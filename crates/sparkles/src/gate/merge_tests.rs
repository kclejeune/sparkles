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
    let head = ds.store().snapshot().commit;
    let preview = ds
        .store()
        .preview_merge("dev", MAIN, &Default::default())
        .unwrap();
    assert_eq!(preview.gate.unwrap().suites[0].blocked, [CHECK]);
    assert_eq!(ds.store().snapshot().commit, head);
    assert!(ds.store().snapshot().runs_namespace().is_none());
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

#[cfg(feature = "ontology")]
#[test]
fn a_merge_that_changes_an_existing_entailment_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let terms = "PREFIX owl: <http://www.w3.org/2002/07/owl#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> ";
    ds.update(&format!(
        "{terms} INSERT DATA {{ GRAPH <urn:onto> {{ <urn:A> a owl:Class . <urn:B> a owl:Class }} }}"
    ))
    .unwrap();
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ GRAPH <{SUITE}> {{
           <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
           <{CHECK}> a chk:ConservativityCheck ; chk:graph <urn:onto> .
         }} }}"
    ))
    .unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    ds.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = ds.branch("dev").unwrap();
    // a new class below an old one is conservative
    dev.update(&format!(
        "{terms} INSERT DATA {{ GRAPH <urn:onto> {{ <urn:N> a owl:Class ; rdfs:subClassOf <urn:A> }} }}"
    ))
    .unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    // a subsumption between two old classes is not, although no class is added or removed
    dev.update(&format!(
        "{terms} INSERT DATA {{ GRAPH <urn:onto> {{ <urn:A> rdfs:subClassOf <urn:B> }} }}"
    ))
    .unwrap();
    let head = ds.store().snapshot().commit;
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("not refused by the gate: {e}");
    };
    let result = &v.suites[0].report_json["results"][0];
    assert_eq!(result["type"], "ConservativityCheck", "{result}");
    // N and A each gain B
    assert_eq!(result["findings"], 2, "{result}");
    assert_eq!(ds.store().snapshot().commit, head);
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
        expect_source_id: Some(dev.store().branch_id()),
        expect_target_id: Some(ds.store().branch_id()),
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
    // The shapes are pinned with the suite, so the changed shapes judge no merge until
    // the suite is required again: an ordinary merge cannot change the rules.
    dev.update("INSERT DATA { <urn:dave> a <urn:Person> ; <urn:name> \"Dave\" }")
        .unwrap();
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("{e}")
    };
    assert_eq!(v.suites[0].error.as_deref(), Some("suite-input-changed"));
    let pinned = require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    assert_eq!(
        pinned[0].inputs[SHAPES],
        super::merge::graph_digest(&ds.store().snapshot(), SHAPES, None).unwrap()
    );
    ds.merge("dev", MAIN, &Default::default()).unwrap();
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
        super::merge::SuiteGate::new(ds.store().root())
            .with_timeouts(gate, check)
            // the join holds more than the default budgets before its bounds end it
            .with_budgets(super::merge::GateBudgets {
                memory_bytes: u64::MAX,
                rows_produced: u64::MAX,
                ..Default::default()
            }),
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
        expect_source_id: Some(dev.store().branch_id()),
        expect_target_id: Some(ds.store().branch_id()),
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

/// The installed gate's checks run under finite bounds, which a merge's limits lower
/// and never raise (C31).
#[test]
fn the_gate_bounds_are_finite_and_the_merge_lowers_them() {
    use super::merge::{
        DEFAULT_GATE_MEMORY_BYTES, DEFAULT_GATE_REPORT_BYTES, DEFAULT_GATE_RESULTS,
        DEFAULT_GATE_ROWS_PRODUCED, SuiteGate,
    };
    let gate = SuiteGate::new(None);
    let own = gate.controls(&Default::default(), None);
    assert_eq!(
        own.budgets.max_memory_bytes,
        Some(DEFAULT_GATE_MEMORY_BYTES)
    );
    assert_eq!(
        own.budgets.max_rows_produced,
        Some(DEFAULT_GATE_ROWS_PRODUCED)
    );
    assert_eq!(own.max_results, Some(DEFAULT_GATE_RESULTS));
    assert_eq!(own.max_report_bytes, Some(DEFAULT_GATE_REPORT_BYTES));
    let opts = sparkles_core::guard::GateOptions {
        limits: sparkles_core::guard::GateLimits {
            max_memory_bytes: Some(1 << 20),
            max_rows: Some(10),
            max_rows_produced: Some(u64::MAX),
            max_results: Some(5),
            max_report_bytes: Some(1024),
            pool: None,
            settings: None,
        },
        ..Default::default()
    };
    let lowered = gate.controls(&opts, None);
    assert_eq!(lowered.budgets.max_memory_bytes, Some(1 << 20));
    assert_eq!(lowered.budgets.max_rows, Some(10));
    assert_eq!(
        lowered.budgets.max_rows_produced,
        Some(DEFAULT_GATE_ROWS_PRODUCED)
    );
    assert_eq!(lowered.max_results, Some(5));
    assert_eq!(lowered.max_report_bytes, Some(1024));
}

