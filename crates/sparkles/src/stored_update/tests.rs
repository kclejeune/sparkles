use super::*;
use crate::Dataset;
use crate::access::{GraphAccess, Graphs};
use crate::preview::{DryRun, Outcome};
use crate::stored::Definition;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CLOSE: &str = "PREFIX ex: <http://ex.org/>
DELETE { ?item ex:status ?old } INSERT { ?item ex:status \"closed\" }
WHERE { ?item ex:status ?old }";

fn dataset() -> Dataset {
    let ds = Dataset::memory();
    ds.update(
        "PREFIX ex: <http://ex.org/>
         INSERT DATA { ex:a a ex:Task ; ex:status \"open\" . ex:b a ex:Task ; ex:status \"held\" }",
    )
    .unwrap();
    ds
}

fn close(extra: Value) -> Definition {
    let mut j = json!({
        "kind": "update",
        "query": CLOSE,
        "parameters": { "item": { "type": "iri" } }
    });
    for (k, v) in extra.as_object().unwrap() {
        j[k] = v.clone();
    }
    serde_json::from_value(j).unwrap()
}

fn open_only() -> Value {
    json!([{
        "ask": "ASK { ?item <http://ex.org/status> \"open\" }",
        "message": "only an open task can be closed"
    }])
}

fn put(ds: &Dataset, extra: Value) {
    ds.queries()
        .put("close", close(extra), Default::default())
        .unwrap();
}

fn item(name: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([("item".into(), json!(format!("http://ex.org/{name}")))])
}

fn status(ds: &Dataset, name: &str) -> String {
    let r = ds
        .query(&format!(
            "ASK {{ <http://ex.org/{name}> <http://ex.org/status> \"closed\" }}"
        ))
        .unwrap();
    if r.boolean { "closed" } else { "other" }.into()
}

fn run(ds: &Dataset, name: &str, opts: &QueryOptions) -> Result<crate::commit::Receipt> {
    ds.queries()
        .update_version("close", None, &item(name), opts)
        .map(|s| s.commit.expect("a receipt"))
}

#[test]
fn a_failed_ask_refuses_the_write_with_its_message() {
    let ds = dataset();
    put(&ds, json!({ "preconditions": open_only() }));
    let head = ds.store().head_commit().seq;
    match run(&ds, "b", &Default::default()) {
        Err(Error::PreconditionFailed(m)) => assert_eq!(m, "only an open task can be closed"),
        r => panic!("{r:?}"),
    }
    assert_eq!(ds.store().head_commit().seq, head);
    let receipt = run(&ds, "a", &Default::default()).unwrap();
    assert_eq!(receipt.commit.seq, head + 1);
    assert_eq!(status(&ds, "a"), "closed");
    assert_eq!(status(&ds, "b"), "other");
    // the state the first run left fails the condition of a second one
    assert!(matches!(
        run(&ds, "a", &Default::default()),
        Err(Error::PreconditionFailed(_))
    ));
}

#[test]
fn a_condition_ignores_the_callers_dataset_choice() {
    let ds = dataset();
    put(
        &ds,
        json!({ "preconditions": [{
            "ask": "ASK { FILTER NOT EXISTS { ?item <http://ex.org/status> \"held\" } }",
            "message": "the task is held"
        }] }),
    );
    let opts = QueryOptions {
        default_graph_uris: vec!["urn:empty".into()],
        ..Default::default()
    };
    assert!(matches!(
        run(&ds, "b", &opts),
        Err(Error::PreconditionFailed(m)) if m == "the task is held"
    ));
}

#[test]
fn a_dry_run_reports_the_refusal_and_the_changes() {
    let ds = dataset();
    put(&ds, json!({ "preconditions": open_only() }));
    let head = ds.store().head_commit().seq;
    let mut opts = QueryOptions::default();
    opts.write.dry_run = Some(DryRun {
        changes: 10,
        ..Default::default()
    });
    let preview = |name| match run(&ds, name, &opts) {
        Err(Error::DryRun(p)) => p,
        r => panic!("{r:?}"),
    };
    let p = preview("b");
    assert_eq!(p.outcome(), Outcome::PreconditionFailed);
    assert_eq!(
        p.error().as_deref(),
        Some("only an open task can be closed")
    );
    let p = preview("a");
    assert_eq!(p.outcome(), Outcome::Commit);
    assert_eq!(p.changes.len(), 2);
    assert_eq!(ds.store().head_commit().seq, head);
}

#[test]
fn an_earlier_precondition_is_kept_and_checked_first() {
    let ds = dataset();
    put(&ds, json!({ "preconditions": open_only() }));
    let mut opts = QueryOptions::default();
    opts.write.precondition = Some(Precondition::new(|_| {
        Err(Error::PreconditionFailed("earlier".into()))
    }));
    assert!(matches!(
        run(&ds, "b", &opts),
        Err(Error::PreconditionFailed(m)) if m == "earlier"
    ));
}

#[test]
fn a_caller_limited_to_some_graphs_is_refused() {
    let ds = dataset();
    put(&ds, json!({ "preconditions": open_only() }));
    let view = Arc::new(GraphAccess::graphs(Graphs::All, Graphs::All));
    let opts = QueryOptions {
        graphs: Some(view.clone()),
        write: WriteOptions {
            graphs: Some(view),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(matches!(run(&ds, "a", &opts), Err(Error::NotPermitted(_))));
}

#[test]
fn a_reviewed_update_runs_on_a_branch_only() {
    let ds = dataset();
    put(&ds, json!({ "review": true }));
    let stored = ds.queries().get("close", None).unwrap();
    match run(&ds, "a", &Default::default()) {
        Err(Error::Conflict(m)) => assert!(m.starts_with(REVIEW_REQUIRED), "{m}"),
        r => panic!("{r:?}"),
    }
    let mut dry = QueryOptions::default();
    dry.write.dry_run = Some(DryRun::default());
    assert!(matches!(run(&ds, "a", &dry), Err(Error::DryRun(_))));
    ds.create_branch("staged", &Default::default()).unwrap();
    let branch = ds.branch("staged").unwrap();
    branch
        .queries()
        .update_stored("close", &stored, &item("a"), &Default::default())
        .unwrap();
    assert_eq!(status(&branch, "a"), "closed");
    assert_eq!(status(&ds, "a"), "other");
}

#[test]
fn a_governed_commit_names_its_definition() {
    let ds = dataset();
    put(&ds, json!({ "preconditions": open_only() }));
    let stored = ds.queries().get("close", None).unwrap();
    let bindings = ds.queries().bind_stored(&stored, &item("a")).unwrap();
    let mut opts = QueryOptions::default();
    govern("close", &stored, &bindings, true, &mut opts).unwrap();
    assert_eq!(
        opts.write.message.as_deref(),
        Some("stored update close (version 1)")
    );
    opts.write.message = Some("mine".into());
    govern("close", &stored, &bindings, true, &mut opts).unwrap();
    assert_eq!(opts.write.message.as_deref(), Some("mine"));
    // an update without a policy is left as it is
    let plain = Stored {
        definition: close(json!({})),
        ..stored
    };
    let mut opts = QueryOptions::default();
    govern("close", &plain, &bindings, true, &mut opts).unwrap();
    assert!(opts.write.message.is_none() && opts.write.precondition.is_none());
}

const SHAPES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:TaskShape a sh:NodeShape ; sh:targetClass ex:Task ;
  sh:property [ sh:path ex:status ; sh:in ( \"open\" \"closed\" ) ] .";

#[cfg(feature = "shacl")]
#[test]
fn shapes_refuse_a_dataset_that_does_not_conform() {
    let ds = dataset();
    put(
        &ds,
        json!({ "preconditions": [{ "shapes": SHAPES, "message": "a task is held" }] }),
    );
    match run(&ds, "a", &Default::default()) {
        Err(Error::PreconditionFailed(m)) => assert!(m.starts_with("a task is held: "), "{m}"),
        r => panic!("{r:?}"),
    }
    ds.update("PREFIX ex: <http://ex.org/> DELETE DATA { ex:b ex:status \"held\" }")
        .unwrap();
    run(&ds, "a", &Default::default()).unwrap();
    assert_eq!(status(&ds, "a"), "closed");
}

#[cfg(not(feature = "shacl"))]
#[test]
fn shapes_that_cannot_be_checked_refuse_the_write() {
    let ds = dataset();
    put(
        &ds,
        json!({ "preconditions": [{ "shapes": SHAPES, "message": "a task is held" }] }),
    );
    assert!(matches!(
        run(&ds, "a", &Default::default()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(status(&ds, "a"), "other");
}

/// An ASK that joins the numbers of [`numbered`] with each other and holds.
const SCAN: &str = "ASK { { SELECT (SUM(?v + ?w) AS ?t) WHERE { ?a <http://ex.org/n> ?v . ?b <http://ex.org/n> ?w FILTER(?v + ?w > 90) } } FILTER(?t > 0) }";

/// The tasks with 50 numbers beside them.
fn numbered() -> Dataset {
    let ds = dataset();
    let rows: String = (0..50).map(|n| format!("ex:n{n} ex:n {n} . ")).collect();
    ds.update(&format!(
        "PREFIX ex: <http://ex.org/> INSERT DATA {{ {rows} }}"
    ))
    .unwrap();
    ds
}

fn capped(limit: u64) -> QueryOptions {
    QueryOptions {
        max_rows_produced: Some(limit),
        ..Default::default()
    }
}

/// The rows that a run of `preconditions` and its update produce together.
fn produced(ds: &Dataset, preconditions: &Value) -> u64 {
    put(ds, json!({ "preconditions": preconditions }));
    let work = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut opts = QueryOptions {
        work: Some(work.clone()),
        ..capped(1_000_000)
    };
    opts.write.dry_run = Some(DryRun::default());
    match run(ds, "a", &opts) {
        Err(Error::DryRun(p)) => assert_eq!(p.outcome(), Outcome::Commit, "{:?}", p.error()),
        r => panic!("{r:?}"),
    }
    work.load(Ordering::Relaxed)
}

/// Check that `first` and `second` each fit a budget that they exceed together.
fn exceed_together(first: Value, second: Value) {
    let ds = numbered();
    let update = produced(&ds, &json!([]));
    let (a, b) = (
        produced(&ds, &json!([first])),
        produced(&ds, &json!([second])),
    );
    // each condition costs more than the slack that the limit leaves
    assert!(a > update + 1 && b > update + 1, "{update} {a} {b}");
    let limit = a.max(b) + 1;
    let head = ds.store().head_commit().seq;
    put(&ds, json!({ "preconditions": [first, second] }));
    match run(&ds, "a", &capped(limit)) {
        Err(Error::BudgetExceeded(b)) => {
            assert_eq!(b.kind, crate::BudgetKind::RowsProduced);
            assert_eq!(b.limit, limit);
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(ds.store().head_commit().seq, head);
    assert_eq!(status(&ds, "a"), "other");
    // one of them alone is within it
    put(&ds, json!({ "preconditions": [first] }));
    run(&ds, "a", &capped(limit)).unwrap();
    assert_eq!(status(&ds, "a"), "closed");
}

#[test]
fn conditions_share_the_budget_of_produced_rows() {
    exceed_together(
        json!({ "ask": SCAN, "message": "first" }),
        json!({ "ask": SCAN, "message": "second" }),
    );
}

#[cfg(feature = "shacl")]
#[test]
fn shapes_share_the_budget_of_produced_rows() {
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:TaskShape a sh:NodeShape ; sh:targetClass ex:Task ;
  sh:sparql [ sh:message \"a number is too large\" ;
    sh:select \"SELECT $this WHERE { $this <http://ex.org/status> ?x . ?a <http://ex.org/n> ?v . ?b <http://ex.org/n> ?w FILTER(?v + ?w > 1000) }\" ] .";
    exceed_together(
        json!({ "shapes": shapes, "message": "shapes" }),
        json!({ "ask": SCAN, "message": "ask" }),
    );
}

/// The precondition of a run of `condition` whose write options are `write`.
fn precondition(ds: &Dataset, condition: &Value, write: WriteOptions) -> Precondition {
    put(ds, json!({ "preconditions": [condition] }));
    let stored = ds.queries().get("close", None).unwrap();
    let bindings = ds.queries().bind_stored(&stored, &item("a")).unwrap();
    let mut opts = QueryOptions {
        write,
        ..Default::default()
    };
    govern("close", &stored, &bindings, true, &mut opts).unwrap();
    opts.write.precondition.expect("a precondition")
}

/// Check that a cancellation of the write reaches `condition` while it runs.
fn cancelled_while_it_runs(condition: Value) {
    let ds = numbered();
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancel_at = |n: usize| {
        let checks = checks.clone();
        checks.store(0, Ordering::Relaxed);
        WriteOptions {
            cancellation: Some(Cancellation::from_check(move || {
                checks.fetch_add(1, Ordering::Relaxed) >= n
            })),
            ..Default::default()
        }
    };
    let head = ds.store().snapshot();
    precondition(&ds, &condition, cancel_at(usize::MAX))
        .check(&head)
        .unwrap();
    // the run checks once before the condition and once after it
    let n = checks.load(Ordering::Relaxed);
    assert!(n > 2, "the condition never checked the cancellation: {n}");
    let r = precondition(&ds, &condition, cancel_at(n / 2)).check(&head);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    // a flag of the write is a source too
    let write = WriteOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ..Default::default()
    };
    let r = precondition(&ds, &condition, write).check(&head);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
}

/// Check that `condition`, which takes minutes, stops at the deadline of the write.
fn stops_at_the_write_deadline(condition: Value) {
    let ds = numbered();
    let start = Instant::now();
    let write = WriteOptions {
        deadline: Some(start + std::time::Duration::from_millis(200)),
        ..Default::default()
    };
    let r = precondition(&ds, &condition, write).check(&ds.store().snapshot());
    assert!(matches!(r, Err(Error::Timeout)), "{r:?}");
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
}

/// A join of 50^6 rows of [`numbered`] that a filter over all of them empties.
const LONG: &str = "?a <http://ex.org/n> ?u . ?b <http://ex.org/n> ?v . ?c <http://ex.org/n> ?w . ?d <http://ex.org/n> ?x . ?e <http://ex.org/n> ?y . ?f <http://ex.org/n> ?z FILTER(?u + ?v + ?w + ?x + ?y + ?z > 1000)";

#[test]
fn a_running_ask_stops_with_its_write() {
    cancelled_while_it_runs(json!({ "ask": SCAN, "message": "ask" }));
    stops_at_the_write_deadline(json!({ "ask": format!("ASK {{ {LONG} }}"), "message": "ask" }));
}

#[cfg(feature = "shacl")]
#[test]
fn running_shapes_stop_with_their_write() {
    let shapes = |pattern: &str| {
        format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:TaskShape a sh:NodeShape ; sh:targetClass ex:Task ;
  sh:sparql [ sh:message \"a number is too large\" ;
    sh:select \"SELECT $this WHERE {{ $this <http://ex.org/status> ?s . {pattern} }}\" ] ."
        )
    };
    let short = "?a <http://ex.org/n> ?v . ?b <http://ex.org/n> ?w FILTER(?v + ?w > 1000)";
    cancelled_while_it_runs(json!({ "shapes": shapes(short), "message": "shapes" }));
    stops_at_the_write_deadline(json!({ "shapes": shapes(LONG), "message": "shapes" }));
}

#[test]
fn the_update_runs_on_what_its_conditions_leave() {
    let ds = numbered();
    let scan = json!([{ "ask": SCAN, "message": "scan" }]);
    let (update, all) = (produced(&ds, &json!([])), produced(&ds, &scan));
    assert!(update > 0 && all > update, "{update} {all}");
    // enough for the condition and for the update, and one row short for both
    assert!(matches!(
        run(&ds, "a", &capped(all - 1)),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(status(&ds, "a"), "other");
    run(&ds, "a", &capped(all)).unwrap();
    assert_eq!(status(&ds, "a"), "closed");
}

#[test]
fn conditions_share_one_deadline() {
    let ds = dataset();
    put(&ds, json!({ "preconditions": open_only() }));
    let stored = ds.queries().get("close", None).unwrap();
    let bindings = ds.queries().bind_stored(&stored, &item("a")).unwrap();
    let timeout = std::time::Duration::from_millis(50);
    let mut opts = QueryOptions {
        timeout: Some(timeout),
        ..Default::default()
    };
    let before = Instant::now();
    govern("close", &stored, &bindings, true, &mut opts).unwrap();
    let deadline = opts.deadline.expect("the timeout is a deadline");
    assert!(deadline >= before + timeout && deadline <= Instant::now() + timeout);
    // a condition that starts after it gets no time of its own
    std::thread::sleep(timeout * 2);
    let precondition = opts.write.precondition.expect("a precondition");
    assert!(matches!(
        precondition.check(&ds.store().snapshot()),
        Err(Error::Timeout)
    ));
}
