//! Integration tests for bounded-memory sorted-run graph replacement
//! ([`SortedQuadSpooler`], [`SortedQuadRuns`], [`Snapshot::diff_graph_runs`], and
//! [`WriteTxn::replace_graph_runs`]).

use super::*;
use crate::guard::{
    Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary, WriteOptions,
};
use crate::preview::DryRun;
use oxrdf::{NamedNode, Quad, Term};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const TARGET_GRAPH: &str = "urn:x-sparkles:inferred";
const OTHER_GRAPH: &str = "http://ex.org/other";

fn iri(s: &str) -> Term {
    Term::NamedNode(NamedNode::new_unchecked(s))
}

/// Collect every quad in `snap` across a specific permutation as canonical N-Quad strings,
/// verifying every index permutation holds the exact same logical quad set.
fn collect_perm_quads(snap: &Snapshot, perm: Perm) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    snap.scan(perm, &[], |chunk| {
        let mut add = |k: Key| {
            let q = perm.to_quad(&k);
            let decoded: Quad = snap.quad_to_terms(&q).expect("decode quad");
            out.insert(decoded.to_string());
        };
        match chunk {
            Chunk::Block(b, s, e) => {
                for i in s..e {
                    add([b.cols[0][i], b.cols[1][i], b.cols[2][i], b.cols[3][i]]);
                }
            }
            Chunk::Row(k) => add(k),
        }
        Ok(true)
    })
    .unwrap();
    out
}

/// Assert that all 7 permutations of `snap` agree on the exact same quad set and return it.
fn assert_all_perms_consistent(snap: &Snapshot) -> BTreeSet<String> {
    let expected = collect_perm_quads(snap, Perm::Gspo);
    for perm in [
        Perm::Spo,
        Perm::Sop,
        Perm::Pso,
        Perm::Pos,
        Perm::Osp,
        Perm::Ops,
    ] {
        assert_eq!(
            collect_perm_quads(snap, perm),
            expected,
            "permutation {perm:?} diverged from Gspo"
        );
    }
    expected
}

fn build_runs(
    quads: &[[Id; 4]],
    max_run_quads: usize,
    max_merge_fan_in: usize,
    temp_dir: &Path,
) -> SortedQuadRuns {
    let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
        max_run_quads,
        max_merge_fan_in,
        merge_io_buf_bytes: 4096,
        max_disk_bytes: None,
        temp_dir: Some(temp_dir.to_path_buf()),
        ..Default::default()
    });
    spooler.push_slice(quads).unwrap();
    spooler.finish().unwrap()
}

fn seed_base_store(path: &Path, bulk_threshold: u64) -> Store {
    seed_with(path, bulk_threshold, StoreOptions::default)
}

fn seed_with(path: &Path, bulk_threshold: u64, options: fn() -> StoreOptions) -> Store {
    let opts = StoreOptions {
        bulk_threshold,
        change_log: true,
        change_log_bulk_max_quads: 5_000,
        ..options()
    };
    let store = Store::open(path, opts).unwrap();
    let mut w = store.write();
    let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
    let p = w.intern(&iri("http://ex.org/keep")).unwrap();
    for i in 0..10i64 {
        let s = w
            .intern(&iri(&format!("http://ex.org/other_s/{i}")))
            .unwrap();
        w.insert([s, p, Id::from_i64(i).unwrap(), other]).unwrap();
        w.insert([s, p, Id::from_i64(i + 100).unwrap(), Id::DEFAULT_GRAPH])
            .unwrap();
    }
    w.commit().unwrap();
    store
}

/// Build a sequence of quads in `g` mixing vocab terms, delta terms, inline ints, blank
/// nodes, and deliberate duplicates across chunks.
fn make_dataset_quads(
    w: &mut WriteTxn<'_>,
    g: Id,
    range: std::ops::Range<usize>,
    include_dups: bool,
) -> Vec<[Id; 4]> {
    let p_int = w.intern(&iri("http://ex.org/p_int")).unwrap();
    let p_iri = w.intern(&iri("http://ex.org/p_iri")).unwrap();
    let p_bn = w.intern(&iri("http://ex.org/p_bn")).unwrap();
    let mut quads = Vec::new();
    for i in range.clone() {
        let s = w.intern(&iri(&format!("http://ex.org/s/{i}"))).unwrap();
        let o_iri = w
            .intern(&iri(&format!("http://ex.org/o/{}", i % 53)))
            .unwrap();
        quads.push([s, p_int, Id::from_i64(i as i64).unwrap(), g]);
        quads.push([s, p_iri, o_iri, g]);
        if i % 25 == 0 {
            let bn = w.new_bnode();
            quads.push([s, p_bn, bn, g]);
        }
    }
    if include_dups && !quads.is_empty() {
        // Scramble order and sprinkle duplicates that will land across different runs.
        let n = quads.len();
        for i in (0..n).step_by(3) {
            quads.push(quads[i]);
        }
        quads.reverse();
    }
    quads
}

#[test]
fn replace_graph_runs_counts_staged_appends_and_only_clears_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let store = seed_base_store(&dir.path().join("db"), 3);
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
    let mut rows = make_dataset_quads(&mut w, g, 1..4, false);
    let keep = [rows[0][0], rows[0][1], rows[0][2], other];
    rows.push(rows[0]);
    rows.push(keep);
    w.insert_bulk(rows.clone()).unwrap();
    assert_eq!(w.staged_bulk_quads(), &rows);
    let same = build_runs(&rows[..6], 2, 2, dir.path());
    let out = w.replace_graph_runs(g, same).unwrap();
    assert_eq!(out.path, GraphReplacePath::NoOp);
    assert_eq!(
        (out.old_count, out.new_count, out.added, out.removed),
        (6, 6, 0, 0)
    );
    assert_eq!(w.staged_bulk_quads(), &rows);

    let empty = build_runs(&[], 2, 2, dir.path());
    let out = w.replace_graph_runs(g, empty).unwrap();
    assert_eq!(
        (out.old_count, out.new_count, out.added, out.removed),
        (6, 0, 0, 6)
    );
    assert_ne!(out.path, GraphReplacePath::NoOp);
    assert_eq!(w.staged_bulk_quads(), &[keep]);
    w.commit().unwrap();
    let snap = store.snapshot();
    assert_eq!(assert_all_perms_consistent(&snap).len(), 21);
    let other = snap.lookup_iri(OTHER_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[other.0]).unwrap(), 11);
}

#[test]
fn replace_graph_runs_deduplicates_staged_appends_against_the_wal_view() {
    let dir = tempfile::tempdir().unwrap();
    let store = seed_base_store(&dir.path().join("db"), 4);
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let rows = make_dataset_quads(&mut w, g, 1..6, false);
    w.insert(rows[3]).unwrap();
    w.insert(rows[5]).unwrap();
    w.insert_bulk(vec![rows[7], rows[3], rows[2], rows[1], rows[7], rows[6]])
        .unwrap();
    let out = w
        .replace_graph_runs(
            g,
            build_runs(&[rows[2], rows[3], rows[8]], 2, 2, dir.path()),
        )
        .unwrap();
    assert_eq!(
        out,
        GraphReplaceOutcome {
            old_count: 6,
            new_count: 3,
            added: 1,
            removed: 4,
            path: GraphReplacePath::WalDelta,
        }
    );
    assert!(w.staged_bulk_quads().is_empty());
    w.commit().unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 3);
    for i in [2, 3, 8] {
        assert!(snap.contains(&rows[i]).unwrap());
    }
}

