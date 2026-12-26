use super::*;
use crate::stored::{Catalog, Change, Viewer};
use serde_json::{Value, json};

const FACTS_QUERY: &str = "PREFIX ex: <http://ex.org/>
# every order
SELECT ?order ?amount ?region ?category WHERE {
  ?order ex:amount ?amount ; ex:region ?region OPTIONAL { ?order ex:category ?category }
} # the end";

/// A revenue metric with the members of `metric` over the defaults, and a null member
/// taken out.
fn revenue(metric: Value) -> Definition {
    with(metric, json!({}))
}

fn with(metric: Value, def: Value) -> Definition {
    let mut m = json!({
        "aggregate": "sum",
        "measure": "amount",
        "unit": "EUR",
        "grain": ["order"],
        "dimensions": ["region", "category"],
        "aliases": ["Net revenue", "total sales"],
    });
    merge(&mut m, metric);
    let mut d = json!({ "query": FACTS_QUERY, "metric": m });
    merge(&mut d, def);
    serde_json::from_value(d).unwrap()
}

fn merge(into: &mut Value, from: Value) {
    let into = into.as_object_mut().unwrap();
    for (k, v) in from.as_object().unwrap() {
        if v.is_null() {
            into.remove(k);
        } else {
            into.insert(k.clone(), v.clone());
        }
    }
}