/// A merge's limits reach the checks of its gate: a check past them leaves its suite
/// unjudged, which no override covers, and nothing is published (C31).
#[test]
fn a_check_past_the_merge_limits_refuses_the_merge() {
    let (_dir, ds) = gated_by("SELECT ?s WHERE { ?s ?p ?o . ?t ?q ?u }");
    let dev = ds.branch("dev").unwrap();
    let values: String = (0..50)
        .map(|i| format!("<urn:s{i}> <urn:n> {i} . "))
        .collect();
    dev.update(&format!("INSERT DATA {{ {values} }}")).unwrap();
    let head = ds.store().head_commit().seq;
    let o = MergeOptions {
        gate_limits: sparkles_core::guard::GateLimits {
            max_rows_produced: Some(100),
            ..Default::default()
        },
        ..Default::default()
    };
    let e = ds.merge("dev", MAIN, &o).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("not refused by the gate: {e}");
    };
    assert_eq!(
        v.suites[0].error.as_deref(),
        Some("budget-exceeded"),
        "{v:?}"
    );
    assert_eq!(ds.store().head_commit().seq, head);
    assert!(runs(&ds.store().snapshot()).unwrap().is_empty());
    // without the limit the same merge is judged: the check finds rows and fails
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("{e}")
    };
    assert_eq!(v.suites[0].error, None);
}

/// History ignores unrelated lookalikes and keeps its trusted namespace on reopen.
#[test]
fn run_history_skips_lookalikes_in_other_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    ds.update(&suite_update("SELECT ?s WHERE { ?s a <urn:Bad> }"))
        .unwrap();
    // A different graph can hold any number of lookalikes.
    let junk = super::merge::MAX_GRAPH_TRIPLES + 10;
    let mut txn = ds.store().write();
    let mut labels = std::collections::HashMap::new();
    for i in 0..junk {
        let q = oxrdf::Quad::new(
            oxrdf::NamedNode::new_unchecked(format!("urn:x-sparkles:checks:run:other:{i}:0")),
            oxrdf::NamedNode::new_unchecked("urn:p"),
            oxrdf::Literal::new_simple_literal("x"),
            oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:other")),
        );
        let ids = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(ids).unwrap();
    }
    txn.commit().unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    ds.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = ds.branch("dev").unwrap();
    for i in 0..3 {
        dev.update(&format!("INSERT DATA {{ <urn:g{i}> <urn:p> <urn:o> }}"))
            .unwrap();
        ds.merge("dev", MAIN, &Default::default()).unwrap();
    }
    let snap = ds.store().snapshot();
    assert_eq!(runs(&snap).unwrap().len(), 3);
    let id = ds.store().branch_id().to_string();
    let first = super::merge::runs_page(&snap, &id, None, 2, None, None).unwrap();
    assert_eq!(first.runs.len(), 2);
    assert!(first.runs.iter().all(|r| r.target_branch == id));
    let rest = super::merge::runs_page(&snap, &id, first.next, 2, None, None).unwrap();
    assert_eq!(rest.runs.len(), 1);
    assert_eq!(rest.next, None);
    assert!(rest.runs[0].parent_commit > first.runs[1].parent_commit);
    let namespace = snap.runs_namespace().unwrap();
    drop(snap);
    drop(dev);
    drop(ds);
    let reopened = Dataset::open(dir.path().join("ds")).unwrap();
    let snap = reopened.store().snapshot();
    assert_eq!(snap.runs_namespace(), Some(namespace));
    assert_eq!(
        super::merge::runs_page(&snap, &id, first.next, 2, None, None)
            .unwrap()
            .runs
            .len(),
        1
    );
}

/// A run that pinned a stored query is stale once that version no longer resolves to
/// the pinned text (C31).
#[test]
fn a_run_is_stale_once_its_stored_query_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let text = "SELECT ?s WHERE { ?s a <urn:Bad> }";
    let def: crate::stored::Definition =
        serde_json::from_value(serde_json::json!({ "query": text })).unwrap();
    // through the dataset, whose open catalog its merge gate reads
    ds.queries().put("bad", def, Default::default()).unwrap();
    let digest = sparkles_core::managed::settings_digest(text.as_bytes());
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ GRAPH <{SUITE}> {{
           <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
           <{CHECK}> a chk:QueryCheck ; chk:storedQuery \"bad\" ;
             chk:storedQueryVersion 1 ; chk:storedQueryDigest \"{digest}\" .
         }} }}"
    ))
    .unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    ds.create_branch("dev", &BranchOptions::default()).unwrap();
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { <urn:x> a <urn:Good> }")
        .unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    let snap = ds.store().snapshot();
    let records = runs(&snap).unwrap();
    let current = crate::stored::Catalog::open(ds.store().root()).unwrap();
    let mut stale = super::merge::Staleness::new(&snap, Some(&current), None, None);
    assert!(stale.of(&records[0]).unwrap().is_empty());
    current
        .delete("bad", None, crate::stored::Viewer::TRUSTED)
        .unwrap();
    let gone = crate::stored::Catalog::open(ds.store().root()).unwrap();
    let mut stale = super::merge::Staleness::new(&snap, Some(&gone), None, None);
    assert_eq!(stale.of(&records[0]).unwrap(), vec![CHECK.to_string()]);
}