#[test]
fn replace_graph_runs_keeps_a_large_staged_replacement_out_of_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    let store = seed_base_store(&dir.path().join("db"), 3);
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let rows = make_dataset_quads(&mut w, g, 1..5, false);
    w.insert_bulk(rows.clone()).unwrap();
    let replace = || build_runs(&rows[1..], 2, 2, dir.path());
    let out = w.replace_graph_runs(g, replace()).unwrap();
    assert_eq!(out.path, GraphReplacePath::BulkRebuild);
    assert_eq!(
        (out.old_count, out.new_count, out.added, out.removed),
        (8, 7, 0, 1)
    );
    assert_eq!(
        w.replace_graph_runs(g, replace()).unwrap().path,
        GraphReplacePath::NoOp
    );
    assert!(w.commit().unwrap().commit.bulk);
    let snap = store.snapshot();
    let g = snap.lookup_iri(TARGET_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 7);
}

fn replace_graph_runs_matches_replace_graph_bulk_across_all_paths_and_reopen(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();

    let path_runs = dir.path().join("store_runs");
    let path_vec = dir.path().join("store_vec");
    // Low threshold so small deltas stay on WAL and larger replacements trigger BulkRebuild.
    let bulk_threshold = 40;
    let store_runs = seed_with(&path_runs, bulk_threshold, options);
    let store_vec = seed_with(&path_vec, bulk_threshold, options);

    // 1. Empty graph -> empty replacement: zero-cost NoOp.
    {
        let mut w = store_runs.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let out = w.replace_graph_runs(g, SortedQuadRuns::empty()).unwrap();
        assert_eq!(
            out,
            GraphReplaceOutcome {
                old_count: 0,
                new_count: 0,
                added: 0,
                removed: 0,
                path: GraphReplacePath::NoOp,
            }
        );
        let r = w.commit().unwrap();
        assert!(!r.committed, "empty -> empty must not create a commit");
    }

    // 2. Empty graph -> large multi-run spilled replacement (BulkRebuild) vs replace_graph_bulk.
    {
        let mut w_runs = store_runs.write();
        let g_runs = w_runs.intern(&iri(TARGET_GRAPH)).unwrap();
        let q_runs = make_dataset_quads(&mut w_runs, g_runs, 0..180, true);
        // Strip blank nodes for exact cross-store string comparison by using deterministic IRIs
        // (we also test blank nodes explicitly below).
        let q_runs: Vec<_> = q_runs
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let runs = build_runs(&q_runs, 19, 3, &spill_parent);
        assert!(runs.is_spilled());
        assert!(runs.run_count() <= 3);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        assert!(temp_path.is_dir());

        let out = w_runs.replace_graph_runs(g_runs, runs).unwrap();
        assert_eq!(out.old_count, 0);
        assert_eq!(out.new_count, 360);
        assert_eq!(out.added, 360);
        assert_eq!(out.removed, 0);
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        assert!(w_runs.staged_bulk_drop_graphs().contains(&g_runs));
        assert!(w_runs.has_staged_bulk_runs());

        let r_runs = w_runs.commit().unwrap();
        assert!(r_runs.committed);
        assert!(r_runs.commit.bulk);
        assert!(
            !temp_path.exists(),
            "spilled run temp dir must be cleaned up during/after commit"
        );
        assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);

        let mut w_vec = store_vec.write();
        let g_vec = w_vec.intern(&iri(TARGET_GRAPH)).unwrap();
        let q_vec: Vec<_> = make_dataset_quads(&mut w_vec, g_vec, 0..180, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        w_vec.replace_graph_bulk(g_vec, q_vec).unwrap();
        let r_vec = w_vec.commit().unwrap();
        assert!(r_vec.committed);
        assert!(r_vec.commit.bulk);

        let snap_runs = store_runs.snapshot();
        let snap_vec = store_vec.snapshot();
        assert_eq!(
            assert_all_perms_consistent(&snap_runs),
            assert_all_perms_consistent(&snap_vec)
        );
    }

    // 3. No-change rerun on the populated graph: zero-cost NoOp, no commit bump, temp cleaned.
    {
        let seq_before = store_runs.head_commit().seq;
        let mut w_runs = store_runs.write();
        let g_runs = w_runs.base().lookup_iri(TARGET_GRAPH).unwrap();
        let q_same: Vec<_> = make_dataset_quads(&mut w_runs, g_runs, 0..180, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let runs = build_runs(&q_same, 17, 2, &spill_parent);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        let out = w_runs.replace_graph_runs(g_runs, runs).unwrap();
        assert_eq!(
            out,
            GraphReplaceOutcome {
                old_count: 360,
                new_count: 360,
                added: 0,
                removed: 0,
                path: GraphReplacePath::NoOp,
            }
        );
        assert!(!temp_path.exists(), "NoOp must drop runs immediately");
        assert!(!w_runs.has_staged_bulk_runs());
        let r = w_runs.commit().unwrap();
        assert!(!r.committed);
        assert_eq!(store_runs.head_commit().seq, seq_before);
    }

    // 4. Small delta on a large graph -> exact WAL delta path (not bulk rebuild).
    {
        let mut w_runs = store_runs.write();
        let g_runs = w_runs.base().lookup_iri(TARGET_GRAPH).unwrap();
        // Drop subjects 0..3 (6 quads removed) and add subjects 180..184 (8 quads added) => diff 14 < 40.
        let q_small: Vec<_> = make_dataset_quads(&mut w_runs, g_runs, 3..184, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let runs = build_runs(&q_small, 23, 3, &spill_parent);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        let out = w_runs.replace_graph_runs(g_runs, runs).unwrap();
        assert_eq!(
            out,
            GraphReplaceOutcome {
                old_count: 360,
                new_count: 362,
                added: 8,
                removed: 6,
                path: GraphReplacePath::WalDelta,
            }
        );
        assert!(!temp_path.exists(), "WAL delta must drop runs immediately");
        assert!(!w_runs.has_staged_bulk_runs());
        let r_runs = w_runs.commit().unwrap();
        assert!(r_runs.committed);
        assert!(
            !r_runs.commit.bulk,
            "small delta must commit via WAL, not generation rebuild"
        );
        assert_eq!(r_runs.commit.inserted, 8);
        assert_eq!(r_runs.commit.deleted, 6);

        let mut w_vec = store_vec.write();
        let g_vec = w_vec.base().lookup_iri(TARGET_GRAPH).unwrap();
        let q_vec: Vec<_> = make_dataset_quads(&mut w_vec, g_vec, 3..184, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        w_vec.replace_graph_bulk(g_vec, q_vec).unwrap();
        w_vec.commit().unwrap();

        assert_eq!(
            assert_all_perms_consistent(&store_runs.snapshot()),
            assert_all_perms_consistent(&store_vec.snapshot())
        );
    }

    // 5. Large multi-run replacement on top of base + WAL delta -> BulkRebuild.
    {
        let mut w_runs = store_runs.write();
        let g_runs = w_runs.base().lookup_iri(TARGET_GRAPH).unwrap();
        // Replace with 100..420 (big removal + big addition, with duplicates across runs).
        let q_big: Vec<_> = make_dataset_quads(&mut w_runs, g_runs, 100..420, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let runs = build_runs(&q_big, 15, 2, &spill_parent);
        assert!(runs.is_spilled());
        assert!(runs.run_count() <= 2);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        let out = w_runs.replace_graph_runs(g_runs, runs).unwrap();
        assert_eq!(out.old_count, 362);
        assert_eq!(out.new_count, 640);
        // Overlap is subjects 100..184 = 84 subjects * 2 quads = 168 quads.
        assert_eq!(out.removed, 362 - 168);
        assert_eq!(out.added, 640 - 168);
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        let r_runs = w_runs.commit().unwrap();
        assert!(r_runs.committed);
        assert!(r_runs.commit.bulk);
        assert!(!temp_path.exists());

        let mut w_vec = store_vec.write();
        let g_vec = w_vec.base().lookup_iri(TARGET_GRAPH).unwrap();
        let q_vec: Vec<_> = make_dataset_quads(&mut w_vec, g_vec, 100..420, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        w_vec.replace_graph_bulk(g_vec, q_vec).unwrap();
        w_vec.commit().unwrap();

        assert_eq!(
            assert_all_perms_consistent(&store_runs.snapshot()),
            assert_all_perms_consistent(&store_vec.snapshot())
        );
    }

    // 6. Reopen both persistent stores from disk and verify exact equivalence across all 7
    //    permutations (`Gspo`, `Spo`, `Sop`, `Pso`, `Pos`, `Osp`, `Ops`).
    drop(store_runs);
    drop(store_vec);
    let reopen_opts = StoreOptions {
        bulk_threshold,
        ..options()
    };
    let reopened_runs = Store::open(&path_runs, reopen_opts.clone()).unwrap();
    let reopened_vec = Store::open(&path_vec, reopen_opts).unwrap();
    let expected = assert_all_perms_consistent(&reopened_vec.snapshot());
    let actual = assert_all_perms_consistent(&reopened_runs.snapshot());
    assert_eq!(actual, expected);
    assert_eq!(
        reopened_runs.snapshot().len(),
        reopened_vec.snapshot().len()
    );

    // 7. Large replacement to empty graph clears target graph while preserving other graphs.
    {
        let mut w = reopened_runs.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let out = w.replace_graph_runs(g, SortedQuadRuns::empty()).unwrap();
        assert_eq!(out.old_count, 640);
        assert_eq!(out.new_count, 0);
        assert_eq!(out.added, 0);
        assert_eq!(out.removed, 640);
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        let r = w.commit().unwrap();
        assert!(r.committed);
        assert!(r.commit.bulk);
    }
    let snap_after_clear = reopened_runs.snapshot();
    assert_eq!(
        snap_after_clear.len(),
        20,
        "other + default graphs remain intact"
    );
    assert_all_perms_consistent(&snap_after_clear);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

crate::store::for_each_layout!(
    replace_graph_runs_matches_replace_graph_bulk_across_all_paths_and_reopen
);

fn replace_graph_runs_handles_blank_nodes_delta_terms_and_other_graph_edits(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();
    let store = seed_with(&dir.path().join("db"), 20, options);

    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
    let p_meta = w.intern(&iri("http://ex.org/meta")).unwrap();
    let quads = make_dataset_quads(&mut w, g, 0..60, true);
    let runs = build_runs(&quads, 11, 2, &spill_parent);
    let out = w.replace_graph_runs(g, runs).unwrap();
    assert_eq!(out.path, GraphReplacePath::BulkRebuild);

    // Per-quad edits on the run-staged graph are rejected before commit.
    let probe = [g, p_meta, Id::from_i64(1).unwrap(), g];
    assert!(w.contains(&probe).is_err());
    assert!(w.insert(probe).is_err());
    assert!(w.delete(probe).is_err());

    // Edits on OTHER graphs in the same transaction still work cleanly.
    let meta_s = w.intern(&iri("http://ex.org/run_meta")).unwrap();
    assert!(
        w.insert([meta_s, p_meta, Id::from_i64(999).unwrap(), other])
            .unwrap()
    );

    let r = w.commit().unwrap();
    assert!(r.committed);
    assert!(r.commit.bulk);
    drop(store);

    let reopened = Store::open(&dir.path().join("db"), options()).unwrap();
    let snap = reopened.snapshot();
    assert_all_perms_consistent(&snap);
    let g_id = snap.lookup_iri(TARGET_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[g_id.0]).unwrap(), out.new_count);
    let other_id = snap.lookup_iri(OTHER_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[other_id.0]).unwrap(), 11);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

crate::store::for_each_layout!(
    replace_graph_runs_handles_blank_nodes_delta_terms_and_other_graph_edits
);

#[test]
fn dropped_cancelled_and_rejected_transactions_preserve_old_snapshot_and_clean_temp_runs() {
    struct RejectGuard {
        calls: AtomicUsize,
    }
    impl CommitGuard for RejectGuard {
        fn check(&self, _c: &Candidate<'_>) -> Result<ValidationSummary> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(ValidationSummary::empty(
                GuardStatus::Rejected,
                GuardMode::Reject,
                Severity::Violation,
            ))
        }

        fn describe(&self) -> String {
            "reject-guard".into()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();
    let db_path = dir.path().join("db");
    let store = seed_base_store(&db_path, 25);

    // Seed initial TARGET_GRAPH so we can verify old snapshot is completely preserved.
    {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let quads = make_dataset_quads(&mut w, g, 0..30, false);
        let runs = build_runs(&quads, 10, 2, &spill_parent);
        w.replace_graph_runs(g, runs).unwrap();
        w.commit().unwrap();
    }
    let baseline = assert_all_perms_consistent(&store.snapshot());
    let baseline_seq = store.head_commit().seq;

    // 1. Dropped uncommitted WriteTxn cleans up spilled runs and preserves snapshot.
    {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let quads = make_dataset_quads(&mut w, g, 100..220, true);
        let runs = build_runs(&quads, 13, 2, &spill_parent);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        assert!(temp_path.is_dir());
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        assert!(temp_path.is_dir());
        drop(w);
        assert!(!temp_path.exists());
    }
    assert_eq!(store.head_commit().seq, baseline_seq);
    assert_eq!(assert_all_perms_consistent(&store.snapshot()), baseline);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);

    // 2. Cancelled transaction fails cleanly, leaves snapshot intact, removes temp dir.
    {
        let cancel = Arc::new(AtomicBool::new(true));
        let opts = WriteOptions {
            cancel: Some(cancel),
            ..Default::default()
        };
        let mut w = store.write_with(CommitKind::Reason, opts);
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let quads = make_dataset_quads(&mut w, g, 200..300, false);
        let runs = build_runs(&quads, 11, 2, &spill_parent);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        let err = w.replace_graph_runs(g, runs).unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        drop(w);
        assert!(!temp_path.exists());
    }
    assert_eq!(store.head_commit().seq, baseline_seq);
    assert_eq!(assert_all_perms_consistent(&store.snapshot()), baseline);

    // 3. Dry-run preview returns `Error::DryRun`, leaves snapshot intact, removes temp dir.
    {
        let opts = WriteOptions {
            dry_run: Some(DryRun::default()),
            ..Default::default()
        };
        let mut w = store.write_with(CommitKind::Reason, opts);
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let quads = make_dataset_quads(&mut w, g, 50..150, false);
        let runs = build_runs(&quads, 12, 2, &spill_parent);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        let err = w.commit().unwrap_err();
        match err {
            Error::DryRun(preview) => {
                assert!(preview.commit.is_some());
                assert!(preview.graphs.iter().any(|gc| {
                    matches!(&gc.graph, oxrdf::GraphName::NamedNode(n) if n.as_str() == TARGET_GRAPH)
                }));
            }
            other => panic!("expected DryRun, got {other:?}"),
        }
        assert!(!temp_path.exists());
    }
    assert_eq!(store.head_commit().seq, baseline_seq);
    assert_eq!(assert_all_perms_consistent(&store.snapshot()), baseline);

    // 4. Write guard rejection aborts bulk rebuild, leaves snapshot intact, removes temp dir.
    let guard = Arc::new(RejectGuard {
        calls: AtomicUsize::new(0),
    });
    store.set_guard(Some(guard.clone()));
    {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let quads = make_dataset_quads(&mut w, g, 50..150, false);
        let runs = build_runs(&quads, 12, 2, &spill_parent);
        let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        let err = w.commit().unwrap_err();
        assert!(matches!(err, Error::Rejected(_)));
        assert!(!temp_path.exists());
    }
    assert_eq!(guard.calls.load(Ordering::Relaxed), 1);
    assert_eq!(store.head_commit().seq, baseline_seq);
    assert_eq!(assert_all_perms_consistent(&store.snapshot()), baseline);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

#[test]
fn replace_graph_runs_validates_target_graph_and_term_tags() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 10,
        ..Default::default()
    });
    let mut w = store.write();
    let g1 = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let g2 = w.intern(&iri(OTHER_GRAPH)).unwrap();
    let s = w.intern(&iri("http://ex.org/s")).unwrap();
    let p = w.intern(&iri("http://ex.org/p")).unwrap();

    // Wrong graph rejected.
    let mut sp = SortedQuadSpooler::with_defaults();
    sp.push([s, p, Id::from_i64(1).unwrap(), g2]).unwrap();
    let runs = sp.finish().unwrap();
    assert!(w.replace_graph_runs(g1, runs).is_err());

    // Mixed graphs rejected.
    let mut sp = SortedQuadSpooler::with_defaults();
    sp.push([s, p, Id::from_i64(1).unwrap(), g1]).unwrap();
    sp.push([s, p, Id::from_i64(2).unwrap(), g2]).unwrap();
    let runs = sp.finish().unwrap();
    assert!(w.replace_graph_runs(g1, runs).is_err());

    // Invalid term tags (Undef, Local, local BNode) rejected.
    for bad_obj in [
        Id::UNDEF,
        Id::new(Tag::Local, 1),
        Id::bnode(Id::LOCAL_BNODE_BIT | 1),
    ] {
        let mut sp = SortedQuadSpooler::with_defaults();
        sp.push([s, p, bad_obj, g1]).unwrap();
        let runs = sp.finish().unwrap();
        assert!(w.replace_graph_runs(g1, runs).is_err());
    }
}

fn replace_graph_runs_respects_bounded_changelog_cap_under_and_over(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();

    // Cap = 100 quads: first replacement (60 quads) stays under cap; second (240 quads) exceeds cap.
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 20,
            change_log: true,
            change_log_bulk_max_quads: 100,
            ..options()
        },
    )
    .unwrap();
    // Seed non-empty dataset so changelog records bulk commits against `prior`.
    {
        let mut w = store.write();
        let s = w.intern(&iri("http://ex.org/seed")).unwrap();
        let p = w.intern(&iri("http://ex.org/p")).unwrap();
        w.insert([s, p, Id::from_i64(1).unwrap(), Id::DEFAULT_GRAPH])
            .unwrap();
        w.commit().unwrap();
    }

    // Under cap (60 quads <= 100).
    let seq_under = {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let quads: Vec<_> = make_dataset_quads(&mut w, g, 0..30, false)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        assert_eq!(quads.len(), 60);
        let runs = build_runs(&quads, 11, 2, &spill_parent);
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        w.commit().unwrap().commit.seq
    };
    store.flush_change_log().unwrap();
    let page_under = store
        .changes(seq_under - 1, &ChangesOptions::default())
        .unwrap();
    let rec_under = page_under
        .commits
        .iter()
        .find(|c| c.commit.seq == seq_under)
        .expect("under-cap record");
    assert!(
        rec_under.complete(),
        "under-cap bulk run replacement should retain detailed changelog quads"
    );
    assert_eq!(rec_under.added, 60);
    assert_eq!(rec_under.removed, 0);

    // Over cap (240 quads > 100).
    let seq_over = {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let quads: Vec<_> = make_dataset_quads(&mut w, g, 0..120, false)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        assert_eq!(quads.len(), 240);
        let runs = build_runs(&quads, 13, 2, &spill_parent);
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        w.commit().unwrap().commit.seq
    };
    store.flush_change_log().unwrap();
    let page_over = store
        .changes(seq_over - 1, &ChangesOptions::default())
        .unwrap();
    let rec_over = page_over
        .commits
        .iter()
        .find(|c| c.commit.seq == seq_over)
        .expect("over-cap record");
    assert!(
        !rec_over.complete(),
        "over-cap bulk run replacement must emit summary changelog without materializing quads"
    );
    assert_all_perms_consistent(&store.snapshot());
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

crate::store::for_each_layout!(replace_graph_runs_respects_bounded_changelog_cap_under_and_over);

#[test]
fn replace_graph_runs_handles_prior_txn_edits_and_repeated_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();
    let store = seed_base_store(&dir.path().join("db"), 25);

    // Seed 10 quads in TARGET_GRAPH.
    {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let p = w.intern(&iri("http://ex.org/p")).unwrap();
        for i in 0..10i64 {
            let s = w.intern(&iri(&format!("http://ex.org/s/{i}"))).unwrap();
            w.insert([s, p, Id::from_i64(i).unwrap(), g]).unwrap();
        }
        w.commit().unwrap();
    }

    // Prior uncommitted edits on TARGET_GRAPH + small WAL delta replacement.
    {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let p = w.base().lookup_iri("http://ex.org/p").unwrap();
        let s0 = w.base().lookup_iri("http://ex.org/s/0").unwrap();
        let s10 = w.intern(&iri("http://ex.org/s/10")).unwrap();
        // Mutate graph in txn before calling replace_graph_runs: view now has 1..=10.
        assert!(w.delete([s0, p, Id::from_i64(0).unwrap(), g]).unwrap());
        assert!(w.insert([s10, p, Id::from_i64(10).unwrap(), g]).unwrap());

        // Replace with 2..=11 (diff against view is remove 1, add 11 => 2 < 25 => WalDelta).
        let mut target = Vec::new();
        for i in 2..=11i64 {
            let s = w.intern(&iri(&format!("http://ex.org/s/{i}"))).unwrap();
            target.push([s, p, Id::from_i64(i).unwrap(), g]);
        }
        let runs = build_runs(&target, 4, 2, &spill_parent);
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(
            out,
            GraphReplaceOutcome {
                old_count: 10,
                new_count: 10,
                added: 1,
                removed: 1,
                path: GraphReplacePath::WalDelta,
            }
        );
        let r = w.commit().unwrap();
        assert!(r.committed);
        assert!(!r.commit.bulk);
    }

    // Repeated replace_graph_runs on the same graph in one transaction: first run's temp
    // dir is deleted immediately when superseded, and final commit matches the second run.
    {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let q1: Vec<_> = make_dataset_quads(&mut w, g, 0..40, false)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let r1 = build_runs(&q1, 9, 2, &spill_parent);
        let temp1 = r1.temp_dir_path().unwrap().to_path_buf();
        let out1 = w.replace_graph_runs(g, r1).unwrap();
        assert_eq!(out1.path, GraphReplacePath::BulkRebuild);
        assert!(temp1.is_dir());

        let q2: Vec<_> = make_dataset_quads(&mut w, g, 100..160, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let r2 = build_runs(&q2, 9, 2, &spill_parent);
        let temp2 = r2.temp_dir_path().unwrap().to_path_buf();
        let out2 = w.replace_graph_runs(g, r2).unwrap();
        assert_eq!(out2.path, GraphReplacePath::BulkRebuild);
        assert!(
            !temp1.exists(),
            "superseded run temp dir must be cleaned up"
        );
        assert!(temp2.is_dir());

        let r = w.commit().unwrap();
        assert!(r.committed);
        assert!(r.commit.bulk);
        assert!(!temp2.exists());
    }

    let snap = store.snapshot();
    assert_all_perms_consistent(&snap);
    let g = snap.lookup_iri(TARGET_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 120);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

/// Truncate the single spilled run file inside `runs` cleanly at the end of its first block.
fn truncate_first_run_at_block1_boundary(runs: &SortedQuadRuns) -> (u32, u64) {
    let dir = runs.temp_dir_path().expect("spilled runs temp dir");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "expected single multi-block run file");
    let path = &files[0];
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.len() >= 36, "run file too short for block header");
    let u32_at = |i: usize| u32::from_le_bytes(bytes[16 + i..20 + i].try_into().unwrap());
    let rows = u32_at(0);
    let block1_len =
        36u64 + u32_at(4) as u64 + u32_at(8) as u64 + u32_at(12) as u64 + u32_at(16) as u64;
    assert!(
        block1_len < bytes.len() as u64,
        "run file must span at least 2 blocks (block1={block1_len}, total={})",
        bytes.len()
    );
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_len(block1_len).unwrap();
    (rows, block1_len)
}

