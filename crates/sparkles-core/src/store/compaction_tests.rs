//! Compaction in the background: commits made during the build are carried over, and
//! crashes, bulk commits, cancellation, history, quotas, backups and the free-space
//! reserve are handled.
//!
//! Tests of physical block and `partitioned` range rewrites select the legacy writer.
//! An `lsm` flush can leave the seed intact and append an immutable run.

use super::compaction::in_writer_profile;
use super::*;
use crate::history::{At, HistoryOptions, Retention};
use crate::io::RdfFormat;
use crate::sparql::QueryOptions;
use crate::sparql::update::update;
use std::sync::atomic::AtomicI64;

/// `n` subjects from `off`, each with a type and two values, in a few predicates.
fn nt(n: usize, off: usize) -> Source {
    let mut s = String::new();
    for i in off..off + n {
        s.push_str(&format!(
            "<urn:s{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:C{}> .\n<urn:s{i}> <urn:p{}> \"v{i}\" .\n<urn:s{i}> <urn:q> {} .\n",
            i % 5,
            i % 7,
            i % 100
        ));
    }
    Source::from_bytes(s.into_bytes(), RdfFormat::Turtle, None)
}

/// A commit and the dump of its state.
type State = (u64, Vec<String>);

fn upd(s: &Store, u: &str) {
    update(s, u, &QueryOptions::default()).unwrap_or_else(|e| panic!("{u}: {e}"));
}

fn lines(snap: &Snapshot) -> Vec<String> {
    let mut b = Vec::new();
    dump_snapshot(snap, &mut b).unwrap();
    let mut v: Vec<String> = String::from_utf8(b)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    v.sort();
    v
}

fn dump(s: &Store) -> Vec<String> {
    lines(&s.snapshot())
}

fn dump_at(s: &Store, seq: u64) -> Vec<String> {
    let (snap, _) = s
        .snapshot_at(&At::Commit(seq), &HistoryOptions::default())
        .unwrap();
    lines(&snap)
}

/// Write `i` of a sequence that inserts new terms, deletes base quads, deletes quads
/// it inserted, makes blank nodes and changes several quads in one commit.
fn churn(s: &Store, i: usize) {
    let u = match i % 6 {
        0 => format!("INSERT DATA {{ <urn:n{i}> <urn:new> \"new {i}\" }}"),
        1 => format!("DELETE DATA {{ <urn:s{i}> <urn:q> {} }}", i % 100),
        2 => format!(
            "INSERT DATA {{ <urn:n{i}> <urn:p1> {i} . <urn:s{i}> <urn:q> 1000 }} ; DELETE DATA {{ <urn:s{}> <urn:p{}> \"v{}\" }}",
            i + 1,
            (i + 1) % 7,
            i + 1
        ),
        3 => format!(
            "DELETE DATA {{ <urn:n{}> <urn:new> \"new {}\" }}",
            i - 3,
            i - 3
        ),
        4 => {
            format!("INSERT DATA {{ _:b <urn:p1> {i} . GRAPH <urn:g> {{ _:b <urn:q> \"g{i}\" }} }}")
        }
        _ => format!(
            "INSERT DATA {{ <urn:s{}> <urn:q> {} }}",
            i - 4,
            (i - 4) % 100
        ),
    };
    upd(s, &u);
}

/// Write `i` of a sequence like [`churn`]'s that uses only terms of the vocabulary of a
/// store loaded with [`nt`] (and integers, which are inline), so that a partial
/// compaction can fold it: new and deleted quads, types, a named graph, blank nodes and
/// several quads in one commit.
fn churn_known(s: &Store, i: usize) {
    let u = match i % 6 {
        0 => format!("INSERT DATA {{ <urn:s{i}> <urn:q> {} }}", 1000 + i),
        1 => format!("DELETE DATA {{ <urn:s{i}> <urn:q> {} }}", i % 100),
        2 => format!(
            "INSERT DATA {{ <urn:s{i}> a <urn:C{}> . GRAPH <urn:s2> {{ <urn:s{i}> <urn:q> 7 }} }} ; DELETE DATA {{ <urn:s{}> <urn:p{}> \"v{}\" }}",
            (i + 1) % 5,
            i + 1,
            (i + 1) % 7,
            i + 1
        ),
        3 => format!(
            "DELETE DATA {{ <urn:s{}> <urn:q> {} }}",
            i - 3,
            1000 + i - 3
        ),
        4 => format!(
            "INSERT DATA {{ _:b <urn:q> {i} . GRAPH <urn:s2> {{ _:b <urn:p1> \"v{i}\" }} }}"
        ),
        _ => format!(
            "INSERT DATA {{ <urn:s{}> <urn:q> {} }}",
            i - 4,
            (i - 4) % 100
        ),
    };
    upd(s, &u);
}

pub(super) fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        // The PID belongs to the live process, not the durable image.
        // A second handle cannot read a locked byte range on Windows.
        #[cfg(windows)]
        if e.file_name() == "sparkles.lock" {
            continue;
        }
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), &t).unwrap();
        }
    }
}

fn gens(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    v.sort();
    v
}

fn current(root: &Path) -> String {
    std::fs::read_to_string(root.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn volume_commit_during_compaction_counts_output_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::open(
        root,
        StoreOptions {
            min_free_disk_bytes: Some(4096),
            ..crate::store::flat_options()
        },
    )
    .unwrap();
    store.load(&[nt(2048, 0)]).unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    let bytes = snap.generation.disk_bytes();
    let peak = compaction::rebuild_disk_need(bytes, snap.generation.meta.quads, snap.len());
    // More headroom than one build, less than the peak plus its output.
    let capacity = dir_size(root) + 4096 + peak + bytes / 2;
    let _disk = crate::disk::fake::install(root, capacity);
    store.set_failpoint(
        "compact-built",
        Some(Arc::new(move |st: &Store| {
            assert!(crate::disk::free_bytes(st.root().unwrap()).unwrap() < peak + 4096);
            upd(st, "INSERT DATA { <urn:a> <urn:p> <urn:b> }");
        })),
    );
    let report = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.caught_up_commits, 1);
}

#[test]
fn volume_unknown_stream_stops_before_the_first_scratch_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _disk = crate::disk::fake::install(root, 1 << 20);
    let sibling = crate::disk::Reservation::new(root, 0, 1 << 20).unwrap();
    let source = || {
        Source::from_reader(
            std::io::Cursor::new(b"<urn:s> <urn:p> <urn:o> .\n"),
            RdfFormat::NTriples,
            None,
        )
    };
    let builder = Builder::new(root, Default::default()).unwrap().with_volume(
        crate::disk::Reservation::new(root, 0, 0)
            .unwrap()
            .building(root),
    );
    assert!(matches!(
        builder.add_source(&source()),
        Err(Error::StorageFull(_))
    ));
    assert_eq!(dir_size(root), 0, "no scratch bytes can precede admission");
    drop(builder);
    drop(sibling);
    let builder = Builder::new(root, Default::default()).unwrap().with_volume(
        crate::disk::Reservation::new(root, 0, 0)
            .unwrap()
            .building(root),
    );
    builder.add_source(&source()).unwrap();
    assert!(dir_size(root) > 0);
}

#[test]
fn volume_in_memory_bulk_honors_the_temporary_volume_floor() {
    let store = Store::in_memory(StoreOptions {
        min_free_disk_bytes: Some(u64::MAX / 2),
        ..Default::default()
    });
    assert!(matches!(
        store.load_base(&[nt(20, 0)]),
        Err(Error::StorageFull(_))
    ));
    assert!(store.snapshot().is_empty());
}

#[test]
fn volume_zero_floor_bulk_and_commit_obey_a_sibling_promise() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::open(
        root,
        StoreOptions {
            min_free_disk_bytes: None,
            ..crate::store::flat_options()
        },
    )
    .unwrap();
    let _disk = crate::disk::fake::install(root, dir_size(root) + (1 << 20));
    let sibling = crate::disk::Reservation::new(root, 4096, (1 << 20) - 4096).unwrap();
    assert!(matches!(
        store.load_base(&[nt(200, 0)]),
        Err(Error::StorageFull(_))
    ));
    assert!(matches!(
        update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> <urn:b> }",
            &QueryOptions::default()
        ),
        Err(Error::StorageFull(_))
    ));
    drop(sibling);
    store.load_base(&[nt(200, 0)]).unwrap();
}

fn commits_made_during_the_build_are_carried_over(options: fn() -> StoreOptions) {
    for persistent in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = match persistent {
            true => Store::open(&root, options()).unwrap(),
            false => Store::in_memory(StoreOptions::default()),
        };
        let control = Arc::new(Store::in_memory(StoreOptions::default()));
        for x in [&s, &*control] {
            x.load(&[nt(3000, 0)]).unwrap();
        }
        s.compact().unwrap();
        for i in 0..60 {
            churn(&s, i);
            churn(&control, i);
        }
        let head0 = s.head_commit().seq;
        let seen: Arc<Mutex<Vec<State>>> = Default::default();
        s.set_failpoint(
            "compact-built",
            Some(Arc::new({
                let (control, seen) = (control.clone(), seen.clone());
                move |st: &Store| {
                    for i in 60..360 {
                        churn(st, i);
                        churn(&control, i);
                        if i % 61 == 0 {
                            seen.lock().push((st.head_commit().seq, dump(st)));
                        }
                    }
                }
            })),
        );
        let r = s.compact_with(&CompactOptions::default()).unwrap();
        s.set_failpoint("compact-built", None);
        assert_eq!(r.abandoned, None);
        assert_eq!(r.base_commit, head0);
        assert_eq!(r.caught_up_commits, s.head_commit().seq - head0);
        assert!(r.caught_up_commits >= 290, "{r:?}");
        assert_eq!(dump(&s), dump(&control), "persistent: {persistent}");
        assert_eq!(s.snapshot().commit, s.head_commit().seq);
        assert!(!s.snapshot().delta.is_empty());
        assert!(s.writer.lock().tap.is_none());
        if persistent {
            assert_eq!(gens(&root), vec![current(&root)]);
            // the commits of the build read the same from the new generation's log
            for (seq, d) in seen.lock().iter() {
                assert!(*seq > head0);
                assert_eq!(&dump_at(&s, *seq), d, "commit {seq}");
            }
            assert_eq!(dump_at(&s, head0).len(), {
                let (snap, _) = s
                    .snapshot_at(&At::Commit(head0), &Default::default())
                    .unwrap();
                snap.len() as usize
            });
        }
        // later commits, and another compaction with nothing to carry over
        for i in 360..380 {
            churn(&s, i);
            churn(&control, i);
        }
        let r = s.compact_with(&CompactOptions::default()).unwrap();
        assert_eq!(r.caught_up_commits, 0);
        assert!(s.snapshot().delta.is_empty());
        assert_eq!(dump(&s), dump(&control));
        if persistent {
            let head = s.head_commit();
            drop(s);
            let s = Store::open(&root, options()).unwrap();
            assert_eq!(s.head_commit(), head);
            assert_eq!(dump(&s), dump(&control));
        }
    }
}

for_each_layout!(commits_made_during_the_build_are_carried_over);

fn a_reopen_replays_the_carried_commits(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, options()).unwrap();
    s.load(&[nt(1000, 0)]).unwrap();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new(|st: &Store| {
            for i in 0..100 {
                churn(st, i);
            }
        })),
    );
    s.compact().unwrap();
    let (head, d) = (s.head_commit(), dump(&s));
    let delta = s.snapshot().delta.inserts() + s.snapshot().delta.deletes();
    assert!(delta > 0);
    drop(s);
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(s.head_commit(), head);
    assert_eq!(dump(&s), d);
    assert_eq!(
        s.snapshot().delta.inserts() + s.snapshot().delta.deletes(),
        delta
    );
    // and goes on taking commits in the new generation's log
    churn(&s, 100);
    let d = dump(&s);
    drop(s);
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(dump(&s), d);
    // the integrity check finds nothing wrong, next to the open store too
    let r = crate::check::check(&root, &Default::default()).unwrap();
    assert_eq!(r.errors, 0, "{}", r.to_text());
    assert_eq!(r.head, Some(s.head_commit().seq));
    // nor with a pinned generation whose carried-over commits are its last ones
    s.create_snapshot("p", &At::Commit(head.seq - 1), None)
        .unwrap();
    s.set_failpoint("compact-built", Some(Arc::new(|st: &Store| churn(st, 101))));
    s.compact().unwrap();
    drop(s);
    let r = crate::check::check(&root, &Default::default()).unwrap();
    assert_eq!(r.errors, 0, "{}", r.to_text());
    let readable = crate::history::reconstructable_offline(
        &root,
        Store::open(&root, options()).unwrap().dataset_id(),
    )
    .unwrap();
    assert!(
        readable.iter().any(|&(a, b)| a < head.seq && head.seq < b),
        "{readable:?}"
    );
}

for_each_layout!(a_reopen_replays_the_carried_commits);

fn writes_and_reads_go_on_during_a_compaction(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Arc::new(Store::open(&root, options()).unwrap());
    let control = Arc::new(Store::in_memory(StoreOptions::default()));
    for x in [&*s, &*control] {
        x.load(&[nt(4000, 0)]).unwrap();
    }
    s.compact().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (writer_ready_tx, writer_ready_rx) = std::sync::mpsc::channel();
    let (reader_ready_tx, reader_ready_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn({
        let (s, control, stop) = (s.clone(), control.clone(), stop.clone());
        move || {
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) || i < 50 {
                churn(&s, i);
                churn(&control, i);
                i += 1;
                if i == 1 {
                    let _ = writer_ready_tx.send(());
                }
            }
            i
        }
    });
    let reader = std::thread::spawn({
        let (s, stop) = (s.clone(), stop.clone());
        move || {
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) || n == 0 {
                let snap = s.snapshot();
                let r = crate::sparql::query(
                    snap.clone(),
                    "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p",
                    &QueryOptions::default(),
                )
                .unwrap();
                assert!(!r.test_application_rows().is_empty());
                let mut all = 0;
                snap.for_each_quad(|_| {
                    all += 1;
                    Ok(())
                })
                .unwrap();
                assert_eq!(all, snap.len());
                n += 1;
                if n == 1 {
                    let _ = reader_ready_tx.send(());
                }
            }
            n
        }
    });
    writer_ready_rx.recv().unwrap();
    reader_ready_rx.recv().unwrap();
    let r = s
        .compact_with(&CompactOptions {
            threads: Some(2),
            low_priority: true,
            ..Default::default()
        })
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    let writes = writer.join().unwrap();
    let reads = reader.join().unwrap();
    assert!(writes >= 50 && reads > 0);
    assert_eq!(r.abandoned, None);
    assert_eq!(dump(&s), dump(&control));
    let head = s.head_commit();
    drop(Arc::into_inner(s).unwrap());
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(s.head_commit(), head);
    assert_eq!(dump(&s), dump(&control));
}

for_each_layout!(writes_and_reads_go_on_during_a_compaction);