/// A budget stop of a blocking check leaves its suite unjudged, so even an override
/// that names every blocking check does not cover it, while an advisory check past a
/// budget is reported and does not change the verdict (C31).
#[test]
fn a_budget_stop_is_never_overridden_and_an_advisory_one_never_blocks() {
    let (_dir, ds) = gated_by("SELECT ?s WHERE { ?s ?p ?o . ?t ?q ?u }");
    let dev = ds.branch("dev").unwrap();
    let values: String = (0..50)
        .map(|i| format!("<urn:s{i}> <urn:n> {i} . "))
        .collect();
    dev.update(&format!("INSERT DATA {{ {values} }}")).unwrap();
    let limits = sparkles_core::guard::GateLimits {
        max_rows_produced: Some(100),
        ..Default::default()
    };
    let o = MergeOptions {
        expect_source: Some(dev.store().head_commit().seq),
        expect_target: Some(ds.store().head_commit().seq),
        expect_source_id: Some(dev.store().branch_id()),
        expect_target_id: Some(ds.store().branch_id()),
        gate_override: Some(GateOverride {
            principal: "user:admin".into(),
            reason: "every blocking check".into(),
            checks: vec![CHECK.into()],
        }),
        gate_limits: limits.clone(),
        ..Default::default()
    };
    let e = ds.merge("dev", MAIN, &o).unwrap_err();
    let Error::GateFailed(v) = &e else {
        panic!("not refused by the gate: {e}");
    };
    assert_eq!(v.suites[0].error.as_deref(), Some("budget-exceeded"));
    assert!(v.overridden.is_none());
    // the same check as an advisory one: reported, and the suite passes
    let advisory = "urn:example:advisory";
    let check = "urn:example:advisory#big";
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ GRAPH <{advisory}> {{
           <{advisory}> a chk:Suite ; chk:check <{check}> .
           <{check}> a chk:QueryCheck ;
             chk:severity <http://www.w3.org/ns/shacl#Warning> ;
             chk:query \"SELECT ?s WHERE {{ ?s ?p ?o . ?t ?q ?u }}\" .
         }} }}"
    ))
    .unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    require(ds.store(), MAIN, &[advisory.to_string()]).unwrap();
    ds.create_branch("dev", &BranchOptions::default()).unwrap();
    ds.branch("dev")
        .unwrap()
        .update(&format!("INSERT DATA {{ {values} }}"))
        .unwrap();
    let o = MergeOptions {
        gate_limits: limits,
        ..Default::default()
    };
    let r = match ds.merge("dev", MAIN, &o).unwrap() {
        MergeOutcome::Merged(r) => r,
        o => panic!("{o:?}"),
    };
    let g = r.gate.unwrap();
    assert!(g.passed, "{g:?}");
    assert_eq!(g.suites[0].error, None);
    assert_eq!(
        g.suites[0].report_json["results"][0]["code"],
        "budget-exceeded"
    );
}

/// A gate charges each check's result against its report budget as it is retained: under
/// some budget that holds the compact verdicts, the suite whose results pass it is
/// unjudged with `gate-report-too-large`, and every later suite is marked the same way
/// without being read (C31).
#[test]
fn a_gate_past_its_report_budget_reads_no_later_suite() {
    let (_dir, ds) = gated();
    let pinned = ds.store().required_suites(MAIN).unwrap();
    let mut required = pinned.clone();
    // a suite the branch does not hold: read, it would be `suite-missing`
    required.push(sparkles_core::store::RequiredSuite {
        iri: "urn:example:later".into(),
        revision: format!("sha256:{}", "b".repeat(64)),
        inputs: Default::default(),
    });
    ds.store().set_required_suites(MAIN, &required).unwrap();
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { <urn:x> a <urn:Bad> }")
        .unwrap();
    let large = Some("gate-report-too-large".to_string());
    let held = (0..1_000).any(|i| {
        with_report_budget(&ds, i * 16);
        match ds.merge("dev", MAIN, &Default::default()) {
            Err(Error::GateFailed(v)) => {
                v.suites.iter().map(|s| s.error.clone()).collect::<Vec<_>>()
                    == vec![large.clone(), large.clone()]
            }
            _ => false,
        }
    });
    assert!(held, "no budget left the later suite unread");
}

/// A budget that cannot hold even the compact verdicts of the required suites refuses
/// the merge once with `budget-exceeded`, before any suite is read, and writes nothing
/// (C31).
#[test]
fn a_gate_refuses_a_budget_that_cannot_hold_its_fallbacks() {
    let (_dir, ds) = gated();
    with_report_budget(&ds, 300);
    let head = ds.store().head_commit().seq;
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { <urn:x> a <urn:Good> }")
        .unwrap();
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    assert_eq!(e.code(), "budget-exceeded", "{e}");
    assert_eq!(ds.store().head_commit().seq, head);
}

/// A passing suite's reservation is used toward its verdict: the gate admits it with room
/// for its own record and a few bytes of timing, not the record and its reservation too
/// (C31).
#[test]
fn a_passing_suite_is_admitted_in_its_record() {
    use sparkles_core::guard::{GateOptions, MergeGate};
    let (_dir, ds) = gated();
    let required = ds.store().required_suites(MAIN).unwrap();
    let snap = std::sync::Arc::new(ds.store().snapshot());
    let gate = super::merge::SuiteGate::new(ds.store().root());
    let v = gate
        .check(&snap, &snap, &required, &GateOptions::default())
        .unwrap();
    assert!(v.passed, "{v:?}");
    // each check's timing can take a few more digits in another run
    let room = super::merge::record_bytes(&v.suites[0]) + 64;
    let tight =
        super::merge::SuiteGate::new(ds.store().root()).with_budgets(super::merge::GateBudgets {
            gate_report_bytes: room,
            ..Default::default()
        });
    let v = tight
        .check(&snap, &snap, &required, &GateOptions::default())
        .unwrap();
    assert!(v.passed, "not admitted in {room} bytes: {v:?}");
}