#[test]
fn replace_graph_runs_wal_replay_error_rolls_back_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();
    // High threshold so 32,784 quads takes the WalDelta path.
    let store = seed_base_store(&dir.path().join("db"), 100_000);

    // 1. Mid-replay run truncation during WalDelta (old_count == 0, exact_len known so pass 1
    //    succeeds without reading disk, and pass 2 inserts block 1 before failing on block 2).
    {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let other = w.base().lookup_iri(OTHER_GRAPH).unwrap();
        let p = w.intern(&iri("http://ex.org/p")).unwrap();
        let sentinel_s = w.intern(&iri("http://ex.org/sentinel")).unwrap();
        // Prior valid edit in the same transaction on OTHER_GRAPH.
        assert!(
            w.insert([sentinel_s, p, Id::from_i64(777).unwrap(), other])
                .unwrap()
        );
        let mark_before = w.mutation_mark();

        let total = 32_768 + 16;
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: total,
            max_merge_fan_in: 4,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: None,
            temp_dir: Some(spill_parent.clone()),
            ..Default::default()
        });
        for i in 0..total as i64 {
            spooler
                .push([Id::from_i64(i).unwrap(), p, Id::from_i64(i * 2).unwrap(), g])
                .unwrap();
        }
        let runs = spooler.finish().unwrap();
        assert!(runs.is_spilled());
        assert_eq!(runs.run_count(), 1);
        assert_eq!(runs.exact_len(), Some(total as u64));
        let (block1_rows, _) = truncate_first_run_at_block1_boundary(&runs);
        assert_eq!(block1_rows, 32_768);

        let err = w.replace_graph_runs(g, runs).unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof mid-replay, got {err:?}"
        );
        // Transaction must have rolled back every partial WAL insert cleanly.
        assert_eq!(w.mutation_mark(), mark_before);
        assert_eq!(w.view().count(Perm::Gspo, &[g.0]).unwrap(), 0);

        // Committing the transaction must commit ONLY the prior OTHER_GRAPH edit, never a
        // partial TARGET_GRAPH replacement.
        let r = w.commit().unwrap();
        assert!(r.committed);
        assert_eq!(r.commit.inserted, 1);
        assert_eq!(r.commit.deleted, 0);
    }
    let snap = store.snapshot();
    let g = snap.lookup_iri(TARGET_GRAPH).unwrap();
    let other = snap.lookup_iri(OTHER_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 0);
    assert_eq!(snap.count(Perm::Gspo, &[other.0]).unwrap(), 11);
    assert_all_perms_consistent(&snap);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);

    // 2. Mid-replay failure with `old_count > 0` (private memory budget exceeded after deletes
    //    and partial inserts in `apply_graph_runs_wal`) rolls back both deletes and inserts.
    {
        let limit = Arc::new(std::sync::atomic::AtomicU64::new(64 << 20));
        let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let parent = sparkles_budget::MemoryDomain::new().parent(
            {
                let limit = limit.clone();
                let live = live.clone();
                move |bytes| {
                    let lim = limit.load(Ordering::SeqCst);
                    let cur = live.load(Ordering::SeqCst);
                    let next = cur.saturating_add(bytes);
                    if next > lim {
                        return Err(sparkles_budget::ParentRefused::Limit {
                            limit: lim,
                            requested: next,
                            scope: sparkles_budget::Scope::Local,
                        });
                    }
                    live.store(next, Ordering::SeqCst);
                    Ok(())
                }
            },
            {
                let live = live.clone();
                move |bytes| {
                    live.fetch_sub(bytes, Ordering::SeqCst);
                }
            },
        );
        let mem_store = Store::private_memory(StoreOptions::default(), Some(parent)).unwrap();
        let g = {
            let mut w = mem_store.write();
            let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
            let p = w.intern(&iri("http://ex.org/p")).unwrap();
            for i in 0..20i64 {
                let s = w.intern(&iri(&format!("http://ex.org/s/{i}"))).unwrap();
                w.insert([s, p, Id::from_i64(i).unwrap(), g]).unwrap();
            }
            w.commit().unwrap();
            g
        };
        let baseline = assert_all_perms_consistent(&mem_store.snapshot());
        let mut w = mem_store.write();
        let p = w.base().lookup_iri("http://ex.org/p").unwrap();
        let mut spooler = SortedQuadSpooler::with_defaults();
        for i in 100..400i64 {
            let s = w.intern(&iri(&format!("http://ex.org/s/{i}"))).unwrap();
            spooler.push([s, p, Id::from_i64(i).unwrap(), g]).unwrap();
        }
        let runs = spooler.finish().unwrap();
        // Tighten budget just above current live usage so deletes and initial inserts succeed
        // before `apply_graph_runs_wal` hits `BudgetExceeded` partway through the replacement.
        limit.store(live.load(Ordering::SeqCst) + 4096, Ordering::SeqCst);
        let err = w.replace_graph_runs(g, runs).unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded mid-WAL-replay, got {err:?}"
        );
        assert_eq!(w.view().count(Perm::Gspo, &[g.0]).unwrap(), 20);
        let r = w.commit().unwrap();
        assert!(
            !r.committed,
            "rolled-back failed replacement must not commit"
        );
        assert_eq!(assert_all_perms_consistent(&mem_store.snapshot()), baseline);
    }
}

