//! In-process tests of the ontology routes; the caller's grants are tested in
//! `router_tests::auth::ontology`.

use crate::router;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const DATA: &str = "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology ; rdfs:label \"Teaching\" .
:Professor a owl:Class . :Course a owl:Class . :Person a owl:Class .
:teaches a owl:ObjectProperty .
:Professor rdfs:subClassOf :Person ,
    [ a owl:Restriction ; owl:onProperty :teaches ; owl:someValuesFrom :Course ] .
:ada a :Professor ; :teaches :logic .
";

struct Server {
    _dir: tempfile::TempDir,
    _state: Arc<AppState>,
    app: Router,
}

fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let ds = state.attach("t", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        _state: state,
        app,
    }
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.text()))
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn send(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, "GET", uri, &[], "").await
}

async fn post(app: &Router, uri: &str, body: J) -> Resp {
    send(
        app,
        "POST",
        uri,
        &[(header::CONTENT_TYPE.as_str(), "application/json")],
        &body.to_string(),
    )
    .await
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn sub(a: &str, b: J) -> J {
    json!({"type": "SubClassOf", "subClass": a, "superClass": b})
}

#[tokio::test]
async fn the_summary_counts_the_terminology() {
    let s = server();
    let r = get(&s.app, "/api/v1/datasets/t/ontology").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["header"]["iri"], "http://ex.org/o");
    assert_eq!(
        j["header"]["annotations"][0],
        "Annotation(rdfs:label \"Teaching\")"
    );
    assert_eq!(j["axioms"]["SubClassOf"], 2);
    assert_eq!(j["entities"]["Class"], 3);
    assert_eq!(j["unmapped"], 0);
    assert_eq!(j["graphs"], json!(["default"]));
    assert_eq!(j["mode"], "lenient");
    let tag = r.headers[header::ETAG].to_str().unwrap();
    assert!(tag.ends_with(":owl\""), "{tag}");
    // a parameter that does not parse is a 400
    let r = get(&s.app, "/api/v1/datasets/t/ontology?mode=loose").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = get(&s.app, "/api/v1/datasets/missing/ontology").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// Roadmap item 735: `view=head` answers the summary's header, entity counts, graphs
/// and imports without the axiom counts, under its own tag, which an edit can name.
#[tokio::test]
async fn the_summary_head_answers_the_header_and_counts() {
    let s = server();
    let full = get(&s.app, "/api/v1/datasets/t/ontology").await.json();
    let r = get(&s.app, "/api/v1/datasets/t/ontology?view=head").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["view"], "head");
    for k in [
        "dataset", "commit", "mode", "graphs", "imports", "warnings", "header", "entities",
        "closure",
    ] {
        assert_eq!(j[k], full[k], "{k}");
    }
    for k in [
        "axioms",
        "axiomCount",
        "triples",
        "unmapped",
        "diagnostics",
        "cached",
    ] {
        assert!(j.get(k).is_none(), "{k}");
    }
    let tag = r.headers[header::ETAG].to_str().unwrap().to_string();
    assert!(tag.ends_with(":owl-head\""), "{tag}");
    assert_eq!(
        r.headers["sparkles-commit"],
        full["commit"].to_string().as_str()
    );
    let r = send(
        &s.app,
        "GET",
        "/api/v1/datasets/t/ontology?view=head",
        &[("if-none-match", &tag)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    let r = get(&s.app, "/api/v1/datasets/t/ontology?view=full").await;
    assert_eq!(r.json()["axioms"], full["axioms"]);
    for bad in [
        "/api/v1/datasets/t/ontology?view=light",
        "/api/v1/datasets/t/ontology?view=head&metrics=true",
    ] {
        assert_eq!(
            get(&s.app, bad).await.status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    // an edit's If-Match can name the head's tag
    let body = json!({"add": [sub("http://ex.org/A", json!("http://ex.org/B"))]}).to_string();
    let ct = (header::CONTENT_TYPE.as_str(), "application/json");
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &tag)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &tag)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
}

#[tokio::test]
async fn assertion_pages_refuse_compaction_across_the_hundred_row_boundary() {
    check_assertion_pages_after_compaction("default", 126).await;
}

#[tokio::test]
async fn warm_named_graph_pages_recover_all_assertions_after_compaction() {
    check_assertion_pages_after_compaction("urn:faculty", 125).await;
}

async fn check_assertion_pages_after_compaction(graph: &str, expected_count: usize) {
    use sparkles::store::{CompactOptions, PartialMode};
    use std::collections::BTreeSet;

    let s = persistent();
    let ds = s._state.get("h").unwrap();
    let name = if graph == "default" {
        oxrdf::GraphName::DefaultGraph
    } else {
        oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new(graph).unwrap())
    };
    // Insert in reverse lexical order into the delta. Full compaction
    // remaps the subjects into sorted base vocabulary order.
    ds.dataset
        .transaction(|tx| {
            for i in (0..125).rev() {
                tx.insert(
                    oxrdf::Quad::new(
                        oxrdf::NamedNode::new(format!("http://ex.org/i{i:03}")).unwrap(),
                        oxrdf::vocab::rdf::TYPE,
                        oxrdf::NamedNode::new("http://ex.org/Professor").unwrap(),
                        name.clone(),
                    )
                    .as_ref(),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let graph_id = || ds.dataset.snapshot().lookup_iri(graph).unwrap();
    let old_id = (graph != "default").then(graph_id);
    let summary_path = format!("/api/v1/datasets/h/ontology?graph={graph}");
    let summary = get(&s.app, &summary_path).await;
    assert_eq!(get(&s.app, &summary_path).await.json()["cached"], true);
    let tag = summary.headers[header::ETAG].to_str().unwrap();
    let headers = [("if-match", tag)];
    let path =
        format!("/api/v1/datasets/h/ontology/axioms?graph={graph}&assertions=true&limit=100");
    let first = send(&s.app, "GET", &path, &headers, "").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.json()["next"], 100);
    let token = first.headers["sparkles-ontology-generation"]
        .to_str()
        .unwrap();
    let next = |token: &str| format!("{path}&offset=100&pageGeneration={token}");
    let before = send(&s.app, "GET", &next(token), &headers, "").await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.text());

    ds.store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
    if let Some(old) = old_id {
        assert_ne!(
            graph_id(),
            old,
            "full compaction must remap the named graph"
        );
    }
    let stale = send(&s.app, "GET", &next(token), &headers, "").await;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.text()
    );

    // Restarting at zero recovers every assertion. Mixing the original
    // first page with the new tail would actually have lost assertions.
    assert_eq!(get(&s.app, &summary_path).await.headers[header::ETAG], tag);
    let fresh = send(&s.app, "GET", &path, &headers, "").await;
    let new_token = fresh.headers["sparkles-ontology-generation"]
        .to_str()
        .unwrap();
    assert_ne!(new_token, token);
    let after = send(&s.app, "GET", &next(new_token), &headers, "").await;
    assert_eq!(after.status, StatusCode::OK, "{}", after.text());
    assert!(after.json()["next"].is_null());
    let assertions = |a: &Resp, b: &Resp| {
        let mut seen = BTreeSet::new();
        for page in [a, b] {
            for row in page.json()["axioms"].as_array().unwrap() {
                if row["type"] == "ClassAssertion" {
                    seen.insert(row["ofn"].as_str().unwrap().to_owned());
                }
            }
        }
        seen
    };
    let expected = assertions(&first, &before);
    assert_eq!(expected.len(), expected_count);
    assert_ne!(assertions(&first, &after), expected);
    assert_eq!(assertions(&fresh, &after), expected);
}

#[tokio::test]
async fn axioms_page_and_filter() {
    let s = server();
    let r = get(&s.app, "/api/v1/datasets/t/ontology/axioms?type=SubClassOf").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["total"], 2);
    let ofn: Vec<&str> = j["axioms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["ofn"].as_str().unwrap())
        .collect();
    assert!(
        ofn.contains(&"SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))"),
        "{ofn:?}"
    );
    assert_eq!(j["axioms"][0]["graph"], "default");
    // pages
    let j = get(&s.app, "/api/v1/datasets/t/ontology/axioms?limit=3")
        .await
        .json();
    assert_eq!(j["axioms"].as_array().unwrap().len(), 3);
    assert_eq!(j["next"], 3);
    let total = j["total"].as_u64().unwrap();
    let j = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/axioms?limit=3&offset={}",
            total - 1
        ),
    )
    .await
    .json();
    assert_eq!(j["axioms"].as_array().unwrap().len(), 1);
    assert!(j["next"].is_null());
    // about an entity, with the assertions the store holds
    let about = enc("http://ex.org/ada");
    let j = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/axioms?about={about}&assertions=true"),
    )
    .await
    .json();
    assert_eq!(j["total"], 2, "{j}");
    let unknown = enc("http://ex.org/nobody");
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/axioms?about={unknown}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // the functional-style document
    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?format=ofn&type=SubClassOf",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let text = r.text();
    assert!(text.contains("Ontology(<http://ex.org/o>"), "{text}");
    assert!(text.contains("SubClassOf(:Professor :Person)"), "{text}");
    assert!(
        get(&s.app, "/api/v1/datasets/t/ontology/axioms?type=Nope")
            .await
            .status
            == StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn checks_report_each_profile() {
    let s = server();
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/check",
        json!({"profiles": ["el", "ql", "rl", "dl"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let conforms: Vec<bool> = j["reports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["conforms"].as_bool().unwrap())
        .collect();
    assert_eq!(conforms, [true, true, false, true]);
    assert_eq!(j["conforms"], false);
    let rl = &j["reports"][2];
    assert_eq!(rl["profile"], "rl");
    assert!(
        rl["violations"][0]["rule"]
            .as_str()
            .unwrap()
            .contains("§4.2"),
        "{rl}"
    );
    assert!(
        rl["violations"][0]["axiom"]
            .as_str()
            .unwrap()
            .starts_with("SubClassOf(")
    );
    // the default is DL; a strict read refuses the undeclared individuals' property
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/check",
        json!({"mode": "strict"}),
    )
    .await;
    assert_eq!(r.json()["reports"].as_array().unwrap().len(), 1);
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/check",
        json!({"profiles": ["xl"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/check",
        json!({"nonsense": 1}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn edits_add_and_remove_axioms() {
    let s = server();
    let added = sub("http://ex.org/Lecturer", json!("http://ex.org/Person"));
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"add": [added]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["added"], 2, "{j}");
    assert_eq!(j["declared"], json!(["Class(:Lecturer)"]));
    assert!(r.headers.contains_key("sparkles-commit"), "{:?}", r.headers);
    let j = get(&s.app, "/api/v1/datasets/t/ontology/axioms?type=SubClassOf")
        .await
        .json();
    assert_eq!(j["total"], 3);
    // the restriction goes with its axiom
    let restriction = sub(
        "http://ex.org/Professor",
        json!({"type": "ObjectSomeValuesFrom", "property": "http://ex.org/teaches", "class": "http://ex.org/Course"}),
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"remove": [restriction, added]}),
    )
    .await;
    let j = r.json();
    assert_eq!(
        (j["removed"].as_u64(), j["deleted"].as_u64()),
        (Some(2), Some(5)),
        "{j}"
    );
    let j = get(&s.app, "/api/v1/datasets/t/ontology").await.json();
    assert_eq!(j["axioms"]["SubClassOf"], 1);
    assert_eq!(j["unmapped"], 0);
    // removing what is not there is not an error
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"remove": [sub("http://ex.org/A", json!("http://ex.org/B"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["absent"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn edits_refuse_bad_axioms_and_stale_tags() {
    let s = server();
    let bad = json!({"type": "DisjointClasses", "classes": ["http://ex.org/A"]});
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"add": [bad]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-axiom");
    let r = post(&s.app, "/api/v1/datasets/t/ontology/axioms", json!({})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // If-Match names the summary's commit
    let tag = get(&s.app, "/api/v1/datasets/t/ontology").await.headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let body = json!({"add": [sub("http://ex.org/A", json!("http://ex.org/B"))]}).to_string();
    let ct = (header::CONTENT_TYPE.as_str(), "application/json");
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &tag)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &tag)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
}

#[tokio::test]
async fn a_dry_run_commits_nothing() {
    let s = server();
    let body = json!({"add": [sub("http://ex.org/A", json!("http://ex.org/B"))]});
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?dryRun=true",
        body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = get(&s.app, "/api/v1/datasets/t/ontology/axioms?type=SubClassOf")
        .await
        .json();
    assert_eq!(j["total"], 2);
}

/// A server with a persistent dataset `h`, whose history a diff reads, loaded with
/// [`DATA`].
fn persistent() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let ds = state.attach("h", DbType::Persistent, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        _state: state,
        app,
    }
}

#[tokio::test]
async fn diffs_the_axioms_of_two_commits() {
    let s = persistent();
    let start = s._state.get("h").unwrap().store.head_commit().seq;
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({
            "add": [sub("http://ex.org/Course", json!("http://www.w3.org/2002/07/owl#Thing"))],
            "remove": [sub("http://ex.org/Professor", json!("http://ex.org/Person"))],
        }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/diff?from={start}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["from"], start);
    assert_eq!(j["addedCount"], 1, "{j}");
    assert_eq!(j["removedCount"], 1, "{j}");
    assert!(
        j["added"][0]["ofn"].as_str().unwrap().contains("Course"),
        "{j}"
    );
    assert_eq!(j["added"][0]["type"], "SubClassOf");
    assert_eq!(j["truncated"], false);
    // as lines, in the other order
    let head = s._state.get("h").unwrap().store.head_commit().seq;
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/diff?from={head}&to={start}&format=text"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let t = r.text();
    assert!(
        t.lines()
            .any(|l| l.starts_with("- ") && l.contains("Course")),
        "{t}"
    );
    assert!(
        t.lines()
            .any(|l| l.starts_with("+ ") && l.contains("Person")),
        "{t}"
    );
    // assertions come from the changed triples
    s._state
        .get("h")
        .unwrap()
        .dataset
        .update("INSERT DATA { <http://ex.org/bob> a <http://ex.org/Professor> }")
        .unwrap();
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/diff?from={head}&assertions=true"),
    )
    .await;
    let j = r.json();
    assert_eq!(j["addedCount"], 1, "{j}");
    assert_eq!(j["added"][0]["type"], "ClassAssertion", "{j}");
    // from is required and at does not apply
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/ontology/diff").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(
            &s.app,
            &format!("/api/v1/datasets/h/ontology/diff?from={start}&at={start}")
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn an_entity_diff_keeps_the_axioms_that_mention_it() {
    let s = persistent();
    let start = s._state.get("h").unwrap().store.head_commit().seq;
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({
            "add": [sub("http://ex.org/Course", json!("http://www.w3.org/2002/07/owl#Thing"))],
            "remove": [sub("http://ex.org/Professor", json!("http://ex.org/Person"))],
        }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let diff = |entity: &str| {
        format!(
            "/api/v1/datasets/h/ontology/diff?from={start}&entity={}",
            enc(entity)
        )
    };
    let r = get(&s.app, &diff("http://ex.org/Course")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["entity"], "http://ex.org/Course", "{j}");
    assert_eq!(j["addedCount"], 1, "{j}");
    assert_eq!(j["removedCount"], 0, "{j}");
    // the superclass is mentioned by the removed axiom, in angle brackets too
    let r = get(&s.app, &diff("<http://ex.org/Person>")).await;
    let j = r.json();
    assert_eq!(
        (j["addedCount"].as_u64(), j["removedCount"].as_u64()),
        (Some(0), Some(1)),
        "{j}"
    );
    assert!(
        j["removed"][0]["ofn"]
            .as_str()
            .unwrap()
            .contains("Professor"),
        "{j}"
    );
    // an entity that no changed axiom mentions has an empty diff
    let j = get(&s.app, &diff("http://ex.org/Nothing")).await.json();
    assert_eq!(
        (j["addedCount"].as_u64(), j["removedCount"].as_u64()),
        (Some(0), Some(0)),
        "{j}"
    );
    // as lines too
    let t = get(
        &s.app,
        &format!("{}&format=text", diff("http://ex.org/Course")),
    )
    .await
    .text();
    assert_eq!(t.lines().count(), 1, "{t}");
    assert!(t.starts_with("+ ") && t.contains("Course"), "{t}");
    assert_eq!(
        get(&s.app, &diff("not an iri")).await.status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn graph_store_writes_take_functional_syntax() {
    let s = server();
    let body = "Prefix(:=<http://ex.org/>)
Ontology(<http://ex.org/g-onto>
  Declaration(Class(:Lecture))
  SubClassOf(:Lecture ObjectSomeValuesFrom(:teaches :Course))
)";
    let r = send(
        &s.app,
        "PUT",
        "/t/data?graph=http%3A%2F%2Fex.org%2Fg",
        &[(header::CONTENT_TYPE.as_str(), "text/owl-functional")],
        body,
    )
    .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.text());
    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?graph=http%3A%2F%2Fex.org%2Fg&type=SubClassOf",
    )
    .await;
    let j = r.json();
    assert_eq!(j["total"], 1, "{j}");
    // a syntax error is a 400 that names the position
    let r = send(
        &s.app,
        "PUT",
        "/t/data?graph=http%3A%2F%2Fex.org%2Fh",
        &[(header::CONTENT_TYPE.as_str(), "text/owl-functional")],
        "Ontology(\n SubClassOf(:A))",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("line 2"), "{}", r.text());
}

#[tokio::test]
async fn inferred_views_say_what_they_read() {
    let s = server();
    // without a materialization the view reads the asserted axioms and says so
    let r = get(&s.app, "/api/v1/datasets/t/ontology?inferences=true").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inferences"], json!({"included": false}));
    assert!(
        get(&s.app, "/api/v1/datasets/t/ontology")
            .await
            .json()
            .get("inferences")
            .is_none()
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/check",
        json!({"inferences": true, "profiles": ["rl"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inferences"]["included"], false);
    // an edit changes the asserted axioms only
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?inferences=true",
        json!({"add": [sub("http://ex.org/Course", json!("http://ex.org/Thing"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn entity_routes_answer_the_accessors() {
    let s = server();
    let r = get(&s.app, "/api/v1/datasets/t/ontology/entities?kind=Class").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["total"], 3, "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/t/ontology/entities?kind=Thing").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let prof = enc("http://ex.org/Professor");
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/entity?iri={prof}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["kinds"], json!(["Class"]));
    assert_eq!(
        j["class"]["superClasses"].as_array().unwrap().len(),
        2,
        "{j}"
    );
    assert_eq!(j["class"]["instances"], json!([]));
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/entity?iri={prof}&assertions=true"),
    )
    .await;
    assert_eq!(
        r.json()["class"]["instances"][0]["expression"],
        "http://ex.org/ada"
    );
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/entity?iri={}&assertions=true",
            enc("http://ex.org/ada")
        ),
    )
    .await;
    // an individual that only the stored assertions use is found by them
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["kinds"], json!(["NamedIndividual"]), "{j}");
    assert_eq!(
        j["namedIndividual"]["types"][0]["expression"],
        "http://ex.org/Professor"
    );
    assert_eq!(
        j["namedIndividual"]["assertions"][0]["type"],
        "ObjectPropertyAssertion"
    );
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/entity?iri={}",
            enc("http://ex.org/nobody")
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/entity?iri={prof}&kind=ObjectProperty"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/t/ontology/entity").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn classify_answers_the_taxonomy_and_writes_it() {
    let s = server();
    // the default reads the assertions about :ada with the terminology, and is complete
    let all = post(&s.app, "/api/v1/datasets/t/ontology/classify", json!({}))
        .await
        .json();
    assert_eq!(
        (
            all["complete"].as_bool(),
            all["consistency"].as_str(),
            all["excluded"].as_array().map(Vec::len),
            all["classificationSource"]["producer"]["assertions"].as_bool(),
        ),
        (Some(true), Some("consistent"), Some(0), Some(true)),
        "{all}"
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": false, "about": "http://ex.org/Professor", "nodes": true, "limit": 2}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.headers.contains_key("sparkles-commit"), "{:?}", r.headers);
    let j = r.json();
    // the terminology alone leaves out the assertions about :ada, which a run with the
    // assertions reads
    assert_eq!(
        (
            j["consistent"].as_bool(),
            j["complete"].as_bool(),
            j["completeForTaken"].as_bool(),
            j["consistency"].as_str(),
        ),
        (Some(true), Some(false), Some(true), Some("unknown")),
        "{j}"
    );
    assert_eq!(j["excluded"][0]["rule"], "assertion-not-read", "{j}");
    let query = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?assertions=false",
        json!({}),
    )
    .await
    .json();
    assert_eq!(
        query["excluded"][0]["rule"], "assertion-not-read",
        "{query}"
    );
    let with_assertions = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true}),
    )
    .await
    .json();
    assert_eq!(
        (
            with_assertions["complete"].as_bool(),
            with_assertions["consistency"].as_str(),
        ),
        (Some(true), Some("consistent")),
        "{with_assertions}"
    );
    assert_eq!(j["nodes"].as_array().unwrap().len(), 2, "{j}");
    assert_eq!(j["next"], 2, "{j}");
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&json!("http://ex.org/Person")),
        "{j}"
    );
    // both the terminology-only slot and the default assertion-inclusive slot are kept
    // and reused independently
    let j = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": false}),
    )
    .await
    .json();
    assert_eq!(j["reused"], true, "{j}");
    let j = post(&s.app, "/api/v1/datasets/t/ontology/classify", json!({}))
        .await
        .json();
    assert_eq!(j["reused"], true, "{j}");
    // a class the ontology does not mention, a member the route does not take, inferences
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"about": "http://ex.org/Nobody"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"profiles": ["el"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"inferences": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // the taxonomy in functional-style syntax
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?format=ofn",
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/owl-functional"),
        "{:?}",
        r.headers
    );
    assert!(
        r.text().lines().any(|l| l.starts_with("SubClassOf(")
            && l.contains("Professor")
            && l.contains("Person")),
        "{}",
        r.text()
    );
    // the functional-style form answers a classification without a write
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?format=ofn",
        json!({"target": "http://ex.org/tax"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // a write commits the taxonomy to the target graph, and a dry run commits nothing
    let body = json!({"target": "http://ex.org/tax", "message": "classified"});
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?dryRun=true",
        body.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?graph=http%3A%2F%2Fex.org%2Ftax",
    )
    .await
    .json();
    assert_eq!(j["total"], 0, "{j}");
    let r = post(&s.app, "/api/v1/datasets/t/ontology/classify", body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["written"]["committed"], true, "{}", r.text());
    let j = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?type=SubClassOf&graph=http%3A%2F%2Fex.org%2Ftax",
    )
    .await
    .json();
    assert!(j["total"].as_u64().unwrap() >= 1, "{j}");
}

#[tokio::test]
async fn kept_classification_get_is_fresh_read_only_and_pins_pages() {
    let s = server();
    let uri = "/api/v1/datasets/t/ontology/classification";
    let first = get(&s.app, uri).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.headers[header::CACHE_CONTROL], "no-store");
    assert!(!first.headers.contains_key(header::ETAG));
    assert_eq!(first.json()["status"], "unavailable");
    assert_eq!(first.json()["result"], J::Null);
    // the dataset keeps the classification of the terminology alone
    let classified = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": false}),
    )
    .await;
    assert_eq!(classified.status, StatusCode::OK, "{}", classified.text());
    // A read miss must not have warmed the classifier. Availability changes
    // without a commit and must not be hidden by conditional GET.
    assert_eq!(classified.json()["reused"], false);
    let read = send(&s.app, "GET", uri, &[("if-none-match", "*")], "").await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    assert_eq!(read.headers[header::CACHE_CONTROL], "no-store");
    let j = read.json();
    assert_eq!(j["status"], "available");
    // the fixture holds assertions that a terminology-only run does not read
    assert_eq!(j["outcome"]["consistency"], "unknown");
    assert_eq!(j["outcome"]["complete"], false);
    assert_eq!(j["outcome"]["excludedCount"], 1);
    let pin = format!(
        "at=commit:{}&resultId={}",
        j["commit"],
        j["result"]["resultId"].as_str().unwrap()
    );
    let parents = get(
        &s.app,
        &format!(
            "{uri}?{pin}&part=parents&about={}&limit=1",
            enc("http://ex.org/Professor")
        ),
    )
    .await;
    assert_eq!(parents.status, StatusCode::OK, "{}", parents.text());
    assert_eq!(parents.json()["outcome"]["partial"], false);
    assert_eq!(parents.json()["entity"]["present"], true);
    assert_eq!(parents.json()["entity"]["incomplete"], true);
    assert_eq!(
        parents.json()["page"]["items"][0]["iri"],
        "http://ex.org/Person"
    );
    let clause = format!(
        "{uri}?{pin}&part=parents&about={}&limit=1&justify={}",
        enc("http://ex.org/Professor"),
        enc("http://ex.org/Person")
    );
    let support = get(&s.app, &clause).await;
    assert_eq!(support.status, StatusCode::OK, "{}", support.text());
    assert_eq!(
        support.json()["result"]["resultId"],
        j["result"]["resultId"]
    );
    assert!(
        !support.json()["justification"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_ne!(
        get(&s.app, &clause.replace("Person", "Other")).await.status,
        StatusCode::OK
    );
    let sources = get(&s.app, &format!("{uri}?{pin}&part=sources&limit=1")).await;
    assert_eq!(sources.json()["page"]["items"][0]["kind"], "requestedGraph");
    let next = sources.json()["page"]["nextOffset"].as_u64().unwrap();
    let tail = get(
        &s.app,
        &format!("{uri}?{pin}&part=sources&limit=1&offset={next}"),
    )
    .await;
    assert_eq!(tail.status, StatusCode::OK, "{}", tail.text());
    assert_eq!(tail.json()["page"]["items"][0]["kind"], "resolvedGraph");
    assert_eq!(tail.json()["result"]["resultId"], j["result"]["resultId"]);
    let missing = get(
        &s.app,
        &format!("{uri}?about={}", enc("http://ex.org/Missing")),
    )
    .await;
    assert_eq!(missing.json()["entity"]["present"], false);
    assert!(missing.json()["entity"]["incomplete"].is_null());
}

#[tokio::test]
async fn kept_classification_http_selectors_refuse_ambiguous_or_computing_inputs() {
    let s = server();
    let dataset = crate::dataset(&s._state, "t").unwrap_or_else(|_| panic!("fixture dataset"));
    let head = dataset.store.snapshot().commit;
    for query in [
        "inferences=false",
        "assertions=maybe",
        "assertions=true&assertions=false",
        "partial=false",
        "part=status&part=status",
        "limit=0",
        "limit=18446744073709551616",
        "offset=1&part=sources",
        "part=parents",
        "resultId=bogus",
        "unknown=x",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/classification?{query}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.text());
        assert_eq!(r.headers[header::CACHE_CONTROL], "no-store");
    }
    let ct = [(header::CONTENT_TYPE.as_str(), "application/json")];
    for (query, body) in [
        (
            "?nodes=ture",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?assertions=maybe",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?partial=maybe",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?inferences=maybe",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?projection=frame&imports=false&imports=true",
            r#"{"about":"http://ex.org/Professor"}"#,
        ),
        (
            "?imports=false",
            r#"{"projection":"frame","imports":true,"about":"http://ex.org/Professor"}"#,
        ),
        (
            "?mode=strict",
            r#"{"projection":"frame","mode":"lenient","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?assertions=false&assertions=false",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?inferences=false&inferences=false",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?unknown=ignored",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?graph=urn:query",
            r#"{"projection":"frame","graph":"urn:body","about":"http://ex.org/Professor"}"#,
        ),
        ("", "null"),
        (
            "",
            r#"{"projection":"frame","projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "?projection=frame",
            r#"{"about":"http://ex.org/Professor","limit":1,"limit":2}"#,
        ),
        (
            "?projection=frame&projection=frame",
            r#"{"about":"http://ex.org/Professor"}"#,
        ),
        (
            "?projection=frame",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
        (
            "",
            r#"{"projection":"unknown","about":"http://ex.org/Professor"}"#,
        ),
        (
            "",
            r#"{"projection":"frame","about":"http://ex.org/Professor","nodes":true}"#,
        ),
        (
            "",
            r#"{"projection":"frame","about":"http://ex.org/Professor","target":"http://ex.org/out"}"#,
        ),
        (
            "?format=ofn",
            r#"{"projection":"frame","about":"http://ex.org/Professor"}"#,
        ),
    ] {
        let r = send(
            &s.app,
            "POST",
            &format!("/api/v1/datasets/t/ontology/classify{query}"),
            &ct,
            body,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::BAD_REQUEST,
            "{query} {body}: {}",
            r.text()
        );
    }
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology/classification")
            .await
            .json()["status"],
        "unavailable"
    );
    assert_eq!(dataset.store.snapshot().commit, head);
    assert!(
        !dataset
            .dataset
            .ontology()
            .open(&Default::default(), &Default::default())
            .unwrap()
            .cached,
        "invalid selectors must not map or warm the ontology"
    );
    // the dataset keeps the classification of the terminology alone
    let r = post(&s.app, "/api/v1/datasets/t/ontology/classify", json!({"projection":"frame", "about":"http://ex.org/Professor", "nodes":false,"offset":0,"target":null,"limit":1,"lang":["en"],"assertions":false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert!(j.get("nodes").is_none() && j.get("class").is_none(), "{j}");
    assert_eq!(
        j["frame"]["parents"]["items"][0]["iri"],
        "http://ex.org/Person"
    );
    assert_eq!(j["frame"]["retention"]["kept"], true);
}

#[tokio::test]
async fn kept_classification_http_branch_and_retained_history_are_exact() {
    let s = persistent();
    let ds = crate::dataset(&s._state, "h").unwrap_or_else(|_| panic!("fixture dataset"));
    ds.dataset
        .store()
        .create_branch("kept-dev", &Default::default())
        .unwrap();
    // the dataset keeps the classification of the terminology alone
    let run = post(
        &s.app,
        "/api/v1/datasets/h/ontology/classify?branch=kept-dev",
        json!({"assertions": false}),
    )
    .await;
    assert_eq!(run.status, StatusCode::OK, "{}", run.text());
    let read = get(
        &s.app,
        "/api/v1/datasets/h/ontology/classification?branch=kept-dev",
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    assert_eq!(read.headers["sparkles-branch"], "kept-dev");
    let j = read.json();
    assert_eq!(j["status"], "available");
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/ontology/classification")
            .await
            .json()["status"],
        "unavailable"
    );
    let edit = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms?branch=kept-dev",
        json!({"add":[sub("http://ex.org/Lecturer", json!("http://ex.org/Person"))]}),
    )
    .await;
    assert_eq!(edit.status, StatusCode::OK, "{}", edit.text());
    let current = get(
        &s.app,
        "/api/v1/datasets/h/ontology/classification?branch=kept-dev",
    )
    .await;
    assert_eq!(current.json()["status"], "mismatch");
    let pinned = get(
        &s.app,
        &format!(
            "/api/v1/datasets/h/ontology/classification?branch=kept-dev&at=commit:{}&resultId={}",
            j["commit"],
            j["result"]["resultId"].as_str().unwrap()
        ),
    )
    .await;
    assert_eq!(pinned.status, StatusCode::OK, "{}", pinned.text());
    assert_eq!(pinned.json()["status"], "available");
    assert_eq!(pinned.json()["result"], j["result"]);
    let selection = format!(
        "classification=kept&branch=kept-dev&at=commit:{}&resultId={}",
        j["commit"],
        j["result"]["resultId"].as_str().unwrap()
    );
    let iri = enc("http://ex.org/Professor");
    let entity = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/entity?kind=Class&iri={iri}&{selection}"),
    )
    .await;
    let axioms = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/axioms?about={iri}&{selection}"),
    )
    .await;
    for r in [&entity, &axioms] {
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(r.json()["commit"], j["commit"]);
        assert!(!r.text().contains("Lecturer"), "{}", r.text());
    }
    assert_eq!(entity.json()["classification"]["result"], j["result"]);
    assert_eq!(axioms.json()["result"], j["result"]);
}

/// `at` classifies the state that the UI's Classify actions pin, without replacing the
/// result kept for the head, and a taxonomy cannot be written from a past state.
#[tokio::test]
async fn classifies_a_past_commit_and_refuses_to_write_from_one() {
    let s = persistent();
    let store = &s._state.get("h").unwrap().store;
    let past = store.head_commit().seq;
    let edit = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({"add":[sub("http://ex.org/Lecturer", json!("http://ex.org/Person"))]}),
    )
    .await;
    assert_eq!(edit.status, StatusCode::OK, "{}", edit.text());
    let head = store.head_commit().seq;
    assert!(head > past);
    let classify = "/api/v1/datasets/h/ontology/classify";
    let nodes = json!({"assertions": false, "nodes": true});
    let now = post(&s.app, classify, nodes.clone()).await;
    assert_eq!(now.status, StatusCode::OK, "{}", now.text());
    assert_eq!(now.json()["commit"], head);
    assert!(now.text().contains("Lecturer"), "{}", now.text());

    let pinned = format!("{classify}?at=commit:{past}");
    let then = post(&s.app, &pinned, nodes).await;
    assert_eq!(then.status, StatusCode::OK, "{}", then.text());
    assert_eq!(then.json()["commit"], past);
    assert_eq!(then.headers["sparkles-commit"], past.to_string().as_str());
    assert!(then.text().contains("Professor"), "{}", then.text());
    assert!(!then.text().contains("Lecturer"), "{}", then.text());
    let frame = post(
        &s.app,
        &pinned,
        json!({"projection": "frame", "about": "http://ex.org/Professor", "assertions": false}),
    )
    .await;
    assert_eq!(frame.status, StatusCode::OK, "{}", frame.text());
    assert_eq!(frame.json()["commit"], past);
    let kept = get(&s.app, "/api/v1/datasets/h/ontology/classification")
        .await
        .json();
    assert_eq!(kept["status"], "available", "{kept}");
    assert_eq!(kept["commit"], head, "{kept}");

    for query in ["", "&dryRun=true"] {
        let r = post(
            &s.app,
            &format!("{pinned}{query}"),
            json!({"target": "http://ex.org/taxonomy"}),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
        assert_eq!(r.json()["code"], "at-on-write");
    }
    assert_eq!(store.head_commit().seq, head);
}

/// Item 603's cases in Turtle, as the `sparkles` crate's tests write them: a classification
/// that the disjunctive rules take, long enough that a deadline stops it part way.
fn cases(n: usize, inconsistent: bool) -> String {
    let mut s = String::from(
        "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:r a owl:ObjectProperty . :s a owl:ObjectProperty .\n",
    );
    let some = |p: &str, c: &str| {
        format!("[ a owl:Restriction ; owl:onProperty {p} ; owl:someValuesFrom {c} ]")
    };
    for i in 0..n {
        let (b, d) = ((7 * i + 3) % n, (13 * i + 5) % n);
        s.push_str(&format!(
            ":C{i} a owl:Class ; rdfs:subClassOf [ owl:unionOf ( :B{i} :E{i} ) ] .
             :B{i} rdfs:subClassOf :K{i} , :C{b} . :E{i} rdfs:subClassOf :K{i} .
             :K{i} rdfs:subClassOf {} .
             :E{i} rdfs:subClassOf [ a owl:Restriction ;
                 owl:onProperty [ owl:inverseOf :r ] ; owl:allValuesFrom :F{d} ] .
             {} rdfs:subClassOf :G{b} .\n",
            some(":r", &format!(":C{d}")),
            some(":r", &format!(":F{i}")),
        ));
    }
    if inconsistent {
        s.push_str(&format!(
            "owl:Thing rdfs:subClassOf {} .
             :N1 rdfs:subClassOf owl:Nothing . :N2 rdfs:subClassOf :N3 . :N3 owl:disjointWith :N2 .\n",
            some(":s", "[ owl:unionOf ( :N1 :N2 ) ]"),
        ));
    }
    s
}

/// A server whose dataset `t` holds `data` in Turtle.
fn server_of(data: &str) -> Server {
    server_with_memory(data, None)
}

/// A server whose dataset `t` holds `data` in Turtle, and whose queries have a memory budget
/// of `memory` bytes in place of the default one when it is given.
fn server_with_memory(data: &str, memory: Option<u64>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    if memory.is_some() {
        st.limits.query_memory_bytes = memory;
    }
    let state = Arc::new(st);
    let ds = state.attach("t", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    if memory.is_some() {
        // A budget comes from the classifier's estimate, which leaves out reading the
        // ontology. Read it once without a budget so that the budget stops the run in
        // its saturation, as the handle's budget tests do.
        ds.dataset
            .ontology()
            .open(&Default::default(), &Default::default())
            .unwrap();
    }
    let app = router(state.clone());
    Server {
        _dir: dir,
        _state: state,
        app,
    }
}

/// The size of the cases that a debug build takes.
fn case_count() -> usize {
    if cfg!(debug_assertions) { 120 } else { 400 }
}

/// The full answer to the cases on one thread, from a server of its own, and the time of
/// the call.
async fn whole_over_http(inconsistent: bool) -> (serde_json::Value, f64) {
    let body = json!({"partial": true, "threads": 1, "limit": 10000});
    let t = std::time::Instant::now();
    let full = post(
        &server_of(&cases(case_count(), inconsistent)).app,
        "/api/v1/datasets/t/ontology/classify",
        body,
    )
    .await
    .json();
    let took = t.elapsed().as_secs_f64();
    assert_eq!(full["complete"], true, "{full}");
    assert_eq!(full["partial"], false, "{full}");
    assert_eq!(full["tier"], "disjunctive", "{full}");
    let want = if inconsistent {
        "inconsistent"
    } else {
        "consistent"
    };
    assert_eq!(full["consistency"], want, "{full}");
    assert_eq!(full["consistent"], !inconsistent, "{full}");
    (full, took)
}

/// Classifies the cases on one thread on a server of its own, which keeps a complete
/// answer for the next call, with the query string `query` and the memory budget
/// `memory`. Checks the answer against the full one and returns the consistency of a
/// partial answer, `Some(None)` for a complete one or one whose modules' pass the deadline
/// stopped, and `None` when the call ended with the status `refused`.
async fn stopped_over_http(
    inconsistent: bool,
    full: &serde_json::Value,
    query: &str,
    memory: Option<u64>,
    refused: StatusCode,
) -> Option<Option<String>> {
    let s = server_with_memory(&cases(case_count(), inconsistent), memory);
    let r = post(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/classify{query}"),
        json!({"partial": true, "threads": 1, "limit": 10000}),
    )
    .await;
    if r.status == refused {
        // a stop before the saturation fails as before: a deadline times out, and a
        // budget under the size of the ontology and its index is refused
        return None;
    }
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let want = if inconsistent {
        "inconsistent"
    } else {
        "consistent"
    };
    let j = r.json();
    assert_eq!(j["classes"], full["classes"], "{j}");
    // A deadline that stops the modules' pass after the saturation answers in full for
    // the axioms it took, with every class open and the consistency unknown. It is
    // answered but not partial.
    if j["partial"] == false && j["stats"]["coverageStopped"] == true {
        assert_eq!(j["complete"], false, "{j}");
        assert_eq!(j["consistency"], "unknown", "{j}");
        let open = j["incomplete"].as_array().unwrap();
        assert!(
            open.len() as u64 + 2 >= j["classes"].as_u64().unwrap(),
            "{j}"
        );
        return Some(None);
    }
    if j["partial"] == false {
        if j["complete"] == false {
            // a budget past the one of the disjunctive rules runs the EL rules instead,
            // whose answer leaves the disjunctive axioms out
            assert!(j["excludedCount"].as_u64() > Some(0), "{j}");
            return None;
        }
        assert_eq!(j["consistency"], want, "{j}");
        assert_eq!(j["incompleteCount"], 0, "{j}");
        return Some(None);
    }
    assert_eq!(
        j["complete"], false,
        "a partial answer is presented as complete: {j}"
    );
    let open = j["incomplete"].as_array().unwrap();
    assert_eq!(
        j["incompleteCount"].as_u64(),
        Some(open.len() as u64),
        "{j}"
    );
    let c = j["consistency"].as_str().unwrap().to_string();
    assert!(c == want || c == "unknown", "{j}");
    if c == "unknown" {
        // every class but owl:Thing and owl:Nothing is open
        assert!(
            open.len() as u64 + 2 >= j["classes"].as_u64().unwrap(),
            "{j}"
        );
    }
    Some(Some(c))
}

/// Classifies the cases over HTTP under deadlines that find the saturation, checks each
/// answer and returns the consistencies of the partial ones. The deadlines rise by 8
/// percent from 2 ms until one of them gives an answer instead of a timeout, which has
/// run out in the saturation, since that is the first part of a run that can stop with an
/// answer. The step may be longer than the saturation, so the milliseconds between the
/// last timeout and that answer are halved until they are one apart. The deadlines go on
/// until twenty have answered. A ladder fixed from the time of a full run misses a
/// saturation of some milliseconds on a loaded machine.
async fn partial_over_http(inconsistent: bool) -> Vec<String> {
    let (full, took) = whole_over_http(inconsistent).await;
    let limit = ((took * 20000.0) as u64).max(2000);
    let after = |ms: u64| ms + (ms * 8 / 100).max(1);
    let mut seen = Vec::new();
    let mut answered = 0;
    // whether a classification under a deadline of `ms` milliseconds answered
    async fn run(
        inconsistent: bool,
        full: &serde_json::Value,
        ms: u64,
        answered: &mut usize,
        seen: &mut Vec<String>,
    ) -> bool {
        let query = format!("?timeout={}", ms as f64 / 1000.0);
        let r = stopped_over_http(
            inconsistent,
            full,
            &query,
            None,
            StatusCode::REQUEST_TIMEOUT,
        )
        .await;
        if let Some(c) = &r {
            *answered += 1;
            seen.extend(c.clone());
        }
        r.is_some()
    }
    let (mut lo, mut ms) = (0, 2);
    while ms < limit && !run(inconsistent, &full, ms, &mut answered, &mut seen).await {
        lo = ms;
        ms = after(ms);
    }
    let mut hi = ms;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if run(inconsistent, &full, mid, &mut answered, &mut seen).await {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    while answered < 20 && ms < limit {
        ms = after(ms);
        run(inconsistent, &full, ms, &mut answered, &mut seen).await;
    }
    seen
}

/// Classifies the cases over HTTP under the server's memory budget, from a twentieth of
/// the full run's estimate to nearly all of it, checks each answer and returns the
/// consistencies of the partial ones. A run stops at the same place under the same budget
/// on every machine, where a deadline stops it at a place that depends on the speed of
/// the machine and its load.
async fn partial_over_http_under_budgets(inconsistent: bool) -> Vec<String> {
    let (full, _) = whole_over_http(inconsistent).await;
    let estimate = full["stats"]["estimatedBytes"].as_u64().unwrap();
    let mut seen = Vec::new();
    let mut lo = 0u64;
    let mut hi = estimate;
    for k in 1..20 {
        let budget = estimate * k / 20;
        let r = stopped_over_http(
            inconsistent,
            &full,
            "",
            Some(budget),
            StatusCode::INSUFFICIENT_STORAGE,
        )
        .await;
        match r {
            None => lo = lo.max(budget),
            Some(c) => {
                hi = hi.min(budget);
                seen.extend(c);
            }
        }
    }
    // If the 5% grid stepped across the saturation window, bisect between the
    // highest refusal/fallback and the lowest answer just as `partial_over_http` does.
    while seen.is_empty() && hi.saturating_sub(lo) > 4096 {
        let mid = lo + (hi - lo) / 2;
        let r = stopped_over_http(
            inconsistent,
            &full,
            "",
            Some(mid),
            StatusCode::INSUFFICIENT_STORAGE,
        )
        .await;
        match r {
            None => lo = mid,
            Some(c) => {
                hi = mid;
                seen.extend(c);
            }
        }
    }
    seen
}

#[tokio::test]
async fn classify_answers_in_part_under_a_deadline() {
    let seen = partial_over_http(false).await;
    assert!(!seen.is_empty(), "no deadline gave a partial answer");
    let seen = partial_over_http_under_budgets(false).await;
    assert!(!seen.is_empty(), "no budget gave a partial answer");
    let s = server();
    // a partial answer cannot be written or answered as a functional-style document
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"partial": true, "target": "http://ex.org/tax"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?format=ofn&partial=true",
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"expansion": "greedy"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // a complete run of an EL ontology, with either strategy
    for e in ["cautious", "eager"] {
        let j = post(
            &s.app,
            "/api/v1/datasets/t/ontology/classify",
            json!({"partial": true, "expansion": e, "assertions": true}),
        )
        .await
        .json();
        assert_eq!(
            (
                &j["complete"],
                &j["partial"],
                &j["consistency"],
                &j["tier"],
                &j["incomplete"]
            ),
            (
                &json!(true),
                &json!(false),
                &json!("consistent"),
                &json!("el"),
                &json!([])
            ),
            "{j}"
        );
    }
}

#[tokio::test]
async fn classify_leaves_the_consistency_unknown_when_stopped_early() {
    let seen = partial_over_http_under_budgets(true).await;
    assert!(
        seen.iter().any(|c| c == "unknown"),
        "no budget left the consistency unknown: {seen:?}"
    );
    // the deadlines check every answer, and a stop of the clock may or may not come
    // before the inconsistency is found
    partial_over_http(true).await;
}

#[tokio::test]
async fn partial_classification_reports_per_class_incomplete_on_frame_and_about() {
    let data = cases(case_count(), false);
    let (full, _) = whole_over_http(false).await;
    let estimate = full["stats"]["estimatedBytes"].as_u64().unwrap();
    // Find a deterministic budget that stops the disjunctive run with multiple open classes.
    let mut found = None;
    for k in 1..20 {
        let budget = estimate * k / 20;
        let s = server_with_memory(&data, Some(budget));
        let r = post(
            &s.app,
            "/api/v1/datasets/t/ontology/classify",
            json!({"partial": true, "threads": 1, "limit": 10000}),
        )
        .await;
        if r.status != StatusCode::OK {
            continue;
        }
        let j = r.json();
        if j["partial"] == true
            && j["incomplete"]
                .as_array()
                .is_some_and(|open| open.len() > 1)
        {
            let open_iri = j["incomplete"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .as_str()
                .unwrap()
                .to_string();
            found = Some((budget, open_iri));
            break;
        }
    }
    let (budget, open_iri) = found.expect("no budget gave a partial answer with open classes");

    // Legacy `about` reports `class.incomplete: true` even when `limit: 1` truncates `incomplete`.
    let s = server_with_memory(&data, Some(budget));
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"partial": true, "threads": 1, "limit": 1, "about": open_iri}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["partial"], true, "{j}");
    assert_eq!(j["complete"], false, "{j}");
    assert_eq!(j["incomplete"].as_array().unwrap().len(), 1, "{j}");
    assert_ne!(j["incomplete"][0], json!(open_iri), "{j}");
    assert_eq!(j["class"]["iri"], json!(open_iri), "{j}");
    assert_eq!(j["class"]["incomplete"], true, "{j}");

    // `projection=frame` reports `frame.incomplete: true` alongside outcome and non-retention.
    let s = server_with_memory(&data, Some(budget));
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"projection": "frame", "about": open_iri, "partial": true, "threads": 1, "limit": 10}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let frame = &j["frame"];
    assert_eq!(frame["iri"], json!(open_iri), "{j}");
    assert_eq!(frame["incomplete"], true, "{j}");
    assert_eq!(frame["outcome"]["partial"], true, "{j}");
    assert_eq!(frame["outcome"]["complete"], false, "{j}");
    assert_eq!(frame["outcome"]["tier"], "disjunctive", "{j}");
    assert!(
        frame["outcome"]["incompleteCount"].as_u64().unwrap_or(0) > 1,
        "{j}"
    );
    assert!(
        matches!(
            frame["outcome"]["consistency"].as_str(),
            Some("consistent" | "unknown")
        ),
        "{j}"
    );
    assert_eq!(frame["retention"]["kept"], false, "{j}");
    assert!(frame["retention"]["resultId"].is_null(), "{j}");

    // Complete run reports `incomplete: false` on both legacy `about` and `projection=frame`.
    let s = server_of(&data);
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"about": open_iri, "threads": 1}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["class"]["incomplete"], false);
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"projection": "frame", "about": open_iri, "threads": 1}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["frame"]["incomplete"], false, "{j}");
    assert_eq!(j["frame"]["outcome"]["complete"], true, "{j}");
}

#[tokio::test]
async fn classify_answers_in_part_for_el_and_horn_under_budgets() {
    let n = if cfg!(debug_assertions) { 50 } else { 150 };
    let prefixes = "@prefix : <http://ex.org/> .\n\
                    @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                    @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n";
    let mut el_body = format!(
        "{prefixes}:r1 a owl:ObjectProperty . :r2 a owl:ObjectProperty . :s a owl:ObjectProperty .\n\
         :part a owl:ObjectProperty , owl:TransitiveProperty .\n\
         :s owl:propertyChainAxiom ( :r1 :r2 ) .\n",
    );
    for i in 0..n {
        let next = (i + 1) % n;
        el_body.push_str(&format!(
            ":A{i} a owl:Class ; rdfs:subClassOf :A{next} , [ a owl:Restriction ; owl:onProperty :r1 ; owl:someValuesFrom :B{i} ] .\n\
             :B{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r2 ; owl:someValuesFrom :C{next} ] .\n\
             :C{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :part ; owl:someValuesFrom :P{next} ] .\n\
             :P{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :part ; owl:someValuesFrom :P{next} ] .\n\
             [ a owl:Restriction ; owl:onProperty :s ; owl:someValuesFrom :C{i} ] rdfs:subClassOf :D{i} .\n",
        ));
    }
    let hn = if cfg!(debug_assertions) { 45 } else { 120 };
    let mut horn_body = format!(
        "{prefixes}:r a owl:ObjectProperty . :rinv a owl:ObjectProperty ; owl:inverseOf :r .\n"
    );
    for i in 0..hn {
        let b = (7 * i + 3) % hn;
        let d = (11 * i + 5) % hn;
        horn_body.push_str(&format!(
            ":H{i} a owl:Class ;\n\
              rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :M{i} ] ,\n\
                              [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :F{b} ] ,\n\
                              [ a owl:Restriction ; owl:onProperty :r ; owl:maxCardinality 1 ] ,\n\
                              [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :G{d} ] .\n\
             :M{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :rinv ; owl:allValuesFrom :Back{i} ] .\n",
        ));
    }

    for (tier, data) in [("el", el_body), ("horn", horn_body)] {
        let full = post(
            &server_of(&data).app,
            "/api/v1/datasets/t/ontology/classify",
            json!({"partial": true, "threads": 1, "limit": 10000}),
        )
        .await
        .json();
        assert_eq!(full["complete"], true, "{tier}: {full}");
        assert_eq!(full["partial"], false, "{tier}: {full}");
        assert_eq!(full["tier"], tier, "{tier}: {full}");
        let estimate = full["stats"]["estimatedBytes"].as_u64().unwrap();
        let mut saw_partial = false;
        for k in 1..20 {
            let s = server_with_memory(&data, Some(estimate * k / 20));
            let r = post(
                &s.app,
                "/api/v1/datasets/t/ontology/classify",
                json!({"partial": true, "threads": 1, "limit": 10000}),
            )
            .await;
            if r.status == StatusCode::INSUFFICIENT_STORAGE {
                continue;
            }
            assert_eq!(r.status, StatusCode::OK, "{tier}: {}", r.text());
            let j = r.json();
            assert_eq!(j["tier"], tier, "{tier}: {j}");
            if j["partial"] == true {
                assert_eq!(j["complete"], false, "{tier}: {j}");
                let open = j["incomplete"].as_array().unwrap();
                assert_eq!(
                    j["incompleteCount"].as_u64(),
                    Some(open.len() as u64),
                    "{tier}: {j}"
                );
                let c = j["consistency"].as_str().unwrap();
                assert!(c == "consistent" || c == "unknown", "{tier}: {j}");
                saw_partial = true;
            }
        }
        assert!(saw_partial, "{tier}: no budget gave a partial HTTP answer");
    }
}

/// Every quad of dataset `t`, as sorted N-Quads lines.
async fn quads(app: &Router, ds: &str) -> Vec<String> {
    let r = send(
        app,
        "GET",
        &format!("/{ds}/data"),
        &[("accept", "application/n-quads")],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let mut l: Vec<String> = r
        .text()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    l.sort();
    l
}

/// The inverse of an edit's answer: add back what it removed, remove what it wrote.
fn inverse(j: &J) -> J {
    let axioms = |k: &str| -> Vec<J> {
        j[k].as_array()
            .unwrap()
            .iter()
            .map(|a| a["axiom"].clone())
            .collect()
    };
    json!({"add": axioms("removedAxioms"), "remove": axioms("addedAxioms"), "declare": false})
}

const UNRELATED: &str = "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix dct: <http://purl.org/dc/terms/> .
:o dct:creator \"Ada\" .
:Professor rdfs:comment \"teaches\"@en ; :note [ :about :Course ] .
:logic :credits 6 .
[] a owl:Restriction ; owl:onProperty :teaches .
";

#[tokio::test]
async fn edits_list_what_they_wrote_and_their_inverse_restores_the_graph() {
    let s = server();
    let r = send(
        &s.app,
        "POST",
        "/t/data?default",
        &[("content-type", "text/turtle")],
        UNRELATED,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let before = quads(&s.app, "t").await;
    // a new class under Person: the subclass axiom and the declaration it needs
    let added = sub("http://ex.org/Lecturer", json!("http://ex.org/Person"));
    let present = sub("http://ex.org/Professor", json!("http://ex.org/Person"));
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"add": [added, present]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let types: Vec<&str> = j["addedAxioms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["SubClassOf", "Declaration"], "{j}");
    assert_eq!(j["present"], 1, "{j}");
    assert_eq!(j["removedAxioms"], json!([]));
    assert_eq!(j["axiomsTruncated"], false);
    assert_eq!(j["addedAxioms"][0]["ofn"], "SubClassOf(:Lecturer :Person)");
    // the inverse removes the two axioms and nothing else
    let r = post(&s.app, "/api/v1/datasets/t/ontology/axioms", inverse(&j)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["removed"], 2, "{}", r.text());
    assert_eq!(quads(&s.app, "t").await, before);

    // annotating an axiom replaces it: the plain axiom out, the annotated one in
    let annotated = json!({"type": "SubClassOf", "subClass": "http://ex.org/Professor",
        "superClass": "http://ex.org/Person",
        "annotations": [{"property": "http://www.w3.org/2000/01/rdf-schema#comment",
                         "value": {"@value": "by definition", "@language": "en"}}]});
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"remove": [present], "add": [annotated]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["removedAxioms"][0]["axiom"], present, "{j}");
    assert_eq!(
        j["addedAxioms"][0]["axiom"]["annotations"][0]["value"]["@language"],
        "en"
    );
    // every quad from before is still there, and the new ones describe the owl:Axiom node
    let after = quads(&s.app, "t").await;
    for q in &before {
        assert!(after.contains(q), "lost {q}");
    }
    let new: Vec<&String> = after.iter().filter(|q| !before.contains(q)).collect();
    assert_eq!(new.len(), 5, "{new:?}");
    let node = new[0].split(' ').next().unwrap();
    assert!(node.starts_with("_:"), "{new:?}");
    assert!(new.iter().all(|q| q.starts_with(node)), "{new:?}");
    // and its inverse restores the graph exactly
    let r = post(&s.app, "/api/v1/datasets/t/ontology/axioms", inverse(&j)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(quads(&s.app, "t").await, before);
}

#[tokio::test]
async fn entities_are_removed_with_their_axioms() {
    let s = server();
    let course = "/api/v1/datasets/t/ontology/entity?iri=http%3A%2F%2Fex.org%2FCourse";
    let before = quads(&s.app, "t").await;
    let r = send(
        &s.app,
        "DELETE",
        &format!("{course}&dryRun=true&changes=20"),
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["dryRun"], true, "{}", r.text());
    assert!(
        r.json()["changes"]["total"].as_u64().unwrap() > 0,
        "{}",
        r.text()
    );
    assert_eq!(quads(&s.app, "t").await, before);
    // a stale tag removes nothing
    let r = send(
        &s.app,
        "DELETE",
        course,
        &[(
            "if-match",
            "W/\"00000000-0000-0000-0000-000000000000:0:owl\"",
        )],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    let tag = get(&s.app, "/api/v1/datasets/t/ontology").await.headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let r = send(
        &s.app,
        "DELETE",
        &format!("{course}&message=drop%20courses"),
        &[("if-match", &tag)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let removed: Vec<&str> = j["removedAxioms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["ofn"].as_str().unwrap())
        .collect();
    assert!(removed.contains(&"Declaration(Class(:Course))"), "{j}");
    assert!(
        removed.contains(&"SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))"),
        "{j}"
    );
    assert_eq!(get(&s.app, course).await.status, StatusCode::NOT_FOUND);
    let c = get(&s.app, "/api/v1/datasets/t/commits?limit=1")
        .await
        .json();
    assert_eq!(c["commits"][0]["message"], "drop courses", "{c}");
    // adding back what it removed restores the graph's axioms
    let back = json!({"add": j["removedAxioms"].as_array().unwrap().iter().map(|a| a["axiom"].clone()).collect::<Vec<_>>(), "declare": false});
    let r = post(&s.app, "/api/v1/datasets/t/ontology/axioms", back).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(get(&s.app, course).await.status, StatusCode::OK);
    assert_eq!(quads(&s.app, "t").await.len(), before.len());
    // an IRI the ontology does not mention removes nothing
    let r = send(
        &s.app,
        "DELETE",
        "/api/v1/datasets/t/ontology/entity?iri=http%3A%2F%2Fex.org%2FNone",
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["removed"], 0);
    assert_eq!(r.json()["committed"], false);
    let r = send(
        &s.app,
        "DELETE",
        "/api/v1/datasets/t/ontology/entity",
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = send(
        &s.app,
        "DELETE",
        &format!("{course}&inferences=true"),
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn the_ontology_routes_work_on_a_branch() {
    let s = persistent();
    s._state
        .get("h")
        .unwrap()
        .dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    let main_tag = get(&s.app, "/api/v1/datasets/h/ontology").await.headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let r = get(&s.app, "/api/v1/datasets/h/ontology?branch=dev").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers["sparkles-branch"], "dev");
    let dev_tag = r.headers[header::ETAG].to_str().unwrap().to_string();
    assert_ne!(dev_tag, main_tag);
    let body =
        json!({"add": [sub("http://ex.org/Lecturer", json!("http://ex.org/Person"))]}).to_string();
    let ct = (header::CONTENT_TYPE.as_str(), "application/json");
    // main's tag does not name the branch's head
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/axioms?branch=dev",
        &[ct, ("if-match", &main_tag)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/axioms?branch=dev",
        &[ct, ("if-match", &dev_tag)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let lecturer = "iri=http%3A%2F%2Fex.org%2FLecturer";
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/entity?branch=dev&{lecturer}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        get(
            &s.app,
            &format!("/api/v1/datasets/h/ontology/entity?{lecturer}")
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    for uri in [
        "/api/v1/datasets/h/ontology/entities?branch=dev&kind=Class",
        "/api/v1/datasets/h/ontology/axioms?branch=dev&type=SubClassOf",
    ] {
        let r = get(&s.app, uri).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
        assert!(r.text().contains("Lecturer"), "{uri}: {}", r.text());
    }
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/classify?branch=dev",
        json!({"about": "http://ex.org/Lecturer"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/check?branch=dev",
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(
        &s.app,
        "DELETE",
        &format!("/api/v1/datasets/h/ontology/entity?branch=dev&{lecturer}"),
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["removed"], 2, "{}", r.text());
    // a protected branch takes changes through merges only
    s._state
        .get("h")
        .unwrap()
        .dataset
        .set_branch_protected("dev", true)
        .unwrap();
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/axioms?branch=dev",
        &[ct],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["code"], "branch-protected", "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/h/ontology?branch=nope").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

#[tokio::test]
async fn edits_take_functional_syntax() {
    let s = server();
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"add": ["SubClassOf(<http://ex.org/Tutor> ObjectSomeValuesFrom(<http://ex.org/teaches> <http://ex.org/Course>))"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.json()["addedAxioms"][0]["type"],
        "SubClassOf",
        "{}",
        r.text()
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms",
        json!({"add": ["SubClassOf(<http://ex.org/Tutor>"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(r.json()["code"], "invalid-axiom", "{}", r.text());
}

#[tokio::test]
async fn parse_reads_manchester_and_reports_the_span() {
    let s = server();
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/parse",
        json!({"text": "Person and teaches some Course"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["as"], "classExpression", "{j}");
    // the dataset's prefixes write the names, which read back as they are written
    assert_eq!(
        j["manchester"], ":Person and (:teaches some :Course)",
        "{j}"
    );
    assert_eq!(j["value"]["type"], "ObjectIntersectionOf", "{j}");
    assert_eq!(
        j["ofn"], "ObjectIntersectionOf(:Person ObjectSomeValuesFrom(:teaches :Course))",
        "{j}"
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/parse",
        json!({"text": "Professor SubClassOf Person", "as": "axiom"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["value"]["type"], "SubClassOf");
    // the span counts UTF-16 code units: the emoji before the name takes two
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/parse",
        json!({"text": "'😀' or Robot"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let j = r.json();
    assert_eq!(j["code"], "invalid-manchester", "{j}");
    assert_eq!(j["reason"], "unknown", "{j}");
    assert_eq!(
        (j["start"].as_u64(), j["end"].as_u64()),
        (Some(0), Some(4)),
        "{j}"
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/parse",
        json!({"text": "x", "as": "frame"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/parse",
        json!({"txt": "x"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn dl_query_answers_with_the_reasoning_used() {
    let s = server();
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/dl-query",
        json!({"expression": "teaches some Course"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.headers.contains_key("sparkles-commit"), "{:?}", r.headers);
    let j = r.json();
    assert_eq!(j["reasoning"]["engine"], "el", "{j}");
    assert_eq!(j["reasoning"]["complete"], true, "{j}");
    assert_eq!(j["subclasses"], json!(["http://ex.org/Professor"]), "{j}");
    assert_eq!(
        j["directSubclasses"],
        json!(["http://ex.org/Professor"]),
        "{j}"
    );
    assert_eq!(j["instances"], json!(["http://ex.org/ada"]), "{j}");
    assert_eq!(
        j["superclasses"],
        json!(["http://www.w3.org/2002/07/owl#Thing"]),
        "{j}"
    );
    assert_eq!(j["counts"]["subclasses"], 1, "{j}");
    // the functional-style and JSON forms, and the RL engine by name
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/dl-query",
        json!({
            "expression": "ObjectSomeValuesFrom(<http://ex.org/teaches> <http://ex.org/Course>)",
            "syntax": "functional",
            "reasoning": "rl",
            "answers": ["subclasses", "instances"],
        }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["reasoning"]["engine"], "rl", "{j}");
    assert_eq!(j["instances"], json!(["http://ex.org/ada"]), "{j}");
    assert!(j.get("superclasses").is_none(), "{j}");
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/dl-query",
        json!({"expression": {"type": "ObjectSomeValuesFrom", "property": "http://ex.org/teaches", "class": "http://ex.org/Course"}, "answers": "subclasses"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // an expression that does not read, an answer and an engine the route does not know
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/dl-query",
        json!({"expression": "teaches some"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(r.json()["code"], "invalid-manchester", "{}", r.text());
    for body in [
        json!({"expression": "Course", "answers": ["cousins"]}),
        json!({"expression": "Course", "reasoning": "dl"}),
        json!({}),
    ] {
        let r = post(&s.app, "/api/v1/datasets/t/ontology/dl-query", body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    }
}

#[tokio::test]
async fn a_locality_module_is_extracted_or_refused_whole() {
    let s = server();
    let uri = "/api/v1/datasets/t/ontology/module";
    let r = post(
        &s.app,
        uri,
        json!({"seed": ["http://ex.org/Professor", "http://ex.org/Absent"], "kind": "bot"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.headers.contains_key("sparkles-commit"), "{:?}", r.headers);
    let j = r.json();
    assert_eq!(j["kind"], "bot", "{j}");
    assert_eq!(j["unknown"], json!(["http://ex.org/Absent"]), "{j}");
    let held = j["logicalAxioms"].as_u64().unwrap();
    assert!(
        held > 0 && held <= j["ontologyAxioms"].as_u64().unwrap(),
        "{j}"
    );
    let axioms = j["axioms"].as_array().unwrap();
    assert!(
        axioms.iter().any(|a| a["type"] == "SubClassOf"
            && a["ofn"].as_str().unwrap().contains("Professor")
            && a["axiom"].is_object()),
        "{j}"
    );
    let signature = j["signature"].as_array().unwrap();
    assert!(signature.contains(&json!("http://ex.org/Professor")), "{j}");
    // a star module is contained in the bottom module, and one IRI needs no list
    let r = post(&s.app, uri, json!({"seed": "http://ex.org/Professor"})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["kind"], "star");
    assert!(r.json()["logicalAxioms"].as_u64().unwrap() <= held);
    // a module over the limit is refused, and so are a request without a seed, a kind and
    // a member the route does not know, and inferences
    for (body, says) in [
        (
            json!({"seed": "http://ex.org/Professor", "kind": "bot", "maxAxioms": 1}),
            "maxAxioms",
        ),
        (json!({}), "seed"),
        (json!({"seed": []}), "seed"),
        (json!({"seed": [1]}), "seed"),
        (json!({"seed": "http://ex.org/A", "kind": "left"}), "kind"),
        (
            json!({"seed": "http://ex.org/A", "maxAxioms": 0}),
            "maxAxioms",
        ),
        (json!({"seed": "http://ex.org/A", "limit": 3}), "limit"),
        (
            json!({"seed": "http://ex.org/A", "inferences": true}),
            "inferences",
        ),
    ] {
        let r = post(&s.app, uri, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text());
        assert!(r.text().contains(says), "{body}: {}", r.text());
    }
}

#[tokio::test]
async fn guards_answer_shapes_and_what_they_leave() {
    let s = server();
    let uri = "/api/v1/datasets/t/ontology/guards";
    let r = post(&s.app, uri, json!({"severity": "warning"})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.headers.contains_key("sparkles-commit"), "{:?}", r.headers);
    let j = r.json();
    let shapes = j["shapes"].as_str().unwrap();
    assert!(
        shapes.contains("sh:targetClass <http://ex.org/Professor>")
            && shapes.contains("sh:qualifiedValueShape [ sh:class <http://ex.org/Course> ; ]")
            && shapes.contains("sh:severity sh:Warning"),
        "{j}"
    );
    assert_eq!(
        (&j["shapeCount"], &j["enforcedAxioms"]),
        (&json!(1), &json!(1))
    );
    // the named superclass is left to inference, and the answer says so
    assert_eq!(j["unenforcedAxioms"], 1, "{j}");
    let left = &j["unenforced"][0];
    assert!(left["axiom"].as_str().unwrap().contains("Person"), "{j}");
    assert!(
        left["reason"].is_string() && left["partial"] == false,
        "{j}"
    );
    for (body, says) in [
        (json!({"severity": "fatal"}), "severity"),
        (json!({"maxShapes": 0}), "maxShapes"),
        (json!({"seed": "http://ex.org/A"}), "seed"),
    ] {
        let r = post(&s.app, uri, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text());
        assert!(r.text().contains(says), "{body}: {}", r.text());
    }
}

#[tokio::test]
async fn the_entity_search_ranks_typeahead_hits() {
    let s = server();
    let r = get(&s.app, "/api/v1/datasets/t/ontology/search?q=prof").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.headers.contains_key("sparkles-commit"));
    let j = r.json();
    assert_eq!(j["results"][0]["iri"], "http://ex.org/Professor", "{j}");
    assert_eq!(j["results"][0]["type"], "entity");
    assert_eq!(j["results"][0]["kinds"], json!(["class"]));
    assert_eq!(j["results"][0]["match"]["field"], "shortForm");
    assert_eq!(j["results"][0]["match"]["highlight"], json!([[0, 4]]));
    assert_eq!(j["index"], "built");
    // a typo, a kind filter, a page and the languages of Accept-Language
    let j = get(&s.app, "/api/v1/datasets/t/ontology/search?q=Profesor")
        .await
        .json();
    assert_eq!(j["results"][0]["match"]["kind"], "fuzzy", "{j}");
    assert_eq!(j["index"], "current");
    let j = get(
        &s.app,
        "/api/v1/datasets/t/ontology/search?q=teach&kind=property",
    )
    .await
    .json();
    assert_eq!(j["results"][0]["iri"], "http://ex.org/teaches", "{j}");
    assert_eq!(
        get(
            &s.app,
            "/api/v1/datasets/t/ontology/search?q=teach&kind=class"
        )
        .await
        .json()["results"],
        json!([])
    );
    let r = send(
        &s.app,
        "GET",
        "/api/v1/datasets/t/ontology/search?q=teaching",
        &[("accept-language", "fr-CH, fr;q=0.9, en;q=0.5, *;q=0.1")],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a commit is searched at once
    let r = send(
        &s.app,
        "POST",
        "/t/update",
        &[(header::CONTENT_TYPE.as_str(), "application/sparql-update")],
        "INSERT DATA { <http://ex.org/Lecturer> a <http://www.w3.org/2002/07/owl#Class> ; <http://www.w3.org/2000/01/rdf-schema#label> \"lecturer\"@en }",
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let j = get(&s.app, "/api/v1/datasets/t/ontology/search?q=lect&limit=1")
        .await
        .json();
    assert_eq!(j["results"][0]["label"], "lecturer", "{j}");
    assert_eq!(j["results"][0]["labelLang"], "en", "{j}");
    assert_ne!(j["index"], "current", "{j}");
    // bad requests
    for uri in [
        "/api/v1/datasets/t/ontology/search",
        "/api/v1/datasets/t/ontology/search?q=x&limit=0",
        "/api/v1/datasets/t/ontology/search?q=x&limit=101",
        "/api/v1/datasets/t/ontology/search?q=x&kind=planet",
        "/api/v1/datasets/t/ontology/search?q=x&lang=not_a_tag!",
        "/api/v1/datasets/t/ontology/search?q=x&at=commit:bad",
        "/api/v1/datasets/t/ontology/search?q=x&offset=10000",
    ] {
        let r = get(&s.app, uri).await;
        assert!(
            r.status.is_client_error(),
            "{uri}: {} {}",
            r.status,
            r.text()
        );
    }
}

#[tokio::test]
async fn the_entity_search_reads_the_branch_asked_for() {
    let s = persistent();
    s._state
        .get("h")
        .unwrap()
        .dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms?branch=dev",
        json!({"add": [sub("http://ex.org/Lecturer", json!("http://ex.org/Person"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(
        &s.app,
        "/api/v1/datasets/h/ontology/search?q=lectur&branch=dev",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers["sparkles-branch"], "dev");
    assert_eq!(r.json()["results"][0]["iri"], "http://ex.org/Lecturer");
    let j = get(&s.app, "/api/v1/datasets/h/ontology/search?q=lectur")
        .await
        .json();
    assert_eq!(j["results"], json!([]), "{j}");
}

#[tokio::test]
async fn the_hierarchy_answers_one_level_at_a_time() {
    let s = server();
    let r = get(&s.app, "/api/v1/datasets/t/ontology/hierarchy").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.headers.contains_key("sparkles-commit"));
    let tag = r.headers[header::ETAG].to_str().unwrap().to_string();
    let j = r.json();
    assert_eq!(j["kind"], "class");
    assert_eq!(j["roots"], "computed");
    let roots: Vec<&str> = j["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["iri"].as_str().unwrap())
        .collect();
    assert_eq!(
        roots,
        ["http://ex.org/Course", "http://ex.org/Person"],
        "{j}"
    );
    assert_eq!(j["children"][1]["children"], 1);
    // the same commit is not sent again
    let r = send(
        &s.app,
        "GET",
        "/api/v1/datasets/t/ontology/hierarchy",
        &[("if-none-match", &tag)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    // each route's own tag is a valid precondition of a read
    for uri in [
        "/api/v1/datasets/t/ontology/hierarchy".to_string(),
        format!(
            "/api/v1/datasets/t/ontology/term?iri={}",
            enc("http://ex.org/Person")
        ),
    ] {
        let tag = get(&s.app, &uri).await.headers[header::ETAG]
            .to_str()
            .unwrap()
            .to_string();
        let r = send(&s.app, "GET", &uri, &[("if-match", &tag)], "").await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    }
    let j = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/hierarchy?iri={}&ancestors=true",
            enc("http://ex.org/Professor")
        ),
    )
    .await
    .json();
    assert_eq!(j["node"]["parents"], 1, "{j}");
    assert_eq!(j["children"], json!([]));
    assert_eq!(j["ancestors"]["nodes"][0]["iri"], "http://ex.org/Person");
    assert_eq!(
        j["ancestors"]["edges"],
        json!([["http://ex.org/Professor", "http://ex.org/Person"]])
    );
    let j = get(
        &s.app,
        "/api/v1/datasets/t/ontology/hierarchy?kind=objectProperty",
    )
    .await
    .json();
    assert_eq!(j["children"][0]["iri"], "http://ex.org/teaches", "{j}");
    for uri in [
        "/api/v1/datasets/t/ontology/hierarchy?kind=planet",
        "/api/v1/datasets/t/ontology/hierarchy?limit=0",
        "/api/v1/datasets/t/ontology/hierarchy?limit=x",
        "/api/v1/datasets/t/ontology/hierarchy?inferences=true",
    ] {
        let r = get(&s.app, uri).await;
        assert!(
            r.status.is_client_error(),
            "{uri}: {} {}",
            r.status,
            r.text()
        );
    }
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/hierarchy?iri={}",
            enc("http://ex.org/none")
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

#[tokio::test]
async fn the_term_route_describes_one_entity_and_downloads_it() {
    let s = server();
    let iri = enc("http://ex.org/Professor");
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/term?iri={iri}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["iri"], "http://ex.org/Professor");
    assert_eq!(j["kinds"], json!(["class"]));
    assert_eq!(j["ontologies"][0]["ontology"], "http://ex.org/o");
    let types: Vec<&str> = j["axioms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["type"].as_str().unwrap())
        .collect();
    assert!(types.contains(&"SubClassOf"), "{j}");
    let instances = j["incoming"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["property"] == "http://www.w3.org/1999/02/22-rdf-syntax-ns#type")
        .unwrap();
    assert_eq!(instances["subjects"], json!(["http://ex.org/ada"]));
    assert!(j["names"]["http://ex.org/teaches"].is_object(), "{j}");
    // the course is mentioned by the professor's restriction
    let j = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/term?iri={}",
            enc("http://ex.org/Course")
        ),
    )
    .await
    .json();
    assert_eq!(j["mentions"]["total"], 1, "{j}");
    assert_eq!(j["mentions"]["axioms"][0]["type"], "SubClassOf");
    // downloads
    for (f, mime, needle) in [
        ("ttl", "text/turtle", "subClassOf"),
        ("nt", "application/n-triples", "<http://ex.org/Professor>"),
        ("rdfxml", "application/rdf+xml", "rdf:RDF"),
        ("jsonld", "application/ld+json", "@id"),
        ("ofn", "text/owl-functional", "SubClassOf("),
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/term?iri={iri}&format={f}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{f}: {}", r.text());
        assert!(
            r.headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with(mime),
            "{f}"
        );
        assert!(
            r.headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .contains("attachment"),
            "{f}"
        );
        assert!(r.text().contains(needle), "{f}: {}", r.text());
    }
    for uri in [
        "/api/v1/datasets/t/ontology/term".to_string(),
        format!("/api/v1/datasets/t/ontology/term?iri={iri}&format=xls"),
        format!("/api/v1/datasets/t/ontology/term?iri={iri}&mentions=999999"),
    ] {
        let r = get(&s.app, &uri).await;
        assert!(
            r.status.is_client_error(),
            "{uri}: {} {}",
            r.status,
            r.text()
        );
    }
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/term?iri={}",
            enc("http://ex.org/none")
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_browser_routes_read_the_branch_asked_for() {
    let s = persistent();
    s._state
        .get("h")
        .unwrap()
        .dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms?branch=dev",
        json!({"add": [sub("http://ex.org/Lecturer", json!("http://ex.org/Person"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let person = enc("http://ex.org/Person");
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/hierarchy?iri={person}&branch=dev"),
    )
    .await;
    assert_eq!(r.headers["sparkles-branch"], "dev");
    let kids: Vec<String> = r.json()["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["iri"].as_str().unwrap().to_string())
        .collect();
    assert!(
        kids.contains(&"http://ex.org/Lecturer".to_string()),
        "{kids:?}"
    );
    let j = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/hierarchy?iri={person}"),
    )
    .await
    .json();
    assert!(
        !j["children"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["iri"] == "http://ex.org/Lecturer"),
        "{j}"
    );
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/h/ontology/term?iri={}&branch=dev",
            enc("http://ex.org/Lecturer")
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/h/ontology/term?iri={}",
            enc("http://ex.org/Lecturer")
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn metrics_include_assertions_at_the_requested_revision_and_have_their_own_tag() {
    let s = persistent();
    let ordinary = get(&s.app, "/api/v1/datasets/h/ontology").await;
    let commit = ordinary.json()["commit"].as_u64().unwrap();
    let tag = ordinary.headers[header::ETAG].to_str().unwrap();
    let r = send(
        &s.app,
        "GET",
        "/api/v1/datasets/h/ontology?metrics=true",
        &[("if-none-match", tag)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["metrics"]["commit"], commit);
    assert_eq!(j["metrics"]["entities"]["NamedIndividual"], 2);
    assert_eq!(j["metrics"]["assertionOccurrences"]["ClassAssertion"], 1);
    assert_eq!(j["metrics"]["reports"].as_array().unwrap().len(), 4);
    assert_ne!(r.headers[header::ETAG], ordinary.headers[header::ETAG]);
    let update = send(
        &s.app,
        "POST",
        "/h/update",
        &[("content-type", "application/sparql-update")],
        "INSERT DATA { <http://ex.org/new> a <http://www.w3.org/2002/07/owl#Class> }",
    )
    .await;
    assert!(update.status.is_success(), "{}", update.text());
    let pinned = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology?metrics=true&at=commit:{commit}"),
    )
    .await;
    assert_eq!(pinned.status, StatusCode::OK, "{}", pinned.text());
    assert_eq!(pinned.json()["metrics"], j["metrics"]);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/ontology?metrics=maybe")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn individuals_route_pages_and_locates_with_revision_receipts() {
    let s = server();
    let root = get(&s.app, "/api/v1/datasets/t/ontology/individuals").await;
    assert_eq!(root.status, StatusCode::OK, "{}", root.text());
    assert!(root.json()["individuals"].as_array().unwrap().is_empty());
    assert_eq!(root.json()["groups"][0]["type"], J::Null); // :logic only occurs as an object
    assert_eq!(
        root.json()["groups"][1]["type"]["iri"],
        "http://ex.org/Professor"
    );
    let uri = format!(
        "/api/v1/datasets/t/ontology/individuals?type={}&limit=1",
        enc("http://ex.org/Professor")
    );
    let r = get(&s.app, &uri).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["individuals"][0]["iri"], "http://ex.org/ada");
    assert_eq!(r.json()["next"], J::Null);
    assert_eq!(
        r.headers["sparkles-commit"],
        root.headers["sparkles-commit"]
    );
    let located = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/individuals?iri={}",
            enc("http://ex.org/ada")
        ),
    )
    .await;
    assert_eq!(
        located.json()["groups"][0]["type"]["iri"],
        "http://ex.org/Professor"
    );
    let tag = r.headers[header::ETAG].to_str().unwrap();
    let cached = send(&s.app, "GET", &uri, &[("If-None-Match", tag)], "").await;
    assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
    for bad in [
        "limit=0",
        "limit=1001",
        "limit=x",
        "untyped=true&type=http%3A%2F%2Fex.org%2FProfessor",
        "inferences=true",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/individuals?{bad}"),
        )
        .await;
        assert!(
            r.status.is_client_error(),
            "{bad}: {} {}",
            r.status,
            r.text()
        );
    }
    let absent = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/individuals?iri={}",
            enc("http://ex.org/Professor")
        ),
    )
    .await;
    assert_eq!(absent.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn individual_pages_read_only_the_selected_branch_and_retained_revision() {
    let s = persistent();
    s._state
        .get("h")
        .unwrap()
        .dataset
        .create_branch("individual-dev", &Default::default())
        .unwrap();
    let before = get(
        &s.app,
        "/api/v1/datasets/h/ontology/individuals?branch=individual-dev",
    )
    .await
    .json()["commit"]
        .as_u64()
        .unwrap();
    let r = post(&s.app, "/api/v1/datasets/h/ontology/axioms?branch=individual-dev", json!({"add": [{"type":"ClassAssertion", "class":"http://ex.org/Person", "individual":"http://ex.org/new-person"}]})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let base = format!(
        "/api/v1/datasets/h/ontology/individuals?type={}",
        enc("http://ex.org/Person")
    );
    let dev = get(&s.app, &format!("{base}&branch=individual-dev")).await;
    assert_eq!(dev.headers["sparkles-branch"], "individual-dev");
    assert!(dev.text().contains("new-person"), "{}", dev.text());
    let main = get(&s.app, &base).await;
    assert!(!main.text().contains("new-person"), "{}", main.text());
    let old = get(
        &s.app,
        &format!("{base}&branch=individual-dev&at=commit:{before}"),
    )
    .await;
    assert_eq!(old.status, StatusCode::OK, "{}", old.text());
    assert!(!old.text().contains("new-person"));
    assert_eq!(old.json()["commit"], before);
}

#[tokio::test]
async fn inferred_browse_materialization_sources_are_read_only_pinned_and_never_commit_cached() {
    let s = server();
    let ds = s._state.get("t").unwrap();
    ds.dataset
        .reasoning()
        .run(&sparkles::reasoning::ReasonRequest {
            profile: sparkles_reasoner::Profile::Rdfs,
            ..Default::default()
        })
        .unwrap();
    let commit = ds.store.head_commit().seq;
    let uri = format!(
        "/api/v1/datasets/t/ontology/hierarchy?inferences=true&at=commit:{commit}&iri={}",
        enc("http://ex.org/Person")
    );
    let page = send(&s.app, "GET", &uri, &[("if-none-match", "*")], "").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    assert_eq!(page.headers[header::CACHE_CONTROL], "no-store");
    assert!(page.headers.get(header::ETAG).is_none());
    let source = page.json()["inferenceSource"].clone();
    assert_eq!(source["kind"], "materialization");
    assert_eq!(source["profile"], "rdfs");
    let pin = enc(source["sourceId"].as_str().unwrap());
    let term = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/term?inferences=true&at=commit:{commit}&sourceId={pin}&iri={}",
            enc("http://ex.org/ada")
        ),
    )
    .await;
    assert_eq!(term.status, StatusCode::OK, "{}", term.text());
    assert_eq!(term.json()["inferenceSource"], source);
    assert_eq!(term.headers[header::CACHE_CONTROL], "no-store");
    let kept = get(
        &s.app,
        &format!("/api/v1/datasets/t/ontology/classification?at=commit:{commit}"),
    )
    .await;
    assert_eq!(kept.json()["status"], "unavailable");
    assert_eq!(ds.store.head_commit().seq, commit);
    ds.dataset.reasoning().clear().unwrap();
    let missing = get(&s.app, &uri).await;
    assert_ne!(missing.status, StatusCode::OK);
    assert_eq!(missing.headers[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn workbench_reads_keep_taxonomy_and_materialization_sources_distinct() {
    let s = server_of(&format!(
        "{DATA}
        :teaches a owl:Class ; rdfs:subClassOf :Person .
        :language a owl:DatatypeProperty .
        :courseLanguage a owl:DatatypeProperty ; rdfs:subPropertyOf :language .
        :teaches rdfs:subPropertyOf :worksWith .
        :worksWith a owl:ObjectProperty ."
    ));
    let ds = s._state.get("t").unwrap();
    ds.dataset
        .reasoning()
        .run(&sparkles::reasoning::ReasonRequest {
            profile: sparkles_reasoner::Profile::Rdfs,
            ..Default::default()
        })
        .unwrap();
    let commit = ds.store.head_commit().seq;
    // the Workbench classifies the terminology alone, which the dataset keeps
    let classify = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": false}),
    )
    .await;
    assert_eq!(classify.status, StatusCode::OK, "{}", classify.text());
    let report = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/entity?classification=kept&kind=Class&iri={}&at=commit:{commit}",
            enc("http://ex.org/teaches")
        ),
    )
    .await;
    assert_eq!(report.status, StatusCode::OK, "{}", report.text());
    let report = report.json();
    let kept = &report["classification"];
    assert_eq!(kept["covers"], json!(["namedClass"]));
    assert_eq!(kept["entity"]["present"], true);
    let id = kept["result"]["resultId"].as_str().unwrap();
    let axioms = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/axioms?classification=kept&about={}&at=commit:{commit}&resultId={id}",
            enc("http://ex.org/teaches")
        ),
    )
    .await;
    assert_eq!(axioms.status, StatusCode::OK, "{}", axioms.text());
    let axioms = axioms.json();
    assert_eq!(axioms["result"], kept["result"]);
    assert_eq!(axioms["outcome"], kept["outcome"]);
    assert!(axioms["axioms"].as_array().unwrap().iter().any(|axiom| {
        axiom["type"] == "SubClassOf" && axiom["axiom"]["superClass"] == "http://ex.org/Person"
    }));

    let mut source = None;
    for path in [
        "hierarchy?kind=objectProperty",
        "hierarchy?kind=dataProperty",
        "individuals?iri=http%3A%2F%2Fex.org%2Fada",
        "term?iri=http%3A%2F%2Fex.org%2Fteaches",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/{path}&inferences=true&at=commit:{commit}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
        assert_eq!(r.headers[header::CACHE_CONTROL], "no-store");
        let page = r.json();
        assert_eq!(page["commit"], commit);
        assert_eq!(page["inferenceSource"]["kind"], "materialization");
        assert_eq!(page["inferenceSource"]["profile"], "rdfs");
        assert_eq!(page["inferenceSource"]["justifications"], "unavailable");
        let selected = source.get_or_insert_with(|| page["inferenceSource"].clone());
        assert_eq!(*selected, page["inferenceSource"]);
    }
    assert_eq!(ds.store.head_commit().seq, commit);
}

#[tokio::test]
async fn inferred_browse_rejects_ambiguous_and_non_json_selectors_before_reading() {
    let s = server();
    for uri in [
        "/api/v1/datasets/t/ontology/hierarchy?inferences=false&inferences=true&at=commit:1",
        "/api/v1/datasets/t/ontology/hierarchy?inferences=true&at=commit:1&at=commit:2",
        "/api/v1/datasets/t/ontology/hierarchy?inferences=true&at=commit:1&unknown=true",
        "/api/v1/datasets/t/ontology/term?inferences=true&at=commit:1&iri=urn:A&format=ttl",
    ] {
        let response = get(&s.app, uri).await;
        assert_eq!(
            response.status,
            StatusCode::BAD_REQUEST,
            "{}",
            response.text()
        );
        assert_eq!(response.headers[header::CACHE_CONTROL], "no-store");
    }
}

// ------------------------------------------------------------- import resolution ------

/// A server whose outbound policy may reach loopback addresses, for the fetch tests.
fn server_with_outbound(allow_private: bool) -> Server {
    server_with_policy(|p| p.allow_private = allow_private)
}

fn server_with_policy(policy: impl FnOnce(&mut sparkles::outbound::OutboundPolicy)) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    policy(&mut state.outbound);
    let state = Arc::new(state);
    let ds = state.attach("t", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        _state: state,
        app,
    }
}

async fn update(app: &Router, ds: &str, u: &str) {
    let r = send(
        app,
        "POST",
        &format!("/{ds}/update"),
        &[(header::CONTENT_TYPE.as_str(), "application/sparql-update")],
        u,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
}

fn edge<'a>(summary: &'a J, iri: &str) -> &'a J {
    summary["closure"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["iri"] == iri)
        .unwrap_or_else(|| panic!("no edge {iri}: {}", summary["closure"]))
}

#[tokio::test]
async fn the_import_map_resolves_imports_and_changes_the_tags() {
    let s = server();
    update(
        &s.app,
        "t",
        "INSERT DATA { <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <http://ex.org/lib> .
          GRAPH <urn:local> { <http://ex.org/Extra> a <http://www.w3.org/2002/07/owl#Class> } }",
    )
    .await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology").await;
    let before = r.json();
    let tag = r.headers[header::ETAG].to_str().unwrap().to_string();
    assert!(tag.ends_with(":owl\""), "{tag}");
    let e = edge(&before, "http://ex.org/lib");
    assert_eq!(
        (e["graphs"].clone(), e["via"].clone()),
        (json!([]), J::Null)
    );
    // the map
    let r = get(&s.app, "/api/v1/datasets/t/ontology/imports").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rev = r.headers[header::ETAG].to_str().unwrap().to_string();
    assert_eq!(r.json()["entries"], json!([]));
    let patch = json!({"set": {"http://ex.org/lib": "urn:local"}}).to_string();
    let ct = (header::CONTENT_TYPE.as_str(), "application/json");
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &rev)],
        &patch,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["entries"][0]["source"], "manual");
    let current = r.headers[header::ETAG].to_str().unwrap().to_string();
    // a change must name the revision it starts from: no If-Match, or *, is refused
    for h in [None, Some("*")] {
        let mut headers = vec![ct];
        if let Some(h) = h {
            headers.push(("if-match", h));
        }
        let r = send(
            &s.app,
            "PATCH",
            "/api/v1/datasets/t/ontology/imports",
            &headers,
            r#"{"remove": ["http://ex.org/lib"]}"#,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_REQUIRED,
            "{h:?}: {}",
            r.text()
        );
    }
    // a stale revision is refused
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &rev)],
        &patch,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &current)],
        r#"{"set": {"http://ex.org/x": "not an iri"}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // the read follows the map, and its tag changes without a commit
    let r = get(&s.app, "/api/v1/datasets/t/ontology").await;
    let after = r.json();
    assert_eq!(after["commit"], before["commit"]);
    let mapped = r.headers[header::ETAG].to_str().unwrap().to_string();
    assert_ne!(mapped, tag);
    assert!(mapped.contains(":owl."), "{mapped}");
    let e = edge(&after, "http://ex.org/lib");
    assert_eq!(
        (e["graphs"].clone(), e["via"].clone()),
        (json!(["urn:local"]), json!("map"))
    );
    assert!(
        after["graphs"]
            .as_array()
            .unwrap()
            .contains(&json!("urn:local"))
    );
    assert!(
        after["entities"]["Class"].as_u64().unwrap()
            > before["entities"]["Class"].as_u64().unwrap()
    );
    // without imports nothing changes, and the tag has no digest
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=false").await;
    assert!(
        r.headers[header::ETAG]
            .to_str()
            .unwrap()
            .ends_with(":owl\"")
    );
    // an edit's If-Match takes the digest-bearing tag of the head
    let body = json!({"add": [sub("http://ex.org/Lecturer", json!("http://ex.org/Person"))]});
    // A pager pinned to the previous summary cannot mix the two maps,
    // even though neither the dataset identity nor its commit moved.
    for format in ["json", "ofn"] {
        let path =
            format!("/api/v1/datasets/t/ontology/axioms?assertions=true&format={format}&offset=1");
        let page = send(&s.app, "GET", &path, &[("if-match", &tag)], "").await;
        assert_eq!(
            page.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            page.text()
        );
        let page = send(&s.app, "GET", &path, &[("if-match", &mapped)], "").await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text());
        assert_eq!(page.headers["sparkles-ontology-etag"], mapped);
    }
    let stale = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &tag)],
        &body.to_string(),
    )
    .await;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.text()
    );
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        before["commit"]
    );
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &mapped)],
        &body.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // the old commit's tag is stale whatever its digest
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[ct, ("if-match", &mapped)],
        &body.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    // removing the entry
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &current)],
        r#"{"remove": ["http://ex.org/lib"]}"#,
    )
    .await;
    assert_eq!(r.json()["entries"], json!([]));
    let e = edge(
        &get(&s.app, "/api/v1/datasets/t/ontology").await.json(),
        "http://ex.org/lib",
    )
    .clone();
    assert_eq!(e["graphs"], json!([]));
}

/// A multipart body of `parts`, each a name, a file name and its bytes.
fn multipart(parts: &[(&str, &str, &str)]) -> (String, String) {
    let b = "XbOuNdArY";
    let mut body = String::new();
    for (name, file, text) in parts {
        body.push_str(&format!(
            "--{b}\r\ncontent-disposition: form-data; name=\"{name}\"; filename=\"{file}\"\r\n\r\n{text}\r\n"
        ));
    }
    body.push_str(&format!("--{b}--\r\n"));
    (format!("multipart/form-data; boundary={b}"), body)
}

const CATALOG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<catalog prefer="public" xmlns="urn:oasis:names:tc:entity:xmlns:xml:catalog">
  <group prefer="public">
    <uri name="http://ex.org/lib" uri="./lib.ttl"/>
    <uri name="http://ex.org/mirror" uri="urn:local"/>
    <uri name="http://ex.org/gone" uri="gone.owl"/>
  </group>
  <rewriteURI uriStartString="http://ex.org/r/" rewritePrefix="r/"/>
</catalog>"#;

#[tokio::test]
async fn a_catalog_loads_its_files_and_maps_its_entries() {
    let s = server();
    update(
        &s.app,
        "t",
        "INSERT DATA { <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <http://ex.org/lib>, <http://ex.org/mirror> .
          GRAPH <urn:local> { <http://ex.org/M> a <http://www.w3.org/2002/07/owl#Class> } }",
    )
    .await;
    let lib = "<http://ex.org/Lib> a <http://www.w3.org/2002/07/owl#Class> .";
    let (ct, body) = multipart(&[
        ("catalog", "catalog-v001.xml", CATALOG),
        ("lib.ttl", "lib.ttl", lib),
    ]);
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/imports/catalog",
        &[(header::CONTENT_TYPE.as_str(), &ct)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        j["loaded"],
        json!([{"graph": "http://ex.org/lib", "file": "lib.ttl", "triples": 1}])
    );
    assert_eq!(j["changed"], true);
    let skipped: Vec<&str> = j["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["entry"].as_str().unwrap())
        .collect();
    assert_eq!(
        skipped,
        ["rewriteURI http://ex.org/r/", "uri http://ex.org/gone"]
    );
    let map = get(&s.app, "/api/v1/datasets/t/ontology/imports")
        .await
        .json();
    let entries: Vec<(String, String, String)> = map["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["iri"].as_str().unwrap().into(),
                e["graph"].as_str().unwrap().into(),
                e["source"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        entries,
        [
            (
                "http://ex.org/lib".to_string(),
                "http://ex.org/lib".to_string(),
                "catalog".to_string()
            ),
            (
                "http://ex.org/mirror".into(),
                "urn:local".into(),
                "catalog".into()
            ),
        ]
    );
    assert!(
        map["entries"][0]["digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    let summary = get(&s.app, "/api/v1/datasets/t/ontology").await.json();
    assert_eq!(edge(&summary, "http://ex.org/lib")["via"], "map");
    assert_eq!(
        edge(&summary, "http://ex.org/mirror")["graphs"],
        json!(["urn:local"])
    );
    // the same upload again changes nothing
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/imports/catalog",
        &[(header::CONTENT_TYPE.as_str(), &ct)],
        &body,
    )
    .await;
    assert_eq!(r.json()["changed"], false, "{}", r.text());
    // a catalog with a document type declaration is refused before anything changes
    let commit = summary["commit"].clone();
    let bad_catalog = CATALOG.replacen("?>", "?><!DOCTYPE catalog [ <!ENTITY x \"y\"> ]>", 1);
    let (ct2, body2) = multipart(&[
        ("catalog", "c.xml", &bad_catalog),
        ("lib.ttl", "lib.ttl", "<urn:x> <urn:y> <urn:z> ."),
    ]);
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/imports/catalog",
        &[(header::CONTENT_TYPE.as_str(), &ct2)],
        &body2,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("document type"), "{}", r.text());
    // a file that does not parse is refused before anything changes
    let (ct3, body3) = multipart(&[
        ("catalog", "c.xml", CATALOG),
        ("lib.ttl", "lib.ttl", "this is not turtle"),
    ]);
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/imports/catalog",
        &[(header::CONTENT_TYPE.as_str(), &ct3)],
        &body3,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // so is a catalog cut off before its end, although its entries are usable
    let truncated = CATALOG.replace("</catalog>", "");
    let (ct4, body4) = multipart(&[
        ("catalog", "c.xml", &truncated),
        ("lib.ttl", "lib.ttl", "<urn:x> <urn:y> <urn:z> ."),
    ]);
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/imports/catalog",
        &[(header::CONTENT_TYPE.as_str(), &ct4)],
        &body4,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
    // an entry as the map gives it (and as an import-map-unwritten answer lists it) can be
    // set again whole, keeping its source, file and digest
    let r = get(&s.app, "/api/v1/datasets/t/ontology/imports").await;
    let rev = r.headers[header::ETAG].to_str().unwrap().to_string();
    let lib_entry = r.json()["entries"][0].clone();
    assert_eq!(lib_entry["iri"], "http://ex.org/lib");
    let ct = (header::CONTENT_TYPE.as_str(), "application/json");
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &rev)],
        r#"{"remove": ["http://ex.org/lib"]}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rev = r.headers[header::ETAG].to_str().unwrap().to_string();
    let replay = json!({"set": {"http://ex.org/lib": lib_entry}}).to_string();
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &rev)],
        &replay,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["entries"][0], lib_entry);
    // an entry object is validated like the map file
    let rev = r.headers[header::ETAG].to_str().unwrap().to_string();
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[ct, ("if-match", &rev)],
        r#"{"set": {"http://ex.org/q": {"graph": "urn:g", "source": "fetch", "other": 1}}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn a_protected_branch_refuses_a_catalog_and_a_fetch() {
    let s = persistent();
    let ds = s._state.get("h").unwrap();
    ds.dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    ds.dataset.set_branch_protected("dev", true).unwrap();
    let (ct, body) = multipart(&[
        ("catalog", "catalog-v001.xml", CATALOG),
        ("lib.ttl", "lib.ttl", "<urn:a> <urn:b> <urn:c> ."),
    ]);
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/imports/catalog?branch=dev",
        &[(header::CONTENT_TYPE.as_str(), &ct)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // a catalog that only maps changes no graph, and is refused before the map changes
    let (ct, body) = multipart(&[(
        "catalog",
        "c.xml",
        r#"<catalog><uri name="http://ex.org/z" uri="urn:z"/></catalog>"#,
    )]);
    let r = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/imports/catalog?branch=dev",
        &[(header::CONTENT_TYPE.as_str(), &ct)],
        &body,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/imports/fetch?branch=dev",
        json!({"iri": "http://ex.org/far"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/ontology/imports")
            .await
            .json()["entries"],
        json!([])
    );
}

/// A server that answers every request with `body` as Turtle and `etag`.
fn serve_turtle(body: &'static str, etag: &'static str) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\ncontent-type: text/turtle\r\netag: {etag}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

#[tokio::test]
async fn a_fetch_loads_an_import_and_a_refresh_of_the_same_document_commits_nothing() {
    let port = serve_turtle(
        "<http://ex.org/Far> a <http://www.w3.org/2002/07/owl#Class> .",
        "\"v1\"",
    );
    let s = server_with_outbound(true);
    update(&s.app, "t", "INSERT DATA { <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <http://ex.org/far> }").await;
    let location = format!("http://127.0.0.1:{port}/far.ttl");
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/imports/fetch",
        json!({"iri": "http://ex.org/far", "location": location}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["changed"], true);
    assert_eq!(j["entry"]["etag"], "\"v1\"");
    assert_eq!(j["entry"]["graph"], "http://ex.org/far");
    assert_eq!(j["entry"]["location"], location);
    assert_eq!(j["entry"]["branch"], "main");
    assert!(
        j["entry"]["digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    let summary = get(&s.app, "/api/v1/datasets/t/ontology").await.json();
    assert_eq!(
        edge(&summary, "http://ex.org/far")["graphs"],
        json!(["http://ex.org/far"])
    );
    // a refresh reads the recorded location again
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/imports/fetch",
        json!({"iri": "http://ex.org/far"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], false);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        summary["commit"]
    );
    // only http and https locations are fetched
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/imports/fetch",
        json!({"iri": "http://ex.org/x", "location": "file:///etc/passwd"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn the_outbound_policy_refuses_a_fetch_and_nothing_changes() {
    let port = serve_turtle("<urn:a> <urn:b> <urn:c> .", "\"v1\"");
    let s = server_with_outbound(false);
    let commit = get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"].clone();
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/imports/fetch",
        json!({"iri": "http://ex.org/far", "location": format!("http://127.0.0.1:{port}/x.ttl")}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology/imports")
            .await
            .json()["entries"],
        json!([])
    );
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
}

/// A classification that leaves an axiom out is not complete, names the classes it may
/// miss, and is refused when strict (roadmap item 1271).
#[tokio::test]
async fn classify_reports_what_a_left_out_axiom_reaches_and_strict_refuses_it() {
    // A transitive property is not simple and cannot be counted in OWL 2 DL.
    // The existential brings both r and B into A's module.
    let s = server_of(
        r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology .
:A a owl:Class . :B a owl:Class . :X a owl:Class . :Y a owl:Class .
:r a owl:ObjectProperty , owl:TransitiveProperty .
:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] .
:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:onClass :B ;
    owl:maxQualifiedCardinality "1"^^<http://www.w3.org/2001/XMLSchema#nonNegativeInteger> ] .
:X rdfs:subClassOf :Y .
:k a owl:NamedIndividual , :X .
"#,
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["complete"], false, "{j}");
    assert_eq!(j["completeForTaken"], true, "{j}");
    assert_eq!(j["partial"], false, "{j}");
    assert_eq!(j["excludedCount"], 1, "{j}");
    assert_eq!(j["incomplete"], json!(["http://ex.org/A"]), "{j}");
    assert_eq!(j["consistency"], "consistent", "{j}");
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true, "strict": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    let j = r.json();
    assert_eq!(j["code"], "classification-incomplete", "{j}");
    assert!(
        j["error"]
            .as_str()
            .unwrap()
            .contains("ObjectMaxCardinality"),
        "{j}"
    );
    // strict as a query parameter refuses a terminology-only run that leaves assertions unread
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?strict=true&assertions=false",
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    let j = r.json();
    assert_eq!(j["code"], "classification-incomplete", "{j}");
    assert!(
        j["error"].as_str().unwrap().contains("assertion-not-read"),
        "{j}"
    );
    // strict as a query parameter, on an answer that is complete
    let complete = server_of(
        r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology .
:A a owl:Class . :B a owl:Class . :C a owl:Class . :X a owl:Class . :Y a owl:Class .
:A rdfs:subClassOf [ a owl:Class ; owl:unionOf ( :B :C ) ] .
:X rdfs:subClassOf :Y .
"#,
    );
    let r = post(
        &complete.app,
        "/api/v1/datasets/t/ontology/classify?strict=true",
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["complete"], true);
}

const DL663_TRAILING_SUPERROLES: &str = include_str!(
    "../../../sparkles-owl/tests/fixtures/dl663_top_chain_default/03-trailing-superroles.ofn"
);
const DL663_CLASSIFY: &str = "/api/v1/datasets/t/ontology/classify?graph=urn%3Adl663%3Ainput";
const DL663_GAP: &str = "property chains through the top object property";

async fn dl663_classification_server() -> Server {
    let s = server();
    // Supply declarations for the reverse RDF mapping of the retained OFN fixture.
    let body = DL663_TRAILING_SUPERROLES.replacen(
        "Ontology(",
        "Ontology(<urn:dl663:input>
         Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:D))
         Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s))
         Declaration(ObjectProperty(:t)) Declaration(ObjectProperty(:g))
         ",
        1,
    );
    let r = send(
        &s.app,
        "PUT",
        "/t/data?graph=urn%3Adl663%3Ainput",
        &[(header::CONTENT_TYPE.as_str(), sparkles::io::OFN_MEDIA_TYPE)],
        &body,
    )
    .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.text());
    s
}

#[tokio::test]
async fn dl663_http_default_classification_includes_the_projected_parent() {
    let s = dl663_classification_server().await;
    let about = "urn:top-domain:A";
    let r = post(&s.app, DL663_CLASSIFY, json!({"about": about})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let plain = r.json();
    assert_eq!(plain["reused"], false, "{plain}");
    assert_eq!(plain["complete"], false, "{plain}");
    assert_eq!(plain["completeForTaken"], true, "{plain}");
    assert_eq!(plain["excludedCount"], 1, "{plain}");
    assert_eq!(plain["excluded"][0]["partial"], DL663_GAP, "{plain}");

    let r = post(
        &s.app,
        DL663_CLASSIFY,
        json!({"projection": "frame", "about": about}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let projected = r.json();
    let frame = &projected["frame"];
    assert_eq!(
        projected["classificationSource"],
        plain["classificationSource"]
    );
    assert_eq!(
        projected["classificationSource"]["producer"]["elOnly"],
        false
    );
    assert_eq!(frame["result"]["resultId"], plain["resultId"]);
    assert_eq!(frame["retention"]["kept"], true);
    assert_eq!(frame["retention"]["resultId"], plain["resultId"]);
    assert_eq!(frame["result"]["elOnly"], false);
    assert_eq!(frame["outcome"]["complete"], false);
    assert_eq!(frame["outcome"]["partial"], false);
    assert_eq!(frame["outcome"]["unmappedCount"], 0);
    assert_eq!(frame["excluded"]["total"], 1);
    let e = &frame["excluded"]["items"][0];
    assert_eq!(
        e["gap"],
        json!({"kind": "partiallyUsed", "reason": DL663_GAP})
    );
    let original = sparkles::owl::ofn_read::parse_axiom(
        "SubObjectPropertyOf(ObjectPropertyChain(<urn:top-domain:r> owl:topObjectProperty) <urn:top-domain:t>)",
        &[],
    )
    .unwrap();
    assert_eq!(e["axiom"], sparkles::owl::json::axiom(&original));

    let r = post(&s.app, DL663_CLASSIFY, json!({"about": "urn:top-domain:C"})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        !r.json()["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&json!("urn:top-domain:D"))
    );
    assert!(
        frame["parents"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["iri"] == "urn:top-domain:D")
            && plain["class"]["superClasses"]
                .as_array()
                .unwrap()
                .contains(&json!("urn:top-domain:D")),
        "dl663 missing: HTTP default projected domain",
    );
    println!("dl663 ok: HTTP default projected domain");
}

#[tokio::test]
async fn dl663_http_strict_refusal_leaves_the_target_unpublished() {
    let s = dl663_classification_server().await;
    let ds = s._state.get("t").unwrap();
    let head = ds.store.head_commit().seq;
    let r = post(
        &s.app,
        DL663_CLASSIFY,
        json!({"strict": true, "target": "urn:dl663:target"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    let j = r.json();
    assert_eq!(j["code"], "classification-incomplete", "{j}");
    let message = j["error"].as_str().unwrap();
    assert!(
        message.contains("ObjectPropertyChain") && message.contains(DL663_GAP),
        "{j}"
    );
    assert_eq!(ds.store.head_commit().seq, head);

    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?graph=urn%3Adl663%3Atarget",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["total"], 0);
    println!("dl663 ok: HTTP strict leaves target unpublished");
}

#[tokio::test]
async fn patterns_preview_dry_run_and_atomic_apply_robot_and_dosdp() {
    let s = server();
    let ds = s._state.get("t").unwrap();
    let initial_head = ds.store.head_commit().seq;

    let robot_body = json!({
        "table": {
            "format": "csv",
            "data": "ID,Label,Type,Parent,Note\nID,LABEL@en,TYPE,SC %,A rdfs:comment\nex:Lecturer,Lecturer,owl:Class,ex:Person,Teaches classes\nex:Seminar,Seminar,owl:Class,ex:Course,Small class\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        },
        "declare": true,
        "limit": 50
    });

    // 1. Preview returns generated axioms, diff summary, ETag, and leaves dataset unchanged.
    let prev = post(
        &s.app,
        "/api/v1/datasets/t/ontology/patterns/preview",
        robot_body.clone(),
    )
    .await;
    assert_eq!(prev.status, StatusCode::OK, "{}", prev.text());
    let etag = prev
        .headers
        .get(header::ETAG)
        .expect("preview returns ETag")
        .to_str()
        .unwrap()
        .to_string();
    let pj = prev.json();
    assert_eq!(pj["valid"], true);
    assert_eq!(pj["rowsProcessed"], 2);
    assert_eq!(pj["rowsWithErrors"], 0);
    assert!(pj["newAxioms"].as_u64().unwrap() >= 6);
    assert!(pj["estimatedTriples"].as_u64().unwrap() >= 6);
    assert_eq!(ds.store.head_commit().seq, initial_head);

    // 2. Dry-run apply returns WritePreview parity without committing.
    let dry_body = json!({
        "table": robot_body["table"],
        "spec": robot_body["spec"],
        "declare": true,
        "message": "Import roles from ROBOT sheet"
    });
    let dry = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/patterns/apply?dryRun=true",
        &[("content-type", "application/json"), ("if-match", &etag)],
        &dry_body.to_string(),
    )
    .await;
    assert_eq!(dry.status, StatusCode::OK, "{}", dry.text());
    let dj = dry.json();
    assert_eq!(dj["dryRun"], true, "{dj}");
    assert!(dj["commit"]["inserted"].as_u64().unwrap() >= 6, "{dj}");
    assert_eq!(ds.store.head_commit().seq, initial_head);

    // 3. Apply commits atomically in one commit with If-Match.
    let applied = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/patterns/apply?receipt=true",
        &[("content-type", "application/json"), ("if-match", &etag)],
        &dry_body.to_string(),
    )
    .await;
    assert_eq!(applied.status, StatusCode::OK, "{}", applied.text());
    let aj = applied.json();
    assert_eq!(aj["committed"], true, "{aj}");
    assert!(aj["added"].as_u64().unwrap() >= 6);
    assert_eq!(aj["pattern"]["rowsProcessed"], 2);
    assert_eq!(ds.store.head_commit().seq, initial_head + 1);

    // 4. Reusing stale If-Match returns 412 Precondition Failed.
    let stale = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/patterns/apply",
        &[("content-type", "application/json"), ("if-match", &etag)],
        &dry_body.to_string(),
    )
    .await;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.text()
    );

    // 5. DOSDP pattern mode with errors aborts by default (422) and commits valid rows with onError=skip.
    let dosdp_err = json!({
        "table": {
            "data": "cls,parent\nAdjunct,ex:Person\nBad One,not a valid ( expr\n"
        },
        "spec": {
            "mode": "pattern",
            "baseIri": "http://ex.org/",
            "prefixes": { "ex": "http://ex.org/" },
            "declarations": [{ "column": "cls", "kind": "Class" }],
            "rules": [{
                "name": "sub",
                "template": "${cls|iri} SubClassOf ${parent}",
                "syntax": "manchester"
            }]
        }
    });
    let aborted = post(
        &s.app,
        "/api/v1/datasets/t/ontology/patterns/apply",
        dosdp_err.clone(),
    )
    .await;
    assert_eq!(
        aborted.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        aborted.text()
    );
    assert_eq!(aborted.json()["code"], "pattern-errors");
    assert_eq!(ds.store.head_commit().seq, initial_head + 1);

    let mut dosdp_skip = dosdp_err;
    dosdp_skip["onError"] = json!("skip");
    let skipped = post(
        &s.app,
        "/api/v1/datasets/t/ontology/patterns/apply",
        dosdp_skip,
    )
    .await;
    assert_eq!(skipped.status, StatusCode::OK, "{}", skipped.text());
    let sj = skipped.json();
    assert_eq!(sj["committed"], true, "{sj}");
    assert_eq!(sj["pattern"]["rowsWithErrors"], 1);
    assert_eq!(ds.store.head_commit().seq, initial_head + 2);
}

#[tokio::test]
async fn patterns_preview_assertion_parity_row_atomicity_and_refusal_ordering() {
    let s = persistent();
    let ds = s._state.get("h").unwrap();

    // 1. Apply an individual + class assertion + object property assertion table, then
    //    re-preview: store-resident assertions must be reported as `existing` with 0 new
    //    axioms and 0 estimated triples (matching apply).
    let ind_body = json!({
        "table": {
            "format": "tsv",
            "data": "ID\tClass\tTeaches\nID\tTYPE\tI ex:teaches\nex:bob\tex:Professor\tex:logic\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        },
        "declare": true
    });
    let first_prev = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        ind_body.clone(),
    )
    .await;
    assert_eq!(first_prev.status, StatusCode::OK, "{}", first_prev.text());
    let fpj = first_prev.json();
    assert_eq!(fpj["valid"], true);
    assert_eq!(fpj["newAxioms"], 3, "{fpj}");
    assert_eq!(fpj["existingAxioms"], 0, "{fpj}");

    // Dry-run with changes=50 returns triple sample quads.
    let dry = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply?dryRun=true&changes=50",
        ind_body.clone(),
    )
    .await;
    assert_eq!(dry.status, StatusCode::OK, "{}", dry.text());
    let dj = dry.json();
    assert!(
        !dj["changes"]["quads"].as_array().unwrap().is_empty(),
        "dryRun with changes=50 must return quads: {dj}"
    );

    let applied = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply",
        ind_body.clone(),
    )
    .await;
    assert_eq!(applied.status, StatusCode::OK, "{}", applied.text());
    assert_eq!(applied.json()["committed"], true);

    let second_prev = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        ind_body,
    )
    .await;
    assert_eq!(second_prev.status, StatusCode::OK, "{}", second_prev.text());
    let spj = second_prev.json();
    assert_eq!(
        spj["newAxioms"], 0,
        "repeat preview must see stored assertions: {spj}"
    );
    assert_eq!(spj["existingAxioms"], 3, "{spj}");
    assert_eq!(spj["estimatedTriples"], 0, "{spj}");

    // 2. Row-atomic onError=skip: Row 2 has a valid declaration (`ex:ValidBadRow`) AND a
    //    broken restriction; skipping it must NOT commit `Declaration(Class(ex:ValidBadRow))`.
    let partial_row = json!({
        "table": {
            "data": "ID,Parent\nID,SC %\nex:GoodRow,ex:Person\nex:ValidBadRow,not valid ( syntax\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        },
        "onError": "skip"
    });
    let skip_resp = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply",
        partial_row,
    )
    .await;
    assert_eq!(skip_resp.status, StatusCode::OK, "{}", skip_resp.text());
    let sj = skip_resp.json();
    assert_eq!(sj["committed"], true, "{sj}");
    assert_eq!(sj["pattern"]["rowsWithErrors"], 1);
    let entities = get(&s.app, "/api/v1/datasets/h/ontology/entities?kind=Class")
        .await
        .json();
    let entity_text = entities.to_string();
    assert!(
        entity_text.contains("http://ex.org/GoodRow"),
        "{entity_text}"
    );
    assert!(
        !entity_text.contains("http://ex.org/ValidBadRow"),
        "failed row's declaration must not commit under onError=skip: {entity_text}"
    );

    // 3. Structural spec errors refuse commit even under onError=skip.
    let structural_err = json!({
        "table": { "data": "ID,Parent\nID,NO_SUCH_DIRECTIVE\nex:X,ex:Person\n" },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        },
        "onError": "skip"
    });
    let struct_resp = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply",
        structural_err,
    )
    .await;
    assert_eq!(
        struct_resp.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        struct_resp.text()
    );
    assert_eq!(struct_resp.json()["code"], "pattern-errors");

    // 4. Stale If-Match and protected branch refuse BEFORE 422 pattern-errors.
    let invalid_pattern = json!({
        "table": { "data": "ID,Parent\nID,SC %\nex:Bad,not valid (\n" },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let stale_tag = format!("W/\"{}:0:owl\"", ds.store.dataset_id());
    let stale_resp = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/patterns/apply",
        &[
            ("content-type", "application/json"),
            ("if-match", &stale_tag),
        ],
        &invalid_pattern.to_string(),
    )
    .await;
    assert_eq!(
        stale_resp.status,
        StatusCode::PRECONDITION_FAILED,
        "stale If-Match must win over 422 pattern-errors: {}",
        stale_resp.text()
    );

    // 5. Import-target digest change invalidates preview ETag on apply with 412.
    let valid_pattern = json!({
        "table": { "data": "ID,Parent\nID,SC %\nex:AfterImport,ex:Person\n" },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let prev_before_import = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        valid_pattern.clone(),
    )
    .await;
    assert_eq!(prev_before_import.status, StatusCode::OK);
    let tag_before = prev_before_import.headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let imp_get = get(&s.app, "/api/v1/datasets/h/ontology/imports").await;
    assert_eq!(imp_get.status, StatusCode::OK, "{}", imp_get.text());
    let imp_etag = imp_get.headers[header::ETAG].to_str().unwrap().to_string();
    let patch_imp = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/h/ontology/imports",
        &[
            ("content-type", "application/json"),
            ("if-match", &imp_etag),
        ],
        &json!({ "set": { "http://ex.org/imp": "http://ex.org/g-imp" } }).to_string(),
    )
    .await;
    assert_eq!(patch_imp.status, StatusCode::OK, "{}", patch_imp.text());
    let apply_after_import = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/patterns/apply",
        &[
            ("content-type", "application/json"),
            ("if-match", &tag_before),
        ],
        &valid_pattern.to_string(),
    )
    .await;
    assert_eq!(
        apply_after_import.status,
        StatusCode::PRECONDITION_FAILED,
        "import map change must invalidate preview ETag: {}",
        apply_after_import.text()
    );

    // 6. Protected branch returns 403 branch-protected BEFORE 422 pattern-errors.
    ds.dataset
        .create_branch("locked", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds.dataset.set_branch_protected("locked", true).unwrap();
    let prot_resp = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply?branch=locked",
        invalid_pattern,
    )
    .await;
    assert_eq!(
        prot_resp.status,
        StatusCode::FORBIDDEN,
        "branch-protected must win over 422 pattern-errors: {}",
        prot_resp.text()
    );
    assert_eq!(prot_resp.json()["code"], "branch-protected");
}

#[tokio::test]
async fn patterns_apply_refuses_read_only_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.read_only = true;
    let state = Arc::new(st);
    let ds = state.attach("ro", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state);
    let body = json!({
        "table": { "data": "ID,Parent\nID,SC %\nex:A,ex:Person\n" },
        "spec": { "mode": "robot", "headerTemplateRow": true, "prefixes": { "ex": "http://ex.org/" } }
    });
    assert_eq!(
        post(
            &app,
            "/api/v1/datasets/ro/ontology/patterns/preview",
            body.clone()
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        post(&app, "/api/v1/datasets/ro/ontology/patterns/apply", body)
            .await
            .status,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn patterns_r2_triple_limit_parity_dry_run_precondition_prefix_etag_and_response_caps() {
    let s = persistent();
    let ds = s._state.get("h").unwrap();

    // 1. Triple-limit parity (507 triple-limit) across preview, apply (abort & skip), and
    //    apply?dryRun=true under tight max_triples, leaving head unchanged.
    {
        let lim = sparkles::owl::patterns::Limits {
            max_triples: 4,
            ..Default::default()
        };
        *s._state.pattern_test_limits.lock() = Some((lim, 16 * 1024 * 1024));
    }
    let over_triples_body = json!({
        "table": {
            "data": "ID,Parent\nID,SC %\nex:C1,ex:Person\nex:C2,ex:Person\nex:C3,ex:Person\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        },
        "declare": true
    });
    let head_before = ds.store.head_commit().seq;

    let prev_507 = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        over_triples_body.clone(),
    )
    .await;
    assert_eq!(
        prev_507.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        prev_507.text()
    );
    assert_eq!(prev_507.json()["code"], "triple-limit");

    let apply_abort_507 = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply",
        over_triples_body.clone(),
    )
    .await;
    assert_eq!(
        apply_abort_507.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        apply_abort_507.text()
    );
    assert_eq!(apply_abort_507.json()["code"], "triple-limit");
    assert_eq!(ds.store.head_commit().seq, head_before);

    let mut over_skip = over_triples_body.clone();
    over_skip["onError"] = json!("skip");
    let apply_skip_507 = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply",
        over_skip,
    )
    .await;
    assert_eq!(
        apply_skip_507.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        apply_skip_507.text()
    );
    assert_eq!(apply_skip_507.json()["code"], "triple-limit");
    assert_eq!(ds.store.head_commit().seq, head_before);

    let dry_507 = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply?dryRun=true",
        over_triples_body,
    )
    .await;
    assert_eq!(
        dry_507.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        dry_507.text()
    );
    assert_eq!(dry_507.json()["code"], "triple-limit");
    assert_eq!(ds.store.head_commit().seq, head_before);

    // Reset limits for subsequent checks.
    *s._state.pattern_test_limits.lock() = None;

    // 2. Stale If-Match + dryRun=true + invalid table row MUST return 412 with dry-run
    //    precondition-failed headers, NOT 422 pattern-errors.
    let invalid_table = json!({
        "table": { "data": "ID,Parent\nID,SC %\nex:Bad,not valid (\n" },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let stale_tag = format!(
        "W/\"{}:0:owl-patterns.0000000000000000\"",
        ds.store.dataset_id()
    );
    let dry_stale = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/patterns/apply?dryRun=true",
        &[
            ("content-type", "application/json"),
            ("if-match", &stale_tag),
        ],
        &invalid_table.to_string(),
    )
    .await;
    assert_eq!(
        dry_stale.status,
        StatusCode::PRECONDITION_FAILED,
        "stale dry-run If-Match must win over 422 pattern-errors: {}",
        dry_stale.text()
    );
    assert_eq!(
        dry_stale
            .headers
            .get("sparkles-dry-run")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    assert_eq!(
        dry_stale
            .headers
            .get("sparkles-dry-run-outcome")
            .and_then(|v| v.to_str().ok()),
        Some("precondition-failed")
    );

    // 3. Same-head dataset prefix rebind MUST invalidate the pattern preview ETag (412).
    ds.store.set_prefix("dyn", "http://dyn1.org/").unwrap();
    let prefix_body = json!({
        "table": { "data": "ID,Parent\nID,SC %\ndyn:Heart,ex:Person\n" },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let prev_pref = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        prefix_body.clone(),
    )
    .await;
    assert_eq!(prev_pref.status, StatusCode::OK, "{}", prev_pref.text());
    let pref_tag = prev_pref.headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        pref_tag.contains(":owl-patterns."),
        "expected owl-patterns ETag, got {pref_tag}"
    );
    let head_same = ds.store.head_commit().seq;
    // Mutate dataset prefix with NO commit.
    ds.store.set_prefix("dyn", "http://dyn2.org/").unwrap();
    assert_eq!(ds.store.head_commit().seq, head_same);

    let apply_rebound = send(
        &s.app,
        "POST",
        "/api/v1/datasets/h/ontology/patterns/apply",
        &[
            ("content-type", "application/json"),
            ("if-match", &pref_tag),
        ],
        &prefix_body.to_string(),
    )
    .await;
    assert_eq!(
        apply_rebound.status,
        StatusCode::PRECONDITION_FAILED,
        "same-head prefix rebind must invalidate preview ETag: {}",
        apply_rebound.text()
    );
    assert_eq!(ds.store.head_commit().seq, head_same);

    // 4. Queued apply under writer-lock contention: if import map changes while queued
    //    for the writer lock, apply must check and evaluate under ONE single context
    //    captured after acquiring the writer lock.
    let prev_q = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        prefix_body.clone(),
    )
    .await;
    assert_eq!(prev_q.status, StatusCode::OK);
    let tag_q = prev_q.headers[header::ETAG].to_str().unwrap().to_string();
    let imp_get = get(&s.app, "/api/v1/datasets/h/ontology/imports").await;
    let imp_etag = imp_get.headers[header::ETAG].to_str().unwrap().to_string();

    // Hold the dataset writer lock so the apply task queues behind it.
    let held_txn = ds
        .store
        .try_write_with(
            sparkles::commit::CommitKind::Update,
            sparkles::guard::WriteOptions::default(),
        )
        .unwrap();
    let app_clone = s.app.clone();
    let body_str = prefix_body.to_string();
    let tag_q_clone = tag_q.clone();
    let apply_task = tokio::spawn(async move {
        send(
            &app_clone,
            "POST",
            "/api/v1/datasets/h/ontology/patterns/apply",
            &[
                ("content-type", "application/json"),
                ("if-match", &tag_q_clone),
            ],
            &body_str,
        )
        .await
    });
    // Give the apply request a moment to parse and block on the writer lock, then mutate
    // the import map while it is queued before releasing the writer lock.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let patch_imp = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/h/ontology/imports",
        &[
            ("content-type", "application/json"),
            ("if-match", &imp_etag),
        ],
        &json!({ "set": { "http://ex.org/queued-imp": "http://ex.org/g-queued" } }).to_string(),
    )
    .await;
    assert_eq!(patch_imp.status, StatusCode::OK, "{}", patch_imp.text());
    drop(held_txn);

    let queued_resp = apply_task.await.unwrap();
    assert_eq!(
        queued_resp.status,
        StatusCode::PRECONDITION_FAILED,
        "queued apply must observe the import map under the writer lock and fail 412: {}",
        queued_resp.text()
    );

    // 5. Tight byte limits on preview (long namespace + annotations) and apply response
    //    ceiling (truncating addedAxioms cleanly, including entry 0 on preview).
    let long_ns = format!("http://example.org/{}/", "n".repeat(1_500));
    let long_ns_body = json!({
        "table": { "data": "ID,Note\nID,A rdfs:comment\np:1,hello\np:2,world\np:3,again\n" },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "p": long_ns }
        }
    });
    {
        let lim = sparkles::owl::patterns::Limits {
            max_total_expanded_bytes: 5_000,
            ..Default::default()
        };
        *s._state.pattern_test_limits.lock() = Some((lim, 512));
    }
    let prev_budget = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        long_ns_body,
    )
    .await;
    assert_eq!(prev_budget.status, StatusCode::OK, "{}", prev_budget.text());
    let pbj = prev_budget.json();
    assert_eq!(pbj["valid"], false, "{pbj}");
    assert!(
        pbj["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "expansion-bytes-limit"),
        "expected expansion-bytes-limit diagnostic: {pbj}"
    );

    // Replicated >A annotation bytes on preview also hit expansion-bytes-limit before cloning.
    let rep_ann_body = json!({
        "table": {
            "data": format!(
                "ID,Parents,Note\nID,SC % SPLIT=|,>A rdfs:comment\nex:Rep,ex:A|ex:B|ex:C|ex:D|ex:E|ex:F|ex:G|ex:H|ex:I|ex:J,{}\n",
                "z".repeat(600)
            )
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let prev_rep = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        rep_ann_body,
    )
    .await;
    assert_eq!(prev_rep.status, StatusCode::OK, "{}", prev_rep.text());
    let prj = prev_rep.json();
    assert_eq!(prj["valid"], false, "{prj}");
    assert!(
        prj["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "expansion-bytes-limit"),
        "expected replicated >A expansion-bytes-limit diagnostic: {prj}"
    );

    // Preview response byte ceiling must cap the full serialized response (including
    // entry 0, long ontology labels, and diagnostics).
    {
        let lim = sparkles::owl::patterns::Limits::default();
        *s._state.pattern_test_limits.lock() = Some((lim, 420));
    }
    let small_ok_body = json!({
        "table": {
            "data": "ID,Parent\nID,SC %\nex:CapA,ex:Person\nex:CapB,ex:Person\nex:CapC,ex:Person\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let prev_capped = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        small_ok_body.clone(),
    )
    .await;
    assert_eq!(prev_capped.status, StatusCode::OK, "{}", prev_capped.text());
    assert!(
        prev_capped.body.len() <= 420,
        "preview response exceeded 420-byte cap: {} bytes: {}",
        prev_capped.body.len(),
        prev_capped.text()
    );
    let pcj = prev_capped.json();
    assert_eq!(pcj["axiomsTruncated"], true, "{pcj}");
    assert_eq!(
        pcj["axioms"].as_array().unwrap().len(),
        0,
        "entry 0 must not bypass tight preview response byte cap: {pcj}"
    );

    // Preview with an existing long ontology label must bail out in Manchester bounded
    // rendering and stay within the serialized response byte ceiling.
    let long_label = "L".repeat(2_000);
    let add_long_label = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({
            "add": [format!("AnnotationAssertion(rdfs:label <http://ex.org/Person> \"{long_label}\")")]
        }),
    )
    .await;
    assert_eq!(
        add_long_label.status,
        StatusCode::OK,
        "{}",
        add_long_label.text()
    );
    {
        let lim = sparkles::owl::patterns::Limits::default();
        *s._state.pattern_test_limits.lock() = Some((lim, 1_200));
    }
    let prev_long_label = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        small_ok_body.clone(),
    )
    .await;
    assert_eq!(
        prev_long_label.status,
        StatusCode::OK,
        "{}",
        prev_long_label.text()
    );
    assert!(
        prev_long_label.body.len() <= 1_200,
        "preview with long ontology label exceeded 1200-byte cap: {} bytes",
        prev_long_label.body.len()
    );
    let pllj = prev_long_label.json();
    assert_eq!(pllj["axiomsTruncated"], true, "{pllj}");

    // Apply response byte ceiling bounds addedAxioms and serialized body length (without
    // and with receipt=true).
    {
        let lim = sparkles::owl::patterns::Limits::default();
        *s._state.pattern_test_limits.lock() = Some((lim, 1_200));
    }
    let apply_capped = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply",
        small_ok_body.clone(),
    )
    .await;
    assert_eq!(
        apply_capped.status,
        StatusCode::OK,
        "{}",
        apply_capped.text()
    );
    assert!(
        apply_capped.body.len() <= 1_200,
        "apply response exceeded 1200-byte cap: {} bytes: {}",
        apply_capped.body.len(),
        apply_capped.text()
    );
    let acj = apply_capped.json();
    assert_eq!(acj["committed"], true, "{acj}");
    assert_eq!(acj["axiomsTruncated"], true, "{acj}");
    assert!(
        acj["addedAxioms"].as_array().unwrap().len() < acj["added"].as_u64().unwrap() as usize,
        "apply response byte cap must bound rendered addedAxioms: {acj}"
    );

    let receipt_body = json!({
        "table": {
            "data": "ID,Parent\nID,SC %\nex:RecA,ex:Person\nex:RecB,ex:Person\nex:RecC,ex:Person\nex:RecD,ex:Person\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let apply_receipt_capped = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply?receipt=true",
        receipt_body,
    )
    .await;
    assert_eq!(
        apply_receipt_capped.status,
        StatusCode::OK,
        "{}",
        apply_receipt_capped.text()
    );
    assert!(
        apply_receipt_capped.body.len() <= 1_200,
        "apply?receipt=true response exceeded 1200-byte cap: {} bytes: {}",
        apply_receipt_capped.body.len(),
        apply_receipt_capped.text()
    );
    let arcj = apply_receipt_capped.json();
    assert_eq!(arcj["committed"], true, "{arcj}");
    assert_eq!(arcj["axiomsTruncated"], true, "{arcj}");
    assert!(
        arcj["commit"].is_object(),
        "receipt must be present: {arcj}"
    );

    // OFN `# "` comment bypass and ROBOT `I <data-prop>` typed literal prefix expansion
    // are both caught under tight expanded-byte limits on HTTP preview.
    let add_dp = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({ "add": ["Declaration(DataProperty(<http://ex.org/score>))"] }),
    )
    .await;
    assert_eq!(add_dp.status, StatusCode::OK, "{}", add_dp.text());
    {
        let lim = sparkles::owl::patterns::Limits {
            max_total_expanded_bytes: 1_200,
            ..sparkles::owl::patterns::Limits::default()
        };
        *s._state.pattern_test_limits.lock() = Some((lim, 64 * 1024));
    }
    let long_ns = format!("http://ex.org/{}/", "p".repeat(500));
    let ofn_comment_body = json!({
        "table": { "data": "a\nx\n" },
        "spec": {
            "mode": "pattern",
            "prefixes": { "p": long_ns },
            "rules": [{
                "syntax": "functional",
                "template": "# \"\nSubClassOf(p:${a} ObjectIntersectionOf(p:1 p:2 p:3 p:4))"
            }]
        }
    });
    let prev_ofn_comment = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        ofn_comment_body,
    )
    .await;
    assert_eq!(
        prev_ofn_comment.status,
        StatusCode::OK,
        "{}",
        prev_ofn_comment.text()
    );
    let pocj = prev_ofn_comment.json();
    assert_eq!(pocj["valid"], false, "{pocj}");
    assert!(
        pocj["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "expansion-bytes-limit"),
        "OFN comment quote bypass must hit expansion-bytes-limit: {pocj}"
    );

    let dp_lit_body = json!({
        "table": {
            "data": "ID,Score\nID,I ex:score\nex:i1,\"\"\"1\"\"^^p:t\"\nex:i2,\"\"\"2\"\"^^p:t\"\nex:i3,\"\"\"3\"\"^^p:t\"\nex:i4,\"\"\"4\"\"^^p:t\"\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/", "p": format!("http://ex.org/{}/", "q".repeat(500)) }
        }
    });
    let prev_dp_lit = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        dp_lit_body,
    )
    .await;
    assert_eq!(prev_dp_lit.status, StatusCode::OK, "{}", prev_dp_lit.text());
    let pdlj = prev_dp_lit.json();
    assert_eq!(pdlj["valid"], false, "{pdlj}");
    assert!(
        pdlj["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "expansion-bytes-limit"),
        "ROBOT I <data-prop> typed literal expansion must hit expansion-bytes-limit: {pdlj}"
    );

    // Multi-triple unannotated axiom exceeding max_triples is refused cleanly with 507
    // without materializing RDF triples during presence checks.
    {
        let lim = sparkles::owl::patterns::Limits {
            max_triples: 5,
            ..sparkles::owl::patterns::Limits::default()
        };
        *s._state.pattern_test_limits.lock() = Some((lim, 64 * 1024));
    }
    let multi_triple_body = json!({
        "table": { "data": "c\nex:Complex\n" },
        "spec": {
            "mode": "pattern",
            "prefixes": { "ex": "http://ex.org/" },
            "rules": [{
                "syntax": "functional",
                "template": "SubClassOf(${c} ObjectIntersectionOf(ex:C1 ex:C2 ex:C3 ex:C4))"
            }]
        }
    });
    let prev_multi = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/preview",
        multi_triple_body,
    )
    .await;
    assert_eq!(
        prev_multi.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        prev_multi.text()
    );
    assert_eq!(prev_multi.json()["code"], "triple-limit");

    *s._state.pattern_test_limits.lock() = None;
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn patterns_r4_shacl_warn_receipt_respects_response_cap() {
    let s = persistent();

    // Oversized SHACL warn-mode validation receipt on apply?receipt=true must preserve
    // the committed outcome and stay strictly within the response byte ceiling.
    let huge_shacl_msg = "V".repeat(2_000);
    let warn_shapes = format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://ex.org/> .\n\
         ex:WarnShape a sh:NodeShape ; sh:targetClass ex:Person ;\n\
           sh:property [ sh:path ex:mustHave ; sh:minCount 1 ; sh:message \"{huge_shacl_msg}\" ] .\n"
    );
    let put_guard = send(
        &s.app,
        "PUT",
        "/api/v1/datasets/h/settings/validation",
        &[("content-type", "application/json")],
        &json!({
            "mode": "warn",
            "shapes": { "inline": warn_shapes, "format": "text/turtle" }
        })
        .to_string(),
    )
    .await;
    assert_eq!(put_guard.status, StatusCode::OK, "{}", put_guard.text());

    {
        let lim = sparkles::owl::patterns::Limits::default();
        *s._state.pattern_test_limits.lock() = Some((lim, 1_400));
    }
    let shacl_apply_body = json!({
        "table": {
            "data": "ID,Kind,Class\nID,TYPE,TI %\nex:WarnInd1,owl:NamedIndividual,ex:Person\nex:WarnInd2,owl:NamedIndividual,ex:Person\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let apply_warn_capped = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply?receipt=true",
        shacl_apply_body,
    )
    .await;
    assert_eq!(
        apply_warn_capped.status,
        StatusCode::OK,
        "{}",
        apply_warn_capped.text()
    );
    assert!(
        apply_warn_capped.body.len() <= 1_400,
        "apply?receipt=true with oversized SHACL warn receipt exceeded 1400-byte cap: {} bytes: {}",
        apply_warn_capped.body.len(),
        apply_warn_capped.text()
    );
    assert!(
        apply_warn_capped
            .headers
            .contains_key("sparkles-validation"),
        "Sparkles-Validation header must still be present"
    );
    let awj = apply_warn_capped.json();
    assert_eq!(awj["committed"], true, "{awj}");
    assert!(awj["commit"].is_object(), "commit receipt missing: {awj}");
    assert_eq!(awj["validation"]["status"], "warned", "{awj}");
    assert_eq!(awj["validation"]["truncated"], true, "{awj}");
    assert_eq!(
        awj["validation"]["results"].as_array().unwrap().len(),
        0,
        "oversized SHACL results must be omitted to stay under cap: {awj}"
    );

    // Even when the remaining budget cannot fit the validation shell itself, the commit
    // outcome is preserved and the body stays within the cap while keeping the header.
    {
        let lim = sparkles::owl::patterns::Limits::default();
        *s._state.pattern_test_limits.lock() = Some((lim, 700));
    }
    let shacl_tight_body = json!({
        "table": {
            "data": "ID,Kind,Class\nID,TYPE,TI %\nex:WarnInd3,owl:NamedIndividual,ex:Person\n"
        },
        "spec": {
            "mode": "robot",
            "headerTemplateRow": true,
            "prefixes": { "ex": "http://ex.org/" }
        }
    });
    let apply_warn_ultra_tight = post(
        &s.app,
        "/api/v1/datasets/h/ontology/patterns/apply?receipt=true",
        shacl_tight_body,
    )
    .await;
    assert_eq!(
        apply_warn_ultra_tight.status,
        StatusCode::OK,
        "{}",
        apply_warn_ultra_tight.text()
    );
    assert!(
        apply_warn_ultra_tight.body.len() <= 700,
        "apply?receipt=true with ultra-tight cap exceeded 700 bytes: {} bytes: {}",
        apply_warn_ultra_tight.body.len(),
        apply_warn_ultra_tight.text()
    );
    assert!(
        apply_warn_ultra_tight
            .headers
            .contains_key("sparkles-validation")
    );
    let awuj = apply_warn_ultra_tight.json();
    assert_eq!(awuj["committed"], true, "{awuj}");
    assert!(awuj["commit"].is_object(), "{awuj}");
    assert!(awuj.get("validation").is_none(), "{awuj}");

    let del_guard = send(
        &s.app,
        "DELETE",
        "/api/v1/datasets/h/settings/validation",
        &[],
        "",
    )
    .await;
    assert_eq!(
        del_guard.status,
        StatusCode::NO_CONTENT,
        "{}",
        del_guard.text()
    );

    *s._state.pattern_test_limits.lock() = None;
}

#[tokio::test]
async fn el_only_http_classify_kept_and_dl_query_reproduce_elk_separately() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let ds = state.attach("horn", DbType::Mem, None).unwrap();
    let ttl = "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology .
:A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class . :BC a owl:Class .
:r a owl:ObjectProperty .
:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] ,
                   [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :C ] .
:BC owl:equivalentClass [ a owl:Class ; owl:intersectionOf ( :B :C ) ] .
[ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :BC ] rdfs:subClassOf :D .
";
    ds.store
        .load(&[Source::from_bytes(
            ttl.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state);

    // Default classification uses Horn rules and derives :A subClassOf :D.
    let full = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify",
        json!({"about": "http://ex.org/A"}),
    )
    .await;
    assert_eq!(full.status, StatusCode::OK, "{}", full.text());
    let fj = full.json();
    assert_eq!(fj["reused"], false);
    assert_eq!(fj["complete"], true);
    assert_eq!(fj["tier"], "horn");
    assert_eq!(fj["classificationSource"]["producer"]["elOnly"], false);
    assert!(
        fj["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&json!("http://ex.org/D")),
        "{fj}"
    );

    // EL-only classification reproduces ELK: leaves out ObjectAllValuesFrom and omits :D.
    let elk = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify",
        json!({"about": "http://ex.org/A", "elOnly": true}),
    )
    .await;
    assert_eq!(elk.status, StatusCode::OK, "{}", elk.text());
    let ej = elk.json();
    assert_eq!(ej["reused"], false);
    assert_eq!(ej["complete"], false);
    assert_eq!(ej["completeForTaken"], true);
    assert_eq!(ej["tier"], "horn");
    assert_eq!(ej["excludedCount"], 1);
    assert_eq!(ej["classificationSource"]["producer"]["elOnly"], true);
    assert!(
        !ej["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&json!("http://ex.org/D")),
        "{ej}"
    );

    // Both stay cached under their own keys without clobbering each other.
    let full2 = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify",
        json!({"about": "http://ex.org/A"}),
    )
    .await;
    assert_eq!(full2.json()["reused"], true);
    assert_eq!(full2.json()["resultId"], fj["resultId"]);

    let elk2 = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify?elOnly=true",
        json!({"about": "http://ex.org/A"}),
    )
    .await;
    assert_eq!(elk2.status, StatusCode::OK, "{}", elk2.text());
    assert_eq!(elk2.json()["reused"], true);
    assert_eq!(elk2.json()["resultId"], ej["resultId"]);

    // Frame projection with elOnly=true reports elOnly=true and keeps the EL-only pin.
    let frame = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify",
        json!({"projection": "frame", "about": "http://ex.org/A", "elOnly": true}),
    )
    .await;
    assert_eq!(frame.status, StatusCode::OK, "{}", frame.text());
    assert_eq!(frame.json()["frame"]["result"]["elOnly"], true);
    assert_eq!(frame.json()["frame"]["retention"]["kept"], true);
    assert_eq!(
        frame.json()["frame"]["retention"]["resultId"],
        ej["resultId"]
    );

    // GET /classification separates elOnly=false vs elOnly=true within the assertions slot.
    let kept_full = get(
        &app,
        "/api/v1/datasets/horn/ontology/classification?assertions=true",
    )
    .await;
    assert_eq!(kept_full.json()["status"], "available");
    assert_eq!(kept_full.json()["result"]["elOnly"], false);
    assert_eq!(kept_full.json()["result"]["resultId"], fj["resultId"]);

    let kept_elk = get(
        &app,
        "/api/v1/datasets/horn/ontology/classification?assertions=true&elOnly=true",
    )
    .await;
    assert_eq!(kept_elk.json()["status"], "available");
    assert_eq!(kept_elk.json()["result"]["elOnly"], true);
    assert_eq!(kept_elk.json()["result"]["resultId"], ej["resultId"]);

    // Strict mode succeeds for full and refuses EL-only (422 classification-incomplete).
    let strict_full = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify",
        json!({"strict": true}),
    )
    .await;
    assert_eq!(strict_full.status, StatusCode::OK, "{}", strict_full.text());
    let strict_elk = post(
        &app,
        "/api/v1/datasets/horn/ontology/classify",
        json!({"strict": true, "elOnly": true}),
    )
    .await;
    assert_eq!(
        strict_elk.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        strict_elk.text()
    );
    assert_eq!(strict_elk.json()["code"], "classification-incomplete");

    // Selector validation rejects invalid, duplicate, or conflicting elOnly values on
    // GET /classification, projection classify, and ordinary POST /classify (leaving target
    // writes uncommitted).
    assert_eq!(
        get(
            &app,
            "/api/v1/datasets/horn/ontology/classification?elOnly=maybe"
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(
            &app,
            "/api/v1/datasets/horn/ontology/classify?projection=frame&elOnly=true",
            json!({"about": "http://ex.org/A", "elOnly": true}),
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    let head_before = ds.store.snapshot().commit;
    for (uri, body) in [
        (
            "/api/v1/datasets/horn/ontology/classify?elOnly=treu",
            json!({"about": "http://ex.org/A", "target": "urn:elk:bad-target"}),
        ),
        (
            "/api/v1/datasets/horn/ontology/classify?elOnly=false&elOnly=true",
            json!({"about": "http://ex.org/A", "target": "urn:elk:bad-target"}),
        ),
        (
            "/api/v1/datasets/horn/ontology/classify?elOnly=true",
            json!({"about": "http://ex.org/A", "elOnly": false, "target": "urn:elk:bad-target"}),
        ),
        (
            "/api/v1/datasets/horn/ontology/classify?elOnly=true",
            json!({"about": "http://ex.org/A", "elOnly": true, "target": "urn:elk:bad-target"}),
        ),
    ] {
        let bad = post(&app, uri, body).await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{uri}: {}", bad.text());
        assert_eq!(
            ds.store.snapshot().commit,
            head_before,
            "{uri} must not write target"
        );
    }

    // DL query: default reasoning="el" derives :A; elOnly=true reproduces ELK and omits :A.
    let q_horn = post(
        &app,
        "/api/v1/datasets/horn/ontology/dl-query",
        json!({"expression": "r some (B and C)", "reasoning": "el", "answers": ["subclasses"]}),
    )
    .await;
    assert_eq!(q_horn.status, StatusCode::OK, "{}", q_horn.text());
    assert_eq!(q_horn.json()["reasoning"]["engine"], "el");
    assert_eq!(q_horn.json()["reasoning"]["elOnly"], false);
    assert_eq!(q_horn.json()["subclasses"], json!(["http://ex.org/A"]));

    let q_elk = post(
        &app,
        "/api/v1/datasets/horn/ontology/dl-query",
        json!({"expression": "r some (B and C)", "elOnly": true, "answers": ["subclasses"]}),
    )
    .await;
    assert_eq!(q_elk.status, StatusCode::OK, "{}", q_elk.text());
    assert_eq!(q_elk.json()["reasoning"]["engine"], "el");
    assert_eq!(q_elk.json()["reasoning"]["elOnly"], true);
    assert_eq!(q_elk.json()["reasoning"]["complete"], false);
    assert_eq!(q_elk.json()["subclasses"], json!([]));

    // elOnly=true with reasoning="rl" is 400.
    let q_bad = post(
        &app,
        "/api/v1/datasets/horn/ontology/dl-query",
        json!({"expression": "r some (B and C)", "reasoning": "rl", "elOnly": true}),
    )
    .await;
    assert_eq!(q_bad.status, StatusCode::BAD_REQUEST, "{}", q_bad.text());
}

#[tokio::test]
async fn kept_entity_and_axioms_routes_read_the_kept_classification_without_classifying() {
    let s = server();
    let entity = format!(
        "/api/v1/datasets/t/ontology/entity?iri={}&classification=kept",
        enc("http://ex.org/Professor")
    );
    let axioms = "/api/v1/datasets/t/ontology/axioms?classification=kept";
    // misses classify nothing, answer the status and keep the asserted accessors
    let e = get(&s.app, &entity).await;
    assert_eq!(e.status, StatusCode::OK, "{}", e.text());
    assert_eq!(e.headers[header::CACHE_CONTROL], "no-store");
    let j = e.json();
    assert_eq!(j["classification"]["status"], "unavailable", "{j}");
    assert!(j["classification"]["parents"].is_null());
    assert!(j["class"]["superClasses"].is_array());
    let a = get(&s.app, axioms).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text());
    assert_eq!(a.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(a.json()["status"], "unavailable");
    assert!(a.json()["axioms"].is_null() && a.json()["total"].is_null());
    // the dataset keeps the classification of the terminology alone
    let classified = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": false}),
    )
    .await;
    assert_eq!(classified.status, StatusCode::OK, "{}", classified.text());
    assert_eq!(classified.json()["reused"], false);
    let kept = get(&s.app, "/api/v1/datasets/t/ontology/classification")
        .await
        .json();
    let id = kept["result"]["resultId"].as_str().unwrap().to_string();
    let e = send(&s.app, "GET", &entity, &[("if-none-match", "*")], "").await;
    assert_eq!(e.status, StatusCode::OK, "{}", e.text());
    assert_eq!(e.headers[header::CACHE_CONTROL], "no-store");
    let c = &e.json()["classification"];
    assert_eq!(c["status"], "available", "{c}");
    assert_eq!(c["result"]["resultId"], id.as_str());
    assert_eq!(c["entity"]["present"], true);
    assert_eq!(c["parents"]["items"][0]["iri"], "http://ex.org/Person");
    assert_eq!(c["source"], "keptClassification");
    let a = get(&s.app, axioms).await.json();
    assert_eq!(a["status"], "available", "{a}");
    let total = a["total"].as_u64().unwrap();
    assert!(total >= 1);
    let list = a["axioms"].as_array().unwrap();
    assert!(
        list.iter()
            .all(|x| matches!(x["type"].as_str(), Some("SubClassOf" | "EquivalentClasses")))
    );
    assert!(list.iter().any(|x| x["type"] == "SubClassOf"
        && x["ofn"].as_str().unwrap().contains("Professor")
        && x["ofn"].as_str().unwrap().contains("Person")));
    let about = get(
        &s.app,
        &format!("{axioms}&about={}", enc("http://ex.org/Professor")),
    )
    .await
    .json();
    assert!(about["total"].as_u64().unwrap() >= 1);
    assert_eq!(about["entity"]["present"], true);
    let missing = get(
        &s.app,
        &format!("{axioms}&about={}", enc("http://ex.org/Missing")),
    )
    .await
    .json();
    assert_eq!(missing["total"], 0);
    assert_eq!(missing["entity"]["present"], false);
    assert!(
        about["axioms"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["ofn"].as_str().unwrap().contains("Professor"))
    );
    // a pinned continuation reads the same result
    let pin = format!("at=commit:{}&resultId={id}", a["commit"]);
    let page = get(&s.app, &format!("{axioms}&{pin}&limit=1&offset=0")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    if total > 1 {
        let tail = get(&s.app, &format!("{axioms}&{pin}&limit=1&offset=1")).await;
        assert_eq!(tail.status, StatusCode::OK, "{}", tail.text());
        assert_eq!(tail.json()["axioms"][0], list[1]);
    }
    for query in [
        "classification=materialized",
        "elOnly=true",
        "classification=kept&elOnly=maybe",
        "classification=kept&classification=kept",
        "classification=kept&inferences=true",
        "classification=kept&assertions=true",
        "classification=kept&format=ofn",
        "classification=kept&limit=1001",
        "classification=kept&offset=1",
        "classification=kept&resultId=bogus",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/axioms?{query}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.text());
    }
    for query in [
        "classification=kept&inferences=true",
        "classification=kept&limit=1001",
        "elOnly=false",
    ] {
        let r = get(
            &s.app,
            &format!(
                "/api/v1/datasets/t/ontology/entity?iri={}&{query}",
                enc("http://ex.org/Professor")
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.text());
    }
    // an ordinary entity read keeps its shape
    let plain = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/ontology/entity?iri={}",
            enc("http://ex.org/Professor")
        ),
    )
    .await;
    assert!(plain.json().get("classification").is_none());
}

#[tokio::test]
async fn kept_route_refusals_are_never_cached_and_take_strict_selectors() {
    let s = server();
    let professor = enc("http://ex.org/Professor");
    // a refusal before the read, a missing dataset included, is no-store too
    for (uri, status) in [
        (
            "/api/v1/datasets/missing/ontology/axioms?classification=kept".to_string(),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("/api/v1/datasets/missing/ontology/entity?iri={professor}&classification=kept"),
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/v1/datasets/t/ontology/axioms?classification=kept&offset=1".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(
                "/api/v1/datasets/t/ontology/entity?iri={professor}&classification=kept&limit=1001"
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/datasets/t/ontology/axioms?classification=bogus".to_string(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let r = get(&s.app, &uri).await;
        assert_eq!(r.status, status, "{uri}: {}", r.text());
        assert_eq!(r.headers[header::CACHE_CONTROL], "no-store", "{uri}");
    }
    for query in [
        "classification=kept&inferences=maybe",
        "classification=kept&assertions=maybe",
        "classification=kept&inferences=false&inferences=true",
        "classification=kept&limit=1&limit=2",
        "classification=kept&type=SubClassOf&type=EquivalentClasses",
        "classification=kept&about=urn:a&about=urn:b",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/axioms?{query}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.text());
        assert_eq!(r.headers[header::CACHE_CONTROL], "no-store", "{query}");
    }
    for query in [
        "classification=kept&inferences=maybe",
        "classification=kept&assertions=maybe",
        "classification=kept&assertions=false&assertions=true",
        "classification=kept&limit=1&limit=2",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/entity?iri={professor}&{query}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.text());
    }
    // the selectors that are written once and as booleans are answered
    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?classification=kept&inferences=false&assertions=false",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // an asserted read keeps its own path and caching
    let r = get(&s.app, "/api/v1/datasets/missing/ontology/axioms").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.headers
            .get(header::CACHE_CONTROL)
            .is_none_or(|v| v.as_bytes() != b"no-store")
    );
    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?assertions=true&limit=1",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.headers
            .get(header::CACHE_CONTROL)
            .is_none_or(|v| v.as_bytes() != b"no-store")
    );
}

/// The default of counting (roadmap item 896): `/api/v1/datasets/{ds}/ontology/classify` takes a minimum
/// of three and a maximum of two into its case analysis and answers in full.
#[tokio::test]
async fn classify_counts_by_default() {
    let s = server_with_memory(
        "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:o a owl:Ontology .
:A a owl:Class . :B a owl:Class . :r a owl:ObjectProperty .
:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ;
    owl:minQualifiedCardinality \"3\"^^xsd:nonNegativeInteger ; owl:onClass :B ] ,
  [ a owl:Restriction ; owl:onProperty :r ;
    owl:maxQualifiedCardinality \"2\"^^xsd:nonNegativeInteger ; owl:onClass :B ] .
",
        None,
    );
    let r = post(&s.app, "/api/v1/datasets/t/ontology/classify", json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["complete"], true, "{j}");
    assert_eq!(j["unsatisfiableCount"], 1, "{j}");
    assert_eq!(j["excluded"], json!([]), "{j}");
}

#[tokio::test]
async fn kept_classification_http_assertions_slot_is_isolated_and_reused() {
    let s = server();
    let uri = "/api/v1/datasets/t/ontology/classification";

    // Initially neither terminology-only nor assertions kept slot exists.
    let miss_tbox = get(&s.app, uri).await;
    assert_eq!(miss_tbox.json()["status"], "unavailable");
    let miss_abox = get(&s.app, &format!("{uri}?assertions=true")).await;
    assert_eq!(miss_abox.status, StatusCode::OK, "{}", miss_abox.text());
    assert_eq!(miss_abox.json()["status"], "unavailable");

    // Classify with assertions=true: kept in its own slot, invisible to default GET.
    let c1 = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true}),
    )
    .await;
    assert_eq!(c1.status, StatusCode::OK, "{}", c1.text());
    assert_eq!(c1.json()["reused"], false);
    assert_eq!(c1.json()["complete"], true);

    assert_eq!(get(&s.app, uri).await.json()["status"], "unavailable");
    let k1 = get(&s.app, &format!("{uri}?assertions=true")).await;
    assert_eq!(k1.status, StatusCode::OK, "{}", k1.text());
    assert_eq!(k1.json()["status"], "available");
    assert_eq!(k1.json()["result"]["assertions"], true);
    assert_eq!(k1.json()["result"]["elOnly"], false);
    assert_eq!(k1.json()["outcome"]["complete"], true);

    // Repeating POST classify with assertions=true reuses the kept publication.
    let c2 = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true}),
    )
    .await;
    assert_eq!(c2.status, StatusCode::OK, "{}", c2.text());
    assert_eq!(c2.json()["reused"], true);

    // Also classify with assertions=true & elOnly=true: separate slot, cross-slot pin mismatches.
    let c_el = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true, "elOnly": true}),
    )
    .await;
    assert_eq!(c_el.status, StatusCode::OK, "{}", c_el.text());
    assert_eq!(c_el.json()["reused"], false);
    let k_el = get(&s.app, &format!("{uri}?assertions=true&elOnly=true")).await;
    assert_eq!(k_el.json()["status"], "available");
    assert_eq!(k_el.json()["result"]["assertions"], true);
    assert_eq!(k_el.json()["result"]["elOnly"], true);

    let abox_id = k1.json()["result"]["resultId"]
        .as_str()
        .unwrap()
        .to_string();
    let cross = get(
        &s.app,
        &format!("{uri}?assertions=true&elOnly=true&resultId={abox_id}"),
    )
    .await;
    assert_eq!(cross.json()["status"], "mismatch");
    assert_eq!(cross.json()["reason"], "resultChanged");
}

/// The default of rooted classification (roadmap item 823): `/api/v1/datasets/{ds}/ontology/classify`
/// takes individuals and unions together into the rooted run and answers in full.
#[tokio::test]
async fn classify_is_rooted_by_default() {
    let s = server_with_memory(
        "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology .
:K a owl:Class . :S a owl:Class . :D1 a owl:Class . :D2 a owl:Class . :Ans a owl:Class .
:r a owl:ObjectProperty ; rdfs:subPropertyOf :s .
:s a owl:ObjectProperty .
:a a owl:NamedIndividual , :K .
:K rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :S ] .
:S rdfs:subClassOf [ a owl:Class ; owl:unionOf ( :D1 :D2 ) ] .
:D1 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty [ owl:inverseOf :s ] ; owl:allValuesFrom :Ans ] .
:D2 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty [ owl:inverseOf :s ] ; owl:allValuesFrom :Ans ] .
",
        None,
    );
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"assertions": true, "about": "http://ex.org/K"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["complete"], true, "{j}");
    assert_eq!(j["excluded"], json!([]), "{j}");
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&json!("http://ex.org/Ans")),
        "{j}"
    );
}

/// A read with `imports=fetch` fetches an import that resolves to no graph, through the
/// outbound policy, before it reads, and a later read finds the graph (roadmap item 559).
#[tokio::test]
async fn a_read_with_imports_fetch_fetches_missing_imports_first() {
    let port = serve_turtle(
        "<http://ex.org/Far> a <http://www.w3.org/2002/07/owl#Class> .",
        "\"v1\"",
    );
    let s = server_with_outbound(true);
    let far = format!("http://127.0.0.1:{port}/far.ttl");
    update(
        &s.app,
        "t",
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <{far}> }}"
        ),
    )
    .await;
    // a plain read leaves the import unresolved
    let plain = get(&s.app, "/api/v1/datasets/t/ontology").await.json();
    assert_eq!(edge(&plain, &far)["graphs"], json!([]));
    for selector in [
        "individuals?type=urn:C&untyped=true",
        "individuals?type=",
        "term?iri=urn:t&inferences=true",
        "hierarchy?after=urn:t",
        "hierarchy?inferences=true",
        "individuals?sourceId=invalid",
        "search?q=text&offset=10000&limit=100",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/{selector}&imports=fetch"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{selector} {}", r.text());
        assert_eq!(
            get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
            plain["commit"]
        );
    }
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["fetchedImports"], json!([far]));
    assert_eq!(j["fetchWarnings"], json!([]));
    assert_eq!(edge(&j, &far)["graphs"], json!([far]));
    assert!(j["commit"].as_u64() > plain["commit"].as_u64());
    // the fetch is recorded in the import map, so the next read fetches nothing
    let again = get(
        &s.app,
        "/api/v1/datasets/t/ontology?imports=fetch&view=head",
    )
    .await
    .json();
    assert_eq!(again["fetchedImports"], json!([]));
    assert_eq!(again["commit"], j["commit"]);
    let entries = get(&s.app, "/api/v1/datasets/t/ontology/imports")
        .await
        .json();
    assert_eq!(entries["entries"][0]["iri"], far);
    for path in [
        "axioms",
        "entities",
        "entity",
        "hierarchy",
        "term",
        "individuals",
        "classification",
        "entity?classification=kept",
        "axioms?classification=kept",
    ] {
        let sep = if path.contains('?') { "&" } else { "?" };
        let args = if path.starts_with("entity") || path == "term" {
            "&iri=http%3A%2F%2Fex.org%2FFar"
        } else {
            ""
        };
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/{path}{sep}imports=fetch{args}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{path} {}", r.text());
        assert_eq!(r.json()["fetchedImports"], json!([]), "{path}");
        assert!(!r.headers.contains_key(header::ETAG));
    }
    // the check read takes it too
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/check",
        json!({"imports": "fetch", "profiles": ["el"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["fetchedImports"], json!([]));
}

#[tokio::test]
async fn a_read_with_imports_fetch_keeps_the_fetch_guards() {
    let port = serve_turtle("<urn:a> <urn:b> <urn:c> .", "\"v1\"");
    let far = format!("http://127.0.0.1:{port}/x.ttl");
    // the outbound policy refuses the destination, and nothing changes
    let s = server_with_outbound(false);
    update(
        &s.app,
        "t",
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <{far}> }}"
        ),
    )
    .await;
    let commit = get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"].clone();
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
    // a past state cannot fetch, since the fetch writes the head
    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology?imports=fetch&at=commit:1",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    for path in [
        "axioms",
        "entities",
        "entity",
        "classification",
        "hierarchy",
        "term",
        "individuals",
        "search",
    ] {
        let args = if matches!(path, "entity" | "term") {
            "&iri=urn:a"
        } else if path == "search" {
            "&q=test"
        } else {
            ""
        };
        let url = format!("/api/v1/datasets/t/ontology/{path}?imports=fetch{args}");
        let r = get(&s.app, &url).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.text());
        let r = send(&s.app, "HEAD", &url, &[], "").await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}");
    }
    // a document that does not parse is a warning, and the read goes on
    let bad = serve_turtle("this is not turtle <", "\"v1\"");
    let s = server_with_outbound(true);
    let broken = format!("http://127.0.0.1:{bad}/broken.ttl");
    update(
        &s.app,
        "t",
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <{broken}> }}"
        ),
    )
    .await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["fetchedImports"], json!([]));
    assert_eq!(j["fetchWarnings"].as_array().unwrap().len(), 1, "{j}");
}