/// A gate's report budget is at most the one a page of run history assumes, so a record a
/// gate writes is never passed over by the default history (C31).
#[test]
fn a_gate_report_budget_is_at_most_the_history_bound() {
    let gate = super::merge::SuiteGate::new(None).with_budgets(super::merge::GateBudgets {
        gate_report_bytes: usize::MAX,
        ..Default::default()
    });
    assert_eq!(
        gate.budgets().gate_report_bytes,
        super::merge::MAX_GATE_REPORT_BYTES
    );
}

/// A gate whose own deadline passes while it admits the last suite's record refuses the
/// merge with `timeout` and writes nothing, also without a deadline of the merge (C31).
#[test]
fn a_gate_past_its_deadline_at_the_last_record_writes_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_dir, ds) = gated();
    let ran = std::sync::Arc::new(AtomicBool::new(false));
    let mut gate = super::merge::SuiteGate::new(ds.store().root()).with_timeouts(
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(60),
    );
    let seen = ran.clone();
    gate.before_admit = Some(std::sync::Arc::new(move || {
        seen.store(true, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(2_500));
    }));
    ds.store().set_merge_gate(Some(std::sync::Arc::new(gate)));
    let head = ds.store().head_commit().seq;
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { <urn:x> a <urn:Good> }")
        .unwrap();
    let e = ds.merge("dev", MAIN, &Default::default()).unwrap_err();
    assert!(ran.load(Ordering::SeqCst), "the hook ran");
    assert_eq!(e.code(), "timeout", "{e}");
    assert_eq!(ds.store().head_commit().seq, head, "nothing was merged");
}

// Synthetic malformed records live outside the protected graph.
fn fixture_index(txn: &mut sparkles_core::store::WriteTxn<'_>, id: &str, parent: u64) {
    let mut q = super::merge::index_quad(uuid::Uuid::nil(), id, parent).unwrap();
    q.graph_name = oxrdf::NamedNode::new_unchecked("urn:fixture").into();
    let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
    txn.insert(ids).unwrap();
}

/// A page of run history holds whole merges within its decode budgets and passes over
/// subjects a gate cannot have written: an index past the most required suites, a name
/// that is not the one a gate writes, and the records of a merge past its budget,
/// after which the cursor still moves on (C31).
#[test]
fn a_page_of_run_history_holds_whole_merges_within_its_bounds() {
    use super::merge::{RunsBudget, fixture_page};
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let id = ds.store().branch_id().to_string();
    let prefix = format!("urn:x-sparkles:checks:run:00000000-0000-0000-0000-000000000000:{id}:");
    let g = oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:fixture"));
    let chk = |l: &str| oxrdf::NamedNode::new_unchecked(format!("{}{l}", super::NS));
    let mut txn = ds.store().write();
    let mut labels = std::collections::HashMap::new();
    for parent in 1..=5 {
        fixture_index(&mut txn, &id, parent);
    }
    let mut add = |subject: String, parent: u64, report: usize| {
        let s = oxrdf::NamedNode::new_unchecked(subject);
        let lit = |v: String| oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(v));
        for (p, o) in [
            (
                oxrdf::NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
                oxrdf::Term::NamedNode(chk("Run")),
            ),
            (chk("targetBranch"), lit(id.clone())),
            (chk("parentCommit"), lit(parent.to_string())),
            (chk("report"), lit(format!("\"{}\"", "r".repeat(report)))),
        ] {
            let q = oxrdf::Quad::new(s.clone(), p, o, g.clone());
            let ids = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(ids).unwrap();
        }
    };
    for parent in 1..=5 {
        add(format!("{prefix}{parent}:0"), parent, 10);
    }
    // the second record of merge 2 brings it past the merge budget
    add(format!("{prefix}2:1"), 2, 10_000);
    add(format!("{prefix}3:1"), 3, 10);
    // not names a gate writes
    add(format!("{prefix}40:40"), 40, 10);
    add(format!("{prefix}05:0"), 5, 10);
    add(format!("{prefix}6:+0"), 6, 10);
    txn.commit().unwrap();
    let snap = ds.store().snapshot();
    let budget = RunsBudget {
        page_bytes: usize::MAX,
        merge_bytes: 5_000,
    };
    let parents = |p: &super::merge::RunsPage| -> Vec<u64> {
        p.runs.iter().map(|r| r.parent_commit).collect()
    };
    let page = |after, limit, budget| fixture_page(&snap, &id, after, limit, budget).unwrap();
    let first = page(None, 2, budget);
    assert_eq!(parents(&first), vec![1], "merge 2 is passed over whole");
    assert_eq!(first.next, Some(2));
    let second = page(first.next, 2, budget);
    assert_eq!(parents(&second), vec![3, 3], "a whole merge");
    assert_eq!(second.next, Some(3));
    let third = page(second.next, 2, budget);
    assert_eq!(parents(&third), vec![4, 5]);
    assert_eq!(third.next, None, "nothing past merge 5 is a gate's record");
    // a page past its byte budget ends after its first merge
    let small = RunsBudget {
        page_bytes: 1,
        merge_bytes: 5_000,
    };
    let one = page(None, 10, small);
    assert_eq!(parents(&one), vec![1]);
    assert_eq!(one.next, Some(1));
}

