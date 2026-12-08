//! Shared in-flight reconstruction of historical snapshots: concurrent readers of one
//! commit share one replay, readers of other commits do not wait for it, and a failed,
//! cancelled or panicking leader wakes its waiters to try again.

use super::*;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

fn persistent(dir: &Path) -> Store {
    let store = Store::open(
        dir,
        StoreOptions {
            build: crate::builder::BuildOptions {
                threads: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    store
        .set_retention(crate::history::Retention {
            keep_commits: Some(64),
            keep_age_ms: None,
            max_bytes: None,
        })
        .unwrap();
    store
}

fn insert(store: &Store, name: &str) -> Receipt {
    let mut txn = store.write_with(CommitKind::Update, Default::default());
    let quad = Quad::new(
        NamedNode::new(format!("urn:{name}")).unwrap(),
        NamedNode::new("urn:p").unwrap(),
        NamedNode::new("urn:o").unwrap(),
        GraphName::DefaultGraph,
    );
    let q = txn.encode_quad(&quad, &mut Default::default()).unwrap();
    txn.insert(q).unwrap();
    txn.commit().unwrap()
}

/// A store with `n` single-quad commits; returns the receipts.
fn history(store: &Store, n: usize) -> Vec<Receipt> {
    (0..n).map(|i| insert(store, &format!("s{i}"))).collect()
}

fn quads(snap: &Snapshot) -> usize {
    let mut n = 0;
    snap.for_each_quad(|_| {
        n += 1;
        Ok(())
    })
    .unwrap();
    n
}

fn materializations(store: &Store) -> u64 {
    store.history.as_ref().unwrap().lock().materializations
}

fn settled(store: &Store) {
    let h = store.history.as_ref().unwrap().lock();
    let f = h.flights.lock();
    assert!(f.inflight.is_empty(), "no reconstruction stays registered");
    assert!(f.reading.is_empty(), "no generation stays held for reading");
}

/// A gate the `history-replay` failpoint blocks on, for the first `blocked` replays.
struct Gate {
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

fn gate(store: &Store, blocked: usize) -> Gate {
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (release, release_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let release_rx = Mutex::new(release_rx);
    let left = Mutex::new(blocked);
    store.set_failpoint(
        "history-replay",
        Some(Arc::new(move |_: &Store| {
            let take = {
                let mut left = left.lock();
                let take = *left > 0;
                *left = left.saturating_sub(1);
                take
            };
            if take {
                let _ = entered_tx.lock().send(());
                let _ = release_rx.lock().recv_timeout(Duration::from_secs(30));
            }
        })),
    );
    Gate { entered, release }
}

impl Gate {
    fn wait_entered(&self) {
        self.entered
            .recv_timeout(Duration::from_secs(30))
            .expect("a reconstruction reached its replay");
    }
}

/// Wait until `n` readers wait on the flight of `(owner, seq)`: the flight's `Arc` count
/// is the table's reference, the leader's and one per waiter.
fn await_waiters(store: &Store, seq: u64, n: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let count = {
            let h = store.history.as_ref().unwrap().lock();
            let f = h.flights.lock();
            f.inflight
                .iter()
                .find(|((_, s), _)| *s == seq)
                .map_or(0, |(_, f)| Arc::strong_count(f))
        };
        if count >= 2 + n {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "readers did not join the flight"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn concurrent_readers_of_one_commit_share_one_reconstruction() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let at = crate::history::At::Commit(receipts[3].commit.seq);
    let before = materializations(&store);
    let gate = gate(&store, 1);
    let snaps = std::thread::scope(|scope| {
        let leader = scope.spawn(|| store.snapshot_at(&at, &Default::default()).unwrap().0);
        gate.wait_entered();
        let waiters: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| store.snapshot_at(&at, &Default::default()).unwrap().0))
            .collect();
        await_waiters(&store, receipts[3].commit.seq, 4);
        gate.release.send(()).unwrap();
        let mut snaps = vec![leader.join().unwrap()];
        snaps.extend(waiters.into_iter().map(|w| w.join().unwrap()));
        snaps
    });
    assert_eq!(
        materializations(&store) - before,
        1,
        "one replay serves all"
    );
    for s in &snaps {
        assert!(
            Arc::ptr_eq(s, &snaps[0]),
            "every reader shares the one state"
        );
    }
    assert_eq!(quads(&snaps[0]), 4);
    settled(&store);
}

#[test]
fn a_reconstruction_in_flight_blocks_no_other_commit_or_writer() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let slow = crate::history::At::Commit(receipts[2].commit.seq);
    let other = crate::history::At::Commit(receipts[8].commit.seq);
    let gate = gate(&store, 1);
    std::thread::scope(|scope| {
        let leader = scope.spawn(|| store.snapshot_at(&slow, &Default::default()).unwrap().0);
        gate.wait_entered();
        // The first replay is parked outside the history lock: another commit is read,
        // the history status is reported and a writer commits meanwhile.
        let (snap, _) = store.snapshot_at(&other, &Default::default()).unwrap();
        assert_eq!(quads(&snap), 9);
        let _ = store.history();
        insert(&store, "during");
        gate.release.send(()).unwrap();
        assert_eq!(quads(&leader.join().unwrap()), 3);
    });
    settled(&store);
}

#[test]
fn a_cancelled_leader_wakes_its_waiters_to_try_again() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let seq = receipts[4].commit.seq;
    let at = crate::history::At::Commit(seq);
    let before = materializations(&store);
    let gate = gate(&store, 1);
    let cancel = Arc::new(AtomicBool::new(false));
    let leader_opts = crate::history::HistoryOptions {
        cancel: Some(cancel.clone()),
        deadline: None,
    };
    std::thread::scope(|scope| {
        let leader = scope.spawn(|| store.snapshot_at(&at, &leader_opts).map(|r| r.0));
        gate.wait_entered();
        let waiters: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| store.snapshot_at(&at, &Default::default()).unwrap().0))
            .collect();
        await_waiters(&store, seq, 3);
        cancel.store(true, Ordering::Relaxed);
        gate.release.send(()).unwrap();
        assert!(matches!(leader.join().unwrap(), Err(Error::Cancelled)));
        for w in waiters {
            assert_eq!(quads(&w.join().unwrap()), 5);
        }
    });
    // the cancelled replay published nothing; one waiter replayed for all
    assert_eq!(materializations(&store) - before, 1);
    settled(&store);
}