/// An import whose server cannot be reached is a warning, and the read goes on, while
/// every fetch of one read draws on one outbound request budget (roadmap item 559).
#[tokio::test]
async fn a_read_with_imports_fetch_warns_on_a_dead_import_and_shares_one_budget() {
    // a port with no listener: the connection fails
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let s = server_with_outbound(true);
    let gone = format!("http://127.0.0.1:{dead}/gone.ttl");
    update(
        &s.app,
        "t",
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <{gone}> }}"
        ),
    )
    .await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["fetchedImports"], json!([]));
    assert_eq!(j["fetchWarnings"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(edge(&j, &gone)["graphs"], json!([]));

    // two documents that each fit the request budget, but not together
    const DOC: &str = "<http://ex.org/Far> a <http://www.w3.org/2002/07/owl#Class> .";
    let (a, b) = (serve_turtle(DOC, "\"a\""), serve_turtle(DOC, "\"b\""));
    let limit = DOC.len() as u64 + DOC.len() as u64 / 2;
    let s = server_with_policy(|p| {
        p.allow_private = true;
        p.max_request_bytes = limit;
    });
    let (a, b) = (
        format!("http://127.0.0.1:{a}/a.ttl"),
        format!("http://127.0.0.1:{b}/b.ttl"),
    );
    update(
        &s.app,
        "t",
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <{a}>, <{b}> }}"
        ),
    )
    .await;
    // each alone fits: the explicit fetch has a budget of its own
    for iri in [&a, &b] {
        let r = post(
            &s.app,
            "/api/v1/datasets/t/ontology/imports/fetch",
            json!({ "iri": iri }),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    let s = server_with_policy(|p| {
        p.allow_private = true;
        p.max_request_bytes = limit;
    });
    update(
        &s.app,
        "t",
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <{a}>, <{b}> }}"
        ),
    )
    .await;
    // one read spends the budget on the first and fails on the second
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert!(
        !r.status.is_success() && r.status != StatusCode::BAD_REQUEST,
        "{} {}",
        r.status,
        r.text()
    );
}