#[test]
fn queries_answer_the_same_after_a_compaction() {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[nt(2000, 0)]).unwrap();
    s.compact().unwrap();
    for i in 0..400 {
        churn(&s, i);
    }
    let qs = [
        "SELECT ?c (COUNT(?s) AS ?n) { ?s a ?c } GROUP BY ?c ORDER BY ?c",
        "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p ORDER BY ?p",
        "SELECT (COUNT(DISTINCT ?o) AS ?n) { ?s ?p ?o }",
        "SELECT (COUNT(*) AS ?n) { ?s <urn:q> ?o FILTER(?o > 50) }",
        "SELECT ?s ?o { ?s <urn:p1> ?o } ORDER BY ?s ?o",
    ];
    let answers = |s: &Store| -> Vec<String> {
        qs.iter()
            .map(|q| {
                let r = crate::sparql::query(s.snapshot(), q, &QueryOptions::default()).unwrap();
                format!("{:?}", r.test_application_rows())
            })
            .collect()
    };
    let before = answers(&s);
    s.set_failpoint(
        "compact-built",
        Some(Arc::new(|st: &Store| {
            for i in 400..420 {
                churn(st, i);
            }
        })),
    );
    s.compact().unwrap();
    s.set_failpoint("compact-built", None);
    let control = Store::in_memory(StoreOptions::default());
    control.load(&[nt(2000, 0)]).unwrap();
    for i in 0..420 {
        churn(&control, i);
    }
    assert_eq!(answers(&s), answers(&control));
    // and with nothing carried over, the answers do not change at all
    s.compact().unwrap();
    assert!(s.snapshot().delta.is_empty());
    assert_eq!(answers(&s), answers(&control));
    assert_ne!(before, answers(&s));
}

#[test]
fn a_crash_at_any_point_recovers() {
    crash_at_each_point(churn, PartialMode::Off, false);
}

#[test]
fn a_crash_during_a_partial_compaction_recovers() {
    crash_at_each_point(churn_known, PartialMode::Always, false);
}

#[test]
fn format6_interrupted_partial_and_catch_up() {
    crash_at_each_point(churn, PartialMode::Always, true);
}

/// Crash a compaction at each of its points, with commits made by `churn` before and
/// during the build, and check what a reopen recovers.
fn crash_at_each_point(churn: fn(&Store, usize), mode: PartialMode, format6: bool) {
    for point in [
        "compact-started",
        "compact-built",
        "compact-indexed",
        "compact-caught-up",
        "compact-before-current",
        "after",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let crash = dir.path().join("crash");
        let s = Store::open(&root, crate::store::flat_options()).unwrap();
        s.set_compaction_settings(Some(CompactionSettings {
            partial: Some(mode),
            ..Default::default()
        }))
        .unwrap();
        s.load_base(&[nt(1500, 0)]).unwrap();
        let runs = *crate::format6::runs::WRITE && mode == PartialMode::Always;
        if runs || (format6 && mode == PartialMode::Always) {
            // Both churn functions write named graphs. Make the initial fold
            // build physical GSPO so that the crash points exercise a partial
            // compaction, and not the full rebuild of a base with virtual GSPO.
            upd(
                &s,
                "INSERT DATA { GRAPH <urn:s2> { <urn:s0> <urn:q> 999 } }",
            );
        }
        let options = CompactOptions {
            format6,
            ..Default::default()
        };
        s.compact_with(&options).unwrap();
        for i in 0..30 {
            churn(&s, i);
        }
        s.set_failpoint(
            "compact-built",
            Some(Arc::new(move |st: &Store| {
                for i in 30..130 {
                    churn(st, i);
                }
            })),
        );
        let state: Arc<Mutex<Option<State>>> = Default::default();
        if point != "after" && point != "compact-built" {
            s.set_failpoint(
                point,
                Some(Arc::new({
                    let (crash, state) = (crash.clone(), state.clone());
                    move |st: &Store| {
                        *state.lock() = Some((st.snapshot().commit, dump(st)));
                        copy_dir(st.root.as_ref().unwrap(), &crash);
                    }
                })),
            );
        }
        if point == "compact-built" {
            s.set_failpoint(
                point,
                Some(Arc::new({
                    let (crash, state) = (crash.clone(), state.clone());
                    move |st: &Store| {
                        for i in 30..130 {
                            churn(st, i);
                        }
                        *state.lock() = Some((st.snapshot().commit, dump(st)));
                        copy_dir(st.root.as_ref().unwrap(), &crash);
                    }
                })),
            );
        }
        let r = s.compact_with(&options).unwrap();
        let expected = if mode == PartialMode::Off {
            "full"
        } else {
            "partial"
        };
        assert_eq!(r.mode, expected, "{point}: {r:?}");
        if runs {
            let snap = s.snapshot();
            let layout = snap
                .generation
                .meta
                .directory
                .as_ref()
                .unwrap()
                .layout
                .as_ref()
                .unwrap();
            assert_eq!(layout.runs.len(), 1, "{point}");
        }
        assert_eq!(r.caught_up_commits, 100, "{point}");
        if point == "after" {
            *state.lock() = Some((s.head_commit().seq, dump(&s)));
            copy_dir(&root, &crash);
        }
        let (head, d) = state.lock().clone().unwrap();
        let c = Store::open(&crash, crate::store::flat_options()).unwrap();
        assert_eq!(c.head_commit().seq, head, "{point}");
        assert_eq!(dump(&c), d, "{point}");
        // the change log lost nothing: the crashed copy records what the original did
        let changes = |s: &Store| -> Vec<(u64, DiffOp, String)> {
            let r = s
                .history_changes(&HistoryQuery {
                    to: Some(HistoryBound::Commit(head)),
                    ..Default::default()
                })
                .unwrap();
            assert!(
                r.unrecorded.iter().all(|u| u.to <= 1),
                "{point}: {:?}",
                r.unrecorded
            );
            r.changes
                .iter()
                .map(|x| (x.commit.seq, x.op, crate::annotations::nquads_line(&x.quad)))
                .collect()
        };
        assert_eq!(changes(&c), changes(&s), "{point}");
        assert_eq!(gens(&crash), vec![current(&crash)], "{point}");
        // the recovered store takes writes and compacts
        churn(&c, 130);
        c.compact_with(&options).unwrap();
        assert_eq!(gens(&crash), vec![current(&crash)], "{point}");
    }
}

fn a_bulk_commit_during_the_build_makes_it_moot(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let opts = StoreOptions {
        bulk_threshold: 1000,
        ..options()
    };
    let s = Store::open(&root, opts.clone()).unwrap();
    s.load(&[nt(500, 0)]).unwrap();
    for i in 0..10 {
        churn(&s, i);
    }
    let reserved: Arc<Mutex<String>> = Default::default();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let reserved = reserved.clone();
            move |st: &Store| {
                *reserved.lock() =
                    format!("gen-{:04}", st.compaction.reserved.load(Ordering::Relaxed));
                churn(st, 10);
                st.load(&[nt(2000, 10_000)]).unwrap();
                churn(st, 11);
            }
        })),
    );
    let before = current(&root);
    let r = s.compact().map(|_| ());
    assert!(r.is_ok());
    s.set_failpoint("compact-built", None);
    let reserved = reserved.lock().clone();
    let now = current(&root);
    assert_ne!(now, before);
    assert_ne!(now, reserved, "the bulk commit took a number of its own");
    assert!(!root.join(&reserved).exists());
    assert_eq!(gens(&root), vec![now.clone()]);
    assert!(s.writer.lock().tap.is_none());
    let d = dump(&s);
    // the report says so
    s.set_failpoint(
        "compact-built",
        Some(Arc::new(|st: &Store| {
            st.load(&[nt(2000, 20_000)]).unwrap();
        })),
    );
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    s.set_failpoint("compact-built", None);
    assert!(r.abandoned.is_some(), "{r:?}");
    assert!(dump(&s).len() > d.len());
    // a compaction afterwards works
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    assert_eq!(r.abandoned, None);
    assert_eq!(gens(&root), vec![current(&root)]);
    drop(s);
    let s = Store::open(&root, opts).unwrap();
    assert_eq!(gens(&root), vec![current(&root)]);
    assert!(dump(&s).len() > d.len());
}

for_each_layout!(a_bulk_commit_during_the_build_makes_it_moot);

fn a_cancelled_compaction_leaves_nothing_behind(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, options()).unwrap();
    s.load(&[nt(500, 0)]).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    s.set_failpoint(
        "compact-started",
        Some(Arc::new({
            let cancel = cancel.clone();
            move |_: &Store| cancel.store(true, Ordering::Relaxed)
        })),
    );
    let before = gens(&root);
    let e = s
        .compact_with(&CompactOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(e, Error::Cancelled), "{e}");
    assert_eq!(gens(&root), before);
    assert!(s.writer.lock().tap.is_none());
    assert!(!s.compaction.running.load(Ordering::Relaxed));
    churn(&s, 0);
    s.set_failpoint("compact-started", None);
    s.compact().unwrap();
    assert_ne!(gens(&root), before);
}

for_each_layout!(a_cancelled_compaction_leaves_nothing_behind);

#[test]
fn only_one_compaction_runs_at_a_time() {
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    s.load(&[nt(200, 0)]).unwrap();
    let inner: Arc<Mutex<Option<String>>> = Default::default();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let inner = inner.clone();
            move |st: &Store| {
                *inner.lock() = Some(st.compact().unwrap_err().to_string());
                assert_eq!(
                    st.compaction_blocker(false).map(|b| b.reason),
                    Some("running")
                );
            }
        })),
    );
    s.compact().unwrap();
    assert!(inner.lock().as_deref().unwrap().contains("already running"));
}

#[test]
fn rebuilds_are_counted_by_reason() {
    let s = Store::in_memory(StoreOptions {
        bulk_threshold: 50,
        ..Default::default()
    });
    assert_eq!(s.rebuilds(RebuildReason::Bulk).count(), 0);
    // Only the large load rebuilds. Both the small first load and the update use the delta.
    s.load(&[nt(10, 0)]).unwrap();
    s.load(&[nt(100, 10)]).unwrap();
    upd(&s, "INSERT DATA { <urn:x> <urn:y> 1 }");
    let bulk = s.rebuilds(RebuildReason::Bulk);
    assert_eq!(bulk.count(), 1, "{bulk:?}");
    assert_eq!(s.rebuilds(RebuildReason::Compact).count(), 0);
    s.compact().unwrap();
    let c = s.rebuilds(RebuildReason::Compact);
    assert_eq!(c.count(), 1, "{c:?}");
    assert!(c.sum_seconds > 0.0);
    // the rebuild lands in exactly one bucket; which one depends on the machine's load
    assert_eq!(c.buckets.iter().filter(|&&n| n == 1).count(), 1, "{c:?}");
    // a dry run publishes nothing and counts nothing
    let dry = crate::guard::WriteOptions {
        dry_run: Some(crate::preview::DryRun::default()),
        ..Default::default()
    };
    match s.load_with(&[nt(100, 200)], CommitKind::Load, &dry) {
        Err(Error::DryRun(p)) => assert!(p.commit.unwrap().bulk),
        r => panic!("not a dry run: {r:?}"),
    }
    assert_eq!(s.rebuilds(RebuildReason::Bulk).count(), 1);
}

fn named_snapshots_and_history_stay_readable(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, options()).unwrap();
    s.load(&[nt(300, 0)]).unwrap();
    for i in 0..10 {
        churn(&s, i);
    }
    let mid = s.head_commit().seq - 5;
    let mid_dump = dump_at(&s, mid);
    s.create_snapshot("mid", &At::Commit(mid), None).unwrap();
    let during: Arc<Mutex<Option<State>>> = Default::default();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let during = during.clone();
            move |st: &Store| {
                for i in 10..20 {
                    churn(st, i);
                }
                // a pin made during the build, at a commit the build does not hold
                let seq = st.head_commit().seq;
                st.create_snapshot("during", &At::Head, None).unwrap();
                *during.lock() = Some((seq, dump(st)));
                churn(st, 20);
            }
        })),
    );
    s.compact().unwrap();
    s.set_failpoint("compact-built", None);
    let (seq, d) = during.lock().clone().unwrap();
    assert_eq!(dump_at(&s, mid), mid_dump);
    assert_eq!(dump_at(&s, seq), d);
    // the old generation is kept for the pin in its middle
    assert_eq!(gens(&root).len(), 2);
    // after the next compaction, the pin made during the build still reads, from the
    // generation whose log holds it
    churn(&s, 21);
    s.compact().unwrap();
    assert_eq!(dump_at(&s, seq), d);
    assert_eq!(dump_at(&s, mid), mid_dump);
    drop(s);
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(dump_at(&s, seq), d);
    assert_eq!(dump_at(&s, mid), mid_dump);
}

for_each_layout!(named_snapshots_and_history_stay_readable);

fn the_retention_window_is_never_cut_short_by_waiting(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let opts = StoreOptions {
        history_max_generations: 2,
        ..options()
    };
    let s = Store::open(&root, opts).unwrap();
    s.load(&[nt(100, 0)]).unwrap();
    s.set_retention(Retention {
        keep_commits: Some(1_000_000),
        ..Default::default()
    })
    .unwrap();
    let mut i = 0;
    let mut step = |s: &Store| {
        for _ in 0..3 {
            churn(s, i);
            i += 1;
        }
    };
    step(&s);
    assert_eq!(s.compaction_blocker(false), None);
    s.compact().unwrap();
    step(&s);
    assert_eq!(s.compaction_blocker(false), None);
    s.compact().unwrap();
    step(&s);
    // a third would make the window drop the first generation
    let b = s.compaction_blocker(false).unwrap();
    assert_eq!(b.reason, "history", "{b:?}");
    assert_eq!(gens(&root).len(), 3);
    // a manual compaction goes ahead
    s.compact().unwrap();
    assert_eq!(gens(&root).len(), 3);
    // without the window, nothing waits
    s.set_retention(Retention::default()).unwrap();
    step(&s);
    assert_eq!(s.compaction_blocker(false), None);
}

for_each_layout!(the_retention_window_is_never_cut_short_by_waiting);

fn a_backup_lease_and_too_little_disk_make_it_wait(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    {
        let s = Store::open(&root, options()).unwrap();
        s.load(&[nt(100, 0)]).unwrap();
        let cur = commit::generation_number(&s.snapshot().generation.name);
        let id = s
            .history
            .as_ref()
            .unwrap()
            .lock()
            .lease(cur, "backup:nightly");
        let b = s.compaction_blocker(false).unwrap();
        assert_eq!(b.reason, "backup");
        assert!(b.detail.contains("backup:nightly"), "{b:?}");
        s.history.as_ref().unwrap().lock().leases.remove(&id);
        assert_eq!(s.compaction_blocker(true), None);
        {
            // overlapping rebuilds keep the blocker until the last one ends
            let first = compaction::Rebuilding::start(&s.compaction.rebuilding);
            let second = compaction::Rebuilding::start(&s.compaction.rebuilding);
            assert_eq!(s.compaction_blocker(false).unwrap().reason, "bulk-load");
            drop(first);
            assert_eq!(s.compaction_blocker(false).unwrap().reason, "bulk-load");
            drop(second);
        }
    }
    let s = Store::open(
        &root,
        StoreOptions {
            min_free_disk_bytes: Some(u64::MAX / 4),
            ..options()
        },
    )
    .unwrap();
    assert_eq!(s.compaction_blocker(true).unwrap().reason, "disk");
    assert_eq!(s.compaction_blocker(false), None);
}

for_each_layout!(a_backup_lease_and_too_little_disk_make_it_wait);

