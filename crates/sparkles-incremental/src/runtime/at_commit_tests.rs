//! What a commit with views does to them when it fails, waits or is cancelled, and what
//! it does to the writers and readers beside it.

use super::*;
use sparkles_core::commit::CommitKind;
use sparkles_core::guard::PublishHook;
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::StoreOptions;
use sparkles_core::task::Cancellation;
use std::sync::atomic::AtomicUsize;

const ROWS: &str = "SELECT ?s ?v WHERE { ?s <urn:v> ?v }";

fn upd(s: &Store, text: &str) -> Result<()> {
    update(s, text, &QueryOptions::default()).map(drop)
}

/// `n` rows of the views' query from the subject `from` on.
fn data(from: usize, n: usize) -> String {
    (from..from + n)
        .map(|i| format!("<urn:s{i}> <urn:v> \"value {i}\" . "))
        .collect()
}

fn insert(s: &Store, from: usize, n: usize) -> Result<()> {
    upd(s, &format!("INSERT DATA {{ {} }}", data(from, n)))
}

/// Insert one row with `o`.
fn insert_with(s: &Store, o: WriteOptions) -> Result<()> {
    let mut t = s.write_with(CommitKind::Update, o);
    let quad = oxrdf::Quad::new(
        oxrdf::NamedNode::new_unchecked("urn:new"),
        oxrdf::NamedNode::new_unchecked("urn:v"),
        oxrdf::Literal::new_simple_literal("new"),
        oxrdf::GraphName::DefaultGraph,
    );
    let ids = t.encode_quad(&quad, &mut Default::default())?;
    t.insert(ids)?;
    t.commit().map(drop)
}

fn at_commit(text: &str) -> ViewDef {
    ViewDef {
        maintenance: views::Maintenance::Commit,
        ..ViewDef::table(text)
    }
}

fn guarding(text: &str) -> ViewDef {
    ViewDef {
        on_failure: Some(views::OnFailure::Reject),
        ..at_commit(text)
    }
}

fn runtime(s: &Store, options: RuntimeOptions) -> Arc<Runtime> {
    let rt = Runtime::open(None, s.dataset_id(), options);
    rt.set_host(Arc::new(OpenHost));
    rt
}

fn state(rt: &Runtime, s: &Store, name: &str) -> ViewState {
    rt.get(s, name).expect("the view").state
}

fn cell(rt: &Runtime, name: &str) -> Arc<Cell> {
    rt.reg.lock().view(name).unwrap().cell.clone().unwrap()
}

/// Whether the locked state of `name` holds as many rows as the store has at its head.
fn complete(rt: &Runtime, s: &Store, name: &str) -> bool {
    let cell = cell(rt, name);
    let st = cell.state.lock();
    let rows = sparkles_core::sparql::query(s.snapshot(), ROWS, &QueryOptions::default())
        .unwrap()
        .test_application_rows()
        .len();
    st.circuit.applied == s.snapshot().commit && st.circuit.result.total() as usize == rows
}