#[test]
fn replace_graph_runs_repeated_identical_staging_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();
    let store = seed_base_store(&dir.path().join("db"), 20);

    // Seed initial TARGET_GRAPH with 10 quads so committed base differs from staged runs.
    {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let p = w.intern(&iri("http://ex.org/p")).unwrap();
        for i in 0..10i64 {
            let s = w.intern(&iri(&format!("http://ex.org/init/{i}"))).unwrap();
            w.insert([s, p, Id::from_i64(i).unwrap(), g]).unwrap();
        }
        w.commit().unwrap();
    }

    let mut w = store.write();
    let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
    let q1: Vec<_> = make_dataset_quads(&mut w, g, 0..50, true)
        .into_iter()
        .filter(|q| q[2].tag() != Tag::BNode)
        .collect();
    let r1 = build_runs(&q1, 13, 2, &spill_parent);
    let temp1 = r1.temp_dir_path().unwrap().to_path_buf();
    let out1 = w.replace_graph_runs(g, r1).unwrap();
    assert_eq!(out1.old_count, 10);
    assert_eq!(out1.new_count, 100);
    assert_eq!(out1.added, 100);
    assert_eq!(out1.removed, 10);
    assert_eq!(out1.path, GraphReplacePath::BulkRebuild);
    assert!(temp1.is_dir());

    // Staging the identical replacement a second time in the same transaction must diff
    // against the staged replacement (not committed base) and report NoOp.
    let r2 = build_runs(&q1, 11, 3, &spill_parent);
    let temp2 = r2.temp_dir_path().unwrap().to_path_buf();
    let out2 = w.replace_graph_runs(g, r2).unwrap();
    assert_eq!(
        out2,
        GraphReplaceOutcome {
            old_count: 100,
            new_count: 100,
            added: 0,
            removed: 0,
            path: GraphReplacePath::NoOp,
        }
    );
    assert!(
        !temp2.exists(),
        "duplicate NoOp runs must be dropped immediately"
    );
    assert!(temp1.is_dir(), "original staged runs must stay intact");

    // Staging a third replacement differing by 2 subjects (4 quads) from `r1` must report the
    // exact diff against `r1` (not against the 10-quad committed base).
    let q3: Vec<_> = make_dataset_quads(&mut w, g, 2..52, false)
        .into_iter()
        .filter(|q| q[2].tag() != Tag::BNode)
        .collect();
    let r3 = build_runs(&q3, 13, 2, &spill_parent);
    let temp3 = r3.temp_dir_path().unwrap().to_path_buf();
    let out3 = w.replace_graph_runs(g, r3).unwrap();
    assert_eq!(
        out3,
        GraphReplaceOutcome {
            old_count: 100,
            new_count: 100,
            added: 4,
            removed: 4,
            path: GraphReplacePath::BulkRebuild,
        }
    );
    assert!(!temp1.exists(), "superseded runs must be cleaned up");
    assert!(temp3.is_dir());

    let r = w.commit().unwrap();
    assert!(r.committed);
    assert!(r.commit.bulk);
    assert!(!temp3.exists());
    let snap = store.snapshot();
    assert_all_perms_consistent(&snap);
    let g = snap.lookup_iri(TARGET_GRAPH).unwrap();
    assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 100);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