fn the_quota_does_not_count_the_generation_being_built(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, options()).unwrap();
    s.load(&[nt(3000, 0)]).unwrap();
    s.compact().unwrap();
    s.quota.invalidate();
    let used = s.quota.used();
    // room for small commits, not for a second copy of the index
    s.set_quota(Some(used + (64 << 10))).unwrap();
    let ok = Arc::new(AtomicUsize::new(0));
    s.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let ok = ok.clone();
            move |st: &Store| {
                let building = st.root.as_ref().unwrap().join(format!(
                    "gen-{:04}",
                    st.compaction.reserved.load(Ordering::Relaxed)
                ));
                assert!(dir_size(&building) > 64 << 10);
                st.quota.invalidate();
                for i in 0..20 {
                    upd(st, &format!("INSERT DATA {{ <urn:x{i}> <urn:p> {i} }}"));
                    ok.fetch_add(1, Ordering::Relaxed);
                }
            }
        })),
    );
    s.compact().unwrap();
    assert_eq!(ok.load(Ordering::Relaxed), 20);
    // and the old generation is gone again
    s.quota.invalidate();
    assert!(s.quota.used() < used + (64 << 10));
}

for_each_layout!(the_quota_does_not_count_the_generation_being_built);

#[test]
fn settings_are_kept_in_compaction_json() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(s.compaction_settings().is_empty());
    let mut own = CompactionSettings::default();
    own.set("deltaRatio", "0.02").unwrap();
    own.set("enabled", "false").unwrap();
    s.set_compaction_settings(Some(own.clone())).unwrap();
    let j: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join(COMPACTION_FILE)).unwrap()).unwrap();
    assert_eq!(
        j,
        serde_json::json!({"format": 1, "deltaRatio": 0.02, "enabled": false})
    );
    let bad = CompactionSettings {
        delta_ratio: Some(f64::NAN),
        ..Default::default()
    };
    assert!(s.set_compaction_settings(Some(bad)).is_err());
    drop(s);
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert_eq!(s.compaction_settings(), own);
    let p = CompactionPolicy::default().with(&s.compaction_settings());
    assert!(!p.enabled && p.delta_ratio == 0.02 && p.min_delta_quads == 10_000);
    s.set_compaction_settings(None).unwrap();
    assert!(!root.join(COMPACTION_FILE).exists());
    drop(s);
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(s.compaction_settings().is_empty());
    // a damaged file fails the open rather than being ignored
    drop(s);
    std::fs::write(root.join(COMPACTION_FILE), b"{\"deltaRatio\": \"x\"}").unwrap();
    assert!(Store::open(&root, StoreOptions::default()).is_err());
}

fn linked_branch_threshold_discounts_only_its_own_deletions(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let main = Store::open(dir.path(), options()).unwrap();
    main.load_base(&[nt(10, 0)]).unwrap();
    upd(&main, "DELETE DATA { <urn:s0> <urn:q> 0 }");
    assert_eq!(main.compaction_measures().delta_deletes, 1);
    main.create_branch("dev", &Default::default()).unwrap();
    let dev = main.branch("dev").unwrap();
    assert!(dev.snapshot().generation.linked().is_some());
    let policy = CompactionPolicy {
        min_delta_quads: 1,
        delta_ratio: 0.1,
        ..Default::default()
    };
    upd(&dev, "INSERT DATA { <urn:new> <urn:q> 1, 2, 3 }");
    let mut m = dev.compaction_measures();
    m.idle_ms = Some(1000); // Isolate deletion pressure from the write rate.
    assert_eq!((m.delta_quads, m.delta_deletes), (3, 0));
    assert_eq!(policy.effective_threshold(&m), 4);
    assert!(policy.verdict(&m).is_none());
    upd(&dev, "DELETE DATA { <urn:s1> <urn:q> 1 }");
    let mut m = dev.compaction_measures();
    m.idle_ms = Some(1000);
    assert_eq!((m.delta_quads, m.delta_deletes), (4, 1));
    assert_eq!(policy.effective_threshold(&m), 3);
}

for_each_layout!(linked_branch_threshold_discounts_only_its_own_deletions);

fn measures_follow_commits_and_compactions(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let now = Arc::new(AtomicI64::new(5_000_000_000_000));
    let clock = {
        let now = now.clone();
        Arc::new(move || now.load(Ordering::SeqCst)) as Clock
    };
    let s = Store::open(&root, options()).unwrap();
    s.set_clock(clock.clone());
    s.load(&[nt(100, 0)]).unwrap();
    s.compact().unwrap();
    let m = s.compaction_measures();
    assert_eq!((m.base_seq, m.head, m.delta_quads), (1, 1, 0));
    assert_eq!(m.oldest_change_ms, None);
    assert_eq!(m.base_quads, 300);
    let p = CompactionPolicy::default();
    assert_eq!(p.verdict(&m), None);
    now.fetch_add(1000, Ordering::SeqCst);
    churn(&s, 0);
    now.fetch_add(5000, Ordering::SeqCst);
    churn(&s, 1);
    now.fetch_add(2000, Ordering::SeqCst);
    let m = s.compaction_measures();
    assert_eq!((m.base_seq, m.head, m.delta_quads), (1, 3, 2));
    assert_eq!(m.oldest_change_ms, Some(7000));
    assert_eq!(m.idle_ms, Some(2000));
    assert!(m.wal_bytes > 0 && m.delta_bytes > 0);
    // a day later the age trigger fires
    now.fetch_add(86_400_000, Ordering::SeqCst);
    let t = p.verdict(&s.compaction_measures()).unwrap();
    assert_eq!(t.kind, TriggerKind::Age);
    // a compaction with commits during its build starts the clock at the first of them
    s.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let now = now.clone();
            move |st: &Store| {
                now.fetch_add(10, Ordering::SeqCst);
                churn(st, 2);
                now.fetch_add(10, Ordering::SeqCst);
                churn(st, 3);
            }
        })),
    );
    s.compact().unwrap();
    s.set_failpoint("compact-built", None);
    let m = s.compaction_measures();
    assert_eq!((m.base_seq, m.head), (3, 5));
    assert_eq!(m.oldest_change_ms, Some(10));
    assert_eq!(m.idle_ms, Some(0));
    drop(s);
    // a reopen finds the same
    let s = Store::open(&root, options()).unwrap();
    s.set_clock(clock);
    let m = s.compaction_measures();
    assert_eq!((m.base_seq, m.head), (3, 5));
    assert_eq!(m.oldest_change_ms, Some(10));
    assert_eq!(m.idle_ms, Some(0));
}

for_each_layout!(measures_follow_commits_and_compactions);

#[test]
fn a_build_can_be_held_to_a_write_rate() {
    // The final pacing check in the reference builder accounts for the
    // build directory. Publication adds files that are outside that budget.
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), crate::store::flat_options()).unwrap();
    s.load(&[nt(2000, 0)]).unwrap();
    let root = dir.path().to_owned();
    let (send, recv) = std::sync::mpsc::channel();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new(move |_| {
            let name = gens(&root).pop().unwrap();
            assert_ne!(name, current(&root));
            send.send(dir_size(&root.join(name))).unwrap();
        })),
    );
    let rate = 200 << 10;
    let r = s
        .compact_with(&CompactOptions {
            threads: Some(1),
            partial: Some(PartialMode::Off),
            force_reference_full: true,
            io_bytes_per_sec: Some(rate),
            ..Default::default()
        })
        .unwrap();
    let bytes = recv.try_recv().unwrap();
    assert!(bytes > 0);
    // This is a lower bound on the reported build time. Descheduling can
    // only increase it. No estimate of the published generation is involved.
    assert!(
        r.build_ms >= 1000.0 * bytes as f64 / rate as f64,
        "{r:?} {bytes}"
    );
}

#[cfg(feature = "text")]
fn full_text_search_sees_the_commits_carried_over(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(&root, options()).unwrap();
    s.load(&[nt(300, 0)]).unwrap();
    s.enable_text(crate::text::TextConfig::default()).unwrap();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new(|st: &Store| {
            upd(st, "INSERT DATA { <urn:t1> <urn:label> \"carried zebra\" }");
        })),
    );
    s.compact().unwrap();
    s.set_failpoint("compact-built", None);
    upd(&s, "INSERT DATA { <urn:t2> <urn:label> \"later zebra\" }");
    let hits = |s: &Store| {
        let r = crate::sparql::query(
            s.snapshot(),
            "PREFIX text: <http://jena.apache.org/text#> SELECT ?s { ?s text:query \"zebra\" } ORDER BY ?s",
            &QueryOptions::default(),
        )
        .unwrap();
        r.test_application_rows().len()
    };
    assert_eq!(hits(&s), 2);
    drop(s);
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(hits(&s), 2);
}

#[cfg(feature = "text")]
for_each_layout!(full_text_search_sees_the_commits_carried_over);

/// A store at `root` loaded with `n` subjects of [`nt`], whose compactions are partial as
/// `mode` says.
fn partial_store(root: &Path, n: usize, mode: PartialMode) -> Store {
    let s = Store::open(root, crate::store::flat_options()).unwrap();
    s.set_compaction_settings(Some(CompactionSettings {
        partial: Some(mode),
        ..Default::default()
    }))
    .unwrap();
    s.load_base(&[nt(n, 0)]).unwrap();
    s
}

