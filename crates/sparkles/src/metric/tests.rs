use super::*;
use crate::incr::ViewDef;
use crate::stored::{Change, Definition};
use std::collections::BTreeMap;
use std::time::Duration;

const FACTS: &str = "PREFIX ex: <http://ex.org/>
SELECT ?order ?amount ?region ?category WHERE {
  ?order ex:amount ?amount ; ex:region ?region OPTIONAL { ?order ex:category ?category }
}";

/// Three orders worth 60. The first has two categories and the third has none.
fn dataset() -> Dataset {
    let ds = Dataset::memory();
    ds.update(
        "PREFIX ex: <http://ex.org/> INSERT DATA {
           ex:o1 ex:amount 10 ; ex:region \"eu\" ; ex:category \"a\", \"b\" .
           ex:o2 ex:amount 20 ; ex:region \"eu\" ; ex:category \"a\" .
           ex:o3 ex:amount 30 ; ex:region \"us\" }",
    )
    .unwrap();
    ds
}

fn definition(query: &str, metric: Value) -> Definition {
    let mut m = json!({
        "aggregate": "sum", "measure": "amount", "unit": "EUR", "grain": ["order"],
        "dimensions": ["region", "category"], "status": "approved",
    });
    for (k, v) in metric.as_object().unwrap() {
        m[k] = v.clone();
    }
    serde_json::from_value(json!({ "query": query, "metric": m })).unwrap()
}

fn put(ds: &Dataset, metric: Value) {
    ds.queries()
        .put("revenue", definition(FACTS, metric), Change::default())
        .unwrap();
}

fn run(ds: &Dataset, by: &[&str]) -> Result<Value> {
    let by: Vec<String> = by.iter().map(|d| d.to_string()).collect();
    ds.queries()
        .metric(
            "revenue",
            None,
            &by,
            &BTreeMap::new(),
            &QueryOptions::default(),
        )
        .map(|a| a.json)
}

fn code(r: Result<Value>) -> String {
    r.unwrap_err().code().to_string()
}

