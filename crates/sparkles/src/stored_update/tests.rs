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