/// The statistics of the current generation with their ids written as terms, which
/// compares two generations whose vocabularies differ.
fn stats_terms(s: &Store) -> serde_json::Value {
    let snap = s.snapshot();
    let st = &snap.generation.stats;
    let t = |id: u64| {
        let (kind, id) = match Id(id).tag() as u8 {
            0xF => (
                "class",
                Id::new(crate::id::Tag::Vocab, id & crate::id::PAYLOAD_MASK),
            ),
            0xE => (
                "incoming",
                Id::new(crate::id::Tag::Vocab, id & crate::id::PAYLOAD_MASK),
            ),
            _ => ("term", Id(id)),
        };
        snap.term(id)
            .map_or_else(|| format!("{id:?}"), |t| format!("{kind} {t}"))
    };
    let sets = |v: &[crate::builder::CharSet]| {
        let mut v: Vec<_> = v
            .iter()
            .map(|c| {
                (
                    c.preds.iter().map(|p| t(*p)).collect::<Vec<_>>(),
                    c.subjects,
                    c.triples.clone(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let rest = |r: &crate::builder::correlations::Rest| {
        let mut v: Vec<_> = r.items.iter().map(|&(i, h, n)| (t(i), h, n)).collect();
        v.sort();
        (r.n, v)
    };
    let correlations = st.correlations.get().map(|c| {
        serde_json::json!({
            "subjectRest": rest(&c.subject_rest),
            "nodeSets": sets(&c.node_sets),
            "nodeRest": rest(&c.node_rest),
        })
    });
    serde_json::json!({
        "quads": st.quads,
        "subjects": st.distinct_subjects,
        "predicates": st.distinct_predicates,
        "objects": st.distinct_objects,
        "perPredicate": st.predicates.iter().map(|p| (t(p.p), p.count, p.distinct_subjects, p.distinct_objects)).collect::<Vec<_>>(),
        "graphs": st.graphs.iter().map(|(g, n)| (t(*g), *n)).collect::<Vec<_>>(),
        "classes": st.classes.iter().map(|(c, n)| (t(*c), *n)).collect::<Vec<_>>(),
        "charsets": st.charsets.iter().map(|c| (c.preds.iter().map(|p| t(*p)).collect::<Vec<_>>(), c.subjects, c.triples.clone())).collect::<Vec<_>>(),
        "charsetOthers": st.charset_others,
        "correlations": correlations,
    })
}

/// Queries whose answers must not depend on how a generation was written.
const DIFF_QUERIES: [&str; 8] = [
    "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p ORDER BY ?p",
    "SELECT ?c (COUNT(DISTINCT ?s) AS ?n) { ?s a ?c } GROUP BY ?c ORDER BY ?c",
    "SELECT (COUNT(DISTINCT ?s) AS ?n) (COUNT(DISTINCT ?o) AS ?m) { ?s ?p ?o }",
    "SELECT ?g (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g ORDER BY ?g",
    "SELECT ?s ?o { ?s <urn:q> ?o FILTER(?o > 50 && ?o < 100060) } ORDER BY ?s ?o LIMIT 500",
    "SELECT ?s ?c ?v { ?s a ?c ; <urn:p3> ?v } ORDER BY DESC(?s) LIMIT 200",
    "SELECT (COUNT(*) AS ?n) { ?s <urn:q> ?o . ?s a <urn:C2> }",
    "ASK { <urn:s5> <urn:q> 100007 }",
];

fn diff_answers(s: &Store) -> Vec<String> {
    DIFF_QUERIES
        .iter()
        .map(|q| {
            let r = crate::sparql::query(s.snapshot(), q, &QueryOptions::default())
                .unwrap_or_else(|e| panic!("{q}: {e}"));
            format!("{:?}", r.test_application_rows())
        })
        .collect()
}

/// Compact `p` (partially) and `f` (in full), which took the same commits, and compare
/// them: the quads, query answers, statistics, `sparkles check` and a reopen.
fn compare_partial_and_full(p: Store, f: Store, round: &str) -> (Store, Store) {
    let rp = p.compact_with(&CompactOptions::default()).unwrap();
    let rf = f.compact_with(&CompactOptions::default()).unwrap();
    assert_eq!(rp.mode, "partial", "{round}: {rp:?}");
    assert_eq!(rf.mode, "full", "{round}: {rf:?}");
    assert_eq!(rp.quads, rf.quads, "{round}");
    assert!(p.snapshot().delta.is_empty());
    let has_links = |s: &Store| {
        s.snapshot()
            .generation
            .stats
            .correlations
            .get()
            .is_some_and(|c| c.links.is_some())
    };
    assert!(
        !has_links(&p),
        "partial update retained stale links in {round}"
    );
    if rf.quads != 0 {
        assert!(has_links(&f), "missing rebuilt links in {round}");
    }
    assert_eq!(dump(&p), dump(&f), "{round}");
    assert_eq!(diff_answers(&p), diff_answers(&f), "{round}");
    assert_eq!(stats_terms(&p), stats_terms(&f), "{round}");
    let mut out = Vec::new();
    for s in [p, f] {
        let root = s.root.clone().unwrap();
        let rep = crate::check::check(&root, &Default::default()).unwrap();
        assert_eq!(
            rep.status,
            crate::check::Status::Ok,
            "{round}: {}",
            rep.to_text()
        );
        let (head, d) = (s.head_commit(), dump(&s));
        drop(s);
        let s = Store::open(&root, crate::store::flat_options()).unwrap();
        assert_eq!((s.head_commit(), dump(&s)), (head, d), "{round}");
        out.push(s);
    }
    let f = out.pop().unwrap();
    (out.pop().unwrap(), f)
}

#[test]
fn damaged_sets_force_a_full_compaction() {
    for format6 in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let s = Store::open(root.path(), crate::store::flat_options()).unwrap();
        s.load_base(&[nt(40, 0)]).unwrap();
        let opts = CompactOptions {
            format6,
            partial: Some(PartialMode::Always),
            ..Default::default()
        };
        if format6 {
            s.compact_with(&opts).unwrap();
        }
        let file = root
            .path()
            .join(&s.snapshot().generation.name)
            .join("stats.bin");
        drop(s);
        let mut bytes = std::fs::read(&file).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(file, bytes).unwrap();
        let s = Store::open(root.path(), crate::store::flat_options()).unwrap();
        assert!(s.statistics_check().is_some());
        upd(&s, "INSERT DATA { <urn:s1> <urn:q> 999 }");
        let expected = dump(&s);
        let report = s.compact_with(&opts).unwrap();
        assert_eq!(report.mode, "full");
        assert!(report.full_reason.unwrap().contains("stats.bin"));
        assert_eq!(dump(&s), expected);
        // the compaction checked the file that it published
        assert!(s.statistics_check().is_none());
        s.snapshot().generation.stats.verify_sets().unwrap();
    }
}

#[test]
fn a_partial_compaction_matches_a_full_one() {
    if !in_writer_profile(false) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // 90,000 quads: three blocks per permutation
    let n = 30_000;
    let mut p = partial_store(&dir.path().join("p"), n, PartialMode::Always);
    let mut f = partial_store(&dir.path().join("f"), n, PartialMode::Off);
    let both = |p: &Store, f: &Store, u: &str| {
        upd(p, u);
        upd(f, u);
    };
    let blocks = |s: &Store| -> Vec<usize> {
        let snap = s.snapshot();
        Perm::ALL
            .iter()
            .map(|&x| snap.perm(x).blocks.len())
            .collect()
    };
    // one subject gains 40,000 quads, so that its block splits; the subjects s10000 to
    // s19999 lose every quad, which empties blocks; types, a named graph and a blank
    // node change
    let mut ins = String::new();
    for j in 0..40_000 {
        ins += &format!("<urn:s5> <urn:q> {} . ", 100_000 + j);
    }
    both(&p, &f, &format!("INSERT DATA {{ {ins} }}"));
    both(
        &p,
        &f,
        "DELETE { ?s ?p ?o } WHERE { ?s ?p ?o FILTER(STRSTARTS(STR(?s), \"urn:s1\") && STRLEN(STR(?s)) = 10) }",
    );
    both(
        &p,
        &f,
        "INSERT DATA { <urn:s7> a <urn:C3> . <urn:s8> a <urn:C4> . _:x <urn:q> 3 . _:x a <urn:C1> . GRAPH <urn:s3> { <urn:s4> <urn:q> 1 . <urn:s5> <urn:p1> \"v6\" } } ; DELETE DATA { <urn:s9> a <urn:C4> }",
    );
    (p, f) = compare_partial_and_full(p, f, "concentrated");
    let b = blocks(&p);
    assert!(b[Perm::Spo.index()] >= 3, "{b:?}");
    // changes spread over every block, on top of the partial generation
    let mut ins = String::new();
    let mut del = String::new();
    for i in (0..n).filter(|i| !(10_000..20_000).contains(i)) {
        if i % 7 == 0 {
            ins += &format!("<urn:s{i}> <urn:q> {} . ", 200_000 + i);
        }
        if i % 11 == 0 {
            del += &format!("<urn:s{i}> <urn:p{}> \"v{i}\" . ", i % 7);
        }
    }
    both(
        &p,
        &f,
        &format!("INSERT DATA {{ {ins} }} ; DELETE DATA {{ {del} }}"),
    );
    (p, f) = compare_partial_and_full(p, f, "spread");
    // everything goes, then a few quads of known terms come back
    both(&p, &f, "DELETE WHERE { ?s ?p ?o }");
    both(&p, &f, "DELETE WHERE { GRAPH ?g { ?s ?p ?o } }");
    (p, f) = compare_partial_and_full(p, f, "emptied");
    assert_eq!(blocks(&p), vec![0; 7]);
    both(
        &p,
        &f,
        "INSERT DATA { <urn:s1> <urn:q> 5 . <urn:s2> a <urn:C0> . GRAPH <urn:s3> { <urn:s1> <urn:p1> \"v1\" } }",
    );
    let (p, _f) = compare_partial_and_full(p, f, "refilled");
    assert_eq!(p.snapshot().len(), 3);
}

#[test]
fn the_automatic_choice_and_its_reasons() {
    if !in_writer_profile(false) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // 300,000 quads: ten blocks per permutation
    let s = partial_store(&dir.path().join("db"), 100_000, PartialMode::Auto);
    // a few changes to known terms touch few blocks
    upd(
        &s,
        "INSERT DATA { <urn:s5> <urn:q> 100001 } ; DELETE DATA { <urn:s6> <urn:q> 6 }",
    );
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    assert_eq!(
        (r.mode.as_str(), r.full_reason.as_deref()),
        ("partial", None)
    );
    assert!(
        r.blocks_rewritten > 0 && r.blocks_rewritten * 4 < r.blocks_copied,
        "{r:?}"
    );
    // a new term needs a full build
    upd(&s, "INSERT DATA { <urn:new> <urn:q> 1 }");
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    assert_eq!(r.mode, "full");
    assert!(r.full_reason.unwrap().contains("not in the vocabulary"));
    // changes spread over most blocks still cost less than a full build
    let mut ins = String::new();
    for i in (0..100_000).step_by(1_000) {
        ins += &format!(
            "<urn:s{i}> <urn:q> {} . <urn:s{i}> a <urn:C{}> . ",
            500_000 + i,
            (i + 1) % 5
        );
    }
    upd(&s, &format!("INSERT DATA {{ {ins} }}"));
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    assert_eq!(r.mode, "partial", "{r:?}");
    assert!(r.blocks_rewritten > r.blocks_copied, "{r:?}");
    upd(&s, &format!("DELETE DATA {{ {ins} }}"));
    let r = s
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Always),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.mode, "partial");
    // and never when it is off
    upd(&s, "INSERT DATA { <urn:s5> <urn:q> 100002 }");
    let r = s
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        (r.mode.as_str(), r.full_reason.as_deref()),
        ("full", Some("partial compaction is off"))
    );
}

#[test]
fn commits_during_a_partial_build_are_carried_over() {
    if !in_writer_profile(false) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = partial_store(&root, 3000, PartialMode::Always);
    let control = Arc::new(Store::in_memory(StoreOptions::default()));
    control.load_base(&[nt(3000, 0)]).unwrap();
    for i in 0..60 {
        churn_known(&s, i);
        churn_known(&control, i);
    }
    let head0 = s.head_commit().seq;
    let seen: Arc<Mutex<Vec<State>>> = Default::default();
    s.set_failpoint(
        "compact-built",
        Some(Arc::new({
            let (control, seen) = (control.clone(), seen.clone());
            move |st: &Store| {
                for i in 60..360 {
                    // new terms too: the build read the delta before them
                    if i % 50 == 0 {
                        upd(
                            st,
                            &format!("INSERT DATA {{ <urn:n{i}> <urn:new> \"new {i}\" }}"),
                        );
                        upd(
                            &control,
                            &format!("INSERT DATA {{ <urn:n{i}> <urn:new> \"new {i}\" }}"),
                        );
                    }
                    churn_known(st, i);
                    churn_known(&control, i);
                    if i % 61 == 0 {
                        seen.lock().push((st.head_commit().seq, dump(st)));
                    }
                }
            }
        })),
    );
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    s.set_failpoint("compact-built", None);
    assert_eq!(r.mode, "partial", "{r:?}");
    assert_eq!(r.base_commit, head0);
    assert_eq!(r.caught_up_commits, s.head_commit().seq - head0);
    assert_eq!(dump(&s), dump(&control));
    for (seq, d) in seen.lock().iter() {
        assert_eq!(&dump_at(&s, *seq), d, "commit {seq}");
    }
    let rep = crate::check::check(&root, &Default::default()).unwrap();
    assert_eq!(rep.status, crate::check::Status::Ok, "{}", rep.to_text());
    let head = s.head_commit();
    drop(s);
    let s = Store::open(&root, crate::store::flat_options()).unwrap();
    assert_eq!(s.head_commit(), head);
    assert_eq!(dump(&s), dump(&control));
    // the carried new terms make the next compaction a full one
    let r = s.compact_with(&CompactOptions::default()).unwrap();
    assert_eq!(r.mode, "full");
    assert_eq!(dump(&s), dump(&control));
}

/// Partial against full compaction of the benchmark's 10.5M-triple data set, with
/// deltas of 1,000, 10,000 and 100,000 quads that are concentrated in a few subjects or
/// spread over all of them. Each delta is 90% new `foaf:knows` links and 10% deleted
/// `foaf:age` quads, all of known terms. `SPARKLES_BENCH_NT` is the data (`data.nt` of
/// `mise run bench`) and `SPARKLES_BENCH_DIR` a directory on disk for the stores. Run
/// it in release mode: `cargo test --release -p sparkles-core --lib -- --ignored
/// --nocapture partial_compaction_at_scale`.
#[test]
#[ignore]
fn partial_compaction_at_scale() {
    let (Ok(nt), Ok(work)) = (
        std::env::var("SPARKLES_BENCH_NT"),
        std::env::var("SPARKLES_BENCH_DIR"),
    ) else {
        println!("set SPARKLES_BENCH_NT and SPARKLES_BENCH_DIR");
        return;
    };
    let work = PathBuf::from(work);
    let base = work.join("base");
    if !base.join("CURRENT").exists() {
        let _ = std::fs::remove_dir_all(&base);
        let t = std::time::Instant::now();
        let s = Store::open(&base, crate::store::flat_options()).unwrap();
        s.load(&[Source::from_path(Path::new(&nt), None).unwrap()])
            .unwrap();
        println!(
            "loaded {} quads in {:.1} s",
            s.snapshot().len(),
            t.elapsed().as_secs_f64()
        );
    }
    let person = |n: u64| format!("<http://example.org/person/{n}>");
    let knows = "<http://xmlns.com/foaf/0.1/knows>";
    let age = "<http://xmlns.com/foaf/0.1/age>";
    println!(
        "{:<20} {:>7} {:>8} {:>9} {:>9} {:>9} {:>7}  auto",
        "delta", "forced", "mode", "rewritten", "build ms", "total ms", "lock ms"
    );
    // `SPARKLES_BENCH_CASES` limits the cases to those whose label contains it, and
    // `SPARKLES_BENCH_MODES` the modes (`always,off`)
    let cases = std::env::var("SPARKLES_BENCH_CASES").unwrap_or_default();
    let modes = std::env::var("SPARKLES_BENCH_MODES").unwrap_or_else(|_| "always,off".into());
    for size in [1_000u64, 10_000, 100_000] {
        for concentrated in [true, false] {
            let label = format!(
                "{size} {}",
                if concentrated {
                    "concentrated"
                } else {
                    "spread"
                }
            );
            if !label.contains(cases.as_str()) {
                continue;
            }
            for mode in [PartialMode::Always, PartialMode::Off] {
                if !modes.split(',').any(|m| m == mode.as_str()) {
                    continue;
                }
                let run = work.join("run");
                let _ = std::fs::remove_dir_all(&run);
                copy_dir(&base, &run);
                // the copy's dirty pages would otherwise be written back while the
                // compaction syncs its files
                #[cfg(unix)]
                rustix::fs::sync();
                let s = Store::open(&run, crate::store::flat_options()).unwrap();
                let mut seed = 0x5eed_u64 + size;
                let mut rnd = |m: u64| {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    (seed >> 33) % m
                };
                let (ins, del) = (size * 9 / 10, size / 10);
                let mut u = String::from("INSERT DATA { ");
                for j in 0..ins {
                    let (sub, obj) = if concentrated {
                        (500_000 + j % 10, 600_000 + j / 10)
                    } else {
                        (rnd(1_000_000), rnd(1_000_000))
                    };
                    u += &format!("{} {knows} {} . ", person(sub), person(obj));
                }
                u += "}";
                upd(&s, &u);
                let mut u = format!("DELETE {{ ?s {age} ?a }} WHERE {{ VALUES ?s {{ ");
                for j in 0..del {
                    let sub = if concentrated {
                        700_000 + j
                    } else {
                        rnd(1_000_000)
                    };
                    u += &person(sub);
                    u += " ";
                }
                u += &format!("}} ?s {age} ?a }}");
                upd(&s, &u);
                let snap = s.snapshot();
                let auto = match crate::store::partial::plan(&snap) {
                    Err(why) => format!("full: {why}"),
                    Ok(p) => {
                        let (pm, fm) = p.estimate_ms();
                        format!(
                            "{} ({:.1}% of blocks, {:.3}x, estimated {pm:.0} against {fm:.0} ms)",
                            if p.auto_refusal().is_some() {
                                "full"
                            } else {
                                "partial"
                            },
                            p.share() * 100.0,
                            p.fragmentation()
                        )
                    }
                };
                drop(snap);
                let r = s
                    .compact_with(&CompactOptions {
                        partial: Some(mode),
                        ..Default::default()
                    })
                    .unwrap();
                println!(
                    "{label:<20} {:>7} {:>8} {:>9} {:>9.0} {:>9.0} {:>7.1}  {auto}",
                    mode.as_str(),
                    r.mode,
                    format!(
                        "{}/{}",
                        r.blocks_rewritten,
                        r.blocks_rewritten + r.blocks_copied
                    ),
                    r.build_ms,
                    r.total_ms,
                    r.lock_ms
                );
                drop(s);
                let _ = std::fs::remove_dir_all(&run);
            }
        }
    }
}

/// A feature with a point geometry and a label: three quads.
#[cfg(feature = "geo")]
fn feature(i: usize) -> String {
    let geo = "http://www.opengis.net/ont/geosparql#";
    let (x, y) = (
        (i % 3600) as f64 / 10.0 - 180.0,
        (i / 3600 % 1800) as f64 / 10.0 - 90.0,
    );
    format!(
        "<urn:f{i}> <{geo}hasGeometry> <urn:g{i}> .\n<urn:g{i}> <{geo}asWKT> \"POINT({x} {y})\"^^<{geo}wktLiteral> .\n<urn:f{i}> <http://www.w3.org/2000/01/rdf-schema#label> \"feature {i}\" .\n"
    )
}

#[cfg(feature = "geo")]
fn insert_feature(s: &Store, i: usize) {
    upd(
        s,
        &format!("INSERT DATA {{ {} }}", feature(i).replace(" .\n", " . ")),
    );
}

/// How long the switch holds the writer lock with and without a spatial index, and with
/// the index's base built under the lock (as before it was built with the generation)
/// or beforehand. `SPARKLES_BENCH_GEOMS` sets the number of geometries (100,000). Run
/// it in release mode: `cargo test --release -p sparkles-core --features geo --lib --
/// --ignored --nocapture compaction_lock_with_a_spatial_index`.
#[cfg(feature = "geo")]
#[test]
#[ignore]
fn compaction_lock_with_a_spatial_index() {
    let n: usize = std::env::var("SPARKLES_BENCH_GEOMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let mut data = String::new();
    for i in 0..n {
        data.push_str(&feature(i));
    }
    println!("{n} geometries, {} quads", n * 3);
    println!(
        "{:<28} {:>9} {:>9} {:>9} {:>8}",
        "case", "lock ms", "build ms", "total ms", "carried"
    );
    for (label, with_geo) in [
        ("no spatial index", false),
        ("spatial base with the build", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db"), crate::store::flat_options()).unwrap();
        s.load(&[Source::from_bytes(
            data.clone().into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        s.compact().unwrap();
        if with_geo {
            let st = s.enable_geo(crate::geo::GeoConfig::default()).unwrap();
            assert_eq!(st.state, "ready", "{st:?}");
        }
        let mut next = n;
        let mut locks = Vec::new();
        for round in 0..3 {
            for _ in 0..500 {
                insert_feature(&s, next);
                next += 1;
            }
            let start = next;
            next += 100;
            s.set_failpoint(
                "compact-built",
                Some(Arc::new(move |st: &Store| {
                    for i in start..start + 100 {
                        insert_feature(st, i);
                    }
                })),
            );
            let r = s.compact_with(&CompactOptions::default()).unwrap();
            s.set_failpoint("compact-built", None);
            assert!(r.abandoned.is_none());
            if with_geo {
                assert_eq!(s.geo_status().unwrap().state, "ready");
            }
            println!(
                "{:<28} {:>9.1} {:>9.0} {:>9.0} {:>8}   (round {round})",
                label, r.lock_ms, r.build_ms, r.total_ms, r.caught_up_commits
            );
            locks.push(r.lock_ms);
        }
        locks.sort_by(f64::total_cmp);
        println!("{label:<28} median lock {:.1} ms", locks[1]);
    }
}

/// The `leftover:` warnings of `sparkles check` on `root`.
fn leftovers(root: &Path) -> Vec<String> {
    let r = crate::check::check(root, &Default::default()).unwrap();
    assert_eq!(r.errors, 0, "{}", r.to_text());
    r.checks
        .iter()
        .flat_map(|c| &c.issues)
        .filter(|i| i.message.starts_with("leftover:"))
        .map(|i| format!("{} {}", i.file.as_deref().unwrap_or(""), i.message))
        .collect()
}

fn open_removes_a_compaction_that_a_power_loss_left_without_its_marker(
    options: fn() -> StoreOptions,
) {
    // A power loss can keep the new generation's directory while its build marker and
    // its commit.json are empty or missing, and CURRENT on the old generation. Open
    // removes the directory all the same.
    for point in [
        "compact-started",
        "compact-caught-up",
        "compact-before-current",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let crash = dir.path().join("crash");
        let s = Store::open(&root, options()).unwrap();
        s.load(&[nt(300, 0)]).unwrap();
        churn(&s, 0);
        s.set_failpoint(
            point,
            Some(Arc::new({
                let crash = crash.clone();
                move |st: &Store| copy_dir(st.root.as_ref().unwrap(), &crash)
            })),
        );
        s.compact().unwrap();
        drop(s);
        let old = current(&crash);
        let newer: Vec<String> = gens(&crash).into_iter().filter(|g| *g > old).collect();
        assert_eq!(newer.len(), 1, "{point}: {:?}", gens(&crash));
        let g = crash.join(&newer[0]);
        for f in ["compacting", "commit.json"] {
            if g.join(f).exists() {
                std::fs::write(g.join(f), b"").unwrap();
            }
        }
        assert!(
            leftovers(&crash)
                .iter()
                .any(|l| l.contains("newer than CURRENT")),
            "{point}: {:?}",
            leftovers(&crash)
        );
        let s = Store::open(&crash, options()).unwrap();
        assert_eq!(gens(&crash), vec![old.clone()], "{point}");
        let d = dump(&s);
        drop(s);
        assert_eq!(leftovers(&crash), Vec::<String>::new(), "{point}");
        // a compaction afterwards reuses the number
        let s = Store::open(&crash, options()).unwrap();
        s.compact().unwrap();
        assert_eq!(current(&crash), newer[0], "{point}");
        assert_eq!(dump(&s), d, "{point}");
    }
}

for_each_layout!(open_removes_a_compaction_that_a_power_loss_left_without_its_marker);

fn open_removes_only_unfinished_generations_newer_than_current(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    // every load a bulk commit, which builds a new generation
    let bulk = StoreOptions {
        bulk_threshold: 0,
        ..options()
    };
    let s = Store::open(&root, bulk.clone()).unwrap();
    s.load(&[nt(50, 0)]).unwrap();
    s.load(&[nt(50, 50)]).unwrap();
    let d = dump(&s);
    drop(s);
    let cur = current(&root);
    let no = commit::generation_number(&cur);
    assert!(no >= 3, "{cur}");
    // an interrupted bulk build: a copy of the current generation without its
    // commit.json, which is written last
    let g1 = commit::generation_name(no + 1);
    copy_dir(&root.join(&cur), &root.join(&g1));
    std::fs::remove_file(root.join(&g1).join("commit.json")).unwrap();
    // an empty directory, as a power loss right after its creation leaves it
    let g2 = commit::generation_name(no + 7);
    std::fs::create_dir(root.join(&g2)).unwrap();
    // another dataset's generation above CURRENT is set aside, not removed
    let other = dir.path().join("other");
    let o = Store::open(&other, bulk.clone()).unwrap();
    o.load(&[nt(5, 0)]).unwrap();
    let ocur = current(&other);
    drop(o);
    let g3 = commit::generation_name(no + 9);
    copy_dir(&other.join(&ocur), &root.join(&g3));
    // an interrupted removal
    let deleting = format!("{}.deleting", commit::generation_name(no + 2));
    copy_dir(&root.join(&cur), &root.join(&deleting));
    // left alone: an older unattributable directory, names that are not generations,
    // a file with a generation's name and a damaged catalog set aside
    let older = commit::generation_name(no - 1);
    std::fs::create_dir_all(root.join(&older).join("x")).unwrap();
    let keep = [
        older.clone(),
        format!("{}x", commit::generation_name(no + 3)),
        "gen-".to_string(),
        "commits.bin.corrupt-1".to_string(),
        commit::generation_name(no + 4),
    ];
    std::fs::create_dir(root.join(&keep[1])).unwrap();
    std::fs::create_dir(root.join(&keep[2])).unwrap();
    std::fs::write(root.join(&keep[3]), b"x").unwrap();
    std::fs::write(root.join(&keep[4]), b"x").unwrap();
    // the temporary copy of an interrupted CURRENT switch goes, a user's file and a
    // directory so named stay
    let tmp = "CURRENT.tmp".to_string();
    std::fs::write(root.join(&tmp), g1.as_bytes()).unwrap();
    std::fs::create_dir(root.join("x.tmp")).unwrap();
    std::fs::write(root.join("notes.tmp"), b"mine").unwrap();
    let s = Store::open(&root, bulk).unwrap();
    assert_eq!(dump(&s), d);
    assert!(root.join("x.tmp").is_dir());
    assert!(root.join("notes.tmp").is_file());
    for g in [&g1, &g2, &g3, &deleting, &tmp] {
        assert!(!root.join(g).exists(), "{g} is left");
    }
    let aside = set_aside(&root);
    assert_eq!(aside.len(), 1, "{aside:?}");
    assert!(
        aside[0].starts_with(&format!("{g3}.set-aside-")),
        "{aside:?}"
    );
    assert!(root.join(&aside[0]).join("commit.json").is_file());
    for k in &keep {
        assert!(root.join(k).exists(), "{k} was removed");
    }
    assert_eq!(current(&root), cur);
    // the next bulk commit takes the next number
    s.load(&[nt(10, 100)]).unwrap();
    assert_eq!(current(&root), commit::generation_name(no + 1));
}

for_each_layout!(open_removes_only_unfinished_generations_newer_than_current);

/// The generations open set aside in `root`.
fn set_aside(root: &Path) -> Vec<String> {
    gens(root)
        .into_iter()
        .filter(|g| g.contains(crate::history::SET_ASIDE))
        .collect()
}

/// A dataset compacted three times, whose last generation took commits after its
/// compaction, and a copy of its directory for each test to damage.
fn compacted(
    dir: &Path,
    options: fn() -> StoreOptions,
) -> (std::path::PathBuf, String, Vec<String>, uuid::Uuid) {
    let root = dir.join("db");
    let s = Store::open(&root, options()).unwrap();
    s.load(&[nt(100, 0)]).unwrap();
    // a pinned commit keeps an older generation to point CURRENT at
    churn(&s, 0);
    s.create_snapshot("old", &At::Commit(s.head_commit().seq), None)
        .unwrap();
    s.compact().unwrap();
    churn(&s, 1);
    s.compact().unwrap();
    churn(&s, 2);
    s.compact().unwrap();
    churn(&s, 3);
    let d = dump(&s);
    let id = s.dataset_id();
    drop(s);
    let cur = current(&root);
    (root, cur, d, id)
}

fn open_refuses_to_create_a_database_over_generations_without_current(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let (root, cur, d, _) = compacted(dir.path(), options);
    let before = gens(&root);
    std::fs::remove_file(root.join("CURRENT")).unwrap();
    let e = Store::open(&root, options()).err().expect("refused");
    let m = e.to_string();
    assert!(
        m.contains("no CURRENT") && m.contains("sparkles check"),
        "{m}"
    );
    assert!(m.contains(&cur), "{m}");
    assert_eq!(gens(&root), before, "nothing moved or removed");
    // writing CURRENT back recovers everything
    std::fs::write(root.join("CURRENT"), cur.as_bytes()).unwrap();
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(dump(&s), d);
    drop(s);
    // a creation that a crash interrupted before CURRENT is finished by the next open
    let fresh = dir.path().join("fresh");
    drop(Store::open(&fresh, options()).unwrap());
    std::fs::remove_file(fresh.join("CURRENT")).unwrap();
    std::fs::remove_file(fresh.join("gen-0001").join("wal.log")).ok();
    let s = Store::open(&fresh, options()).unwrap();
    assert_eq!(s.snapshot().len(), 0);
    drop(s);
    // a lone gen-0001 without a log that holds quads is not an interrupted creation
    let full = dir.path().join("full");
    let s = Store::open(
        &full,
        StoreOptions {
            bulk_threshold: 0,
            ..options()
        },
    )
    .unwrap();
    s.load(&[nt(20, 0)]).unwrap();
    drop(s);
    let built = current(&full);
    assert_ne!(built, "gen-0001");
    std::fs::remove_dir_all(full.join("gen-0001")).ok();
    std::fs::rename(full.join(&built), full.join("gen-0001")).unwrap();
    std::fs::remove_file(full.join("gen-0001").join("wal.log")).unwrap();
    std::fs::remove_file(full.join("CURRENT")).unwrap();
    let m = Store::open(&full, options())
        .err()
        .expect("refused")
        .to_string();
    assert!(m.contains("no CURRENT") && m.contains("gen-0001"), "{m}");
    assert!(full.join("gen-0001").join("meta.json").is_file());
    // when only set-aside generations remain, the advice is to rename one back first
    std::fs::remove_file(root.join("CURRENT")).unwrap();
    for g in gens(&root) {
        std::fs::rename(root.join(&g), root.join(format!("{g}.set-aside-1"))).unwrap();
    }
    let m = Store::open(&root, options())
        .err()
        .expect("refused")
        .to_string();
    assert!(m.contains("rename the generation"), "{m}");
    assert!(!m.contains("generation to open into CURRENT"), "{m}");
}

for_each_layout!(open_refuses_to_create_a_database_over_generations_without_current);

fn open_sets_aside_newer_generations_when_current_was_restored_older(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let (root, cur, d, _) = compacted(dir.path(), options);
    let older: Vec<String> = gens(&root).into_iter().filter(|g| *g < cur).collect();
    let old = older.last().expect("the pinned generation").clone();
    // CURRENT restored from an older copy: the newest generation holds commits past it
    std::fs::write(root.join("CURRENT"), old.as_bytes()).unwrap();
    drop(Store::open(&root, options()).unwrap());
    assert!(!root.join(&cur).exists(), "{:?}", gens(&root));
    let aside = set_aside(&root);
    assert_eq!(aside.len(), 1, "{:?}", gens(&root));
    assert!(
        aside[0].starts_with(&format!("{cur}.set-aside-")),
        "{aside:?}"
    );
    let kept = aside[0].clone();
    // renaming it back and pointing CURRENT at it recovers everything
    std::fs::rename(root.join(&kept), root.join(&cur)).unwrap();
    std::fs::write(root.join("CURRENT"), cur.as_bytes()).unwrap();
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(dump(&s), d);
}

for_each_layout!(open_sets_aside_newer_generations_when_current_was_restored_older);

#[test]
fn open_refuses_a_dataset_without_commit_json_and_leaves_its_generations() {
    // A dataset from before commit.json, whose CURRENT names a generation older than
    // one it built, is a pre-release form: the open refuses it with the dump-and-reload
    // message instead of recording a baseline and setting the newer generation aside.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    drop(Store::open(&root, StoreOptions::default()).unwrap());
    let cur = current(&root);
    let no = commit::generation_number(&cur);
    let g = commit::generation_name(no + 1);
    copy_dir(&root.join(&cur), &root.join(&g));
    for name in gens(&root) {
        std::fs::remove_file(root.join(&name).join("commit.json")).ok();
    }
    std::fs::remove_file(root.join("dataset.json")).unwrap();
    std::fs::remove_file(root.join("commits.bin")).ok();
    assert!(!root.join(&g).join("compacting").exists());
    let log = std::fs::read(root.join(&g).join("wal.log")).unwrap();
    let before = gens(&root);
    let e = Store::open(&root, StoreOptions::default()).err().unwrap();
    assert!(matches!(e, crate::Error::Unsupported(_)), "{e}");
    assert!(e.to_string().contains("sparkles dump"), "{e}");
    assert_eq!(gens(&root), before);
    assert!(set_aside(&root).is_empty(), "{:?}", set_aside(&root));
    assert!(!root.join(&cur).join("commit.json").exists());
    assert!(!root.join("dataset.json").exists());
    assert_eq!(std::fs::read(root.join(&g).join("wal.log")).unwrap(), log);
}

fn open_removes_a_newer_generation_whose_commits_current_already_holds(
    options: fn() -> StoreOptions,
) {
    // A compaction that a crash stopped after its commit.json but before CURRENT: its
    // commit.json is complete and its log ends at or before the head, so CURRENT holds
    // every commit it has, and open removes it. A generation whose log goes past the
    // head is set aside instead.
    let dir = tempfile::tempdir().unwrap();
    let (root, cur, d, _) = compacted(dir.path(), options);
    let no = commit::generation_number(&cur);
    let g = commit::generation_name(no + 1);
    copy_dir(&root.join(&cur), &root.join(&g));
    assert!(root.join(&g).join("commit.json").is_file());
    let s = Store::open(&root, options()).unwrap();
    assert_eq!(dump(&s), d);
    assert!(!root.join(&g).exists(), "{:?}", gens(&root));
    assert_eq!(set_aside(&root), Vec::<String>::new());
    // the head moves on in a copy that CURRENT then stops naming
    let ahead = commit::generation_name(no + 2);
    churn(&s, 4);
    drop(s);
    copy_dir(&root.join(&cur), &root.join(&ahead));
    let older: Vec<String> = gens(&root).into_iter().filter(|x| *x < cur).collect();
    std::fs::write(root.join("CURRENT"), older.last().unwrap().as_bytes()).unwrap();
    drop(Store::open(&root, options()).unwrap());
    let aside = set_aside(&root);
    assert_eq!(aside.len(), 2, "{:?}", gens(&root));
    assert!(
        aside
            .iter()
            .any(|a| a.starts_with(&format!("{ahead}.set-aside-")))
    );
    assert!(
        aside
            .iter()
            .any(|a| a.starts_with(&format!("{cur}.set-aside-")))
    );
}

for_each_layout!(open_removes_a_newer_generation_whose_commits_current_already_holds);

fn open_keeps_newer_generations_with_a_damaged_or_foreign_commit_json(
    options: fn() -> StoreOptions,
) {
    for case in ["damaged", "foreign", "marker of another dataset"] {
        let dir = tempfile::tempdir().unwrap();
        let (root, cur, _, id) = compacted(dir.path(), options);
        let no = commit::generation_number(&cur);
        let g = commit::generation_name(no + 1);
        copy_dir(&root.join(&cur), &root.join(&g));
        let cj = root.join(&g).join("commit.json");
        match case {
            "damaged" => {
                let mut b = std::fs::read(&cj).unwrap();
                b.truncate(b.len() / 2);
                std::fs::write(&cj, b).unwrap();
            }
            "foreign" => {
                let other = Store::open(&dir.path().join("other"), options())
                    .unwrap()
                    .dataset_id();
                let b = std::fs::read_to_string(&cj).unwrap();
                assert!(b.contains(&id.to_string()));
                std::fs::write(&cj, b.replace(&id.to_string(), &other.to_string())).unwrap();
            }
            _ => std::fs::write(
                root.join(&g).join("compacting"),
                uuid::Uuid::new_v4().to_string(),
            )
            .unwrap(),
        }
        let log = std::fs::read(root.join(&g).join("wal.log")).unwrap();
        drop(Store::open(&root, options()).unwrap());
        assert!(!root.join(&g).exists(), "{case}: {:?}", gens(&root));
        let aside = set_aside(&root);
        assert_eq!(aside.len(), 1, "{case}: {aside:?}");
        assert_eq!(
            std::fs::read(root.join(&aside[0]).join("wal.log")).unwrap(),
            log,
            "{case}: the data is kept"
        );
        // the next compaction takes the number without touching it
        let s = Store::open(&root, options()).unwrap();
        s.compact().unwrap();
        assert_eq!(current(&root), g, "{case}");
        assert!(root.join(&aside[0]).is_dir(), "{case}");
        // check reports it
        drop(s);
        assert!(
            leftovers(&root).iter().any(|l| l.contains("set aside")),
            "{case}: {:?}",
            leftovers(&root)
        );
    }
}

for_each_layout!(open_keeps_newer_generations_with_a_damaged_or_foreign_commit_json);

/// The ways a generation's log can be unreadable in the tests below.
const UNREADABLE_LOGS: [&str; 7] = [
    "I/O error",
    "damaged header",
    "future version",
    "damage before the last commit",
    "repeated transaction",
    "commit number going back",
    "gap in the commit numbers",
];

/// The indexes of the first and the last commit record of a log.
fn commit_records(log: &[u8]) -> (usize, usize) {
    let recs = log.as_chunks::<WAL_REC>().0;
    let first = recs.iter().position(|r| r[0] == WAL_COMMIT).unwrap();
    let last = recs.iter().rposition(|r| r[0] == WAL_COMMIT).unwrap();
    assert!(first < last, "the log needs two commits");
    (first, last)
}

/// The number in the commit record at index `at`.
fn commit_number(log: &[u8], at: usize) -> u64 {
    let rec = &log.as_chunks::<WAL_REC>().0[at];
    u64::from_le_bytes(rec[9..17].try_into().unwrap())
}

/// Give the last commit of a log the number `seq`, under a valid checksum.
fn renumber_last_commit(log: &mut [u8], seq: u64) {
    let (_, last) = commit_records(log);
    let recs = log.as_chunks_mut::<WAL_REC>().0;
    let start = recs[..last]
        .iter()
        .rposition(|r| matches!(r[0], WAL_COMMIT | WAL_HEADER))
        .unwrap()
        + 1;
    let data = recs[start..last].concat();
    let (_, ts, kind, flags) = commit::open_wal_commit(&recs[last], &data)
        .unwrap()
        .unwrap();
    let unfenced = recs[last][28];
    commit::seal_wal_commit_unfenced(&mut recs[last], seq, ts, kind, flags, unfenced, &data);
}

/// Make the log at `path` unreadable in the way `case` names.
fn make_log_unreadable(path: &Path, case: &str) {
    let mut b = std::fs::read(path).unwrap();
    match case {
        // reading a directory fails for every user, unlike a file without permissions
        "I/O error" => {
            std::fs::remove_file(path).unwrap();
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("records"), b).unwrap();
            return;
        }
        "damaged header" => b[1] ^= 0xff,
        "future version" => b[8..12].copy_from_slice(&u32::MAX.to_le_bytes()),
        // the later commits prove that the damaged first one was durable
        "damage before the last commit" => b[WAL_REC + 1] ^= 0xff,
        // the next cases keep every checksum valid, so that only the numbers are wrong
        "repeated transaction" => {
            let (first, last) = commit_records(&b);
            let copy = b[WAL_REC..(first + 1) * WAL_REC].to_vec();
            let at = (last + 1) * WAL_REC;
            b.splice(at..at, copy);
        }
        "commit number going back" => {
            // to the number of the base commit, as if the log held no commit
            let (first, _) = commit_records(&b);
            let base = commit_number(&b, first) - 1;
            renumber_last_commit(&mut b, base);
        }
        "gap in the commit numbers" => {
            let (_, last) = commit_records(&b);
            let skipped = commit_number(&b, last) + 1;
            renumber_last_commit(&mut b, skipped);
        }
        _ => unreachable!("{case}"),
    }
    std::fs::write(path, b).unwrap();
}

/// The file names in `dir`, for comparing a generation before and after an open.
fn file_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn open_keeps_a_newer_generation_whose_log_cannot_be_read(options: fn() -> StoreOptions) {
    // CURRENT was restored to the generation before the newest one, so the base of the
    // newest is the head and only its log shows that it holds later commits. An open that
    // cannot read the log must not take it for one without commits and remove the only
    // copy of them.
    for case in UNREADABLE_LOGS {
        let dir = tempfile::tempdir().unwrap();
        let (root, older, _, _) = compacted(dir.path(), options);
        let saved = dir.path().join("saved");
        copy_dir(&root.join(&older), &saved);
        let s = Store::open(&root, options()).unwrap();
        s.compact().unwrap();
        for i in 4..8 {
            churn(&s, i);
        }
        drop(s);
        let cur = current(&root);
        if !root.join(&older).exists() {
            copy_dir(&saved, &root.join(&older));
        }
        let log = root.join(&cur).join("wal.log");
        make_log_unreadable(&log, case);
        let files = file_names(&root.join(&cur));
        std::fs::write(root.join("CURRENT"), &older).unwrap();
        if let Err(e) = Store::open(&root, options()) {
            // the check of log versions, which runs before anything is settled, refuses a
            // header that cannot be read or that names a version of a later release
            assert!(
                matches!(case, "I/O error" | "future version"),
                "{case}: {e}"
            );
            assert_eq!(file_names(&root.join(&cur)), files, "{case}");
            continue;
        }
        let aside = set_aside(&root);
        assert_eq!(aside.len(), 1, "{case}: {:?}", gens(&root));
        assert!(
            aside[0].starts_with(&format!("{cur}.set-aside-")),
            "{case}: {aside:?}"
        );
        assert_eq!(file_names(&root.join(&aside[0])), files, "{case}");
    }
}

for_each_layout!(open_keeps_a_newer_generation_whose_log_cannot_be_read);

fn an_unreadable_log_has_no_end(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let (root, cur, _, _) = compacted(dir.path(), options);
    let s = Store::open(&root, options()).unwrap();
    churn(&s, 4);
    let head = s.head_commit().seq;
    drop(s);
    let (_, base, _) = commit::read_gen_commit(&root.join(&cur)).unwrap().unwrap();
    assert!(base.seq < head);
    assert_eq!(wal_end(&root.join(&cur), &base).unwrap(), head);
    for case in UNREADABLE_LOGS {
        let copy = dir.path().join(case.replace('/', "-"));
        copy_dir(&root.join(&cur), &copy);
        make_log_unreadable(&copy.join("wal.log"), case);
        let e = wal_end(&copy, &base).expect_err(case);
        assert!(e.to_string().contains("wal.log"), "{case}: {e}");
    }
    // no commit follows the last possible number
    let full = CommitInfo {
        seq: u64::MAX,
        ..base
    };
    let e = wal_end(&root.join(&cur), &full).unwrap_err();
    assert!(e.to_string().contains("last possible commit"), "{e}");
    // a torn last commit was never acknowledged, so the log ends before it
    let copy = dir.path().join("torn");
    copy_dir(&root.join(&cur), &copy);
    let log = copy.join("wal.log");
    let mut b = std::fs::read(&log).unwrap();
    let last = b
        .as_chunks::<WAL_REC>()
        .0
        .iter()
        .rposition(|r| r[0] == WAL_COMMIT);
    b[last.unwrap() * WAL_REC + 9] ^= 0xff;
    std::fs::write(&log, b).unwrap();
    assert_eq!(wal_end(&copy, &base).unwrap(), head - 1);
    // and a log that was never created holds no commit
    std::fs::remove_file(&log).unwrap();
    assert_eq!(wal_end(&copy, &base).unwrap(), base.seq);
}

for_each_layout!(an_unreadable_log_has_no_end);

fn open_refuses_an_older_generation_whose_log_cannot_be_read(options: fn() -> StoreOptions) {
    // Without the commit catalog, the log alone says which commits an older generation
    // holds. Taking an unreadable one for empty makes the pinned commit look unheld, and
    // the collection at open then removes its generation.
    for case in UNREADABLE_LOGS {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = Store::open(&root, options()).unwrap();
        s.load(&[nt(100, 0)]).unwrap();
        for i in 0..4 {
            churn(&s, i);
        }
        let pinned = s.head_commit().seq;
        let state = dump(&s);
        s.create_snapshot("old", &At::Commit(pinned), None).unwrap();
        let holder = current(&root);
        // the base record of the current generation is all that a rebuilt catalog knows of
        // older ones, and it names the generation before, so the holder is two back
        for c in 4..6 {
            churn(&s, c);
            s.compact().unwrap();
        }
        drop(s);
        assert!(gens(&root).contains(&holder), "{:?}", gens(&root));
        let catalog = std::fs::read(root.join("commits.bin")).unwrap();
        std::fs::remove_file(root.join("commits.bin")).unwrap();

        // a readable log keeps the generation, and the pinned commit reads again once the
        // catalog is back
        let control = dir.path().join("control");
        copy_dir(&root, &control);
        drop(Store::open(&control, options()).unwrap());
        assert!(gens(&control).contains(&holder), "{:?}", gens(&control));
        std::fs::write(control.join("commits.bin"), &catalog).unwrap();
        let s = Store::open(&control, options()).unwrap();
        assert_eq!(dump_at(&s, pinned), state);
        drop(s);

        make_log_unreadable(&root.join(&holder).join("wal.log"), case);
        let files = file_names(&root.join(&holder));
        let opened = Store::open(&root, options()).err();
        assert!(gens(&root).contains(&holder), "{case}: {:?}", gens(&root));
        assert_eq!(file_names(&root.join(&holder)), files, "{case}");
        let e = opened.unwrap_or_else(|| panic!("{case}: the open succeeded"));
        // the check of log versions reports the failed read of a header without its path
        assert!(
            case == "I/O error" || e.to_string().contains("wal.log"),
            "{case}: {e}"
        );
        // and check does not advise removing the generation
        let report = crate::check::check(&root, &Default::default()).unwrap();
        let notes: Vec<&str> = report
            .checks
            .iter()
            .flat_map(|c| &c.issues)
            .map(|i| i.message.as_str())
            .collect();
        assert!(
            notes.iter().any(|l| l.contains("leave it in place"))
                && !notes
                    .iter()
                    .any(|l| l.contains("old generation") && l.contains("safe to remove")),
            "{case}: {notes:?}"
        );
    }
}

for_each_layout!(open_refuses_an_older_generation_whose_log_cannot_be_read);

fn oversized_publication_tail_drains_unlocked_and_rechecks_the_fence(
    options: fn() -> StoreOptions,
) {
    for sustained in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), options()).unwrap();
        s.load(&[nt(10, 0)]).unwrap();
        let large = |store: &Store| {
            let mut w = store.write();
            let p = w.intern_key(&id::iri_key("urn:tail")).unwrap();
            for _ in 0..256 {
                let b = w.new_bnode();
                w.insert([b, p, p, Id::DEFAULT_GRAPH]).unwrap();
            }
            w.commit().unwrap();
        };
        s.set_failpoint("compact-caught-up", Some(Arc::new(large)));
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        s.set_failpoint(
            "compact-draining-tail",
            Some(Arc::new(move |store| {
                assert!(store.writer.try_lock().is_some());
                observed.fetch_add(1, Ordering::Relaxed);
                if sustained {
                    large(store);
                } else {
                    upd(store, "INSERT DATA { <urn:late> <urn:p> 1 }");
                }
            })),
        );
        let report = s.compact_with(&CompactOptions::default()).unwrap();
        assert_eq!(report.abandoned, None);
        if sustained {
            let drains = calls.load(Ordering::Relaxed);
            assert!(drains > 1);
            assert_eq!(report.caught_up_commits, drains as u64 + 1);
            assert_eq!(s.snapshot().len(), 30 + 256 * report.caught_up_commits);
        } else {
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert_eq!(report.caught_up_commits, 2);
        }
        assert!(s.writer.lock().tap.is_none());
        let head = s.head_commit();
        let rows = dump(&s);
        drop(s);
        let reopened = Store::open(dir.path(), options()).unwrap();
        assert_eq!(reopened.head_commit(), head);
        assert_eq!(dump(&reopened), rows);
    }
}

for_each_layout!(oversized_publication_tail_drains_unlocked_and_rechecks_the_fence);

fn replay_keeps_toggle_order_across_probe_batches_and_an_allocated_tail(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), options()).unwrap();
    s.load(&[nt(100, 0)]).unwrap();
    s.compact().unwrap();
    let base = s.head_commit().seq;
    let original = dump(&s);
    let mut w = s.write();
    let p = w.intern_key(&id::iri_key("urn:q")).unwrap();
    for i in (0..100).rev() {
        let subject = w.intern_key(&id::iri_key(&format!("urn:s{i}"))).unwrap();
        let q = [subject, p, Id::from_i64(i).unwrap(), Id::DEFAULT_GRAPH];
        assert!(w.delete(q).unwrap());
        assert!(w.insert(q).unwrap());
        if i % 2 == 0 {
            assert!(w.delete(q).unwrap());
        }
    }
    let head = w.commit().unwrap().commit;
    assert_eq!((head.inserted, head.deleted), (0, 50));
    let expected = dump(&s);
    drop(s);
    let path = dir.path().join(current(dir.path())).join("wal.log");
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(file.metadata().unwrap().len() + (2 << 20) + 7)
        .unwrap();
    drop(file);
    let reopened = Store::open(dir.path(), options()).unwrap();
    assert_eq!(reopened.head_commit(), head);
    assert_eq!(dump(&reopened), expected);
    assert_eq!(dump_at(&reopened, base), original);
}