/// A run history with more merges than a page's selection holds is paged to its end, each
/// merge once and in order, as the selection passes over the larger ones (C31).
#[test]
fn a_long_run_history_is_paged_to_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let id = ds.store().branch_id().to_string();
    let g = oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:fixture"));
    let chk = |l: &str| oxrdf::NamedNode::new_unchecked(format!("{}{l}", super::NS));
    let mut txn = ds.store().write();
    let mut labels = std::collections::HashMap::new();
    // written newest first, so the scan meets the larger names first
    for parent in (1..=40u64).rev() {
        fixture_index(&mut txn, &id, parent);
        let s = oxrdf::NamedNode::new_unchecked(format!(
            "urn:x-sparkles:checks:run:00000000-0000-0000-0000-000000000000:{id}:{parent}:0"
        ));
        let lit = |v: String| oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(v));
        for (p, o) in [
            (
                oxrdf::NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
                oxrdf::Term::NamedNode(chk("Run")),
            ),
            (chk("targetBranch"), lit(id.clone())),
            (chk("parentCommit"), lit(parent.to_string())),
        ] {
            let q = oxrdf::Quad::new(s.clone(), p, o, g.clone());
            let ids = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(ids).unwrap();
        }
    }
    txn.commit().unwrap();
    let snap = ds.store().snapshot();
    let mut seen = Vec::new();
    let mut after = None;
    for _ in 0..50 {
        let page = super::merge::fixture_page(&snap, &id, after, 1, Default::default()).unwrap();
        seen.extend(page.runs.iter().map(|r| r.parent_commit));
        match page.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    assert_eq!(seen, (1..=40).collect::<Vec<u64>>());
}

/// A gate with the budget `bytes` for its reports.
fn with_report_budget(ds: &Dataset, bytes: usize) {
    ds.store().set_merge_gate(Some(std::sync::Arc::new(
        super::merge::SuiteGate::new(ds.store().root()).with_budgets(super::merge::GateBudgets {
            gate_report_bytes: bytes,
            ..Default::default()
        }),
    )));
}

/// An unjudged suite's report is charged against the gate's budget like a judged one's:
/// beside a judged suite with findings, two missing suites with long names are marked
/// `gate-report-too-large` under some budget that holds the judged report, rather than
/// each keeping its whole diagnostic outside the budget (C31).
#[test]
fn an_unjudged_report_is_charged_against_the_gate_budget() {
    let (_dir, ds) = gated();
    let mut required = ds.store().required_suites(MAIN).unwrap();
    for n in 0..2 {
        required.push(sparkles_core::store::RequiredSuite {
            iri: format!("urn:example:missing:{n}:{}", "m".repeat(4000)),
            revision: format!("sha256:{}", "b".repeat(64)),
            inputs: Default::default(),
        });
    }
    ds.store().set_required_suites(MAIN, &required).unwrap();
    ds.branch("dev")
        .unwrap()
        .update(
            "INSERT DATA { <urn:x1> a <urn:Bad> . <urn:x2> a <urn:Bad> . <urn:x3> a <urn:Bad> }",
        )
        .unwrap();
    let codes = |bytes: usize| -> Vec<Option<String>> {
        with_report_budget(&ds, bytes);
        match ds.merge("dev", MAIN, &Default::default()) {
            Err(Error::GateFailed(v)) => v.suites.iter().map(|s| s.error.clone()).collect(),
            // a budget below the compact verdicts is refused whole
            Err(e) if e.code() == "budget-exceeded" => Vec::new(),
            r => panic!("not refused by the gate: {:?}", r.map(|_| ())),
        }
    };
    let large = Some("gate-report-too-large".to_string());
    let missing = Some("suite-missing".to_string());
    assert_eq!(codes(64 << 20), vec![None, missing.clone(), missing]);
    let held = (0..200)
        .map(|i| codes(i * 256))
        .any(|c| c == vec![None, large.clone(), large.clone()]);
    assert!(
        held,
        "no budget held the judged report without the unjudged ones"
    );
}