#[test]
fn replace_graph_runs_truncated_multi_block_run_fails_and_preserves_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();
    let store = seed_base_store(&dir.path().join("db"), 100);

    // Seed an existing TARGET_GRAPH snapshot.
    {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let p = w.intern(&iri("http://ex.org/p")).unwrap();
        for i in 0..25i64 {
            let s = w.intern(&iri(&format!("http://ex.org/s/{i}"))).unwrap();
            w.insert([s, p, Id::from_i64(i).unwrap(), g]).unwrap();
        }
        w.commit().unwrap();
    }
    let baseline = assert_all_perms_consistent(&store.snapshot());
    let baseline_seq = store.head_commit().seq;

    // 1. Multi-block run truncated at block-1 boundary before `replace_graph_runs` fails cleanly
    //    during diff scan and leaves the snapshot intact.
    {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let p = w.base().lookup_iri("http://ex.org/p").unwrap();
        let total = 32_768 + 25;
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: total,
            max_merge_fan_in: 4,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: None,
            temp_dir: Some(spill_parent.clone()),
            ..Default::default()
        });
        for i in 0..total as i64 {
            spooler
                .push([Id::from_i64(i).unwrap(), p, Id::from_i64(i + 1).unwrap(), g])
                .unwrap();
        }
        let runs = spooler.finish().unwrap();
        truncate_first_run_at_block1_boundary(&runs);
        let err = w.replace_graph_runs(g, runs).unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof on truncated run, got {err:?}"
        );
    }
    assert_eq!(store.head_commit().seq, baseline_seq);
    assert_eq!(assert_all_perms_consistent(&store.snapshot()), baseline);

    // 2. Multi-block run truncated at block-1 boundary AFTER staging for BulkRebuild (before
    //    commit) fails cleanly during generation build and preserves the old snapshot.
    {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let p = w.base().lookup_iri("http://ex.org/p").unwrap();
        let total = 32_768 + 25;
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: total,
            max_merge_fan_in: 4,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: None,
            temp_dir: Some(spill_parent.clone()),
            ..Default::default()
        });
        for i in 0..total as i64 {
            spooler
                .push([Id::from_i64(i).unwrap(), p, Id::from_i64(i + 1).unwrap(), g])
                .unwrap();
        }
        let runs = spooler.finish().unwrap();
        let run_dir = runs.temp_dir_path().unwrap().to_path_buf();
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);

        // Truncate the staged run file on disk cleanly at block-1 boundary before commit.
        let run_file = std::fs::read_dir(&run_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let bytes = std::fs::read(&run_file).unwrap();
        let u32_at = |i: usize| u32::from_le_bytes(bytes[16 + i..20 + i].try_into().unwrap());
        let block1_len =
            36u64 + u32_at(4) as u64 + u32_at(8) as u64 + u32_at(12) as u64 + u32_at(16) as u64;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&run_file)
            .unwrap()
            .set_len(block1_len)
            .unwrap();

        let err = w.commit().unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof during bulk commit rebuild, got {err:?}"
        );
    }
    assert_eq!(store.head_commit().seq, baseline_seq);
    assert_eq!(assert_all_perms_consistent(&store.snapshot()), baseline);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