for_each_layout!(replay_keeps_toggle_order_across_probe_batches_and_an_allocated_tail);

#[test]
fn skewed_hub_and_type_edges_match_a_fresh_build() {
    use crate::builder::correlations::{RestTally, node_sets_seen};
    if !in_writer_profile(false) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut data = String::new();
    // Both sides of the hub cross a block boundary. Each type edge adds
    // a predicate, a class and an incoming item to the node statistics.
    for i in 0..33_000 {
        let class = if i % 100 == 0 { 1 + i / 100 } else { 0 };
        data.push_str(&format!(
            "<urn:s{i}> <urn:to> <urn:hub> ; a <urn:C{class}> .\n<urn:hub> <urn:to> <urn:s{i}> .\n"
        ));
    }
    let store = Store::open(&dir.path().join("partial"), crate::store::flat_options()).unwrap();
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    upd(&store, "DELETE DATA { <urn:hub> <urn:to> <urn:s5> . <urn:s6> <urn:to> <urn:hub> . <urn:s7> a <urn:C0> } ;
        INSERT DATA { <urn:hub> <urn:to> <urn:hub> ; a <urn:C0>, <urn:C1> . <urn:s7> a <urn:C1> .
        GRAPH <urn:hub> { <urn:hub> a <urn:C1> } }");
    let mut bytes = Vec::new();
    store.dump_nquads(&mut bytes).unwrap();
    let fresh = Store::open(&dir.path().join("fresh"), crate::store::flat_options()).unwrap();
    fresh
        .load(&[Source::from_bytes(bytes, RdfFormat::NQuads, None)])
        .unwrap();
    let report = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Always),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.mode, "partial");
    assert_eq!(stats_terms(&store), stats_terms(&fresh));

    let snap = fresh.snapshot();
    let g = &snap.generation;
    let rdf_type = g
        .vocab
        .find_id(&crate::id::iri_key(oxrdf::vocab::rdf::TYPE.as_str()))
        .unwrap()
        .0;
    let full = g.stats.correlations.get().unwrap();
    assert_eq!(full.node_rest.n, 0);
    let mut expected = RestTally::default();
    for set in &full.node_sets {
        expected.add(set.subjects, &set.preds, &set.triples, 1);
    }
    let expected = expected.finish();
    assert_eq!(
        expected.items.iter().map(|item| item.2).sum::<u64>(),
        2 * g.stats.quads + 33_003
    );
    for seen in [1, 4, 32] {
        let (kept, rest) =
            node_sets_seen(g.dir.as_ref().unwrap(), Some(rdf_type), 3, seen, &|| Ok(())).unwrap();
        assert_eq!(kept.len(), seen);
        assert_eq!(kept[0], full.node_sets[0]);
        let mut counted = RestTally::of(&rest);
        for set in kept {
            assert!(full.node_sets.contains(&set));
            counted.add(set.subjects, &set.preds, &set.triples, 1);
        }
        assert_eq!(counted.finish(), expected);
    }
}