/// The record a gate admits under its report budget is read back by a page of run
/// history within the same budget: the gate charges the whole record, the report and
/// the input digests it repeats, as the page charges it (C31). Its checks are SHACL
/// checks, which run only in a build with the `shacl` feature.
#[cfg(feature = "shacl")]
#[test]
fn a_record_the_gate_admits_fits_the_history_budget() {
    use sparkles_core::guard::{GateOptions, GateRecordContext, MergeGate};
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let shapes: Vec<String> = (0..4)
        .map(|n| format!("urn:example:shapes:{n}:{}", "s".repeat(1500)))
        .collect();
    let mut body = format!("<{SUITE}> a chk:Suite .\n");
    for (n, g) in shapes.iter().enumerate() {
        body.push_str(&format!(
            "<{SUITE}> chk:check <{CHECK}-{n}> .
             <{CHECK}-{n}> a chk:ShaclCheck ; chk:shapesGraph <{g}> .\n"
        ));
    }
    let mut graphs = String::new();
    for g in &shapes {
        graphs.push_str(&format!(
            "GRAPH <{g}> {{ <urn:shape> a sh:NodeShape ; sh:targetClass <urn:Person> ;
               sh:property <urn:shape-name> . <urn:shape-name> sh:path <urn:name> ; sh:minCount 1 . }}\n"
        ));
    }
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         PREFIX sh: <http://www.w3.org/ns/shacl#>
         INSERT DATA {{ GRAPH <{SUITE}> {{ {body} }} {graphs}
           <urn:alice> a <urn:Person> ; <urn:name> \"Alice\" . }}"
    ))
    .unwrap();
    ds.set_branch_protected(MAIN, true).unwrap();
    let required = require(ds.store(), MAIN, &[SUITE.to_string()]).unwrap();
    assert_eq!(required[0].inputs.len(), 4);
    let snap = std::sync::Arc::new(ds.store().snapshot());
    let admitted = |bytes: usize| {
        let gate = super::merge::SuiteGate::new(ds.store().root()).with_budgets(
            super::merge::GateBudgets {
                gate_report_bytes: bytes,
                ..Default::default()
            },
        );
        // a budget below the compact verdicts is refused whole
        let v = gate
            .check(&snap, &snap, &required, &GateOptions::default())
            .ok()?;
        v.passed.then_some((gate, v))
    };
    // the smallest budget that admits the passing suite, and the verdict it admitted
    let (mut lo, mut hi) = (0usize, 1usize << 20);
    assert!(admitted(hi).is_some());
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if admitted(mid).is_some() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let (gate, verdict) = admitted(hi).expect("admitted at the smallest budget");
    // the records go into a dataset of their own, since the gated main takes merges only
    let out = Dataset::open(dir.path().join("out")).unwrap();
    let id = out.store().branch_id();
    let at = sparkles_core::branch::NamedCommitRef {
        branch: Some(MAIN.into()),
        branch_id: id,
        seq: 12_345,
    };
    let ctx = GateRecordContext {
        namespace: uuid::Uuid::nil(),
        source: at.clone(),
        target: at,
        at_millis: 1_790_000_000_000,
    };
    let quads = gate.record(&verdict, &ctx).unwrap();
    let mut txn = out.store().write();
    let mut labels = std::collections::HashMap::new();
    for mut q in quads {
        q.graph_name = oxrdf::NamedNode::new_unchecked("urn:fixture").into();
        let ids = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(ids).unwrap();
    }
    txn.commit().unwrap();
    let budget = super::merge::RunsBudget {
        page_bytes: usize::MAX,
        merge_bytes: hi,
    };
    let read = |snap: &sparkles_core::store::Snapshot| {
        super::merge::fixture_page(snap, &id.to_string(), None, 10, budget).unwrap()
    };
    let page = read(&out.store().snapshot());
    assert_eq!(
        page.runs.len(),
        1,
        "the admitted record was passed over at {hi} bytes"
    );
    assert_eq!(page.runs[0].inputs.len(), 4);
    // and once its terms are in the compacted vocabulary
    out.compact().unwrap();
    let page = read(&out.store().snapshot());
    assert_eq!(page.runs.len(), 1, "after compaction, at {hi} bytes");
}

/// Write one run record of merge `parent` into the runs graph, with `extra` quads beside
/// the ones a gate writes.
fn write_run(
    ds: &Dataset,
    parent: u64,
    report: oxrdf::Term,
    extra: &[(oxrdf::NamedNode, oxrdf::Term)],
) {
    let id = ds.store().branch_id().to_string();
    let g = oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:fixture"));
    let chk = |l: &str| oxrdf::NamedNode::new_unchecked(format!("{}{l}", super::NS));
    let s = oxrdf::NamedNode::new_unchecked(format!(
        "urn:x-sparkles:checks:run:00000000-0000-0000-0000-000000000000:{id}:{parent}:0"
    ));
    let lit = |v: String| oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(v));
    let mut txn = ds.store().write();
    let mut labels = std::collections::HashMap::new();
    fixture_index(&mut txn, &id, parent);
    let mut quads = vec![
        (
            oxrdf::NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
            oxrdf::Term::NamedNode(chk("Run")),
        ),
        (chk("targetBranch"), lit(id.clone())),
        (chk("parentCommit"), lit(parent.to_string())),
        (chk("report"), report),
    ];
    quads.extend(extra.iter().cloned());
    for (p, o) in quads {
        let q = oxrdf::Quad::new(s.clone(), p, o, g.clone());
        let ids = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(ids).unwrap();
    }
    txn.commit().unwrap();
}

/// A page of run history charges a literal's datatype as well as its value, so a record
/// whose report carries a long datatype IRI is passed over within a small budget, while
/// quads of predicates a record does not use are not decoded or charged (C31).
#[test]
fn a_run_page_charges_every_term_it_keeps_and_skips_the_rest() {
    use super::merge::{RunsBudget, fixture_page};
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let id = ds.store().branch_id().to_string();
    let typed = oxrdf::Term::Literal(oxrdf::Literal::new_typed_literal(
        "{}",
        oxrdf::NamedNode::new_unchecked(format!("urn:type:{}", "t".repeat(10_000))),
    ));
    write_run(&ds, 1, typed, &[]);
    let junk: Vec<(oxrdf::NamedNode, oxrdf::Term)> = (0..2_000)
        .map(|n| {
            (
                oxrdf::NamedNode::new_unchecked(format!("urn:junk:{n}")),
                oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("j".repeat(100))),
            )
        })
        .collect();
    let plain = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("{}"));
    write_run(&ds, 2, plain, &junk);
    // a term past the decode bound, twice the budget and 4 KiB, is refused before its
    // decoding reserves it
    let huge = oxrdf::Term::Literal(oxrdf::Literal::new_typed_literal(
        "{}",
        oxrdf::NamedNode::new_unchecked(format!("urn:type:{}", "h".repeat(40_000))),
    ));
    write_run(&ds, 3, huge, &[]);
    let budget = RunsBudget {
        page_bytes: usize::MAX,
        merge_bytes: 5_000,
    };
    let check = |label: &str| {
        let snap = ds.store().snapshot();
        let page = fixture_page(&snap, &id, None, 10, budget).unwrap();
        let parents: Vec<u64> = page.runs.iter().map(|r| r.parent_commit).collect();
        assert_eq!(
            parents,
            vec![2],
            "{label}: the datatypes are charged, the junk is not"
        );
        assert_eq!(page.next, None, "{label}");
        // one merge a page: the cursor moves past each merge passed over
        let mut seen = Vec::new();
        let mut after = None;
        for _ in 0..5 {
            let page = fixture_page(&snap, &id, after, 1, budget).unwrap();
            seen.push((
                page.runs
                    .iter()
                    .map(|r| r.parent_commit)
                    .collect::<Vec<_>>(),
                page.next,
            ));
            match page.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        assert_eq!(
            seen,
            vec![(vec![], Some(1)), (vec![2], Some(2)), (vec![], None)],
            "{label}"
        );
    };
    check("delta");
    // and from the compacted vocabulary
    ds.compact().unwrap();
    check("compacted");
}