fn bulk_history_sorted_candidates_obey_byte_admission(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 1,
            change_log_bulk_max_quads: 12,
            ..options()
        },
    )
    .unwrap();
    let mut w = store.write();
    let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
    for q in make_dataset_quads(&mut w, other, 0..16, false) {
        w.insert(q).unwrap();
    }
    w.commit().unwrap();
    let before = store.snapshot().len();
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let rows = make_dataset_quads(&mut w, g, 20..24, false);
    let runs = build_runs(&rows, 2, 2, dir.path());
    assert!(runs.is_spilled());
    assert_eq!(
        w.replace_graph_runs(g, runs).unwrap().path,
        GraphReplacePath::BulkRebuild
    );
    let head = changelog::with_change_bytes(4096, || w.commit().unwrap().commit);
    assert!(head.bulk);
    assert_eq!(store.snapshot().len(), before + rows.len() as u64);
    store.flush_change_log().unwrap();
    let result = store.history_changes(&HistoryQuery::default()).unwrap();
    assert!(result.changes.iter().all(|c| c.commit.seq != head.seq));
    assert!(
        result
            .unrecorded
            .iter()
            .any(|u| u.from <= head.seq && head.seq <= u.to && u.reason == UnrecordedReason::Bulk)
    );
}

crate::store::for_each_layout!(bulk_history_sorted_candidates_obey_byte_admission);