#[test]
fn small_edit_bounds_point_reads_and_old_column_bytes() {
    if !in_writer_profile(false) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = partial_store(&root, 40_000, PartialMode::Always);
    let before = s.snapshot();
    let idx = before.perm(Perm::Spo);
    let cache = BlockCache::new(1 << 20);
    let key = idx.blocks[1].first;
    assert!(idx.contains(&cache, &key).unwrap());
    let cold = cache.misses();
    assert!(cold <= 4);
    assert!(cache.bytes() <= 32 * crate::index::SEG_ROWS as u64);
    assert!(idx.contains(&cache, &key).unwrap());
    assert_eq!(cache.misses(), cold);
    let wal = s.wal_bytes();
    upd(&s, "DELETE DATA { <urn:s6> <urn:q> 6 }");
    let written = s.wal_bytes() - wal;
    let edited = s.snapshot();
    let plan = partial::plan(&edited).unwrap();
    assert_eq!(plan.delta_quads, 1);
    assert_eq!(plan.rewritten, Perm::ALL.len() as u64);
    assert!(plan.rewritten_bytes < plan.column_bytes / 2);
    assert!(written > 0 && written < 4096);
    eprintln!(
        "one deletion: decoded {} old compressed column bytes, copied {}, WAL {written} bytes, point misses cold {cold} warm 0, decoded point bytes {}",
        plan.rewritten_bytes,
        plan.column_bytes - plan.rewritten_bytes,
        cache.bytes()
    );
    let q = [
        before.lookup_iri("urn:s6").unwrap(),
        before.lookup_iri("urn:q").unwrap(),
        Id::from_i64(6).unwrap(),
        Id::DEFAULT_GRAPH,
    ];
    assert!(before.contains(&q).unwrap());
    assert!(!edited.contains(&q).unwrap());
    let report = s.compact_with(&Default::default()).unwrap();
    assert_eq!(report.blocks_rewritten, plan.rewritten);
    assert!(before.contains(&q).unwrap());
    drop((before, edited, s));
    let reopened = Store::open(&root, crate::store::flat_options()).unwrap();
    assert_eq!(reopened.snapshot().len(), 119_999);
    assert!(!reopened.snapshot().contains(&q).unwrap());
}