/// What a staleness pass remembers of the suites it read stays within its bound however
/// many distinct suites a page names, and its answers stay right when it forgets (C31).
#[test]
fn a_staleness_pass_remembers_within_its_bound() {
    let (_dir, ds) = gated();
    let dev = ds.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:x> a <urn:Good> }").unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    let snap = ds.store().snapshot();
    let current = runs(&snap).unwrap().remove(0);
    let cap = 4_096;
    let mut stale = super::merge::Staleness::new(&snap, None, None, None).with_memo_bytes(cap);
    for n in 0..64 {
        let mut other = current.clone();
        other.suite = format!("urn:example:gone:{n}:{}", "g".repeat(200));
        assert_eq!(stale.of(&other).unwrap(), vec![other.suite.clone()]);
        assert!(
            stale.memo_bytes() <= cap,
            "{} after {n}",
            stale.memo_bytes()
        );
        assert!(stale.of(&current).unwrap().is_empty(), "after {n}");
    }
}

/// A page's selection decodes a subject only up to the longest name a gate writes for the
/// branch: a long noncanonical subject is refused before its decoding reserves it, and
/// the records beside it, one at the widest canonical name, are read, from the delta and
/// from the compacted vocabulary (C31).
#[test]
fn a_run_page_refuses_a_subject_longer_than_a_record_name() {
    use super::merge::{REFUSED_TERMS, RunsBudget, fixture_page};
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let id = ds.store().branch_id().to_string();
    let plain = || oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("{}"));
    write_run(&ds, 1, plain(), &[]);
    {
        let g = oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:fixture"));
        let chk = |l: &str| oxrdf::NamedNode::new_unchecked(format!("{}{l}", super::NS));
        let lit = |v: String| oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(v));
        let mut txn = ds.store().write();
        let mut labels = std::collections::HashMap::new();
        let mut add = |s: &str, p: oxrdf::NamedNode, o: oxrdf::Term| {
            let q = oxrdf::Quad::new(oxrdf::NamedNode::new_unchecked(s), p, o, g.clone());
            let ids = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(ids).unwrap();
        };
        let long = format!(
            "urn:x-sparkles:checks:run:00000000-0000-0000-0000-000000000000:{id}:{}",
            "9".repeat(100_000)
        );
        add(&long, chk("targetBranch"), lit(id.clone()));
        let widest = format!(
            "urn:x-sparkles:checks:run:00000000-0000-0000-0000-000000000000:{id}:{}:31",
            u64::MAX
        );
        let rdf_type =
            oxrdf::NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
        add(&widest, rdf_type, oxrdf::Term::NamedNode(chk("Run")));
        add(&widest, chk("targetBranch"), lit(id.clone()));
        add(&widest, chk("parentCommit"), lit(u64::MAX.to_string()));
        add(&widest, chk("report"), plain());
        drop(add);
        txn.commit().unwrap();
    }
    let budget = RunsBudget {
        page_bytes: usize::MAX,
        merge_bytes: 5_000,
    };
    let check = |label: &str| {
        let before = REFUSED_TERMS.with(|c| c.get());
        let page = fixture_page(&ds.store().snapshot(), &id, None, 10, budget).unwrap();
        let parents: Vec<u64> = page.runs.iter().map(|r| r.parent_commit).collect();
        assert_eq!(parents, vec![1], "{label}");
        assert!(
            REFUSED_TERMS.with(|c| c.get()) == before,
            "{label}: the long subject was decoded"
        );
    };
    check("delta");
    ds.compact().unwrap();
    check("compacted");
}

/// A record whose suite revision differs is answered stale before any stored query is
/// looked up, so a stored-query write that holds the catalog does not hold it up (C31).
#[test]
fn a_stale_revision_is_answered_without_a_catalog_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("ds")).unwrap();
    let text = "SELECT ?s WHERE { ?s a <urn:Bad> }";
    let def: crate::stored::Definition =
        serde_json::from_value(serde_json::json!({ "query": text })).unwrap();
    ds.queries().put("bad", def, Default::default()).unwrap();
    let digest = sparkles_core::managed::settings_digest(text.as_bytes());
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ GRAPH <{SUITE}> {{
           <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
           <{CHECK}> a chk:QueryCheck ; chk:storedQuery \"bad\" ;
             chk:storedQueryVersion 1 ; chk:storedQueryDigest \"{digest}\" .
         }} }}"
    ))
    .unwrap();
    let snap = ds.store().snapshot();
    let record = super::merge::RunRecord {
        suite: SUITE.to_string(),
        revision: format!("sha256:{}", "0".repeat(64)),
        ..Default::default()
    };
    let catalog = crate::stored::Catalog::open(ds.store().root()).unwrap();
    let held = catalog.hold_writes();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut stale = super::merge::Staleness::new(&snap, Some(&catalog), Some(deadline), None);
    let r = stale.of(&record);
    drop(held);
    assert_eq!(r.unwrap(), vec![SUITE.to_string()]);
}