fn replace_graph_runs_streams_changelog_candidates_without_full_state_diff(
    options: fn() -> StoreOptions,
) {
    let dir = tempfile::tempdir().unwrap();
    let spill_parent = dir.path().join("spills");
    std::fs::create_dir_all(&spill_parent).unwrap();

    // `change_log_bulk_max_quads = 100`, while `OTHER_GRAPH` holds 160 quads so
    // `before.len() + after.len() > 100` forces `changelog::candidate_changes` to replay
    // `BulkCandidates.bulk_runs` directly without falling back to `state_change_keys`.
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            bulk_threshold: 20,
            change_log: true,
            change_log_bulk_max_quads: 100,
            ..options()
        },
    )
    .unwrap();
    {
        let mut w = store.write();
        let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
        let p = w.intern(&iri("http://ex.org/other_p")).unwrap();
        for i in 0..160i64 {
            let s = w
                .intern(&iri(&format!("http://ex.org/other_s/{i}")))
                .unwrap();
            w.insert([s, p, Id::from_i64(i).unwrap(), other]).unwrap();
        }
        w.commit().unwrap();
    }

    // First spilled replacement: 50 quads <= 100 cap (370 total quads > 100 cap).
    let seq1 = {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let quads: Vec<_> = make_dataset_quads(&mut w, g, 0..25, false)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        assert_eq!(quads.len(), 50);
        let runs = build_runs(&quads, 11, 2, &spill_parent);
        assert!(runs.is_spilled());
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        w.commit().unwrap().commit.seq
    };
    store.flush_change_log().unwrap();
    let page1 = store.changes(seq1 - 1, &ChangesOptions::default()).unwrap();
    let rec1 = page1
        .commits
        .iter()
        .find(|c| c.commit.seq == seq1)
        .expect("commit 1 changelog record");
    assert!(
        rec1.complete(),
        "candidate replay should produce complete changelog"
    );
    assert_eq!(rec1.added, 50);
    assert_eq!(rec1.removed, 0);
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);

    // Second spilled replacement: 50 dropped + 40 new = 90 <= 100 cap, with 20 overlapping
    // (15..25 => 20 overlapping, 0..15 => 30 removed, 25..35 => 20 added).
    let seq2 = {
        let mut w = store.write();
        let g = w.base().lookup_iri(TARGET_GRAPH).unwrap();
        let quads: Vec<_> = make_dataset_quads(&mut w, g, 15..35, true)
            .into_iter()
            .filter(|q| q[2].tag() != Tag::BNode)
            .collect();
        let runs = build_runs(&quads, 9, 2, &spill_parent);
        assert!(runs.is_spilled());
        let out = w.replace_graph_runs(g, runs).unwrap();
        assert_eq!(out.path, GraphReplacePath::BulkRebuild);
        assert_eq!(out.removed, 30);
        assert_eq!(out.added, 20);
        w.commit().unwrap().commit.seq
    };
    store.flush_change_log().unwrap();
    let page2 = store.changes(seq2 - 1, &ChangesOptions::default()).unwrap();
    let rec2 = page2
        .commits
        .iter()
        .find(|c| c.commit.seq == seq2)
        .expect("commit 2 changelog record");
    assert!(
        rec2.complete(),
        "candidate replay should handle dropped + bulk_runs"
    );
    assert_eq!(rec2.added, 20);
    assert_eq!(rec2.removed, 30);
    assert_all_perms_consistent(&store.snapshot());
    assert_eq!(std::fs::read_dir(&spill_parent).unwrap().count(), 0);
}

crate::store::for_each_layout!(
    replace_graph_runs_streams_changelog_candidates_without_full_state_diff
);

#[test]
fn vector_replacement_shares_run_diffs_and_restores_editable_staging() {
    let dir = tempfile::tempdir().unwrap();
    let store = seed_base_store(&dir.path().join("db"), 3);
    let before = assert_all_perms_consistent(&store.snapshot());
    for rollback in [true, false] {
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let rows = make_dataset_quads(&mut w, g, 1..6, false);
        w.replace_graph_runs(g, build_runs(&rows, 2, 2, dir.path()))
            .unwrap();
        w.replace_graph_bulk(g, rows.clone()).unwrap();
        assert!(w.delete(rows[0]).unwrap());
        assert!(w.insert(rows[0]).unwrap());
        w.replace_graph_bulk(g, vec![]).unwrap();
        assert!(!w.contains(&rows[0]).unwrap());
        w.replace_graph_bulk(g, rows.clone()).unwrap();
        let outcome = w
            .replace_graph_runs(g, build_runs(&rows[1..], 2, 2, dir.path()))
            .unwrap();
        assert_eq!((outcome.added, outcome.removed), (0, 1));
        if rollback {
            drop(w);
            assert_eq!(assert_all_perms_consistent(&store.snapshot()), before);
        } else {
            w.commit().unwrap();
            let after = assert_all_perms_consistent(&store.snapshot());
            assert!(before.is_subset(&after));
            assert_eq!(after.len(), before.len() + rows.len() - 1);
        }
    }
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let rows = make_dataset_quads(&mut w, g, 1..6, false);
    w.replace_graph_bulk(g, rows[1..].to_vec()).unwrap();
    assert!(!w.is_dirty());
}