#[test]
fn a_panicking_leader_fails_its_flight_without_poisoning_waiters() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let seq = receipts[5].commit.seq;
    let at = crate::history::At::Commit(seq);
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (release, release_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let release_rx = Mutex::new(release_rx);
    let first = AtomicBool::new(true);
    store.set_failpoint(
        "history-replay",
        Some(Arc::new(move |_: &Store| {
            if first.swap(false, Ordering::AcqRel) {
                let _ = entered_tx.lock().send(());
                let _ = release_rx.lock().recv_timeout(Duration::from_secs(30));
                panic!("injected panic during a historical replay");
            }
        })),
    );
    std::thread::scope(|scope| {
        let leader = scope.spawn(|| store.snapshot_at(&at, &Default::default()).map(|r| r.0));
        entered
            .recv_timeout(Duration::from_secs(30))
            .expect("the leader reached its replay");
        let waiters: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| store.snapshot_at(&at, &Default::default()).unwrap().0))
            .collect();
        await_waiters(&store, seq, 3);
        release.send(()).unwrap();
        assert!(leader.join().is_err(), "the leader panicked");
        for w in waiters {
            assert_eq!(quads(&w.join().unwrap()), 6);
        }
    });
    settled(&store);
    // the history lock is usable afterwards
    let (snap, _) = store.snapshot_at(&at, &Default::default()).unwrap();
    assert_eq!(quads(&snap), 6);
}

#[test]
fn a_cancelled_waiter_leaves_the_flight_to_its_leader() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let seq = receipts[6].commit.seq;
    let at = crate::history::At::Commit(seq);
    let gate = gate(&store, 1);
    let cancel = Arc::new(AtomicBool::new(false));
    let waiter_opts = crate::history::HistoryOptions {
        cancel: Some(cancel.clone()),
        deadline: None,
    };
    std::thread::scope(|scope| {
        let leader = scope.spawn(|| store.snapshot_at(&at, &Default::default()).unwrap().0);
        gate.wait_entered();
        let waiter = scope.spawn(|| store.snapshot_at(&at, &waiter_opts).map(|r| r.0));
        await_waiters(&store, seq, 1);
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(waiter.join().unwrap(), Err(Error::Cancelled)));
        // the leader is still parked and its flight still registered
        assert_eq!(
            store
                .history
                .as_ref()
                .unwrap()
                .lock()
                .flights
                .lock()
                .inflight
                .len(),
            1,
            "a waiter's cancellation does not settle the flight"
        );
        gate.release.send(()).unwrap();
        assert_eq!(quads(&leader.join().unwrap()), 7);
    });
    settled(&store);
}

#[test]
fn a_generation_being_replayed_outlives_collection_until_the_read_ends() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            build: crate::builder::BuildOptions {
                threads: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    store
        .set_retention(crate::history::Retention {
            keep_commits: Some(0),
            keep_age_ms: None,
            max_bytes: None,
        })
        .unwrap();
    let receipts = history(&store, 6);
    let at = crate::history::At::Commit(receipts[2].commit.seq);
    store.create_snapshot("held", &at, None).unwrap();
    store.compact().unwrap();
    insert(&store, "after");
    let old = {
        let h = store.history.as_ref().unwrap().lock();
        let current = commit::generation_number(&store.snapshot().generation.name);
        let (&no, entry) = h
            .gens
            .iter()
            .find(|(no, _)| **no != current)
            .expect("the pin keeps the old generation");
        (no, entry.dir.clone())
    };
    let gate = gate(&store, 1);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| store.snapshot_at(&at, &Default::default()).unwrap().0);
        gate.wait_entered();
        // Unpinned and collected while its log is replayed: the generation stays.
        assert!(store.delete_snapshot("held").unwrap());
        store.compact().unwrap();
        assert!(old.1.exists(), "a generation being read is not collected");
        assert!(
            store
                .history
                .as_ref()
                .unwrap()
                .lock()
                .gens
                .contains_key(&old.0)
        );
        gate.release.send(()).unwrap();
        assert_eq!(quads(&reader.join().unwrap()), 3);
    });
    settled(&store);
    // the next collection point removes it
    store.compact().unwrap();
    assert!(
        !old.1.exists(),
        "the next collection removes the old generation"
    );
}