/// Lowering a staleness pass's memo bound below what it remembers forgets it (C31).
#[test]
fn lowering_the_memo_bound_forgets_what_passes_it() {
    let (_dir, ds) = gated();
    let snap = ds.store().snapshot();
    let record = super::merge::RunRecord {
        suite: SUITE.to_string(),
        revision: ds.store().required_suites(MAIN).unwrap()[0]
            .revision
            .clone(),
        ..Default::default()
    };
    let mut stale = super::merge::Staleness::new(&snap, None, None, None);
    assert!(stale.of(&record).unwrap().is_empty());
    assert!(stale.memo_bytes() > 0);
    let mut stale = stale.with_memo_bytes(1);
    assert_eq!(stale.memo_bytes(), 0);
    assert!(stale.of(&record).unwrap().is_empty());
}

#[test]
fn gated_dumps_load_without_importing_history_and_forks_can_clear_user_graphs() {
    use sparkles_core::guard::RUNS_GRAPH;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    let (dir, ds) = gated();
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { GRAPH <urn:data> { <urn:x> a <urn:Good> } }")
        .unwrap();
    ds.merge("dev", MAIN, &Default::default()).unwrap();
    let mut dump = Vec::new();
    ds.store().dump_nquads(&mut dump).unwrap();
    assert!(std::str::from_utf8(&dump).unwrap().contains(RUNS_GRAPH));
    dump.extend(format!("<urn:legacy> <urn:forged> <urn:proof> <{RUNS_GRAPH}> .\n").as_bytes());
    for threshold in [1, u64::MAX] {
        let store = Store::open(
            &dir.path().join(threshold.to_string()),
            StoreOptions {
                bulk_threshold: threshold,
                ..Default::default()
            },
        )
        .unwrap();
        store
            .load(&[Source::from_bytes(dump.clone(), RdfFormat::NQuads, None)])
            .unwrap();
        assert!(runs(&store.snapshot()).unwrap().is_empty());
        // On a populated generation a second bulk load takes the staged path.
        let mut again = dump.clone();
        again.extend_from_slice(b"<urn:second> <urn:p> <urn:o> .\n");
        store
            .load(&[Source::from_bytes(again, RdfFormat::NQuads, None)])
            .unwrap();
        assert!(runs(&store.snapshot()).unwrap().is_empty());
        let mut copy = Vec::new();
        store.dump_nquads(&mut copy).unwrap();
        let data = std::str::from_utf8(&copy).unwrap();
        assert!(data.contains("urn:Good"));
        assert!(data.contains("urn:second"));
        assert!(!data.contains(RUNS_GRAPH));
    }
    for (branch, op) in [
        ("all", "CLEAR ALL"),
        ("named", "CLEAR NAMED"),
        ("drop", "DROP ALL"),
    ] {
        ds.create_branch(branch, &Default::default()).unwrap();
        let fork = ds.branch(branch).unwrap();
        fork.update(op).unwrap();
        let mut data = Vec::new();
        fork.store().dump_nquads(&mut data).unwrap();
        let data = std::str::from_utf8(&data).unwrap();
        assert!(!data.contains("urn:Good"));
        assert!(data.contains(RUNS_GRAPH));
        assert!(fork.update(&format!("CLEAR GRAPH <{RUNS_GRAPH}>")).is_err());
    }
}

#[test]
fn merge_request_source_advancing_inside_gate_cannot_change_the_reviewed_parent() {
    use std::sync::Arc;
    let (_dir, ds) = gated();
    let dev = ds.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:reviewed> a <urn:Good> }")
        .unwrap();
    let reviewed = dev.store().head_commit().seq;
    let opts = MergeOptions {
        expect_source: Some(reviewed),
        expect_target: Some(ds.store().head_commit().seq),
        expect_source_id: Some(dev.store().branch_id()),
        expect_target_id: Some(ds.store().branch_id()),
        reviewed_suites: Some(ds.store().required_suites(MAIN).unwrap()),
        ..Default::default()
    };
    let mut gate = super::merge::SuiteGate::new(ds.store().root());
    let advancing = dev.clone();
    gate.before_admit = Some(Arc::new(move || {
        advancing
            .update("INSERT DATA { <urn:unreviewed> a <urn:Bad> }")
            .unwrap();
    }));
    ds.store().set_merge_gate(Some(Arc::new(gate)));
    ds.merge("dev", MAIN, &opts).unwrap();
    ds.store().set_merge_gate(None);
    assert!(dev.store().head_commit().seq > reviewed);
    let snap = ds.store().snapshot();
    assert!(snap.lookup_iri("urn:reviewed").is_some());
    assert!(snap.lookup_iri("urn:unreviewed").is_none());
    assert_eq!(runs(&snap).unwrap()[0].source_commit, reviewed);
    let parent = sparkles_core::branch::CommitRef {
        branch_id: dev.store().branch_id(),
        seq: reviewed,
    };
    assert_eq!(
        ds.store()
            .merge_commits_of(
                ds.store().branch_id(),
                snap.commit,
                parent,
                opts.expect_target,
                true
            )
            .unwrap(),
        vec![snap.commit]
    );
}