/// A waiter for the pool's memory is called back once the writer is released, whether the
/// commit is published and suspends a view, refused by a view, abandoned by its hook or
/// unwound by it, so a
/// callback that writes to the store finds the writer free.
#[test]
fn a_memory_waiter_can_write_when_a_commit_returns_memory() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Suspending,
        RefusedByAView,
        RefusedByTheHook,
        Unwound,
    }
    for case in [
        Case::Suspending,
        Case::RefusedByAView,
        Case::RefusedByTheHook,
        Case::Unwound,
    ] {
        let s = Arc::new(Store::in_memory(StoreOptions::default()));
        insert(&s, 0, 3000).unwrap();
        let pool = QueryPool::new(64 << 20);
        let rt = Runtime::open_with_pool(
            None,
            s.dataset_id(),
            RuntimeOptions::default(),
            Some(pool.clone()),
        );
        rt.set_host(Arc::new(OpenHost));
        let mut names = vec!["a"];
        rt.put(&s, "a", at_commit(ROWS)).unwrap();
        if case != Case::Suspending {
            names.push("b");
            rt.put(&s, "b", guarding("SELECT ?v WHERE { ?s <urn:v> ?v }"))
                .unwrap();
        }
        rt.round(&s);
        // a waiter for one byte more than is free, which any returned grant wakes
        let need = 4u64 << 20;
        let filler = pool
            .work_parent()
            .reserve(pool.capacity() - need - pool.granted() + 1)
            .unwrap();
        let wrote = Arc::new(Mutex::new(None));
        let (store, outcome) = (s.clone(), wrote.clone());
        let called = AtomicBool::new(false);
        let ticket = pool.enter(
            need,
            Some(Arc::new(move || {
                // the write returns memory too and can call back while it runs
                if called.swap(true, Ordering::AcqRel) {
                    return;
                }
                // the callback runs in the writer's thread, whose passes may fail
                let failing = PASS_CANCEL.with(|c| c.borrow_mut().take());
                let o = WriteOptions {
                    no_wait: true,
                    ..Default::default()
                };
                let written = insert_with(&store, o).map_err(|e| e.to_string());
                PASS_CANCEL.with(|c| *c.borrow_mut() = failing);
                *outcome.lock() = Some(written);
            })),
        );
        assert!(wrote.lock().is_none(), "{case:?}: the waiter waits");
        let hooked = |hook: PublishHook| {
            insert_with(
                &s,
                WriteOptions {
                    before_publish: Some(hook),
                    ..Default::default()
                },
            )
        };
        match case {
            Case::Suspending | Case::RefusedByAView => {
                PASS_CANCEL.with(|c| *c.borrow_mut() = Some(Arc::new(AtomicBool::new(true))));
                let written = insert(&s, 5000, 1);
                PASS_CANCEL.with(|c| *c.borrow_mut() = None);
                if case == Case::Suspending {
                    written.unwrap();
                } else {
                    assert_eq!(written.unwrap_err().code(), "view-maintenance");
                }
            }
            Case::RefusedByTheHook => {
                hooked(PublishHook::new(|| Err(Error::invalid("refused")))).unwrap_err();
            }
            Case::Unwound => {
                let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    hooked(PublishHook::new(|| panic!("a hook that panics")))
                }));
                assert!(unwound.is_err());
            }
        }
        assert_eq!(*wrote.lock(), Some(Ok(())), "{case:?}");
        drop(ticket);
        drop(filler);
        if case == Case::Suspending {
            rt.rebuild("a").unwrap();
        }
        rt.round(&s);
        for name in names {
            assert_eq!(state(&rt, &s, name), ViewState::Current, "{case:?} {name}");
            assert!(complete(&rt, &s, name), "{case:?} {name}");
        }
        rt.close(&s);
    }
}

/// Views of one query share a circuit, which runs under the largest of their budgets. A
/// write is refused when its state would pass the budget of any of them that rejects.
#[test]
fn each_rejecting_view_holds_the_shared_state_to_its_own_budget() {
    let s = Store::in_memory(StoreOptions::default());
    insert(&s, 0, 100).unwrap();
    let rt = runtime(&s, RuntimeOptions::default());
    rt.put(&s, "large", guarding(ROWS)).unwrap();
    rt.round(&s);
    let bytes = cell(&rt, "large").info.lock().bytes;
    let small = ViewDef {
        memory_bytes: bytes * 2,
        ..guarding(ROWS)
    };
    rt.put(&s, "small", small).unwrap();
    rt.round(&s);
    assert!(Arc::ptr_eq(&cell(&rt, "large"), &cell(&rt, "small")));
    let head = s.snapshot().commit;
    let e = insert(&s, 100, 2000).unwrap_err();
    assert_eq!(e.code(), "view-maintenance");
    let text = e.to_string();
    assert!(text.contains("over-budget"), "{text}");
    assert!(
        text.contains("\"small\"") && !text.contains("\"large\""),
        "only the view whose budget is passed refuses: {text}"
    );
    assert_eq!(s.snapshot().commit, head);
    // a write that fits goes through, and neither view was suspended
    insert(&s, 100, 5).unwrap();
    for name in ["small", "large"] {
        assert_eq!(state(&rt, &s, name), ViewState::Current, "{name}");
        assert!(complete(&rt, &s, name));
    }
    rt.round(&s);
    assert_eq!(state(&rt, &s, "small"), ViewState::Current);
    // without the small view the same write goes through
    rt.delete("small").unwrap();
    insert(&s, 200, 2000).unwrap();
    assert!(complete(&rt, &s, "large"));
}