#[test]
fn a_no_wait_or_expiring_reader_does_not_park_on_the_history_lock_after_its_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let gate = gate(&store, 2);
    // a no_wait reader, then a reader with a deadline, each finding the history lock
    // held once its replay starts
    let readers: [(u64, bool); 2] = [
        (receipts[6].commit.seq, true),
        (receipts[4].commit.seq, false),
    ];
    for (seq, no_wait) in readers {
        let at = crate::history::At::Commit(seq);
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let r = if no_wait {
                    let prep =
                        crate::access::Preparation::new(crate::task::Control::none(), 64 << 20)
                            .unwrap()
                            .with_no_wait(true);
                    store
                        .snapshot_at_inner(&at, &prep, Some(64 << 20))
                        .map(|_| ())
                } else {
                    let o = crate::history::HistoryOptions {
                        cancel: None,
                        deadline: Some(std::time::Instant::now() + Duration::from_secs(2)),
                    };
                    store.snapshot_at(&at, &o).map(|_| ())
                };
                let _ = tx.send(r);
            });
            gate.wait_entered();
            let held = store.history.as_ref().unwrap().lock();
            gate.release.send(()).unwrap();
            let r = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the reader returns while the history lock is held");
            drop(held);
            let err = r.expect_err("the reader cannot take the lock");
            if no_wait {
                assert!(err.to_string().contains("no_wait"), "{err}");
            } else {
                assert!(matches!(err, Error::Timeout), "{err:?}");
            }
        });
        settled(&store);
    }
    // the states are read normally once the lock is free
    let (snap, _) = store
        .snapshot_at(
            &crate::history::At::Commit(receipts[6].commit.seq),
            &Default::default(),
        )
        .unwrap();
    assert_eq!(quads(&snap), 7);
    settled(&store);
}

#[test]
fn a_no_wait_reader_does_not_park_on_the_flight_table() {
    let dir = tempfile::tempdir().unwrap();
    let store = persistent(dir.path());
    let receipts = history(&store, 12);
    let flights = store.history.as_ref().unwrap().lock().flights.clone();
    let no_wait = || {
        crate::access::Preparation::new(crate::task::Control::none(), 64 << 20)
            .unwrap()
            .with_no_wait(true)
    };
    // The table is held when the reader looks its commit up: it fails at once.
    let at = crate::history::At::Commit(receipts[5].commit.seq);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let held = flights.lock();
        scope.spawn(|| {
            let prep = no_wait();
            let r = store
                .snapshot_at_inner(&at, &prep, Some(64 << 20))
                .map(|_| ());
            let _ = tx.send(r);
        });
        let r = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the reader returns while the flight table is held");
        drop(held);
        let err = r.expect_err("the reader cannot take the flight table");
        assert!(err.to_string().contains("no_wait"), "{err}");
    });
    settled(&store);
    // The table and the history lock are held when a no_wait leader settles: it wakes
    // its flight and returns, and leaves the settled flight to the next reader.
    let seq = receipts[7].commit.seq;
    let at = crate::history::At::Commit(seq);
    let gate = gate(&store, 1);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let prep = no_wait();
            let r = store
                .snapshot_at_inner(&at, &prep, Some(64 << 20))
                .map(|_| ());
            let _ = tx.send(r);
        });
        gate.wait_entered();
        let held_history = store.history.as_ref().unwrap().lock();
        let held_table = flights.lock();
        gate.release.send(()).unwrap();
        let r = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the leader returns while the flight table is held");
        drop(held_table);
        drop(held_history);
        let err = r.expect_err("the leader cannot publish");
        assert!(err.to_string().contains("no_wait"), "{err}");
    });
    {
        let f = flights.lock();
        let flight = f
            .inflight
            .get(&f.inflight.keys().next().copied().expect("left registered"))
            .cloned()
            .unwrap();
        // The leader settled its flight without the table and returned its error, so
        // no one holds the state it built: the flight left in the table holds only a
        // completion record, not the uncached state.
        assert!(
            matches!(
                flight.settled(),
                Some(crate::history::FlightOutcome::Failed)
            ),
            "the table keeps no state that its leader let go"
        );
        assert_eq!(f.reading.values().sum::<usize>(), 1);
    }
    let before = materializations(&store);
    let (snap, _) = store.snapshot_at(&at, &Default::default()).unwrap();
    assert_eq!(quads(&snap), 8);
    assert_eq!(
        materializations(&store),
        before + 1,
        "the next reader retires the settled flight and builds the state again"
    );
    settled(&store);
}