/// Both generation directories own their vocabulary name. Reclaiming the
/// source must leave a self-contained, readable generation, including after
/// another partial rewrite. File systems without links can still copy.
#[test]
fn partial_vocabulary_survives_source_reclamation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let s = partial_store(root, 500, PartialMode::Always);
    let pinned = s.snapshot();
    let old = pinned.generation.dir.as_ref().unwrap();
    let link_probe = dir.path().join("link-probe");
    let can_link = std::fs::hard_link(old.join("vocab.dat"), &link_probe).is_ok();
    if can_link {
        std::fs::remove_file(link_probe).unwrap();
    }
    let id = pinned.lookup_iri("urn:s6").unwrap();
    let original = lines(&pinned);
    s.set_retention(Retention {
        keep_commits: Some(100),
        ..Default::default()
    })
    .unwrap();
    upd(&s, "DELETE DATA { <urn:s6> <urn:q> 6 }");
    let report = s.compact_with(&Default::default()).unwrap();
    assert_eq!(report.mode, "partial");
    let snap = s.snapshot();
    let new = snap.generation.dir.as_ref().unwrap();
    assert_ne!(old, new);
    assert_eq!(lines(&pinned), original);
    assert_eq!(dump_at(&s, pinned.commit), original);
    assert_eq!(snap.lookup_iri("urn:s6"), Some(id));
    assert_eq!(snap.len() + 1, pinned.len());
    if can_link {
        assert!(same_file::is_same_file(old.join("vocab.dat"), new.join("vocab.dat")).unwrap());
        assert!(!same_file::is_same_file(old.join("wal.log"), new.join("wal.log")).unwrap());
    }
    let source = old.clone();
    drop((pinned, snap));
    s.set_retention(Retention::default()).unwrap();
    upd(&s, "INSERT DATA { <urn:s6> <urn:q> 6 }");
    assert_eq!(s.compact_with(&Default::default()).unwrap().mode, "partial");
    drop(s);
    let reopened = Store::open(root, crate::store::flat_options()).unwrap();
    assert!(!source.exists());
    assert_eq!(dump(&reopened), original);
}

#[test]
fn partial_compaction_extends_sorted_iris_and_keeps_the_encoded_prefix() {
    use crate::builder::VocabCodec;
    if !in_writer_profile(false) {
        return;
    }
    for codec in [VocabCodec::Front, VocabCodec::Fsst] {
        let dir = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            build: crate::builder::BuildOptions {
                vocab_codec: Some(codec),
                ..crate::store::flat_options().build
            },
            ..crate::store::flat_options()
        };
        let s = Store::open(dir.path(), options.clone()).unwrap();
        s.load(&[nt(24000, 0)]).unwrap();
        upd(
            &s,
            r#"INSERT DATA { <urn:s1> <urn:q> "001"^^<http://www.w3.org/2001/XMLSchema#integer> }"#,
        );
        s.compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
        let old = s.snapshot();
        let old_dir = old.generation.dir.as_ref().unwrap();
        let encoded = std::fs::read(old_dir.join("vocab.dat")).unwrap();
        let terms = old.generation.vocab.len();
        upd(
            &s,
            "INSERT DATA { GRAPH <urn:zz3> { <urn:zz2> <urn:zz1> <urn:zz0> . <urn:s5> <urn:q> <urn:zz2> } } ; DELETE DATA { <urn:s8> <urn:q> 8 }",
        );
        let expected = dump(&s);
        let report = s
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Always),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(report.mode, "partial", "{report:?}");
        assert!(report.blocks_copied > 0);
        let after = s.snapshot();
        assert_eq!(after.generation.vocab.len(), terms + 4);
        assert_eq!(after.delta.inserts(), 0);
        for i in 0..4 {
            assert_eq!(
                after.lookup_iri(&format!("urn:zz{i}")),
                Some(Id::new(crate::id::Tag::Vocab, terms + i))
            );
        }
        let bytes =
            std::fs::read(after.generation.dir.as_ref().unwrap().join("vocab.dat")).unwrap();
        assert!(bytes.starts_with(&encoded));
        assert_eq!(dump(&s), expected);
        assert_eq!(old.lookup_iri("urn:zz0"), None);
        drop((after, old, s));
        let reopened = Store::open(dir.path(), options).unwrap();
        assert_eq!(dump(&reopened), expected);
        let report = crate::check::check(dir.path(), &Default::default()).unwrap();
        assert_eq!(report.errors, 0, "{}", report.to_text());
    }
}

#[test]
fn controlled_compaction_only_reports_completion_after_publication() {
    let dir = tempfile::tempdir().unwrap();
    let s = partial_store(dir.path(), 80, PartialMode::Always);
    upd(&s, "INSERT DATA { <urn:zzz> <urn:q> 8 }");
    let original = s.snapshot().generation.name.clone();
    for cancel in [true, false] {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut ctl = crate::task::Control::none();
        let flag = ctl.cancel.flag();
        ctl.progress = crate::task::Progress::new({
            let events = events.clone();
            move |f, _| {
                events.lock().push(f);
                if cancel && f >= 0.75 {
                    flag.store(true, Ordering::Relaxed);
                }
            }
        });
        let result = s.compact_controlled(&Default::default(), &ctl);
        let phases = events.lock();
        assert!(phases.is_sorted());
        assert!(phases.contains(&0.75));
        if cancel {
            assert!(matches!(result, Err(Error::Cancelled)));
            assert_eq!(s.snapshot().generation.name, original);
            assert!(!phases.contains(&1.0));
        } else {
            result.unwrap();
            assert_ne!(s.snapshot().generation.name, original);
            assert_eq!(phases.last(), Some(&1.0));
        }
    }
}

#[test]
fn controlled_full_compaction_counts_the_merged_rows() {
    let dir = tempfile::tempdir().unwrap();
    let s = partial_store(dir.path(), 80, PartialMode::Off);
    upd(&s, "INSERT DATA { <urn:zzz> <urn:q> 8 }");
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut ctl = crate::task::Control::none();
    ctl.progress = crate::task::Progress::new({
        let events = events.clone();
        move |f, m| events.lock().push((f, m.to_owned()))
    });
    let options = CompactOptions {
        partial: Some(PartialMode::Off),
        ..Default::default()
    };
    s.compact_controlled(&options, &ctl).unwrap();
    let events = events.lock();
    assert!(events.is_sorted_by(|a, b| a.0 <= b.0), "{events:?}");
    let steps = events
        .iter()
        .filter(|(_, m)| m.contains("merging permutations"));
    let steps: Vec<_> = steps.collect();
    // the step itself, then the rows counted against all of them
    assert!(steps.len() > 1, "{events:?}");
    assert!(steps[1].1.ends_with(" rows"), "{events:?}");
    assert!(steps[1].0 > steps[0].0 && steps[1].0 < 0.75, "{events:?}");
}

#[test]
fn format6_corrupt_reused_frame_preserves_current_and_wal() {
    use std::fs;
    if !in_writer_profile(false) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let opts = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    let s = Store::open(root, crate::store::flat_options()).unwrap();
    s.load_base(&[nt(1000, 0)]).unwrap();
    assert_eq!(s.compact_with(&opts).unwrap().mode, "full");
    // The delete changes the second SPO segment. The first can be copied.
    upd(&s, "DELETE DATA { <urn:s999> <urn:q> 99 }");
    let snap = s.snapshot();
    assert_eq!(snap.delta.deletes(), 1);
    let dir = snap.generation.dir.clone().unwrap();
    let meta = crate::builder::read_index_meta(&dir, None).unwrap();
    let d = meta.directory.as_ref().unwrap();
    let range = &d.permutations.spo[0];
    assert!(range.rows > crate::index::SEG_ROWS as u64);
    let path = dir.join(range.owner.stem("spo")).with_extension("dat");
    let packed = range.codec == crate::format6::Codec::Bp01;
    assert_eq!(
        packed,
        std::env::var_os("SPARKLES_FORMAT6_BP128").as_deref() == Some(std::ffi::OsStr::new("1"))
    );
    assert_eq!(meta.has_feature(crate::builder::FEATURE_BP128), packed);
    let reader = commit::read_dataset_versions(root)
        .unwrap()
        .unwrap()
        .minimum_reader;
    assert_eq!(reader, meta.required_reader(true));
    assert_eq!(
        reader >= crate::format6::BP128_READER,
        packed || meta.virtual_gspo()
    );
    drop(snap);
    drop(s);
    let mut bytes = fs::read(&path).unwrap();
    let expected = if packed {
        assert!(bytes.starts_with(b"BP1\xff"));
        bytes[4] = 255;
        "unknown group mode"
    } else {
        bytes[..4].fill(255);
        "decompressed size"
    };
    fs::write(path, bytes).unwrap();
    assert_range_rewrite_refused(root, &dir, &opts, |idx| {
        let e = idx.decode_segment(0, 0, 0, false).unwrap_err();
        assert!(e.to_string().contains(expected), "{e}");
    });
}