/// The writer's cancellation and deadline end its wait for a busy circuit. The write fails
/// with the writer's error, and the view goes on.
#[test]
fn a_cancelled_writer_stops_waiting_for_a_busy_view() {
    for def in [at_commit(ROWS), guarding(ROWS)] {
        let s = Store::in_memory(StoreOptions::default());
        let rt = runtime(&s, RuntimeOptions::default());
        rt.put(&s, "v", def).unwrap();
        rt.round(&s);
        let cell = cell(&rt, "v");
        let flag = Arc::new(AtomicBool::new(false));
        let cancelled = WriteOptions {
            cancellation: Some(Cancellation::from_flags([flag.clone()])),
            ..Default::default()
        };
        let busy = cell.state.lock();
        let t0 = Instant::now();
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| insert_with(&s, cancelled));
            std::thread::sleep(Duration::from_millis(60));
            assert!(!writer.is_finished(), "the writer waits for the circuit");
            flag.store(true, Ordering::Release);
            let e = writer.join().unwrap().unwrap_err();
            assert!(matches!(e, Error::Cancelled), "{e}");
        });
        let e = insert_with(
            &s,
            WriteOptions {
                deadline: Some(Instant::now() + Duration::from_millis(60)),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(e, Error::Timeout), "{e}");
        assert!(t0.elapsed() < rt.opts.read().pass_timeout / 2);
        drop(busy);
        assert_eq!(s.snapshot().commit, 0);
        insert(&s, 0, 3).unwrap();
        assert_eq!(state(&rt, &s, "v"), ViewState::Current);
        assert!(complete(&rt, &s, "v"));
    }
}

/// A cancellation that arrives while the views' passes run ends the write as cancelled.
/// It says nothing about the views, so none is suspended.
#[test]
fn a_writer_cancelled_during_a_pass_suspends_no_view() {
    let s = Store::in_memory(StoreOptions::default());
    let hurried = RuntimeOptions {
        pass_timeout: Duration::from_millis(20),
        ..Default::default()
    };
    let rt = runtime(&s, RuntimeOptions::default());
    rt.put(&s, "v", at_commit(ROWS)).unwrap();
    rt.round(&s);
    // a circuit that stays busy is behind the commit that did not wait for it
    let held = cell(&rt, "v");
    let busy = held.state.lock();
    rt.set_options(hurried);
    insert(&s, 0, 3).unwrap();
    rt.set_options(RuntimeOptions::default());
    drop(busy);
    assert_eq!(state(&rt, &s, "v"), ViewState::Behind { commits: 1 });
    // the next commit applies that commit first, and is cancelled right after it
    let flag = Arc::new(AtomicBool::new(false));
    let cancel = flag.clone();
    s.set_failpoint(
        "view-pass-applied",
        Some(Arc::new(move |_| cancel.store(true, Ordering::Release))),
    );
    let e = insert_with(
        &s,
        WriteOptions {
            cancellation: Some(Cancellation::from_flags([flag])),
            ..Default::default()
        },
    )
    .unwrap_err();
    s.set_failpoint("view-pass-applied", None);
    assert!(matches!(e, Error::Cancelled), "{e}");
    assert_eq!(state(&rt, &s, "v"), ViewState::Building);
    insert(&s, 10, 3).unwrap();
    assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    assert!(complete(&rt, &s, "v"));
}