#[test]
fn clear_counts_the_union_of_a_dropped_graph_and_overlapping_appends() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 2,
        ..Default::default()
    });
    let mut w = store.write();
    let graph = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
    let rows = make_dataset_quads(&mut w, graph, 1..10, false);
    let mut keep = rows[0];
    keep[3] = other;
    w.replace_graph_runs(graph, build_runs(&rows, 2, 2, dir.path()))
        .unwrap();
    w.insert_bulk(vec![rows[0], rows[1], keep]).unwrap();
    assert_eq!(
        w.clear_graphs_bulk(&[graph, graph]).unwrap(),
        Some(rows.len() as u64)
    );
    w.commit().unwrap();
    assert_eq!(assert_all_perms_consistent(&store.snapshot()).len(), 1);
    assert!(store.snapshot().lookup_iri(OTHER_GRAPH).is_some());
}

#[test]
fn identical_vector_over_appends_allows_a_subsequent_delete() {
    for threshold in [1, 5] {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: threshold,
            ..Default::default()
        });
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let other = w.intern(&iri(OTHER_GRAPH)).unwrap();
        let rows = make_dataset_quads(&mut w, g, 1..3, false);
        let mut appends = rows.clone();
        appends.extend(rows.iter().map(|q| [q[0], q[1], q[2], other]));
        w.insert_bulk(appends).unwrap();
        assert_eq!(w.staged_bulk_quads().len(), 8);
        w.replace_graph_bulk(g, rows.clone()).unwrap();
        assert!(w.delete(rows[0]).unwrap());
        assert!(!w.contains(&rows[0]).unwrap());
        w.commit().unwrap();
        let snap = store.snapshot();
        let g = snap.lookup_iri(TARGET_GRAPH).unwrap();
        let other = snap.lookup_iri(OTHER_GRAPH).unwrap();
        assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 3);
        assert_eq!(snap.count(Perm::Gspo, &[other.0]).unwrap(), 4);
        assert_eq!(assert_all_perms_consistent(&snap).len(), 7);
    }
}

#[test]
fn replacement_checks_protected_rows_even_when_unchanged() {
    use crate::access::{GraphAccess, Graphs, Protection, Rule, TripleRules};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::in_memory(StoreOptions::default());
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    let rows = make_dataset_quads(&mut w, g, 1..3, false);
    w.insert(rows[0]).unwrap();
    w.commit().unwrap();
    let before = assert_all_perms_consistent(&store.snapshot());
    let head = store.head_commit();
    let rules = TripleRules {
        rules: vec![Rule {
            protection: Arc::new(Protection {
                name: "protected".into(),
                predicates: Some(vec!["http://ex.org/p_int".into()]),
                classes: None,
                subclasses: false,
                graphs: None,
                pattern: None,
                prefixes: Default::default(),
                hide_inferences: false,
            }),
            read: Graphs::All,
            write: Graphs::none(),
        }],
        caller: Default::default(),
        limits: Default::default(),
    };
    let graphs = Arc::new(GraphAccess::with_triples(Graphs::All, Graphs::All, rules));
    for spilled in [false, true] {
        for count in [1, 2] {
            let mut w = store.write_with(
                CommitKind::Update,
                WriteOptions {
                    graphs: Some(graphs.clone()),
                    ..Default::default()
                },
            );
            if spilled {
                let outcome = w
                    .replace_graph_runs(g, build_runs(&rows[..count], 1, 2, dir.path()))
                    .unwrap();
                assert_eq!(outcome.added, count as u64 - 1);
                assert_eq!(outcome.path == GraphReplacePath::NoOp, count == 1);
            } else {
                w.replace_graph_bulk(g, rows[..count].to_vec()).unwrap();
            }
            assert!(matches!(w.commit(), Err(Error::NotPermitted(_))));
            assert_eq!(store.head_commit(), head);
            assert_eq!(assert_all_perms_consistent(&store.snapshot()), before);
        }
    }
}

#[test]
fn graph_edit_buffer_and_streaming_replay_have_the_same_wal_semantics() {
    for removed in [31, 32, 33] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let store = seed_base_store(&root, 1000);
        let mut w = store.write();
        let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
        let p = w.intern(&iri("urn:p")).unwrap();
        let s = w.intern(&iri("urn:s")).unwrap();
        let row = |i| [s, p, Id::from_i64(i).unwrap(), g];
        for i in 0..100 {
            w.insert(row(i)).unwrap();
        }
        w.commit().unwrap();
        let before = store.snapshot();
        let mut w = store.write();
        let rows: Vec<_> = (removed..100).map(row).collect();
        let outcome = w
            .replace_graph_runs(g, build_runs(&rows, 9, 3, dir.path()))
            .unwrap();
        assert_eq!(outcome.path, GraphReplacePath::WalDelta);
        assert_eq!(outcome.removed, removed as u64);
        let receipt = w.commit().unwrap();
        assert_eq!(receipt.commit.deleted, removed as u64);
        assert_eq!(before.count(Perm::Gspo, &[g.0]).unwrap(), 100);
        drop((before, store));
        let reopened = Store::open(&root, StoreOptions::default()).unwrap();
        let snap = reopened.snapshot();
        for i in 0..100 {
            assert_eq!(snap.contains(&row(i)).unwrap(), i >= removed);
        }
    }
}

/// The check of a persistent store asks the file system for its free space, so a rebuild
/// may run it once in a batch of rows but not at every key it decodes.
#[test]
fn a_rebuild_does_not_run_its_check_for_every_key() {
    let dir = tempfile::tempdir().unwrap();
    let store = seed_base_store(&dir.path().join("db"), 1_000_000);
    let mut w = store.write();
    let g = w.intern(&iri(TARGET_GRAPH)).unwrap();
    for q in make_dataset_quads(&mut w, g, 0..2_000, false) {
        w.insert(q).unwrap();
    }
    w.commit().unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    // The compaction gave the graph a new id.
    let g = snap.lookup_iri(TARGET_GRAPH).unwrap();
    let mut rows = Vec::new();
    snap.scan(Perm::Gspo, &[g.0], |chunk| {
        match chunk {
            Chunk::Block(b, s, e) => {
                rows.extend((s..e).map(|i| Perm::Gspo.to_quad(&b.key(i))));
            }
            Chunk::Row(k) => rows.push(Perm::Gspo.to_quad(&k)),
        }
        Ok(true)
    })
    .unwrap();
    assert!(rows.len() > 4_000);
    assert!(rows.iter().all(|q| q[0].tag() == Tag::Vocab));
    let runs = build_runs(&rows, 500, 3, dir.path());

    let builder = Builder::new(&dir.path().join("build"), BuildOptions::default()).unwrap();
    let checks = std::cell::Cell::new(0usize);
    let check = || {
        checks.set(checks.get() + 1);
        Ok(())
    };
    let written = write_snapshot_with_runs(
        &builder,
        &snap,
        None,
        |_| Ok(true),
        &[],
        &[runs],
        Some(&check),
    )
    .unwrap();
    assert_eq!(written, rows.len() as u64);
    // Each target row is read twice, from the snapshot and from the runs, and decodes its
    // subject both times. A decoded key passes several checkpoints.
    assert!(checks.get() > 0);
    assert!(
        checks.get() < 2 * rows.len(),
        "{} checks for {} rows",
        checks.get(),
        rows.len()
    );
}