/// A read with `imports=fetch` on a dataset that refuses writes is refused before it
/// fetches, with the replication fence's answer.
#[tokio::test]
async fn a_read_with_imports_fetch_is_fenced_on_a_demoted_dataset() {
    let s = server_with_outbound(true);
    s._state.create("r", DbType::Persistent).unwrap();
    let ds = s._state.get("r").unwrap();
    update(
        &s.app,
        "r",
        "INSERT DATA { <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> <http://127.0.0.1:9/x.ttl> }",
    )
    .await;
    ds.store
        .set_role(sparkles::replication::Role::Demoted)
        .unwrap();
    let r = get(&s.app, "/api/v1/datasets/r/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "demoted", "{}", r.text());
    // a plain read still answers
    let r = get(&s.app, "/api/v1/datasets/r/ontology").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// A server answering `body` as Turtle after `hook` runs and `delay` passes, as a slow
/// server or another writer between a read's resolution and its fetch.
fn serve_after(
    body: &'static str,
    delay: Duration,
    hook: impl Fn() + Send + Sync + 'static,
) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            hook();
            std::thread::sleep(delay);
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\ncontent-type: text/turtle\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

const FAR: &str = "<http://ex.org/Far> a <http://www.w3.org/2002/07/owl#Class> .";

async fn import(s: &Server, ds: &str, iris: &[&str]) {
    let objects: Vec<String> = iris.iter().map(|i| format!("<{i}>")).collect();
    update(
        &s.app,
        ds,
        &format!(
            "INSERT DATA {{ <http://ex.org/o> <http://www.w3.org/2002/07/owl#imports> {} }}",
            objects.join(", ")
        ),
    )
    .await;
}

/// The automatic fetch of a read checks under the dataset's write lock that the graph it
/// fills still holds nothing: a write that filled it after the read resolved the import
/// is kept, and the fetch writes nothing (roadmap item 559).
#[tokio::test]
async fn a_read_with_imports_fetch_never_replaces_a_graph_filled_meanwhile() {
    let s = server_with_outbound(true);
    let ds = s._state.get("t").unwrap();
    let slot = Arc::new(std::sync::OnceLock::<String>::new());
    let port = {
        let (ds, slot) = (ds.clone(), slot.clone());
        serve_after(FAR, Duration::ZERO, move || {
            // another writer fills the import's graph while the document is on its way
            let g = slot.get().unwrap();
            ds.dataset
                .transaction(|tx| {
                    tx.insert(
                        oxrdf::Quad::new(
                            oxrdf::NamedNode::new("http://ex.org/kept").unwrap(),
                            oxrdf::NamedNode::new("http://ex.org/p").unwrap(),
                            oxrdf::NamedNode::new("http://ex.org/v").unwrap(),
                            oxrdf::NamedNode::new(g.as_str()).unwrap(),
                        )
                        .as_ref(),
                    )
                })
                .unwrap();
        })
    };
    let far = format!("http://127.0.0.1:{port}/far.ttl");
    slot.set(far.clone()).unwrap();
    import(&s, "t", &[&far]).await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["fetchedImports"], json!([]), "{j}");
    assert_eq!(j["fetchWarnings"], json!([]), "{j}");
    // the concurrent write's triple is there and the document's is not
    let ask = |q: String| {
        let app = s.app.clone();
        async move {
            send(
                &app,
                "GET",
                &format!("/t?query={}", enc(&q)),
                &[("accept", "application/sparql-results+json")],
                "",
            )
            .await
            .json()["boolean"]
                .clone()
        }
    };
    assert_eq!(
        ask(format!(
            "ASK {{ GRAPH <{far}> {{ <http://ex.org/kept> ?p ?o }} }}"
        ))
        .await,
        true
    );
    assert_eq!(
        ask(format!(
            "ASK {{ GRAPH <{far}> {{ <http://ex.org/Far> ?p ?o }} }}"
        ))
        .await,
        false
    );
    // and the map records no fetch
    let entries = get(&s.app, "/api/v1/datasets/t/ontology/imports")
        .await
        .json();
    assert_eq!(entries["entries"], json!([]), "{entries}");
}

/// Two imports the map sends to one graph: the read fetches the first, after which the
/// second resolves to the graph, so it is not fetched over it.
#[tokio::test]
async fn a_read_with_imports_fetch_resolves_again_after_each_fetch() {
    let s = server_with_outbound(true);
    let (a, b) = (
        serve_turtle(FAR, "\"a\""),
        serve_turtle("<urn:b> <urn:b> <urn:b> .", "\"b\""),
    );
    let (a, b) = (
        format!("http://127.0.0.1:{a}/a.ttl"),
        format!("http://127.0.0.1:{b}/b.ttl"),
    );
    import(&s, "t", &[&a, &b]).await;
    let rev = get(&s.app, "/api/v1/datasets/t/ontology/imports")
        .await
        .headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let patch = json!({"set": {a.clone(): "urn:shared", b.clone(): "urn:shared"}}).to_string();
    let r = send(
        &s.app,
        "PATCH",
        "/api/v1/datasets/t/ontology/imports",
        &[("content-type", "application/json"), ("if-match", &rev)],
        &patch,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    // the first in IRI order is fetched, after which the other resolves to its graph
    let first = std::cmp::min(&a, &b).clone();
    assert_eq!(j["fetchedImports"], json!([first]), "{j}");
    let ask = |q: &str| {
        let (app, q) = (s.app.clone(), enc(q));
        async move {
            let r = send(
                &app,
                "GET",
                &format!("/t?query={q}"),
                &[("accept", "application/sparql-results+json")],
                "",
            )
            .await;
            r.json()["boolean"].clone()
        }
    };
    let (kept, other) = if first == a {
        ("<http://ex.org/Far> ?p ?o", "<urn:b> ?p ?o")
    } else {
        ("<urn:b> ?p ?o", "<http://ex.org/Far> ?p ?o")
    };
    assert_eq!(
        ask(&format!("ASK {{ GRAPH <urn:shared> {{ {kept} }} }}")).await,
        true
    );
    assert_eq!(
        ask(&format!("ASK {{ GRAPH <urn:shared> {{ {other} }} }}")).await,
        false
    );
}

/// Only the imports the closure admits are fetched: the edges past the closure's bound,
/// listed for their diagnostics, are not (roadmap item 559).
#[tokio::test]
async fn a_read_with_imports_fetch_fetches_only_admitted_imports() {
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let s = server_with_outbound(true);
    let n = sparkles_reasoner::inputs::MAX_IMPORTS + 3;
    let iris: Vec<String> = (0..n)
        .map(|i| format!("http://127.0.0.1:{dead}/i{i:03}.ttl"))
        .collect();
    let refs: Vec<&str> = iris.iter().map(String::as_str).collect();
    import(&s, "t", &refs).await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let warnings = r.json()["fetchWarnings"].as_array().unwrap().clone();
    // one warning for each admitted import that could not be fetched, none for the rest
    assert_eq!(
        warnings.len(),
        sparkles_reasoner::inputs::MAX_IMPORTS,
        "{warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .all(|w| w.as_str().unwrap().contains("could not be fetched")),
        "{warnings:?}"
    );
}

/// A refused write and a spent outbound time budget fail the read instead of turning
/// into warnings, while a document that times out on its own is a warning.
#[tokio::test]
async fn a_read_with_imports_fetch_fails_on_a_spent_time_budget() {
    let slow = serve_after(FAR, Duration::from_millis(800), || {});
    let far = format!("http://127.0.0.1:{slow}/far.ttl");
    // the request's total outbound time runs out before the document comes
    let s = server_with_policy(|p| {
        p.allow_private = true;
        p.request_timeout = Duration::from_millis(100);
        p.timeout = Duration::from_secs(20);
    });
    import(&s, "t", &[&far]).await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::GATEWAY_TIMEOUT, "{}", r.text());
    assert_eq!(r.json()["code"], "outbound-time-budget", "{}", r.text());
    // one request's own timeout is the document's server's, so the read warns
    let s = server_with_policy(|p| {
        p.allow_private = true;
        p.timeout = Duration::from_millis(100);
        p.request_timeout = Duration::from_secs(20);
    });
    import(&s, "t", &[&far]).await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.json()["fetchWarnings"].as_array().unwrap().len(),
        1,
        "{}",
        r.text()
    );
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn a_read_with_imports_fetch_fails_on_a_refused_write() {
    let port = serve_turtle(FAR, "\"v1\"");
    let far = format!("http://127.0.0.1:{port}/far.ttl");
    // a union default graph, so that the guard validates the named graph the fetch writes
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        union_default_graph: true,
        ..StoreOptions::default()
    };
    let mut state = AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap();
    state.outbound.allow_private = true;
    let state = Arc::new(state);
    state.attach("g", DbType::Persistent, None).unwrap();
    let s = Server {
        _dir: dir,
        _state: state.clone(),
        app: router(state),
    };
    import(&s, "g", &[&far]).await;
    // every class needs a label, which the fetched document does not give
    let shapes = r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
<urn:ClassShape> a sh:NodeShape ; sh:targetClass <http://www.w3.org/2002/07/owl#Class> ;
  sh:property [ sh:path <http://www.w3.org/2000/01/rdf-schema#label> ; sh:minCount 1 ] ."#;
    let cfg = json!({ "mode": "reject", "shapes": { "inline": shapes, "format": "text/turtle" } });
    let r = send(
        &s.app,
        "PUT",
        "/api/v1/datasets/g/settings/validation",
        &[("content-type", "application/json")],
        &cfg.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let commit = get(&s.app, "/api/v1/datasets/g/ontology").await.json()["commit"].clone();
    let r = get(&s.app, "/api/v1/datasets/g/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/g/ontology").await.json()["commit"],
        commit
    );
}

/// A HEAD request never fetches: it answers a GET's headers, and a GET is the request
/// that writes.
#[tokio::test]
async fn a_head_request_never_fetches_imports() {
    let port = serve_turtle(FAR, "\"v1\"");
    let far = format!("http://127.0.0.1:{port}/far.ttl");
    let s = server_with_outbound(true);
    import(&s, "t", &[&far]).await;
    let commit = get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"].clone();
    let r = send(
        &s.app,
        "HEAD",
        "/api/v1/datasets/t/ontology?imports=fetch",
        &[],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
    // a plain HEAD still answers
    let r = send(&s.app, "HEAD", "/api/v1/datasets/t/ontology", &[], "").await;
    assert_eq!(r.status, StatusCode::OK);
}

/// A read with `imports=fetch` holds its `If-Match` and `If-None-Match` as a write does,
/// before it fetches: a stale `If-Match` or a current `If-None-Match` is refused with 412
/// and leaves the dataset and the import map as they were.
#[tokio::test]
async fn a_fetching_read_checks_its_preconditions_before_it_fetches() {
    let port = serve_turtle(FAR, "\"v1\"");
    let far = format!("http://127.0.0.1:{port}/far.ttl");
    let s = server_with_outbound(true);
    let stale = get(&s.app, "/api/v1/datasets/t/ontology").await.headers[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    import(&s, "t", &[&far]).await;
    let r = get(&s.app, "/api/v1/datasets/t/ontology").await;
    let current = r.headers[header::ETAG].to_str().unwrap().to_string();
    let commit = r.json()["commit"].clone();
    for (h, tag) in [("if-match", &stale), ("if-none-match", &current)] {
        for uri in [
            "/api/v1/datasets/t/ontology?imports=fetch",
            "/api/v1/datasets/t/ontology?imports=fetch&view=head",
        ] {
            let r = send(&s.app, "GET", uri, &[(h, tag)], "").await;
            assert_eq!(
                r.status,
                StatusCode::PRECONDITION_FAILED,
                "{h} {uri}: {}",
                r.text()
            );
        }
        let r = send(
            &s.app,
            "POST",
            "/api/v1/datasets/t/ontology/check",
            &[(h, tag), ("content-type", "application/json")],
            r#"{"imports": "fetch", "profiles": ["el"]}"#,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "{h} check: {}",
            r.text()
        );
    }
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology/imports")
            .await
            .json()["entries"],
        json!([])
    );
    // the current tag lets the read fetch
    let r = send(
        &s.app,
        "GET",
        "/api/v1/datasets/t/ontology?imports=fetch",
        &[("if-match", &current)],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["fetchedImports"], json!([far]));
}

/// A server that sends the headers and part of the body of `body`, then stalls before
/// the rest, as a server whose body is slower than the request's time budget.
fn serve_stalling_body(body: &'static str, stall: Duration) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            let (head, tail) = body.split_at(body.len() / 2);
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\ncontent-type: text/turtle\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{head}",
                body.len()
            );
            let _ = c.flush();
            std::thread::sleep(stall);
            let _ = c.write_all(tail.as_bytes());
        }
    });
    port
}