/// The control of a pass inside a commit ends with the writer's flag, its further sources
/// and its deadline, and with the pass timeout when that comes first.
#[test]
fn a_pass_inside_a_commit_follows_the_writer() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = runtime(&s, RuntimeOptions::default());
    let flags = [(); 2].map(|()| Arc::new(AtomicBool::new(false)));
    for flag in &flags {
        let o = WriteOptions {
            cancel: Some(flags[0].clone()),
            cancellation: Some(Cancellation::from_flags([flags[1].clone()])),
            ..Default::default()
        };
        let control = rt.control_inside(Some(&Inside::new(&o)));
        control.check().unwrap();
        flag.store(true, Ordering::Release);
        assert!(matches!(control.check(), Err(Error::Cancelled)));
        flag.store(false, Ordering::Release);
    }
    let at = |deadline| {
        let o = WriteOptions {
            deadline,
            ..Default::default()
        };
        rt.control_inside(Some(&Inside::new(&o))).deadline.unwrap()
    };
    let now = Instant::now();
    assert_eq!(at(Some(now)), now);
    let timeout = rt.opts.read().pass_timeout;
    assert!(at(Some(now + timeout * 10)) < now + timeout * 2);
    assert!(at(None) < now + timeout * 2);
}

/// The net changes of a commit take their memory from the pool. Without it the views
/// evaluate their queries again, and the pool gets everything back.
#[test]
fn a_commit_without_memory_for_its_changes_evaluates_again() {
    let s = Store::in_memory(StoreOptions::default());
    let pool = QueryPool::new(16 << 20);
    let rt = Runtime::open_with_pool(
        None,
        s.dataset_id(),
        RuntimeOptions::default(),
        Some(pool.clone()),
    );
    rt.set_host(Arc::new(OpenHost));
    // the view's own state stays small whatever the commit adds
    rt.put(
        &s,
        "v",
        at_commit("SELECT (COUNT(*) AS ?n) WHERE { ?s <urn:v> ?v }"),
    )
    .unwrap();
    insert(&s, 0, 10).unwrap();
    rt.round(&s);
    let evaluations = |rt: &Runtime| rt.counters.resets.load(Ordering::Relaxed);
    let before = evaluations(&rt);
    insert(&s, 100, 20_000).unwrap();
    assert_eq!(evaluations(&rt), before, "the changes fit");
    let filler = pool
        .work_parent()
        .reserve(pool.capacity() - pool.granted() - (512 << 10))
        .unwrap();
    let granted = pool.granted();
    let _ = insert(&s, 50_000, 20_000);
    assert!(
        evaluations(&rt) > before || matches!(state(&rt, &s, "v"), ViewState::Suspended { .. }),
        "changes of about a megabyte do not fit"
    );
    assert!(pool.granted() <= granted + (64 << 10), "nothing is kept");
    drop(filler);
    rt.close(&s);
    assert_eq!(pool.granted(), 0);
}

/// A commit that publishes views wakes the readers that wait for them, and it does not
/// stand in for the worker's round that `settle_checked` asks for.
#[test]
fn a_commit_is_not_a_round() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = runtime(&s, RuntimeOptions::default());
    rt.put(&s, "v", at_commit(ROWS)).unwrap();
    rt.round(&s);
    assert!(
        !rt.settle_checked(Duration::from_millis(5)),
        "no worker runs"
    );
    let settled = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            let done = rt.settle_checked(Duration::from_secs(20));
            settled.fetch_add(1, Ordering::SeqCst);
            done
        });
        let epoch = rt.round_epoch();
        for n in 0..20 {
            insert(&s, n, 1).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(state(&rt, &s, "v"), ViewState::Current);
        assert!(
            rt.wait_round_after(epoch, Instant::now()),
            "readers are told of the commits"
        );
        assert_eq!(settled.load(Ordering::SeqCst), 0, "no round has run");
        rt.complete_round();
        assert!(waiter.join().unwrap());
    });
}

