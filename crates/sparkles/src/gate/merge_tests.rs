//! The merge gate on an opened dataset (spec C31, roadmap item 1136): the acceptance
//! gates of refusal with a per-check report and of stale run records.

use super::merge::{require, runs, stale_inputs};
use crate::Dataset;
use crate::Error;
use crate::branch::{BranchOptions, MAIN, MergeOptions, MergeOutcome};
use crate::guard::GateOverride;

const SUITE: &str = "urn:example:release";
const CHECK: &str = "urn:example:release#no-bad";

fn suite_update(query: &str) -> String {
    format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ GRAPH <{SUITE}> {{
           <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
           <{CHECK}> a chk:QueryCheck ; chk:query {query:?} .
         }} }}"
    )
}

/// A dataset whose protected main requires a suite that refuses `<urn:Bad>` instances.
fn gated() -> (tempfile::TempDir, Dataset) {
    gated_by("SELECT ?s WHERE { ?s a <urn:Bad> }")
}

/// A dataset whose protected main requires a suite with the one query check `query`.
fn gated_by(query: &str) -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:o> }")
        .unwrap();
    ds.update(&suite_update(query)).unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    let pinned = require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    assert!(pinned[0].revision.starts_with("sha256:"));
    ds.create_branch("dev", &BranchOptions::default()).unwrap();
    (dir, ds)
}

#[test]
fn a_failing_merge_is_refused_with_each_failed_check() {
    let (_dir, ds) = gated();
    let dev = ds.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:x> a <urn:Bad> }").unwrap();
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("not refused by the gate: {e}");
    };
    assert_eq!(e.code(), "gate-failed");
    assert_eq!(v.suites[0].suite_iri, SUITE);
    assert_eq!(v.suites[0].blocked, vec![CHECK.to_string()]);
    let results = v.suites[0].report_json["results"].as_array().unwrap();
    assert_eq!(results[0]["check"], CHECK);
    assert_eq!(results[0]["status"], "failed");
    assert!(runs(&ds.store().snapshot()).unwrap().is_empty());
}

#[test]
fn a_passing_merge_records_its_run_and_a_changed_suite_makes_it_stale() {
    let (_dir, ds) = gated();
    let dev = ds.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:x> a <urn:Good> }").unwrap();
    let r = match ds.merge("dev", MAIN, &Default::default()).unwrap() {
        MergeOutcome::Merged(r) => r,
        o => panic!("{o:?}"),
    };
    assert!(r.gate.as_ref().is_some_and(|g| g.passed));
    let snap = ds.store().snapshot();
    let records = runs(&snap).unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].passed);
    assert_eq!(records[0].suite, SUITE);
    assert_eq!(records[0].parent_commit, r.target.seq);
    assert!(stale_inputs(&records[0], &snap).is_empty());
    // the suite changes through a merge the old suite passes
    dev.update(&format!(
        "DELETE WHERE {{ GRAPH <{SUITE}> {{ ?s ?p ?o }} }}"
    ))
    .unwrap();
    dev.update(&suite_update("SELECT ?s WHERE { ?s a <urn:Worse> }"))
        .unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    let snap = ds.store().snapshot();
    let records = runs(&snap).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(stale_inputs(&records[0], &snap), vec![SUITE.to_string()]);
    // the next merge refuses until the new revision is pinned
    dev.update("INSERT DATA { <urn:y> <urn:p> <urn:o> }")
        .unwrap();
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("{e}")
    };
    assert_eq!(
        v.suites[0].error.as_deref(),
        Some("suite-revision-mismatch")
    );
    require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
}

#[test]
fn an_override_merges_a_failing_candidate_and_is_recorded() {
    let (_dir, ds) = gated();
    let dev = ds.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:x> a <urn:Bad> }").unwrap();
    let o = MergeOptions {
        expect_source: Some(dev.store().head_commit().seq),
        expect_target: Some(ds.store().head_commit().seq),
        gate_override: Some(GateOverride {
            principal: "user:admin".into(),
            reason: "known exception".into(),
            checks: vec![CHECK.into()],
        }),
        ..Default::default()
    };
    ds.merge("dev", MAIN, &o).unwrap();
    let records = runs(&ds.store().snapshot()).unwrap();
    assert!(!records[0].passed);
    let ov = records[0].overridden.as_ref().unwrap();
    assert_eq!(ov.principal, "user:admin");
    assert_eq!(ov.reason, "known exception");
    assert_eq!(ov.checks, vec![CHECK.to_string()]);
}

#[test]
fn a_missing_suite_blocks_and_cannot_be_required() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:o> }")
        .unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    assert!(require(ds.store(), MAIN, &[SUITE.to_string()]).is_err());
}