/// A server that reads a request, answers nothing for `stall`, and sends its port with
/// `true` when a request arrives and `false` when its client hangs up before `stall`.
fn serve_until_hangup(stall: Duration, events: std::sync::mpsc::Sender<(u16, bool)>) -> u16 {
    use std::io::Read;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            let _ = events.send((port, true));
            let _ = c.set_read_timeout(Some(stall));
            if matches!(c.read(&mut [0u8; 1]), Ok(0)) {
                let _ = events.send((port, false));
            }
        }
    });
    port
}

/// A read whose client goes away stops fetching. The download under way ends at the
/// policy's time for one request, as the outbound client checks a cancellation only
/// between its steps, and no later import is fetched or committed.
#[tokio::test]
async fn a_read_with_imports_fetch_stops_when_its_client_goes_away() {
    let (tx, events) = std::sync::mpsc::channel();
    let a = serve_until_hangup(Duration::from_secs(10), tx.clone());
    let b = serve_until_hangup(Duration::from_secs(10), tx);
    let (a, b) = (
        format!("http://127.0.0.1:{a}/a.ttl"),
        format!("http://127.0.0.1:{b}/b.ttl"),
    );
    let s = server_with_policy(|p| {
        p.allow_private = true;
        p.request_timeout = Duration::from_secs(1);
        p.timeout = Duration::from_secs(20);
    });
    import(&s, "t", &[&a, &b]).await;
    let commit = get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"].clone();
    // the client goes away once the first download has reached its server
    let mut read = Box::pin(get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch"));
    let first = tokio::task::spawn_blocking(move || {
        let first = events.recv_timeout(Duration::from_secs(20));
        (first, events)
    });
    let (first, events) = tokio::select! {
        r = &mut read => panic!("the read answered before its client went away: {}", r.text()),
        f = first => f.unwrap(),
    };
    drop(read);
    let (port, contacted) = first.expect("no download reached its server");
    assert!(contacted);
    // that download ends, and the other import is never contacted, as it would be if the
    // first one's timeout counted as an unretrievable import
    let seen = tokio::task::spawn_blocking(move || {
        let mut seen = Vec::new();
        while let Ok(e) = events.recv_timeout(Duration::from_secs(4)) {
            seen.push(e);
        }
        seen
    })
    .await
    .unwrap();
    assert_eq!(seen, [(port, false)]);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
    let entries = get(&s.app, "/api/v1/datasets/t/ontology/imports")
        .await
        .json();
    assert_eq!(entries["entries"], json!([]), "{entries}");
}

/// A body that outlasts the request's outbound time budget fails the read, as a
/// dispatch that does: the body's time is counted before the failure is classified.
#[tokio::test]
async fn a_read_with_imports_fetch_fails_when_a_body_spends_the_time_budget() {
    let port = serve_stalling_body(FAR, Duration::from_millis(1500));
    let far = format!("http://127.0.0.1:{port}/far.ttl");
    let s = server_with_policy(|p| {
        p.allow_private = true;
        p.request_timeout = Duration::from_millis(300);
        p.timeout = Duration::from_secs(20);
    });
    import(&s, "t", &[&far]).await;
    let commit = get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"].clone();
    let r = get(&s.app, "/api/v1/datasets/t/ontology?imports=fetch").await;
    assert_eq!(r.status, StatusCode::GATEWAY_TIMEOUT, "{}", r.text());
    assert_eq!(r.json()["code"], "outbound-time-budget", "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
}

/// The read's own deadline bounds its fetches: a document slower than the read's
/// `timeout` ends the read with `408` before anything is committed.
#[tokio::test]
async fn a_read_with_imports_fetch_stops_at_the_read_deadline() {
    let slow = serve_after(FAR, Duration::from_secs(3), || {});
    let far = format!("http://127.0.0.1:{slow}/far.ttl");
    let s = server_with_outbound(true);
    import(&s, "t", &[&far]).await;
    let commit = get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"].clone();
    let started = std::time::Instant::now();
    let r = get(
        &s.app,
        "/api/v1/datasets/t/ontology?imports=fetch&timeout=0.3",
    )
    .await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/ontology").await.json()["commit"],
        commit
    );
    let entries = get(&s.app, "/api/v1/datasets/t/ontology/imports")
        .await
        .json();
    assert_eq!(entries["entries"], json!([]), "{entries}");
}

#[tokio::test]
async fn diagram_and_manchester_document_round_trip() {
    let s = server();
    let j = get(&s.app, "/api/v1/datasets/t/ontology?view=diagram")
        .await
        .json();
    assert_eq!(j["truncated"], false, "{j}");
    assert!(
        j["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "some" && e["property"] == "http://ex.org/teaches")
    );
    {
        let text =
            "Prefix: : <http://ex.org/> Ontology: <urn:o> Class: :A SubClassOf: :B Class: :B";
        let r = post(
            &s.app,
            "/api/v1/datasets/t/ontology/parse",
            json!({"as":"document","text":text}),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let again = post(
            &s.app,
            "/api/v1/datasets/t/ontology/parse",
            json!({"as":"document","text":r.json()["manchester"]}),
        )
        .await;
        assert_eq!(again.json()["ofn"], r.json()["ofn"]);
    }
}

#[tokio::test]
async fn semantic_diff_checks_the_opposite_revision_and_search_keeps_the_live_index() {
    let s = persistent();
    let rev = s._state.get("h").unwrap().store.head_commit().seq;
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({"add":[sub("http://ex.org/Person",json!("http://ex.org/Course"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/diff?semantic=true&from={rev}&assertions=true"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert!(j["added"][0]["manchester"].is_string(), "{j}");
    assert!(
        !j["hierarchy"]["added"]["edges"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{j}"
    );
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/search?q=prof&at=commit:{rev}"),
    )
    .await;
    assert_eq!(r.json()["commit"], rev);
    assert_eq!(r.json()["index"], "built");
    let goal = json!({"justify":"SubClassOf(<http://ex.org/Professor> <http://ex.org/Course>)"});
    let r = post(&s.app, "/api/v1/datasets/h/ontology/classify", goal).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["support"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn refactor_preview_and_usage_check_preserve_the_head() {
    let s = server();
    let read = get(&s.app, "/api/v1/datasets/t/ontology").await;
    let tag = read.headers[header::ETAG].to_str().unwrap();
    let op = json!({"refactor":{"op":"rename","iri":"http://ex.org/Professor","replacement":"urn:Teacher"}});
    let preview = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?dryRun=true",
        op.clone(),
    )
    .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text());
    let write = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("if-match", tag), ("content-type", "application/json")],
        &op.to_string(),
    )
    .await;
    assert_eq!(write.status, StatusCode::OK, "{}", write.text());
    let found = get(&s.app, "/api/v1/datasets/t/ontology/search?q=Teacher")
        .await
        .json();
    assert_eq!(found["results"][0]["iri"], "urn:Teacher");
    let denied = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?dryRun=true",
        json!({"refactor":{"op":"delete","iri":"urn:Teacher"}}),
    )
    .await;
    assert!(denied.status.is_client_error(), "{}", denied.text());
}

#[tokio::test]
async fn move_checks_the_source_and_commits_both_graphs_together() {
    let s = server();
    let read = get(&s.app, "/api/v1/datasets/t/ontology").await;
    let tag = read.headers[header::ETAG].to_str().unwrap();
    let action = |name: &str| json!({"refactor":{"op":"move", "target":"urn:archive", "axioms":[format!("SubClassOf(<http://ex.org/{name}> <http://ex.org/Person>)")]}});
    let missing = post(
        &s.app,
        "/api/v1/datasets/t/ontology/axioms?dryRun=true",
        action("Missing"),
    )
    .await;
    assert!(missing.status.is_client_error(), "{}", missing.text());
    let write = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("if-match", tag), ("content-type", "application/json")],
        &action("Professor").to_string(),
    )
    .await;
    assert_eq!(write.status, StatusCode::OK, "{}", write.text());
    for (scope, expected) in [("default", false), ("urn:archive", true)] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/ontology/axioms?graph={scope}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(
            r.json()["axioms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|ax| ax["ofn"]
                    .as_str()
                    .is_some_and(|ofn| ofn.starts_with("SubClassOf(") && ofn.contains("Person"))),
            expected,
            "{}",
            r.text()
        );
    }
}

/// Run with SPARKLES_DL_ROOT pointing to a self-contained test adapter.
#[tokio::test]
#[ignore = "requires an operator-installed external DL adapter and Bubblewrap"]
async fn external_dl_adapter_round_trip() {
    let s = server();
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify",
        json!({"engine":"external"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["engine"], "external");
    assert_eq!(r.json()["consistent"], true);
    assert!(r.json()["axioms"].as_array().unwrap().iter().any(|a| {
        a.as_str()
            .is_some_and(|text| text.contains("Professor") && text.contains("Person"))
    }));
    let r = post(
        &s.app,
        "/api/v1/datasets/t/ontology/classify?receipt=true",
        json!({"engine":"external","target":"urn:dl"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert!(
        j["written"]["inserted"].is_number() && j["commit"].is_object(),
        "{j}"
    );
    assert!(
        j["datasetId"].is_string() && j["committed"].is_boolean(),
        "{j}"
    );
}

#[tokio::test]
async fn semantic_diff_recognizes_an_empty_subclass_of_a_new_class() {
    let s = persistent();
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({"add":[sub("urn:Empty",json!("http://www.w3.org/2002/07/owl#Nothing"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rev = s._state.get("h").unwrap().store.head_commit().seq;
    let r = post(
        &s.app,
        "/api/v1/datasets/h/ontology/axioms",
        json!({"add":[sub("urn:Empty",json!("urn:New"))]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/ontology/diff?semantic=true&from={rev}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert!(
        j["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["effect"] == "ineffectual"
                && row["ofn"]
                    .as_str()
                    .is_some_and(|s| s.contains("SubClassOf"))),
        "{j}"
    );
}

#[tokio::test]
async fn semantic_diff_separates_equal_commit_numbers_on_two_branches() {
    let s = persistent();
    let main = s._state.get("h").unwrap();
    main.dataset
        .create_branch("review", &Default::default())
        .unwrap();
    let mut commits = Vec::new();
    for (branch, class) in [("main", "First"), ("review", "Second")] {
        let response = post(
            &s.app,
            &format!("/api/v1/datasets/h/ontology/axioms?branch={branch}"),
            json!({"add":[sub(&format!("http://ex.org/{class}"),json!("http://ex.org/Person"))]}),
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        commits.push(
            get(
                &s.app,
                &format!("/api/v1/datasets/h/ontology?branch={branch}"),
            )
            .await
            .json()["commit"]
                .as_u64()
                .unwrap(),
        );
    }
    for (from_branch, to_branch, removed, added, a, b) in [
        ("main", "review", "First", "Second", commits[0], commits[1]),
        ("review", "main", "Second", "First", commits[1], commits[0]),
    ] {
        let r = get(&s.app, &format!("/api/v1/datasets/h/ontology/diff?fromBranch={from_branch}&toBranch={to_branch}&from={a}&to={b}&semantic=true&assertions=true")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let j = r.json();
        assert_eq!(j["fromBranch"], from_branch);
        assert_eq!(j["toBranch"], to_branch);
        assert_eq!(j["from"], a);
        assert_eq!(j["to"], b);
        for (side, class) in [("added", added), ("removed", removed)] {
            assert!(
                j[side].as_array().unwrap().iter().any(|v| v["manchester"]
                    .as_str()
                    .is_some_and(|text| text.contains(class))
                    && v["effect"] == "effectual"),
                "{j}"
            );
            assert!(
                j["hierarchy"][side]["edges"].to_string().contains(class),
                "{j}"
            );
        }
    }
}

#[tokio::test]
async fn resolved_classification_waits_on_reads_and_fences_writes() {
    let s = server();
    let ds = s._state.create("persistent", DbType::Persistent).unwrap();
    let uri = "/api/v1/datasets/persistent/ontology/classify?minCommit=999999&minCommitWait=0";
    let r = post(&s.app, uri, json!({})).await;
    assert_eq!(r.json()["code"], "commit-not-visible", "{}", r.text());
    s._state.replication.inject_startup_fence("persistent");
    let r = post(&s.app, uri, json!({"target":"urn:tax"})).await;
    assert_eq!(r.json()["code"], "replica-conversion-failed");
    s._state.replication.clear_startup_fence("persistent");
    ds.store
        .set_role(sparkles::replication::Role::Demoted)
        .unwrap();
    let r = post(&s.app, uri, json!({"target":"urn:tax"})).await;
    assert_eq!(r.json()["code"], "demoted", "{}", r.text());
}

#[tokio::test]
async fn resolved_classification_preview_requires_read_only_opt_in() {
    for allowed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        state.read_only = true;
        state.allow_dry_runs = allowed;
        let state = Arc::new(state);
        let ds = state.attach("t", DbType::Mem, None).unwrap();
        ds.store
            .load(&[Source::from_bytes(
                DATA.as_bytes().to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let before = ds.store.head_commit().seq;
        let app = router(state);
        for preview in [true, false] {
            let uri = format!("/api/v1/datasets/t/ontology/classify?dryRun={preview}");
            let r = post(&app, &uri, json!({"target":"urn:tax"})).await;
            assert_eq!(
                r.status,
                if preview && allowed {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                },
                "{}",
                r.text()
            );
            assert_eq!(ds.store.head_commit().seq, before);
        }
    }
}