#[test]
fn format6_decodable_graph_corruption_preserves_current_and_wal() {
    use std::fs;
    if !in_writer_profile(false) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let opts = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    let store = Store::open(root, crate::store::flat_options()).unwrap();
    let mut quads = String::new();
    for i in 0..3000 {
        // Both alternatives for the interior group are several labels away
        // from the outer graph, so LZ4 encodes the two transitions alike.
        let graph = if (128..256).contains(&i) {
            "s0001"
        } else {
            "a"
        };
        quads.push_str(&format!("<urn:s{i:04}> <urn:p> <urn:o> <urn:{graph}> .\n"));
    }
    store
        .load_base(&[Source::from_bytes(
            quads.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    store.compact_with(&opts).unwrap();
    upd(
        &store,
        "DELETE DATA { GRAPH <urn:a> { <urn:s2999> <urn:p> <urn:o> } }",
    );
    let snap = store.snapshot();
    assert_eq!(snap.delta.deletes(), 1);
    let g = &snap.generation;
    let dir = g.dir.clone().unwrap();
    let d = g.meta.directory.as_ref().unwrap();
    let stem = dir.join(d.permutations.spo[0].owner.stem("spo"));
    // Replace one interior 128-row graph group with another valid IRI. Use
    // the real writer so both codecs produce syntactically valid frames.
    let other = g.vocab.find_id(b"<urn:s0002").unwrap().0;
    let scratch = tempfile::tempdir().unwrap();
    let mut writer = crate::index::PermWriter::create(scratch.path(), Perm::Spo).unwrap();
    writer.shift = d.shift;
    let block = g.perm(Perm::Spo).decode_block(0).unwrap();
    for i in 0..block.len() {
        let mut key = block.key(i);
        if (128..256).contains(&i) {
            assert_ne!(key[3], other);
            key[3] = other;
        }
        writer.push(key).unwrap();
    }
    writer.finish(scratch.path(), Perm::Spo).unwrap();
    for ext in ["seg", "meta"] {
        assert_eq!(
            fs::read(stem.with_extension(ext)).unwrap(),
            fs::read(scratch.path().join("spo").with_extension(ext)).unwrap()
        );
    }
    drop(snap);
    drop(store);
    fs::copy(scratch.path().join("spo.dat"), stem.with_extension("dat")).unwrap();
    assert_range_rewrite_refused(root, &dir, &opts, |idx| {
        let decoded = idx.decode_block(0).unwrap();
        assert_eq!(decoded.key(128)[3], other);
        assert!((1..decoded.len()).all(|i| decoded.key(i - 1) < decoded.key(i)));
    });
}

fn assert_range_rewrite_refused(
    root: &Path,
    dir: &Path,
    opts: &CompactOptions,
    check: impl FnOnce(&PermIndex),
) {
    use std::fs;
    let current = root.join("CURRENT");
    let wal = dir.join("wal.log");
    let before = (fs::read(&current).unwrap(), fs::read(&wal).unwrap());
    let s = Store::open(root, crate::store::flat_options()).unwrap();
    check(s.snapshot().generation.perm(Perm::Spo));
    let e = s
        .compact_with(opts)
        .expect_err("damaged input must not publish");
    assert!(
        e.to_string().contains("source range digest mismatch"),
        "{e}"
    );
    drop(s);
    assert_eq!(before, (fs::read(current).unwrap(), fs::read(wal).unwrap()));
}

#[test]
fn format6_partial_preserves_grid_and_switches_modes() {
    if !in_writer_profile(false) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let s = Store::open(root.path(), crate::store::flat_options()).unwrap();
    let o = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    s.load_base(&[nt(40, 0)]).unwrap();
    assert_eq!(s.compact_with(&o).unwrap().mode, "full");
    let base = s.snapshot();
    let old = &base.generation.vocab;
    let left = old.find_id(b"<urn:s1").unwrap().payload();
    let d = base.generation.meta.directory.as_ref().unwrap();
    let tail = d.partitions[0].last_id;
    upd(&s, "INSERT DATA { <urn:s1!> <urn:q> <urn:zz> }");
    let expected = dump(&s);
    assert_eq!(s.compact_with(&o).unwrap().mode, "partial");
    assert_eq!(dump(&s), expected);
    let first = s.snapshot();
    let v = &first.generation.vocab;
    assert_eq!(v.find_id(b"<urn:s1!").unwrap().payload(), left + 256);
    assert_eq!(
        v.find_id(b"<urn:zz").unwrap().payload(),
        tail + (1 << d.shift)
    );
    let p = &first.generation.meta.directory.as_ref().unwrap().partitions[0];
    assert_eq!(p.ids.as_ref().unwrap().bytes, 40);
    let mut insert = String::from("INSERT DATA {");
    for i in 0..90 {
        insert.push_str(&format!("<urn:s1!{i:03}> <urn:q> {i} . "));
    }
    insert.push('}');
    upd(&s, &insert);
    let expected = dump(&s);
    assert_eq!(s.compact_with(&o).unwrap().mode, "partial");
    assert_eq!(dump(&s), expected);
    let now = s.snapshot();
    let p = &now.generation.meta.directory.as_ref().unwrap().partitions[0];
    assert_eq!(p.ids.as_ref().unwrap().bytes, 24 + p.terms * 8);
    v.for_each(|rank, k| {
        assert_eq!(
            now.generation.vocab.find_id(k),
            v.id_at(crate::vocab::VocabRank(rank))
        )
    });
    assert_eq!(
        now.generation
            .vocab
            .find_id(b"<urn:s1!000")
            .unwrap()
            .payload(),
        left + 512
    );
    drop(s);
    let check =
        crate::check::check(root.path(), &crate::check::CheckOptions { quick: false }).unwrap();
    assert_eq!(check.errors, 0, "{check:?}");
    assert_eq!(
        dump(&Store::open(root.path(), crate::store::flat_options()).unwrap()),
        expected
    );
}

#[cfg(unix)]
#[test]
fn format6_branch_links_and_retained_snapshot_survive_deletion() {
    use std::os::unix::fs::MetadataExt;
    if !in_writer_profile(false) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let s = Store::open(temp.path(), crate::store::flat_options()).unwrap();
    s.load_base(&[nt(50, 0)]).unwrap();
    let o = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    s.compact_with(&o).unwrap();
    let base = s.snapshot();
    let old = base.generation.meta.directory.as_ref().unwrap();
    let expected = dump(&s);
    s.create_branch("dev", &Default::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    assert!(
        commit::read_dataset_versions(dev.root().unwrap())
            .unwrap()
            .unwrap()
            .minimum_reader
            >= old.reader()
    );
    let report = dev.compact_with(&o).unwrap();
    assert_eq!(report.mode, "partial", "{report:?}");
    let snap = dev.snapshot();
    let d = snap.generation.meta.directory.as_ref().unwrap();
    assert_ne!(old.build, d.build);
    assert_eq!(old.partitions, d.partitions);
    assert_eq!(old.permutations, d.permutations);
    let dir = base.generation.dir.as_ref().unwrap();
    for (name, _) in old
        .files()
        .into_iter()
        .filter(|(name, _)| name.contains('-'))
    {
        let a = dir.join(&name).metadata().unwrap();
        let b = snap
            .generation
            .dir
            .as_ref()
            .unwrap()
            .join(name)
            .metadata()
            .unwrap();
        assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
        assert!(a.nlink() >= 2);
    }
    for perm in Perm::ALL {
        assert!(
            base.generation
                .perm(perm)
                .shares_maps(snap.generation.perm(perm))
        );
    }
    assert!(base.generation.vocab.shares_maps(&snap.generation.vocab));
    upd(&dev, "INSERT DATA { <urn:s1> <urn:q> 1000 }");
    assert_eq!(dev.compact_with(&o).unwrap().mode, "partial");
    let private = dev.snapshot();
    let r = &private
        .generation
        .meta
        .directory
        .as_ref()
        .unwrap()
        .permutations
        .spo[0];
    assert_eq!(r.owner.dataset, dev.dataset_id());
    assert_ne!(r.owner.build, old.build);
    let mut changed = expected.clone();
    changed.push("<urn:s1> <urn:q> \"1000\"^^<http://www.w3.org/2001/XMLSchema#integer> .".into());
    changed.sort();
    s.delete_branch("dev", true).unwrap();
    assert_eq!(dump(&s), expected);
    assert_eq!(lines(&snap), expected);
    assert_eq!(lines(&private), changed);
    assert_eq!(
        dir.join(old.partitions[0].owner.stem("v"))
            .with_extension("dat")
            .metadata()
            .unwrap()
            .nlink(),
        1
    );
}

#[test]
fn format6_memory_refusal_and_exhausted_range_repopulation() {
    if !in_writer_profile(false) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let s = Store::open(temp.path(), crate::store::flat_options()).unwrap();
    let o = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    s.load_base(&[nt(8, 0)]).unwrap();
    s.compact_with(&o).unwrap();
    let before = current(temp.path());
    let old = dump(&s);
    let tight = CompactOptions {
        max_memory_bytes: Some(1),
        ..o.clone()
    };
    assert!(matches!(
        s.compact_with(&tight),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(current(temp.path()), before);
    assert_eq!(dump(&s), old);
    upd(&s, "CLEAR ALL");
    assert_eq!(s.compact_with(&o).unwrap().mode, "partial");
    assert!(
        s.snapshot()
            .generation
            .meta
            .directory
            .as_ref()
            .unwrap()
            .permutations
            .spo
            .is_empty()
    );
    upd(&s, "INSERT DATA { <urn:added> <urn:p1> <urn:s3> }");
    let expected = dump(&s);
    assert_eq!(s.compact_with(&o).unwrap().mode, "partial");
    drop(s);
    assert_eq!(
        dump(&Store::open(temp.path(), crate::store::flat_options()).unwrap()),
        expected
    );
}

#[test]
fn interrupted_windows_retirement_requires_an_unpublished_matching_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = Store::open(root, StoreOptions::default()).unwrap();
    let id = store.dataset_id();
    let base = store.head_commit();
    let current = base.generation;
    drop(store);

    let stage = |no, owner, generation| {
        let dir = root.join(commit::generation_name(no));
        std::fs::create_dir_all(&dir).unwrap();
        let mut record = base;
        record.generation = generation;
        std::fs::write(
            dir.join("commit.json.deleting"),
            commit::gen_commit_bytes(owner, "compaction", &record),
        )
        .unwrap();
        dir
    };
    let live = stage(current, id, current);
    let retired = stage(current + 1, id, current + 1);
    let foreign = stage(current + 2, uuid::Uuid::new_v4(), current);
    let published = stage(current + 3, id, current + 3);
    let future = stage(current + 4, id, current + 5);
    std::fs::copy(
        published.join("commit.json.deleting"),
        published.join("commit.json"),
    )
    .unwrap();
    std::fs::write(retired.join("remaining"), b"old bytes").unwrap();
    crate::fsutil::windows::finish_retirements(root, id, current).unwrap();
    assert!(!retired.exists());
    for kept in [live, foreign, published, future] {
        assert!(kept.join("commit.json.deleting").is_file());
    }
}

fn stage_foreign_generation(
    root: &Path,
    record_name: &str,
    options: fn() -> StoreOptions,
) -> (String, Vec<u8>) {
    let store = Store::open(root, options()).unwrap();
    churn(&store, 0);
    let mut record = store.head_commit();
    record.generation = commit::generation_number(&current(root)) + 1;
    let name = record.generation_name();
    let dir = root.join(&name);
    std::fs::create_dir(&dir).unwrap();
    let bytes = commit::gen_commit_bytes(uuid::Uuid::new_v4(), "compaction", &record);
    std::fs::write(dir.join(record_name), &bytes).unwrap();
    std::fs::write(dir.join("payload"), b"foreign").unwrap();
    (name, bytes)
}

fn windows_retirement_reopen_keeps_foreign_data_when_reusing_the_number(
    options: fn() -> StoreOptions,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (name, bytes) = stage_foreign_generation(root, "commit.json.deleting", options);
    let reopened = Store::open(root, options()).unwrap();
    let aside = set_aside(root);
    assert_eq!(aside.len(), 1);
    assert!(aside[0].starts_with(&format!("{name}.set-aside-")));
    let kept = root.join(&aside[0]);
    assert_eq!(
        std::fs::read(kept.join("commit.json.deleting")).unwrap(),
        bytes
    );
    reopened.compact().unwrap();
    assert_eq!(current(root), name);
    assert_eq!(std::fs::read(kept.join("payload")).unwrap(), b"foreign");
}

for_each_layout!(windows_retirement_reopen_keeps_foreign_data_when_reusing_the_number);

#[test]
fn windows_retirement_blocked_set_aside_prevents_compaction_and_bulk_reuse() {
    for record_name in ["commit.json.deleting", "commit.json"] {
        check_blocked_set_aside(record_name);
    }
}

fn check_blocked_set_aside(record_name: &str) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (name, bytes) = stage_foreign_generation(root, record_name, StoreOptions::default);
    let dir = root.join(&name);
    let before = current(root);
    // An occupied set-aside name must survive even on systems where a
    // directory rename can replace a file.
    let blocker = root.join(format!("{name}{}42", crate::history::SET_ASIDE));
    std::fs::write(&blocker, b"occupied").unwrap();
    crate::history::NEXT_SET_ASIDE_MS.set(Some(42));
    let store = Store::open(
        root,
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(crate::history::NEXT_SET_ASIDE_MS.get(), None);
    assert_eq!(std::fs::read(&blocker).unwrap(), b"occupied");
    let check = |error: crate::Error| {
        assert!(
            matches!(&error, crate::Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists),
            "{error}"
        );
        assert_eq!(current(root), before);
        assert_eq!(std::fs::read(&blocker).unwrap(), b"occupied");
        assert_eq!(std::fs::read(dir.join(record_name)).unwrap(), bytes);
        assert_eq!(std::fs::read(dir.join("payload")).unwrap(), b"foreign");
    };
    check(store.compact().unwrap_err());
    check(store.load(&[nt(10, 0)]).unwrap_err());
}

#[cfg(any(unix, windows))]
#[test]
fn windows_retirement_refuses_redirected_branch_and_generation_roots() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("target");
    let source = temp.path().join("source");
    let doomed = temp.path().join("source.deleting");
    std::fs::create_dir(&target).unwrap();
    for name in ["commit.json", "branch.json", "payload"] {
        std::fs::write(target.join(name), b"unrelated").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &source).unwrap();
    // A directory junction needs no developer mode or symlink privilege.
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd.exe")
            .current_dir(temp.path())
            .args(["/D", "/C", "mklink", "/J", "source", "target"])
            .status()
            .unwrap()
            .success()
    );
    for retire in [
        crate::fsutil::windows::retire_generation,
        crate::fsutil::windows::retire_branch,
    ] {
        assert_eq!(
            retire(&source, &doomed).unwrap_err().kind(),
            std::io::ErrorKind::NotADirectory
        );
        assert!(!doomed.exists());
        assert!(source.is_dir());
        for name in ["commit.json", "branch.json", "payload"] {
            assert_eq!(std::fs::read(target.join(name)).unwrap(), b"unrelated");
        }
    }
}

#[test]
fn windows_retirement_reopen_accepts_blank_zero_and_damaged_records() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    drop(Store::open(root, StoreOptions::default()).unwrap());
    let no = commit::generation_number(&current(root));
    for (i, bytes) in [b"".as_slice(), b" \n", &[0; 256], b"{torn"]
        .into_iter()
        .enumerate()
    {
        let dir = root.join(commit::generation_name(no + 1 + i as u32));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("commit.json.deleting"), bytes).unwrap();
    }
    drop(Store::open(root, StoreOptions::default()).unwrap());
    for n in no + 1..=no + 4 {
        assert!(!root.join(commit::generation_name(n)).exists());
    }
    let aside = set_aside(root);
    assert_eq!(aside.len(), 1);
    assert_eq!(
        std::fs::read(root.join(&aside[0]).join("commit.json.deleting")).unwrap(),
        b"{torn"
    );
}

fn windows_retirement_reopen_after_second_interruption_keeps_identity_until_last(
    options: fn() -> StoreOptions,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = Store::open(root, options()).unwrap();
    churn(&store, 0);
    store.compact().unwrap();
    let name = current(root);
    let older = root.join(&name);
    let (_, base, origin) = commit::read_gen_commit(&older).unwrap().unwrap();
    assert_eq!(origin, "compaction");
    assert!(base.generation < commit::generation_number(&name));
    let record = std::fs::read(older.join("commit.json")).unwrap();
    churn(&store, 6);
    store.compact().unwrap();
    drop(store);
    assert!(!older.exists());
    std::fs::create_dir(&older).unwrap();
    let marker = older.join("commit.json.deleting");
    std::fs::write(&marker, &record).unwrap();
    std::fs::write(older.join("first"), b"old").unwrap();
    std::fs::create_dir(older.join("nested")).unwrap();
    std::fs::write(older.join("nested/second"), b"old").unwrap();

    crate::fsutil::windows::INTERRUPT_RETIREMENT.set(true);
    let result = Store::open(root, options());
    assert!(
        matches!(result, Err(crate::Error::Io(ref e)) if e.to_string() == "interrupted retirement")
    );
    assert_eq!(std::fs::read(&marker).unwrap(), record);
    assert_eq!(std::fs::read_dir(&older).unwrap().count(), 2);
    drop(Store::open(root, options()).unwrap());
    assert!(!older.exists());
}

for_each_layout!(windows_retirement_reopen_after_second_interruption_keeps_identity_until_last);