/// An evaluation at the commit the circuit is already at can order ties otherwise. A
/// subscriber that names the old order at that commit, or an earlier commit, then gets
/// the whole result instead of nothing or a diff from rows it does not have.
#[test]
fn a_rebuild_that_moves_ties_at_one_commit_ends_the_order() {
    let text = "SELECT ?s WHERE { ?s <urn:v> ?v } ORDER BY (STRLEN(STR(?s)) > 1000)";
    let s = Store::in_memory(StoreOptions::default());
    let rt = runtime(&s, RuntimeOptions::default());
    // new terms get their ids in the order they arrive and a compaction sorts them
    for name in ["z", "m", "x", "b"] {
        upd(&s, &format!("INSERT DATA {{ <urn:{name}> <urn:v> 1 }}")).unwrap();
    }
    let live = rt.live(&s, text, None, &LiveOptions::default()).unwrap();
    let rows = |e: &LiveEvent| match e {
        LiveEvent::Snapshot { rows, .. } => rows.iter().map(|r| r.terms.clone()).collect(),
        e => panic!("{e:?}"),
    };
    let first: Vec<_> = rows(&live.try_next().unwrap());
    let earlier = s.snapshot().commit;
    upd(&s, "INSERT DATA { <urn:a> <urn:v> 1 }").unwrap();
    rt.round(&s);
    live.try_next().expect("the new row");
    let order = live.order().expect("an order");
    let resume = |after, order| {
        let o = LiveOptions {
            after: Some(after),
            order,
            ..Default::default()
        };
        rt.live(&s, text, None, &o).unwrap()
    };
    let at = s.snapshot().commit;
    assert!(matches!(
        resume(earlier, Some(order)).try_next(),
        Some(LiveEvent::Diff { .. })
    ));
    assert!(resume(at, Some(order)).try_next().is_none());

    s.compact().unwrap();
    assert_eq!(s.snapshot().commit, at, "a compaction is no commit");
    let mut deferred = DeferredDrops::default();
    {
        let mut st = live.slot.state.lock();
        rt.build(&s, &live.slot, &mut st, None, &mut deferred);
        assert_eq!(st.circuit.applied, at);
        assert!(
            st.circuit.moves_row_count().is_some_and(|n| n > 0),
            "the example needs ties that move"
        );
        assert!(st.history.lock().entries.is_empty());
    }
    drop(deferred);
    let now = resume(at, None);
    let fresh: Vec<_> = rows(&now.try_next().unwrap());
    assert_ne!(fresh[..first.len()], first[..]);
    let renewed = now.order().unwrap();
    assert_ne!(renewed, order);
    for after in [earlier, at] {
        let e = resume(after, Some(order)).try_next();
        assert!(
            matches!(&e, Some(LiveEvent::Snapshot { reset: true, .. })),
            "after {after}: {e:?}"
        );
    }
    assert!(resume(at, Some(renewed)).try_next().is_none());
    // the subscriber that was there all along is told of the moves and the new order
    assert!(matches!(live.try_next(), Some(LiveEvent::Diff { .. })));
    assert_eq!(live.order(), Some(renewed));
}

/// A control whose further source cancels from its check number `at` on (from 0), and
/// the number of its checks so far.
fn cancelled_at(at: usize) -> (Control, Arc<AtomicUsize>) {
    let checks = Arc::new(AtomicUsize::new(0));
    let seen = checks.clone();
    let source = Cancellation::from_check(move || seen.fetch_add(1, Ordering::SeqCst) >= at);
    let mut control = Control::none();
    control.cancel = control.cancel.with_sources(source);
    (control, checks)
}