/// `(dimension or "-", value, facts)` of each row of a run by one dimension.
fn values(j: &Value) -> Vec<(String, f64, u64)> {
    j["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let d = r["dimensions"].as_object().unwrap().values().next();
            (
                d.and_then(|d| d["value"].as_str())
                    .unwrap_or("-")
                    .to_string(),
                r["value"].as_str().unwrap().parse().unwrap(),
                r["facts"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn row(d: &str, value: f64, facts: u64) -> (String, f64, u64) {
    (d.into(), value, facts)
}

#[test]
fn a_run_names_its_definition_and_commit() {
    let ds = dataset();
    put(&ds, json!({}));
    let j = run(&ds, &[]).unwrap();
    assert_eq!(values(&j), [row("-", 60.0, 3)]);
    assert_eq!(j["metric"], "revenue");
    assert_eq!(j["version"], 1);
    assert_eq!(j["status"], "approved");
    assert_eq!(j["commit"], ds.head_commit().seq);
    assert_eq!(j["unit"], "EUR");
    assert_eq!(j["source"], "facts");
    assert_eq!(j["restricted"], false);
    assert_eq!(j["digest"].as_str().unwrap().len(), 64);
    let j = run(&ds, &["region"]).unwrap();
    assert_eq!(values(&j), [row("eu", 30.0, 2), row("us", 30.0, 1)]);
}

#[test]
fn a_fact_in_two_groups_is_refused_or_split() {
    let ds = dataset();
    put(&ds, json!({}));
    let e = run(&ds, &["category"]).unwrap_err();
    assert_eq!(e.code(), "metric-fan-out");
    assert!(e.to_string().contains("o1"), "{e}");
    put(&ds, json!({ "fanOut": "allocate" }));
    let j = run(&ds, &["category"]).unwrap();
    assert_eq!(
        values(&j),
        [row("-", 30.0, 1), row("a", 25.0, 2), row("b", 5.0, 1)]
    );
    put(
        &ds,
        json!({ "aggregate": "count", "measure": null, "fanOut": "allocate" }),
    );
    let j = run(&ds, &["category"]).unwrap();
    assert_eq!(
        values(&j),
        [row("-", 1.0, 1), row("a", 1.5, 2), row("b", 0.5, 1)]
    );
}

#[test]
fn other_aggregates() {
    let ds = dataset();
    for (aggregate, value) in [("avg", 20.0), ("min", 10.0), ("max", 30.0)] {
        put(&ds, json!({ "aggregate": aggregate }));
        assert_eq!(
            values(&run(&ds, &[]).unwrap()),
            [row("-", value, 3)],
            "{aggregate}"
        );
    }
    let empty = Dataset::memory();
    put(&empty, json!({ "aggregate": "avg" }));
    let j = run(&empty, &[]).unwrap();
    assert_eq!(j["rows"][0]["value"], Value::Null, "{j}");
    assert_eq!(j["rows"][0]["facts"], 0);
    put(&empty, json!({}));
    assert_eq!(values(&run(&empty, &[]).unwrap()), [row("-", 0.0, 0)]);
}

#[test]
fn facts_that_do_not_fit_are_refused() {
    let ds = dataset();
    put(&ds, json!({}));
    // a second amount makes the order two facts
    ds.update("PREFIX ex: <http://ex.org/> INSERT DATA { ex:o2 ex:amount 21 }")
        .unwrap();
    assert_eq!(code(run(&ds, &[])), "metric-fan-out");
    // splitting an order does not split its two amounts
    put(&ds, json!({ "fanOut": "allocate" }));
    assert_eq!(code(run(&ds, &[])), "metric-fan-out");
    ds.update(
        "PREFIX ex: <http://ex.org/> DELETE { ex:o2 ex:amount ?a } INSERT { ex:o2 ex:amount \"many\" }
         WHERE { ex:o2 ex:amount ?a }",
    )
    .unwrap();
    assert_eq!(code(run(&ds, &[])), "metric-measure");
    // a grain that the facts leave unbound
    let ds = dataset();
    put(
        &ds,
        json!({ "grain": ["order", "category"], "dimensions": [] }),
    );
    assert_eq!(code(run(&ds, &[])), "metric-grain");
}

#[test]
fn a_draft_runs_only_when_it_is_named() {
    let ds = dataset();
    put(&ds, json!({ "status": "draft" }));
    assert_eq!(code(run(&ds, &[])), "metric-not-approved");
    let j = ds
        .queries()
        .metric(
            "revenue",
            Some(1),
            &[],
            &BTreeMap::new(),
            &QueryOptions::default(),
        )
        .unwrap()
        .json;
    assert_eq!(j["status"], "draft");
    assert_eq!(code(run(&ds, &["order"])), "metric-not-approved");
    put(&ds, json!({}));
    assert_eq!(code(run(&ds, &["order"])), "metric-dimension");
    // the plain run of a stored query would give the facts without the rules
    let e = ds
        .queries()
        .run("revenue", &BTreeMap::new(), &QueryOptions::default())
        .err()
        .expect("a metric does not run as a plain query");
    assert!(e.to_string().contains("is a metric"), "{e}");
}

#[test]
fn parameters_bind_and_the_compiled_query_answers_the_same() {
    let ds = dataset();
    let filtered = FACTS.replace("OPTIONAL", "FILTER(?region = ?wanted) OPTIONAL");
    let mut def = definition(&filtered, json!({}));
    def.parameters = serde_json::from_value(json!({ "wanted": { "type": "string" } })).unwrap();
    ds.queries().put("local", def, Change::default()).unwrap();
    let a = ds
        .queries()
        .metric(
            "local",
            None,
            &[],
            &BTreeMap::from([("wanted".to_string(), json!("eu"))]),
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(values(&a.json), [row("-", 30.0, 2)]);
    assert!(
        a.json["parameters"]["wanted"]
            .as_str()
            .unwrap()
            .contains("eu")
    );
    put(&ds, json!({}));
    let a = ds
        .queries()
        .metric(
            "revenue",
            None,
            &["region".to_string()],
            &BTreeMap::new(),
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(ds.select(&a.query).unwrap().len(), 2);
}

#[test]
fn a_matching_view_backs_the_metric() {
    const SIMPLE: &str = "PREFIX ex: <http://ex.org/>
SELECT ?order ?amount ?region WHERE { ?order ex:amount ?amount ; ex:region ?region }";
    let ds = dataset();
    ds.views().put("facts", ViewDef::table(SIMPLE)).unwrap();
    ds.views()
        .wait_built("facts", Duration::from_secs(10))
        .unwrap();
    let metric = json!({ "view": "facts", "dimensions": ["region"] });
    ds.queries()
        .put("revenue", definition(SIMPLE, metric), Change::default())
        .unwrap();
    let j = run(&ds, &["region"]).unwrap();
    assert_eq!(j["source"], "view", "{j}");
    assert_eq!(j["view"], "facts");
    assert_eq!(values(&j), [row("eu", 30.0, 2), row("us", 30.0, 1)]);
    // the view follows a commit
    ds.update("PREFIX ex: <http://ex.org/> INSERT DATA { ex:o4 ex:amount 5 ; ex:region \"us\" }")
        .unwrap();
    let j = run(&ds, &["region"]).unwrap();
    assert_eq!(values(&j), [row("eu", 30.0, 2), row("us", 35.0, 2)]);
    assert_eq!(j["commit"], ds.head_commit().seq);
    // a view of another text is not the metric's
    ds.views()
        .put(
            "facts",
            ViewDef::table(SIMPLE.replace("ex:amount", "ex:cost")),
        )
        .unwrap();
    let j = run(&ds, &["region"]).unwrap();
    assert_eq!(j["source"], "facts", "{j}");
    assert_eq!(values(&j).len(), 2);
}

/// A view that is replaced between the check and the values holds other facts than the
/// ones that were checked, so the run computes both from the query.
#[test]
fn a_view_replaced_during_a_run_is_not_read() {
    const SIMPLE: &str = "PREFIX ex: <http://ex.org/>
SELECT ?order ?amount ?region WHERE { ?order ex:amount ?amount ; ex:region ?region }";
    let ds = dataset();
    ds.update(
        "PREFIX ex: <http://ex.org/> INSERT DATA { ex:o1 ex:cost 1, 2 . ex:o2 ex:cost 3 . ex:o3 ex:cost 4 }",
    )
    .unwrap();
    let build = |query: &str| {
        ds.views().put("facts", ViewDef::table(query)).unwrap();
        ds.views()
            .wait_built("facts", Duration::from_secs(10))
            .unwrap();
    };
    build(SIMPLE);
    let metric = json!({ "view": "facts", "dimensions": ["region"] });
    ds.queries()
        .put("revenue", definition(SIMPLE, metric), Change::default())
        .unwrap();
    assert_eq!(run(&ds, &[]).unwrap()["source"], "view");

    let other = ds.clone();
    AFTER_CHECK.set(Some(Box::new(move || {
        other
            .views()
            .put(
                "facts",
                ViewDef::table(SIMPLE.replace("ex:amount", "ex:cost")),
            )
            .unwrap();
        other
            .views()
            .wait_built("facts", Duration::from_secs(10))
            .unwrap();
    })));
    let j = run(&ds, &[]).unwrap();
    assert!(AFTER_CHECK.take().is_none(), "the view was replaced");
    assert_eq!(j["source"], "facts", "{j}");
    assert_eq!(values(&j), [row("-", 60.0, 3)]);

    // so does a run whose view is dropped, which fails the read of the values
    build(SIMPLE);
    assert_eq!(run(&ds, &[]).unwrap()["source"], "view");
    let other = ds.clone();
    AFTER_CHECK.set(Some(Box::new(move || {
        other.views().delete("facts").unwrap();
    })));
    let j = run(&ds, &[]).unwrap();
    assert_eq!(j["source"], "facts", "{j}");
    assert_eq!(values(&j), [row("-", 60.0, 3)]);
}

#[test]
fn a_volatile_definition_does_not_run() {
    let ds = dataset();
    put(&ds, json!({}));
    let mut stored = ds.queries().get("revenue", None).unwrap();
    // a file written by hand can hold what a put refuses
    stored.definition.query = FACTS.replace(
        "?order ex:amount ?amount",
        "?order ex:amount ?a BIND(?a * RAND() AS ?amount) ?order ex:region ?x",
    );
    assert!(
        ds.queries()
            .put("volatile", stored.definition.clone(), Change::default())
            .is_err()
    );
    let bindings = ds.queries().bind_stored(&stored, &BTreeMap::new()).unwrap();
    let e = evaluate(
        &ds,
        &ds.store().snapshot(),
        &Run {
            name: "revenue",
            stored: &stored,
            by: &[],
            bindings: &bindings,
            limit: MAX_ROWS,
        },
        &ds.query_options(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("the same facts"), "{e}");
}