fn by(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn code<T: std::fmt::Debug>(r: Result<T>) -> String {
    r.unwrap_err().code().to_string()
}

#[test]
fn a_definition_round_trips() {
    let d = revenue(json!({}));
    d.check().unwrap();
    let j = serde_json::to_value(&d).unwrap();
    assert_eq!(j["metric"]["fanOut"], "refuse");
    assert_eq!(j["metric"]["status"], "draft");
    assert_eq!(j["metric"]["review"], "none");
    assert_eq!(serde_json::from_value::<Definition>(j).unwrap(), d);
    // a query without a metric keeps the JSON and so the digest it had
    let plain: Definition = serde_json::from_value(json!({ "query": FACTS_QUERY })).unwrap();
    assert!(
        serde_json::to_value(&plain)
            .unwrap()
            .get("metric")
            .is_none()
    );
}

#[test]
fn definitions_are_checked() {
    for (metric, def, message) in [
        (json!({ "grain": [] }), json!({}), "grain"),
        (
            json!({ "grain": ["order", "order"] }),
            json!({}),
            "listed twice",
        ),
        (
            json!({ "grain": ["nope"] }),
            json!({}),
            "does not project ?nope",
        ),
        (json!({ "measure": null }), json!({}), "a sum needs one"),
        (json!({ "aggregate": "count" }), json!({}), "leave it out"),
        (
            json!({ "measure": "region" }),
            json!({}),
            "also in the grain",
        ),
        (
            json!({ "dimensions": ["nope"] }),
            json!({}),
            "does not project",
        ),
        (
            json!({ "aggregate": "avg", "fanOut": "allocate" }),
            json!({}),
            "only a sum or a count",
        ),
        (json!({ "unit": " " }), json!({}), "unit"),
        (json!({ "aliases": ["?!"] }), json!({}), "aliases"),
        (
            json!({ "aliases": ["net-revenue", "Net revenue"] }),
            json!({}),
            "listed twice",
        ),
        (json!({}), json!({ "results": "csv" }), "leave out results"),
        (
            json!({}),
            json!({ "visibility": "private", "owner": "user:alice" }),
            "visibility",
        ),
        (
            json!({}),
            json!({ "query": "ASK { ?order ?p ?amount }" }),
            "SELECT",
        ),
        (
            json!({ "dimensions": null }),
            json!({ "query": "SELECT ?order ?amount WHERE { ?order ?p ?amount } LIMIT 5" }),
            "without LIMIT",
        ),
        (
            json!({ "dimensions": null }),
            json!({ "query": "SELECT ?order ?amount FROM <http://ex.org/g> WHERE { ?order ?p ?amount }" }),
            "FROM",
        ),
        (
            json!({ "dimensions": null }),
            json!({ "query": "SELECT ?order ?amount WHERE { ?order ?p ?amount . ?metric_value ?q ?r }" }),
            "reserved",
        ),
        (
            json!({}),
            json!({ "parameters": { "region": { "type": "iri" } } }),
            "is a parameter",
        ),
    ] {
        let e = with(metric.clone(), def.clone()).check().unwrap_err();
        assert!(e.to_string().contains(message), "{metric} {def}: {e}");
    }
    let unknown = json!({ "query": FACTS_QUERY, "metric": { "aggregate": "sum", "grain": ["order"], "sql": "1" } });
    assert!(serde_json::from_value::<Definition>(unknown).is_err());
}

#[test]
fn compiled_queries_parse() {
    for (metric, dims) in [
        (json!({}), vec![]),
        (json!({}), vec!["region"]),
        (json!({ "fanOut": "allocate" }), vec!["category", "region"]),
        (
            json!({ "aggregate": "count", "measure": null, "fanOut": "allocate" }),
            vec!["category"],
        ),
        (json!({ "aggregate": "avg" }), vec![]),
        (json!({ "aggregate": "min" }), vec!["region"]),
    ] {
        let d = revenue(metric);
        let m = d.metric.as_ref().unwrap();
        for source in [Source::Facts, Source::View("facts")] {
            for q in [
                m.check_query(&d.query, source, &dims).unwrap(),
                m.value_query(&d.query, source, &dims, 10).unwrap(),
            ] {
                parse(&q).unwrap_or_else(|e| panic!("{e}: {q}"));
            }
        }
    }
}

#[test]
fn select_is_found_after_the_prologue() {
    for (text, at) in [
        ("SELECT * {}", Some(0)),
        ("# select\n select * {}", Some(10)),
        ("PREFIX select: <http://select/#> SELECT * {}", Some(33)),
        ("BASE <http://b/>PREFIX : <c>SELECT * {}", Some(28)),
        ("ASK {}", None),
    ] {
        assert_eq!(select_offset(text), at, "{text}");
    }
}

#[test]
fn dimensions_are_the_declared_ones() {
    let d = revenue(json!({}));
    let m = d.metric.as_ref().unwrap();
    assert_eq!(
        m.dimensions_of(&by(&["?category", "region"])).unwrap(),
        ["category", "region"]
    );
    assert_eq!(code(m.dimensions_of(&by(&["order"]))), "metric-dimension");
    assert_eq!(
        code(m.dimensions_of(&by(&["region", "region"]))),
        "metric-dimension"
    );
    assert_eq!(
        code(m.dimensions_of(&by(&["region} DROP ALL #"]))),
        "metric-dimension"
    );
}

#[test]
fn questions_match_names_and_dimensions() {
    let revenue = with(json!({}), json!({ "questions": ["How much did we sell?"] }));
    let costs = revenue_named(json!({ "aliases": ["costs", "total sales"] }));
    let ask = |q: &str| {
        match_question(q, [("revenue", &revenue), ("spend", &costs)])
            .map(|(n, d)| (n.to_string(), d))
    };
    let hit = |n: &str, d: &[&str]| Some((n.to_string(), by(d)));
    assert_eq!(ask("Revenue"), hit("revenue", &[]));
    assert_eq!(ask("What is the net_revenue?"), hit("revenue", &[]));
    assert_eq!(ask("what's the revenue"), hit("revenue", &[]));
    assert_eq!(ask("how much did we sell"), hit("revenue", &[]));
    assert_eq!(
        ask("Show me net revenue by region and category."),
        hit("revenue", &["region", "category"])
    );
    assert_eq!(ask("costs by region"), hit("spend", &["region"]));
    // two metrics have the alias, and none has the dimension or the rest of the words
    assert_eq!(ask("total sales"), None);
    assert_eq!(ask("revenue by order"), None);
    assert_eq!(ask("revenue by region and region"), None);
    assert_eq!(ask("revenue of Acme"), None);
    assert_eq!(ask("why did revenue fall"), None);
}

fn revenue_named(metric: Value) -> Definition {
    revenue(metric)
}

fn change(author: &str) -> Change {
    Change {
        author: Some(author.into()),
        ..Default::default()
    }
}

#[test]
fn the_newest_approved_version_runs() {
    let c = Catalog::open(None).unwrap();
    let put = |m: Value| c.put("revenue", revenue(m), Change::default(), Viewer::TRUSTED);
    let version = || {
        c.approved_metric("revenue", Viewer::TRUSTED)
            .map(|s| s.version.version)
    };
    assert_eq!(code(version()), "not-found");
    put(json!({})).unwrap();
    assert_eq!(code(version()), "metric-not-approved");
    put(json!({ "status": "approved" })).unwrap();
    assert_eq!(version().unwrap(), 2);
    // a pending draft changes no answer
    put(json!({ "unit": "USD" })).unwrap();
    assert_eq!(version().unwrap(), 2);
    put(json!({ "unit": "USD", "status": "approved" })).unwrap();
    assert_eq!(version().unwrap(), 4);
    put(json!({ "unit": "USD", "status": "deprecated" })).unwrap();
    assert_eq!(code(version()), "metric-deprecated");
}

#[test]
fn an_independent_review_needs_a_second_author() {
    let c = Catalog::open(None).unwrap();
    let put = |m: Value, who: Change| c.put("revenue", revenue(m), who, Viewer::TRUSTED);
    let draft = json!({ "review": "independent" });
    let approved = json!({ "review": "independent", "status": "approved" });
    // nothing to review yet
    assert_eq!(code(put(approved.clone(), change("ann"))), "metric-review");
    put(draft, change("ann")).unwrap();
    // the author, nobody, and another definition than the draft
    assert_eq!(code(put(approved.clone(), change("ann"))), "metric-review");
    assert_eq!(
        code(put(approved.clone(), Change::default())),
        "metric-review"
    );
    assert_eq!(
        code(put(
            json!({ "review": "independent", "status": "approved", "unit": "USD" }),
            change("bo")
        )),
        "metric-review"
    );
    // dropping the policy with the approval does not avoid it
    assert_eq!(
        code(put(json!({ "status": "approved" }), change("ann"))),
        "metric-review"
    );
    put(approved, change("bo")).unwrap();
    assert_eq!(
        c.approved_metric("revenue", Viewer::TRUSTED)
            .unwrap()
            .version
            .version,
        2
    );
}

#[test]
fn an_independent_review_compares_accounts() {
    let c = Catalog::open(None).unwrap();
    let admin = Viewer {
        name: Some("token:tok_1"),
        admin: true,
        owner: None,
        trusted: false,
    };
    let put = |m: Value, author: &str, account: Option<&str>| {
        c.put_by(
            "revenue",
            revenue(m),
            change(author),
            admin,
            account.map(str::to_string),
        )
    };
    let draft = json!({ "review": "independent" });
    let approved = json!({ "review": "independent", "status": "approved" });
    // two credentials of one account have different author names
    put(draft.clone(), "tok_1", Some("user:ann")).unwrap();
    for (author, account) in [
        ("tok_2", Some("user:ann")),
        ("ann", Some("user:ann")),
        ("tok_3", None),
    ] {
        assert_eq!(
            code(put(approved.clone(), author, account)),
            "metric-review",
            "{author}"
        );
    }
    // a name that is not backed by an account does not count for an untrusted caller
    assert_eq!(
        code(c.put("revenue", revenue(approved.clone()), change("bo"), admin)),
        "metric-review"
    );
    let saved = put(approved.clone(), "tok_1", Some("user:bo")).unwrap();
    assert_eq!(saved.stored.version.version, 2);
    // a draft of a caller without an account has nobody to be independent of
    let c = Catalog::open(None).unwrap();
    c.put("revenue", revenue(draft), change("cfg"), admin)
        .unwrap();
    assert_eq!(
        code(c.put_by(
            "revenue",
            revenue(approved),
            change("bo"),
            admin,
            Some("user:bo".into())
        )),
        "metric-review"
    );
}

#[test]
fn facts_that_can_change_between_evaluations_are_refused() {
    let query = |body: &str| {
        with(
            json!({ "dimensions": null }),
            json!({ "query": format!(
                "PREFIX ex: <http://ex.org/> SELECT ?order ?amount WHERE {{ ?order ex:amount ?a {body} }}"
            ) }),
        )
    };
    for body in [
        "BIND(RAND() AS ?amount)",
        "BIND(IF(RAND() < 0.5, ?a, 0) AS ?amount)",
        "BIND(SECONDS(NOW()) AS ?amount)",
        "BIND(?a AS ?amount) FILTER(STRLEN(STRUUID()) > 0)",
        "BIND(?a AS ?amount) BIND(UUID() AS ?u)",
        "BIND(?a AS ?amount) BIND(BNODE() AS ?b)",
        "BIND(?a AS ?amount) FILTER EXISTS { ?order ex:until ?t FILTER(?t > NOW()) }",
        "BIND(?a AS ?amount) MINUS { ?order ex:x ?x FILTER(RAND() < 0.5) }",
        "{ SELECT ?order (?r AS ?amount) WHERE { ?order ex:b ?b BIND(RAND() AS ?r) } }",
        "{ SELECT ?order ?amount WHERE { ?order ex:b ?amount } LIMIT 5 }",
        "{ SELECT ?order (SAMPLE(?b) AS ?amount) WHERE { ?order ex:b ?b } GROUP BY ?order }",
        "BIND(<http://ex.org/fn>(?a) AS ?amount)",
        "BIND(<http://jena.apache.org/ARQ/function#now>() AS ?amount)",
    ] {
        let e = query(body).check().unwrap_err();
        assert!(e.to_string().contains("the same facts"), "{body}: {e}");
    }
    for body in [
        "BIND(ABS(?a) AS ?amount)",
        "BIND(?a AS ?amount) FILTER NOT EXISTS { ?order ex:void true }",
        "{ SELECT ?order (COUNT(?l) AS ?amount) WHERE { ?order ex:line ?l } GROUP BY ?order }",
    ] {
        query(body)
            .check()
            .unwrap_or_else(|e| panic!("{body}: {e}"));
    }
}