#[cfg(feature = "shacl")]
#[test]
fn a_changed_shapes_graph_makes_a_record_stale() {
    const SHAPES: &str = "urn:example:shapes";
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         PREFIX sh: <http://www.w3.org/ns/shacl#>
         INSERT DATA {{
           GRAPH <{SUITE}> {{
             <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
             <{CHECK}> a chk:ShaclCheck ; chk:shapesGraph <{SHAPES}> .
           }}
           GRAPH <{SHAPES}> {{
             <urn:shape> a sh:NodeShape ; sh:targetClass <urn:Person> ;
               sh:property <urn:shape-name> .
             <urn:shape-name> sh:path <urn:name> ; sh:minCount 1 .
           }}
           <urn:alice> a <urn:Person> ; <urn:name> \"Alice\" .
         }}"
    ))
    .unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    ds.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = ds.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:bob> a <urn:Person> ; <urn:name> \"Bob\" }")
        .unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    dev.update("INSERT DATA { <urn:carol> a <urn:Person> }")
        .unwrap();
    assert!(matches!(
        ds.merge("dev", MAIN, &Default::default()),
        Err(Error::GateFailed(_))
    ));
    dev.update(&format!(
        "PREFIX sh: <http://www.w3.org/ns/shacl#>
         DELETE DATA {{ <urn:carol> a <urn:Person> }} ;
         INSERT DATA {{ GRAPH <{SHAPES}> {{ <urn:shape-name> sh:maxCount 3 }} }}"
    ))
    .unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    let snap = ds.store().snapshot();
    let records = runs(&snap).unwrap();
    assert_eq!(records.len(), 2);
    assert!(records[0].inputs.contains_key(SHAPES));
    // both merges read the shapes as they were before the second one changed them
    assert_eq!(stale_inputs(&records[0], &snap), vec![SHAPES.to_string()]);
    assert_eq!(records[1].inputs[SHAPES], records[0].inputs[SHAPES]);
}

/// A check that runs for minutes: a three-way join of 500 values whose filter never
/// holds, with an intermediate result below the engine's row limit.
const SLOW: &str =
    "SELECT ?a WHERE { ?a <urn:n> ?x . ?b <urn:n> ?y . ?c <urn:n> ?z . FILTER(?x + ?y + ?z < 0) }";

/// A gated dataset whose suite runs [`SLOW`] on a candidate with its 500 values, with
/// the gate's default bounds replaced by `gate` and `check`.
fn slow_gate(
    gate: std::time::Duration,
    check: std::time::Duration,
) -> (tempfile::TempDir, Dataset) {
    let (dir, ds) = gated_by(SLOW);
    ds.store().set_merge_gate(Some(std::sync::Arc::new(
        super::merge::SuiteGate::new(ds.store().root()).with_timeouts(gate, check),
    )));
    let values: String = (0..500)
        .map(|i| format!("<urn:s{i}> <urn:n> {i} . "))
        .collect();
    ds.branch("dev")
        .unwrap()
        .update(&format!("INSERT DATA {{ {values} }}"))
        .unwrap();
    (dir, ds)
}

/// The target is as it was before the merge: the same head and no run record. A write
/// after the refused merge takes the target's writer lock again.
fn target_unchanged(ds: &Dataset, head: u64) {
    assert_eq!(ds.store().head_commit().seq, head);
    assert!(runs(&ds.store().snapshot()).unwrap().is_empty());
    require(ds.store(), MAIN, &[]).unwrap();
    ds.set_branch_protected(MAIN, false).unwrap();
    let t0 = std::time::Instant::now();
    ds.update("INSERT DATA { <urn:after> <urn:p> <urn:o> }")
        .unwrap();
    assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    assert!(ds.store().head_commit().seq > head);
}

/// A cancel that comes while a gate check runs ends the merge inside the check, long
/// before any of its bounds, and leaves no verdict, record or commit behind.
#[test]
fn a_cancel_ends_a_gated_merge_inside_its_check() {
    use std::time::Duration;
    let (_dir, ds) = slow_gate(Duration::from_secs(600), Duration::from_secs(600));
    let head = ds.store().head_commit().seq;
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let o = MergeOptions {
        cancel: Some(cancel),
        ..Default::default()
    };
    let t0 = std::time::Instant::now();
    let e = ds.merge("dev", MAIN, &o).unwrap_err();
    let took = t0.elapsed();
    canceller.join().unwrap();
    assert_eq!(e.code(), "cancelled", "{e}");
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");
    target_unchanged(&ds, head);
}

/// A merge without a deadline, as a merge task runs, still ends at the gate's own
/// bound, so the gate cannot hold the target's writer lock without end.
#[test]
fn a_gated_merge_without_a_deadline_ends_at_the_gate_bound() {
    use std::time::Duration;
    let (_dir, ds) = slow_gate(Duration::from_millis(500), Duration::from_secs(600));
    let head = ds.store().head_commit().seq;
    let t0 = std::time::Instant::now();
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    let took = t0.elapsed();
    assert_eq!(e.code(), "timeout", "{e}");
    assert!(took >= Duration::from_millis(500), "{took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");
    target_unchanged(&ds, head);
}

/// A check that ends at its bound leaves its suite unjudged, so an override that names
/// it does not let the merge through.
#[test]
fn an_override_never_covers_a_check_that_timed_out() {
    use std::time::Duration;
    let (_dir, ds) = slow_gate(Duration::from_secs(600), Duration::from_millis(300));
    let head = ds.store().head_commit().seq;
    let dev = ds.branch("dev").unwrap();
    let o = MergeOptions {
        expect_source: Some(dev.store().head_commit().seq),
        expect_target: Some(head),
        gate_override: Some(GateOverride {
            principal: "user:admin".into(),
            reason: "the check is slow".into(),
            checks: vec![CHECK.into()],
        }),
        ..Default::default()
    };
    let t0 = std::time::Instant::now();
    let e = ds.merge("dev", MAIN, &o).unwrap_err();
    assert!(t0.elapsed() < Duration::from_secs(30));
    let Error::GateFailed(v) = &e else {
        panic!("not refused by the gate: {e}");
    };
    assert_eq!(v.suites[0].blocked, vec![CHECK.to_string()]);
    assert_eq!(v.suites[0].error.as_deref(), Some("check-timeout"));
    assert!(v.overridden.is_none());
    target_unchanged(&ds, head);
}