/// The changes a catch-up reads, net or one commit at a time as for `keepCommits`, end
/// with every source of the writer's cancellation, whichever check of the change reader
/// or of the collection after it meets it.
#[test]
fn a_cancelled_writer_collects_no_changes() {
    let s = Store::in_memory(StoreOptions::default());
    let _recent = s.subscribe_deltas();
    insert(&s, 0, 3000).unwrap();
    insert(&s, 3000, 3000).unwrap();
    // the checks of the change reader alone
    let (control, checks) = cancelled_at(usize::MAX);
    let options = sparkles_core::store::ChangesOptions {
        max_commits: 1000,
        ..Default::default()
    };
    let page = s.commit_deltas_with(0, &options, &control).unwrap();
    assert_eq!(page.commits.len(), 2);
    let reader = checks.load(Ordering::SeqCst);
    assert!(reader > 0);

    let net = |control: &Control| {
        let d = DeltaSet::read(&s, 0, control);
        assert_eq!(d.added.len(), if d.complete { 6000 } else { 0 });
        d.complete
    };
    let stepped = |control: &Control| match DeltaSet::steps(&s, 0, control) {
        Some(steps) => {
            assert_eq!(steps.len(), 2);
            true
        }
        None => false,
    };
    type Probe<'a> = (&'a str, &'a dyn Fn(&Control) -> bool);
    let collections: [Probe<'_>; 2] = [("net", &net), ("stepped", &stepped)];
    for (what, collect) in collections {
        let (control, checks) = cancelled_at(usize::MAX);
        assert!(collect(&control), "{what}");
        let all = checks.load(Ordering::SeqCst);
        assert!(all > reader, "{what}: the collection checks too");
        for at in 0..all {
            let (control, checks) = cancelled_at(at);
            assert!(
                !collect(&control),
                "{what}: cancelled at check {at} of {all}"
            );
            let asked = checks.load(Ordering::SeqCst);
            assert!(asked <= at + 2, "{what}: {asked} checks after check {at}");
        }
    }
}

/// The snapshots that a catch-up reconstructs, before net changes and of each commit of a
/// run, end with the control's cancellation at every check and with its deadline. Neither
/// is kept, so the next reader gets the snapshot.
#[test]
fn a_cancelled_reconstruction_leaves_the_changes_usable() {
    let s = Store::in_memory(StoreOptions::default());
    let _recent = s.subscribe_deltas();
    for from in [0, 3000, 6000] {
        insert(&s, from, 3000).unwrap();
    }
    let late = Control {
        deadline: Some(Instant::now()),
        ..Control::none()
    };
    let rows = |snap: &Arc<Snapshot>| {
        sparkles_core::sparql::query(snap.clone(), ROWS, &QueryOptions::default())
            .unwrap()
            .test_application_rows()
            .len()
    };

    let set = || DeltaSet::read(&s, 1, &Control::none());
    let (control, checks) = cancelled_at(usize::MAX);
    set().old_with(&control).unwrap();
    let all = checks.load(Ordering::SeqCst);
    assert!(all >= 6, "6000 changes have only {all} checks");
    for at in 0..all {
        let d = set();
        let stopped = d.old_with(&cancelled_at(at).0);
        assert!(matches!(stopped, Err(Error::Cancelled)), "net, check {at}");
        assert!(matches!(d.old_with(&late), Err(Error::Timeout)));
        assert_eq!(rows(&d.old().unwrap()), 3000);
    }

    let steps = || DeltaSet::steps(&s, 0, &Control::none()).unwrap();
    let (control, checks) = cancelled_at(usize::MAX);
    steps().next_with(&control).unwrap().unwrap();
    let all = checks.load(Ordering::SeqCst);
    assert!(all >= 3, "3000 changes have only {all} checks");
    for at in 0..all {
        let mut run = steps();
        let stopped = run.next_with(&cancelled_at(at).0);
        assert!(
            matches!(stopped, Some(Err(Error::Cancelled))),
            "stepped, check {at}"
        );
        assert!(matches!(run.next_with(&late), Some(Err(Error::Timeout))));
        assert_eq!(run.len(), 3, "the commit is still the next one");
        for commit in 1..=3 {
            let step = run.next().unwrap().unwrap();
            assert_eq!(step.snapshot.commit, commit);
            assert_eq!(rows(&step.snapshot), 3000 * commit as usize);
        }
        assert!(run.next().is_none());
    }
}

/// A writer that is cancelled while a view catches up fails as cancelled wherever the
/// cancellation meets it, with and without `keepCommits`, and suspends no view.
#[test]
fn a_writer_cancelled_during_a_catch_up_suspends_no_view() {
    for keep in [0, 4] {
        let mut cancelled = 0;
        for at in (0..).map(|n| n * 3) {
            let s = Store::in_memory(StoreOptions::default());
            let rt = runtime(&s, RuntimeOptions::default());
            let def = ViewDef {
                keep_commits: keep,
                ..at_commit(ROWS)
            };
            rt.put(&s, "v", def).unwrap();
            rt.round(&s);
            // commits that do not wait for the busy circuit leave it behind
            let held = cell(&rt, "v");
            let busy = held.state.lock();
            rt.set_options(RuntimeOptions {
                pass_timeout: Duration::from_millis(5),
                ..Default::default()
            });
            insert(&s, 0, 2000).unwrap();
            insert(&s, 2000, 2000).unwrap();
            rt.set_options(RuntimeOptions::default());
            drop(busy);
            assert_eq!(state(&rt, &s, "v"), ViewState::Behind { commits: 2 });
            let (control, _) = cancelled_at(at);
            let written = insert_with(
                &s,
                WriteOptions {
                    cancellation: control.cancel.sources().cloned(),
                    ..Default::default()
                },
            );
            let what = format!("keepCommits {keep}, check {at}");
            let done = match written {
                Ok(()) => true,
                Err(Error::Cancelled) => false,
                Err(e) => panic!("{what}: {e}"),
            };
            let after = state(&rt, &s, "v");
            assert!(!matches!(after, ViewState::Suspended { .. }), "{what}");
            rt.round(&s);
            assert_eq!(state(&rt, &s, "v"), ViewState::Current, "{what}");
            assert!(complete(&rt, &s, "v"), "{what}");
            if done {
                break;
            }
            cancelled += 1;
        }
        assert!(cancelled > 0, "keepCommits {keep}");
    }
}

/// An abandoned commit whose pass evaluated an ordered view again returns the rows of
/// the moves with the rest of the state, before any round recovers the view.
#[test]
fn an_abandoned_evaluation_keeps_no_moves() {
    for abandoned in [false, true] {
        let s = Store::in_memory(StoreOptions::default());
        insert(&s, 0, 50).unwrap();
        let rt = runtime(&s, RuntimeOptions::default());
        rt.put(&s, "v", at_commit(&format!("{ROWS} ORDER BY ?v ?s")))
            .unwrap();
        rt.round(&s);
        let cell = cell(&rt, "v");
        // the pass inside the next commit evaluates the query again
        cell.state.lock().circuit.require_rebuild();
        let refuse = PublishHook::new(|| Err(Error::invalid("refused")));
        let written = insert_with(
            &s,
            WriteOptions {
                before_publish: abandoned.then_some(refuse),
                ..Default::default()
            },
        );
        assert_eq!(written.is_err(), abandoned);
        {
            let st = cell.state.lock();
            let moves = st.circuit.moves_row_count();
            if abandoned {
                assert_eq!(moves, None, "the abandoned moves are dropped");
                assert_eq!(st.circuit.result.total(), 0);
            } else {
                assert!(
                    moves.is_some_and(|n| n > 0),
                    "the evaluation has moves to report"
                );
            }
        }
        rt.round(&s);
        assert_eq!(state(&rt, &s, "v"), ViewState::Current);
        assert!(complete(&rt, &s, "v"));
    }
}

/// After an abandoned commit the worker evaluates the view again. A write meanwhile waits
/// for that evaluation, so a view that rejects still holds.
#[test]
fn a_write_waits_for_the_evaluation_after_an_abandoned_commit() {
    const WAIT: Duration = Duration::from_secs(20);
    let s = Store::in_memory(StoreOptions::default());
    insert(&s, 0, 5).unwrap();
    let rt = runtime(&s, RuntimeOptions::default());
    let small = ViewDef {
        memory_bytes: 1 << 20,
        ..guarding(ROWS)
    };
    rt.put(&s, "v", small).unwrap();
    rt.round(&s);
    insert(&s, 100, 20_000).unwrap_err();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let paused = Mutex::new(Some((entered_tx, release_rx)));
    *rt.note_pass_hook.lock() = Some(Arc::new(move |_| {
        let first = paused.lock().take();
        if let Some((entered, release)) = first {
            entered.send(()).unwrap();
            let _ = release.recv_timeout(WAIT);
        }
    }));
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| rt.round(&s));
        entered.recv_timeout(WAIT).expect("the evaluation runs");
        let writer = scope.spawn(|| insert(&s, 100, 20_000));
        std::thread::sleep(Duration::from_millis(60));
        release.send(()).unwrap();
        let e = writer.join().unwrap().expect_err("the view holds");
        assert_eq!(e.code(), "view-maintenance", "{e}");
        worker.join().unwrap();
    });
    *rt.note_pass_hook.lock() = None;
    insert(&s, 50, 1).unwrap();
    assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    assert!(complete(&rt, &s, "v"));
}

/// A host whose reading of aggregate errors sets the mode of the circuits.
struct ModeHost(sparkles_core::sparql::AggregateErrors);

impl Host for ModeHost {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, _: &str) -> Result<String> {
        Err(Error::NotFound("none".into()))
    }
    fn aggregate_errors(&self) -> sparkles_core::sparql::AggregateErrors {
        self.0
    }
}

/// A view that an open could not evaluate in time, because a host was installed meanwhile,
/// is evaluated by the first write, so a view that rejects holds from that write on. When
/// the circuit has to change its mode first, which only the worker does, the write is
/// refused.
#[test]
fn a_view_that_an_open_left_unsettled_still_refuses() {
    use sparkles_core::sparql::AggregateErrors;
    for mode_changes in [false, true] {
        let s = Store::in_memory(StoreOptions::default());
        insert(&s, 0, 5).unwrap();
        let rt = runtime(&s, RuntimeOptions::default());
        let small = ViewDef {
            memory_bytes: 1 << 20,
            ..guarding(ROWS)
        };
        rt.put(&s, "v", small).unwrap();
        // the preparation is interrupted at its deadline
        rt.set_options(RuntimeOptions {
            pass_timeout: Duration::ZERO,
            ..Default::default()
        });
        let weak = Arc::downgrade(&rt);
        *rt.busy_locked_hook.lock() = Some(Arc::new(move || {
            let rt = weak.upgrade().unwrap();
            rt.set_host(Arc::new(ModeHost(AggregateErrors::default())));
        }));
        rt.prepare_commit_views(&s);
        *rt.busy_locked_hook.lock() = None;
        rt.set_options(RuntimeOptions::default());
        assert!(cell(&rt, "v").info.lock().status == Status::Building);
        if mode_changes {
            rt.set_host(Arc::new(ModeHost(AggregateErrors::Sparkles)));
            rt.refresh_mode();
            let e = insert(&s, 50, 1).unwrap_err();
            assert_eq!(e.code(), "view-maintenance", "{e}");
            rt.round(&s);
        }
        let e = insert(&s, 100, 20_000).unwrap_err();
        assert_eq!(e.code(), "view-maintenance", "{e}");
        assert!(e.to_string().contains("over-budget"), "{e}");
        insert(&s, 50, 1).unwrap();
        assert!(complete(&rt, &s, "v"));
        rt.round(&s);
        assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    }
}
