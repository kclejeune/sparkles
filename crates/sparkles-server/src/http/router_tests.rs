//! In-process tests of the HTTP router (SHACL endpoint, result cache controls).

#[cfg(feature = "shacl")]
use super::MAX_FOCUS_NODES;
use super::router;
use crate::state::{AppState, DbType};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value as J;
#[cfg(feature = "shacl")]
use serde_json::json;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

#[cfg(feature = "auth")]
mod auth;
mod helpers;
use helpers::*;
mod nesting_tests;
mod open;

const DATA: &str = r#"
@prefix ex: <http://example.org/> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

ex:Student rdfs:subClassOf ex:Person .
ex:worksFor rdfs:domain ex:Employee .
ex:alice a ex:Student ; foaf:name "Alice" ; foaf:age 30 .
ex:bob a ex:Person ; foaf:name "Bob" ; foaf:age 200 .
ex:carol ex:worksFor ex:acme .

GRAPH ex:g1 {
  ex:dave a ex:Person ; foaf:age "unknown" .
}
"#;

#[cfg(feature = "shacl")]
const PERSON_SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix ex: <http://example.org/> .

ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [ sh:path foaf:name ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:string ] ;
  sh:property [ sh:path foaf:age ; sh:maxCount 1 ; sh:datatype xsd:integer ;
                sh:minInclusive 0 ; sh:maxInclusive 150 ] .
"#;

/// Conforms on the default graph; `ex:dave` in `ex:g1` has no name.
#[cfg(feature = "shacl")]
const NAME_SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix ex: <http://example.org/> .
ex:NameShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path foaf:name ; sh:minCount 1 ] .
"#;

/// Everyone who works for something must be an `ex:Employee`: only true with RDFS
/// inferences (`rdfs:domain`).
#[cfg(all(feature = "reasoning", feature = "shacl"))]
const EMPLOYEE_SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:EmployeeShape a sh:NodeShape ; sh:targetSubjectsOf ex:worksFor ; sh:class ex:Employee .
"#;

struct Server {
    _dir: tempfile::TempDir,
    #[cfg_attr(not(all(feature = "reasoning", feature = "shacl")), allow(dead_code))]
    state: Arc<AppState>,
    app: Router,
}

fn server() -> Server {
    server_with_type(DbType::Mem)
}

fn server_with_type(kind: DbType) -> Server {
    let opts = StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    };
    let s = server_with(opts, |_| {}, Some(("ds", kind)));
    load_rdf(
        &s.state.get("ds").unwrap().store,
        DATA,
        oxrdfio::RdfFormat::TriG,
    );
    s
}

struct Resp {
    status: StatusCode,
    #[cfg_attr(not(feature = "shacl"), allow(dead_code))]
    content_type: String,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        content_type,
        body,
    }
}

#[cfg(feature = "shacl")]
async fn validate(app: &Router, query: &str, shapes: &str, accept: Option<&str>) -> Resp {
    let mut req =
        Request::post(format!("/ds/shacl{query}")).header(header::CONTENT_TYPE, "text/turtle");
    if let Some(a) = accept {
        req = req.header(header::ACCEPT, a);
    }
    send(app, req.body(Body::from(shapes.to_string())).unwrap()).await
}

#[cfg(feature = "shacl")]
async fn validate_json(app: &Router, query: &str, shapes: &str) -> J {
    let r = validate(app, query, shapes, Some("application/json")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, "application/json");
    r.json()
}

#[cfg(feature = "shacl")]
fn focus_nodes(report: &J) -> Vec<String> {
    let mut v: Vec<String> = report["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["focusNode"]["value"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v.dedup();
    v
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_conforming_and_json_report() {
    let s = server();
    let ok = validate_json(&s.app, "", NAME_SHAPES).await;
    assert_eq!(ok["conforms"], true);
    assert_eq!(ok["results"].as_array().unwrap().len(), 0);

    let r = validate_json(&s.app, "?graph=default", PERSON_SHAPES).await;
    assert_eq!(r["conforms"], false);
    let results = r["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{r:#}");
    let v = &results[0];
    assert_eq!(
        v["focusNode"],
        serde_json::json!({"type": "uri", "value": "http://example.org/bob"})
    );
    assert_eq!(v["resultPath"]["type"], "uri");
    assert_eq!(v["resultPath"]["value"], "http://xmlns.com/foaf/0.1/age");
    assert_eq!(v["value"]["value"], "200");
    assert_eq!(
        v["value"]["datatype"],
        "http://www.w3.org/2001/XMLSchema#integer"
    );
    assert_eq!(v["sourceShape"]["type"], "bnode");
    assert_eq!(
        v["sourceConstraintComponent"]["value"],
        "http://www.w3.org/ns/shacl#MaxInclusiveConstraintComponent"
    );
    assert_eq!(
        v["severity"]["value"],
        "http://www.w3.org/ns/shacl#Violation"
    );
    assert!(!v["messages"].as_array().unwrap().is_empty());
}

/// `PERSON_SHAPES` in the SHACL Compact Syntax.
#[cfg(feature = "shacl")]
const PERSON_SHAPES_SHACLC: &str = r#"
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
PREFIX ex: <http://example.org/>
shape ex:PersonShape -> ex:Person {
    foaf:name xsd:string [1..1] .
    foaf:age xsd:integer [0..1] minInclusive=0 maxInclusive=150 .
}
"#;

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_compact_syntax_body() {
    let s = server();
    let shaclc = |body: &str| {
        Request::post("/ds/shacl")
            .header(header::CONTENT_TYPE, "text/shaclc; charset=utf-8")
            .header(header::ACCEPT, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let r = send(&s.app, shaclc(PERSON_SHAPES_SHACLC)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let compact = r.json();
    let turtle = validate_json(&s.app, "", PERSON_SHAPES).await;
    assert_eq!(compact["conforms"], false);
    assert_eq!(focus_nodes(&compact), focus_nodes(&turtle));
    assert_eq!(
        compact["results"].as_array().unwrap().len(),
        turtle["results"].as_array().unwrap().len()
    );
    // a SHACLC syntax error is a 400 with its position
    let r = send(&s.app, shaclc("shape ex:S {")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.text().contains("SHACLC syntax error at line 1"),
        "{}",
        r.text()
    );
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_rdf_reports() {
    let s = server();
    // Turtle is the default
    let r = validate(&s.app, "", PERSON_SHAPES, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.content_type.starts_with("text/turtle"),
        "{}",
        r.content_type
    );
    let mut g = oxrdf::Graph::new();
    for t in oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::Turtle).for_slice(&r.body) {
        let q = t.unwrap();
        g.insert(oxrdf::TripleRef::new(&q.subject, &q.predicate, &q.object));
    }
    let report = sparkles_shacl::ValidationReport::from_rdf(&g, None).unwrap();
    assert!(!report.conforms);
    assert_eq!(report.results.len(), 1);
    assert_eq!(
        report.results[0].focus_node.to_string(),
        "<http://example.org/bob>"
    );

    let r = validate(&s.app, "", NAME_SHAPES, Some("text/turtle")).await;
    assert!(r.text().contains("sh:conforms true"), "{}", r.text());

    let r = validate(&s.app, "", PERSON_SHAPES, Some("application/n-triples")).await;
    assert_eq!(r.content_type, "application/n-triples");
    assert!(
        r.text()
            .contains("<http://www.w3.org/ns/shacl#focusNode> <http://example.org/bob>")
    );

    let r = validate(&s.app, "", PERSON_SHAPES, Some("application/ld+json")).await;
    assert_eq!(r.content_type, "application/ld+json");
    assert!(
        r.text()
            .contains("http://www.w3.org/ns/shacl#ValidationReport")
    );

    // format= overrides Accept
    let r = validate(&s.app, "?format=json", PERSON_SHAPES, Some("text/turtle")).await;
    assert_eq!(r.content_type, "application/json");
    assert_eq!(r.json()["conforms"], false);
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_graph_selection() {
    let s = server();
    let union = validate_json(&s.app, "?graph=union", NAME_SHAPES).await;
    assert_eq!(union["conforms"], false);
    assert_eq!(focus_nodes(&union), ["http://example.org/dave"]);

    // the same via the Jena special graph IRI
    let q = format!(
        "?graph={}",
        percent_encoding::utf8_percent_encode(
            "urn:x-arq:UnionGraph",
            percent_encoding::NON_ALPHANUMERIC
        )
    );
    let special = validate_json(&s.app, &q, NAME_SHAPES).await;
    assert_eq!(focus_nodes(&special), focus_nodes(&union));
    assert_eq!(special["results"].as_array().unwrap().len(), 1);

    let union = validate_json(&s.app, "?graph=union", PERSON_SHAPES).await;
    assert_eq!(
        focus_nodes(&union),
        ["http://example.org/bob", "http://example.org/dave"]
    );

    // a named graph on its own: dave is a Person there
    let g1 = validate_json(
        &s.app,
        "?graph=http%3A%2F%2Fexample.org%2Fg1",
        PERSON_SHAPES,
    )
    .await;
    assert_eq!(focus_nodes(&g1), ["http://example.org/dave"]);
    let comps: Vec<&str> = g1["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["sourceConstraintComponent"]["value"].as_str().unwrap())
        .collect();
    assert!(comps.contains(&"http://www.w3.org/ns/shacl#MinCountConstraintComponent"));
    assert!(comps.contains(&"http://www.w3.org/ns/shacl#DatatypeConstraintComponent"));

    let missing = validate(
        &s.app,
        "?graph=http%3A%2F%2Fexample.org%2Fnope",
        NAME_SHAPES,
        None,
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let bad = validate(&s.app, "?graph=not%20an%20iri", NAME_SHAPES, None).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_errors() {
    let s = server();
    let r = validate(&s.app, "", "this is not turtle", None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("shapes"));

    let r = send(
        &s.app,
        Request::post("/nope/shacl")
            .body(Body::from(NAME_SHAPES))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let r = send(
        &s.app,
        Request::get("/ds/shacl").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);

    // any non-RDF content type (curl's default form encoding) means Turtle
    let r = send(
        &s.app,
        Request::post("/ds/shacl")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ACCEPT, "application/json")
            .body(Body::from(NAME_SHAPES))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["conforms"], true);

    // N-Triples shapes, no Content-Type charset issues
    let nt = "<http://example.org/S> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/ns/shacl#NodeShape> .\n\
              <http://example.org/S> <http://www.w3.org/ns/shacl#targetNode> <http://example.org/alice> .\n\
              <http://example.org/S> <http://www.w3.org/ns/shacl#class> <http://example.org/Robot> .\n";
    let r = send(
        &s.app,
        Request::post("/ds/shacl")
            .header(header::CONTENT_TYPE, "application/n-triples; charset=utf-8")
            .header(header::ACCEPT, "application/json")
            .body(Body::from(nt))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(focus_nodes(&r.json()), ["http://example.org/alice"]);
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn dataset_info_lists_shacl_endpoint() {
    let s = server();
    let r = send(
        &s.app,
        Request::get("/$/datasets/ds").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["endpoints"]["shacl"], "/ds/shacl");
}

#[cfg(all(feature = "reasoning", feature = "shacl"))]
#[tokio::test]
async fn shacl_with_inferences() {
    let s = server();
    // without materialized inferences carol is not an Employee
    let r = validate_json(&s.app, "", EMPLOYEE_SHAPES).await;
    assert_eq!(focus_nodes(&r), ["http://example.org/carol"]);

    let ds = s.state.get("ds").unwrap();
    let rep = sparkles_reasoner::materialize(
        &ds.store,
        &sparkles_reasoner::Profile::Rdfs,
        &Default::default(),
    )
    .unwrap();
    assert!(rep.inferred > 0);
    ds.set_reasoning(Some(crate::reasoning::recorded(
        &sparkles_reasoner::Profile::Rdfs,
        &Default::default(),
        &rep,
        &ds.store,
    )))
    .unwrap();

    // data ∪ inferred by default
    for q in ["", "?graph=default", "?reasoning=true", "?graph=union"] {
        let r = validate_json(&s.app, q, EMPLOYEE_SHAPES).await;
        assert_eq!(r["conforms"], true, "{q}: {r:#}");
    }
    // reasoning=false leaves the inferred graph out, also of the union of all graphs
    for q in ["?reasoning=false", "?graph=union&reasoning=false"] {
        let r = validate_json(&s.app, q, EMPLOYEE_SHAPES).await;
        assert_eq!(focus_nodes(&r), ["http://example.org/carol"], "{q}");
    }
    // the union without inferences still has the named graphs
    let r = validate_json(&s.app, "?graph=union&reasoning=false", NAME_SHAPES).await;
    assert_eq!(focus_nodes(&r), ["http://example.org/dave"]);
}

// ------------------------------------------------------------- result cache ------

async fn stats(app: &Router) -> J {
    let r = send(
        app,
        Request::get("/$/stats/ds").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    r.json()["resultCache"].clone()
}

async fn query(app: &Router, params: &str) -> J {
    let q = "PREFIX foaf: <http://xmlns.com/foaf/0.1/> \
             SELECT ?t (COUNT(?p) AS ?c) WHERE { ?p a ?t . ?p foaf:name ?n } GROUP BY ?t";
    let r = send(
        app,
        Request::post(format!("/ds/sparql{params}"))
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/x-sparkles+json")
            .body(Body::from(q))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

/// Whether an eager plan, or a cursor plan whose nodes hold their operator, read a
/// result from the cache.
fn plan_cached(p: &J) -> bool {
    p["cached"] == true
        || p["operator"]["cached"] == true
        || p["children"]
            .as_array()
            .is_some_and(|c| c.iter().any(plan_cached))
}

#[tokio::test]
async fn result_cache_nocache_and_clear() {
    let s = server();
    let c0 = stats(&s.app).await;
    assert_eq!(c0["enabled"], true);
    assert_eq!(c0["entries"], 0);

    let a = query(&s.app, "").await;
    assert!(!plan_cached(&a["meta"]["plan"]));
    let c1 = stats(&s.app).await;
    assert!(c1["entries"].as_u64().unwrap() > 0, "{c1}");
    assert!(c1["bytes"].as_u64().unwrap() > 0, "{c1}");

    let b = query(&s.app, "").await;
    assert!(plan_cached(&b["meta"]["plan"]), "{}", b["meta"]["plan"]);
    assert_eq!(a["rows"], b["rows"]);
    let c2 = stats(&s.app).await;
    assert!(c2["hits"].as_u64().unwrap() > c1["hits"].as_u64().unwrap());

    // nocache=true neither reads nor fills the cache
    let n = query(&s.app, "?nocache=true").await;
    assert!(!plan_cached(&n["meta"]["plan"]));
    assert_eq!(n["rows"], a["rows"]);
    let c3 = stats(&s.app).await;
    assert_eq!(
        (c3["hits"].clone(), c3["misses"].clone()),
        (c2["hits"].clone(), c2["misses"].clone())
    );

    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/ds/cache/evictions")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["cleared"], c3["entries"]);
    assert_eq!(stats(&s.app).await["entries"], 0);
    let d = query(&s.app, "").await;
    assert!(!plan_cached(&d["meta"]["plan"]));

    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/nope/cache/evictions")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------------------
// regressions from the implementation review
// ---------------------------------------------------------------------------------------

async fn select_rows(app: &Router, query: &str) -> usize {
    let r = send(
        app,
        Request::post("/ds/sparql")
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::from(query.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["results"]["bindings"].as_array().unwrap().len()
}

#[tokio::test]
async fn graph_store_put_keeps_the_graph_on_invalid_input() {
    let s = server();
    let put = |body: &'static str| {
        Request::put("/ds/data?graph=http://example.org/g1")
            .header(header::CONTENT_TYPE, "text/turtle")
            .body(Body::from(body))
            .unwrap()
    };
    let count = "SELECT * WHERE { GRAPH <http://example.org/g1> { ?s ?p ?o } }";
    assert_eq!(select_rows(&s.app, count).await, 2);
    let r = send(
        &s.app,
        put("<http://example.org/n> <http://example.org/p> 1 . this is not turtle"),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(
        select_rows(&s.app, count).await,
        2,
        "graph must be unchanged"
    );
    let r = send(
        &s.app,
        put("<http://example.org/n> <http://example.org/p> 1 ."),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(select_rows(&s.app, count).await, 1);
}

#[tokio::test]
async fn read_only_server_rejects_compaction() {
    let s = server_with(
        StoreOptions::default(),
        |st| st.read_only = true,
        Some(("ds", DbType::Mem)),
    );
    let r = send(&s.app, empty_req("POST", "/$/compact/ds")).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "server-read-only");
    assert!(s.state.tasks.lock().is_empty(), "no task may be scheduled");
}

#[test]
fn concurrent_dataset_management_is_serialized() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    // distinct names: every creation reported successful survives a restart
    let handles: Vec<_> = (0..30)
        .map(|i| {
            let st = state.clone();
            std::thread::spawn(move || st.create(&format!("d{i}"), DbType::Mem).is_ok())
        })
        .collect();
    assert!(handles.into_iter().all(|h| h.join().unwrap()));
    // the same name: exactly one creation wins
    let handles: Vec<_> = (0..12)
        .map(|_| {
            let st = state.clone();
            std::thread::spawn(move || st.create("same", DbType::Mem).is_ok())
        })
        .collect();
    let won = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|ok| *ok)
        .count();
    assert_eq!(won, 1);
    drop(state);
    let reopened =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let names: Vec<String> = reopened.datasets().keys().cloned().collect();
    assert_eq!(names.len(), 31, "{names:?}");
}

// ------------------------------------------------------------------ commits ------

/// Send a request and return the response with its headers.
async fn send_h(app: &Router, req: Request<Body>) -> (Resp, axum::http::HeaderMap) {
    let res = app.clone().oneshot(req).await.unwrap();
    let headers = res.headers().clone();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (
        Resp {
            status,
            content_type,
            body,
        },
        headers,
    )
}

fn commit_header(h: &axum::http::HeaderMap) -> u64 {
    h.get("sparkles-commit")
        .expect("Sparkles-Commit header")
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn sparql_update(
    app: &Router,
    text: &str,
    accept: Option<&str>,
) -> (Resp, axum::http::HeaderMap) {
    let mut req =
        Request::post("/ds/update").header(header::CONTENT_TYPE, "application/sparql-update");
    if let Some(a) = accept {
        req = req.header(header::ACCEPT, a);
    }
    send_h(app, req.body(Body::from(text.to_string())).unwrap()).await
}

#[tokio::test]
async fn writes_return_commits_and_reads_name_them() {
    let s = server();
    // The small first load is a transactional commit.
    let list = send(
        &s.app,
        Request::get("/api/v1/datasets/ds/commits")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .json();
    assert_eq!(list["head"], 1);
    assert_eq!(list["commits"][0]["kind"], "load");
    assert_eq!(list["commits"][0]["bulk"], false);
    assert_eq!(list["commits"][1]["kind"], "create");
    assert_eq!(list["commits"][1]["parent"], J::Null);
    let id = list["datasetId"].as_str().unwrap().to_string();

    // a receipt when asked for
    let (r, h) = sparql_update(
        &s.app,
        "INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }",
        Some("application/x-sparkles+json"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(commit_header(&h), 2);
    assert_eq!(h["sparkles-dataset-id"], id.as_str());
    let j = r.json();
    assert_eq!(
        (j["inserted"].as_u64(), j["operations"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(j["committed"], true);
    assert_eq!(j["dataset"], "ds");
    assert_eq!(j["commit"]["seq"], 2);
    assert_eq!(j["commit"]["parent"], 1);
    assert_eq!(j["commit"]["kind"], "update");
    assert_eq!(j["commit"]["inserted"], 2);

    // the default body carries no commit fields
    let (r, h) = sparql_update(&s.app, "INSERT DATA { <urn:c> <urn:p> 3 }", None).await;
    assert_eq!(r.content_type, "application/json");
    let mut keys: Vec<String> = r.json().as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "deleted",
            "inserted",
            "memPeakBytes",
            "operations",
            "rowsProduced",
            "timing"
        ]
    );
    assert_eq!(commit_header(&h), 3);

    // no change: no commit
    let (r, h) = sparql_update(
        &s.app,
        "INSERT DATA { <urn:a> <urn:p> 1 }",
        Some("application/x-sparkles+json"),
    )
    .await;
    assert_eq!(r.json()["committed"], false);
    assert_eq!(r.json()["commit"]["seq"], 3);
    assert_eq!(commit_header(&h), 3);

    // Graph Store Protocol
    let (r, h) = send_h(
        &s.app,
        Request::put("/ds/data?graph=urn:g&receipt=true")
            .header(header::CONTENT_TYPE, "text/turtle")
            .body(Body::from("<urn:s> <urn:p> 1, 2, 3 ."))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["count"], 3);
    assert_eq!(j["commit"]["kind"], "gsp-put");
    assert_eq!(j["commit"]["seq"], 4);
    assert_eq!(commit_header(&h), 4);
    let (r, h) = send_h(
        &s.app,
        Request::delete("/ds/data?graph=urn:g")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(commit_header(&h), 5);
    assert_eq!(
        s.state.get("ds").unwrap().store.head_commit().kind.name(),
        "gsp-delete"
    );

    // reads carry the commit they were evaluated against
    let (_, h) = send_h(
        &s.app,
        Request::get("/ds/sparql?query=ASK%7B%7D")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(commit_header(&h), 5);
    assert_eq!(h["sparkles-dataset-id"], id.as_str());
    let (_, h) = send_h(
        &s.app,
        Request::get("/ds/sparql?query=ASK%7B%7D")
            .header(header::ORIGIN, "http://elsewhere.example")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let exposed = h[header::ACCESS_CONTROL_EXPOSE_HEADERS]
        .to_str()
        .unwrap()
        .to_lowercase();
    assert!(
        exposed.contains("sparkles-commit") && exposed.contains("sparkles-dataset-id"),
        "{exposed}"
    );

    // dataset info
    let info = send(
        &s.app,
        Request::get("/$/datasets/ds").body(Body::empty()).unwrap(),
    )
    .await
    .json();
    assert_eq!(info["head"], 5);
    assert_eq!(info["id"], id.as_str());
}

#[tokio::test]
async fn the_commit_catalog_pages_and_rejects_bad_ranges() {
    let s = server();
    for i in 0..7 {
        sparql_update(
            &s.app,
            &format!("INSERT DATA {{ <urn:x{i}> <urn:p> {i} }}"),
            None,
        )
        .await;
    }
    // head is 8 (root 0, fixture load 1, then 2..8)
    let get = |q: &str| {
        Request::get(format!("/api/v1/datasets/ds/commits{q}"))
            .body(Body::empty())
            .unwrap()
    };
    let seqs = |j: &J| -> Vec<u64> {
        j["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["seq"].as_u64().unwrap())
            .collect()
    };
    let j = send(&s.app, get("?limit=3")).await.json();
    assert_eq!(seqs(&j), [8, 7, 6]);
    assert_eq!(j["next"], "/api/v1/datasets/ds/commits?before=6&limit=3");
    assert_eq!(
        seqs(&send(&s.app, get("?before=6&limit=3")).await.json()),
        [5, 4, 3]
    );
    assert_eq!(
        seqs(&send(&s.app, get("?after=5&limit=2")).await.json()),
        [6, 7]
    );
    let last = send(&s.app, get("?before=2&limit=5")).await.json();
    assert_eq!(seqs(&last), [1, 0]);
    assert_eq!(last["next"], J::Null);
    for bad in ["?before=x", "?before=3&after=1", "?limit=0"] {
        assert_eq!(
            send(&s.app, get(bad)).await.status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let nope = Request::get("/api/v1/datasets/nope/commits")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&s.app, nope).await.status, StatusCode::NOT_FOUND);
    let r = send(&s.app, get("/99")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.text().contains("no commit 99 in dataset ds (head is 8)"),
        "{}",
        r.text()
    );
    assert_eq!(
        send(&s.app, get("/commit:2")).await.json()["commit"]["seq"],
        2
    );
    assert_eq!(send(&s.app, get("/head")).await.json()["commit"]["seq"], 8);
    assert_eq!(
        send(&s.app, get("/x")).await.status,
        StatusCode::BAD_REQUEST
    );
}

// ---------------------------------------------------------------- full-text ------

#[cfg(feature = "text")]
#[tokio::test]
async fn full_text_endpoints() {
    let s = server();
    let get = |p: &str| Request::get(p.to_string()).body(Body::empty()).unwrap();
    assert_eq!(
        send(&s.app, get("/api/v1/datasets/ds/indexes/text"))
            .await
            .json()["enabled"],
        false
    );
    let q = "/ds/sparql?query=PREFIX%20text%3A%20%3Chttp%3A%2F%2Fjena.apache.org%2Ftext%23%3E%20SELECT%20%3Fs%20%7B%20%3Fs%20text%3Aquery%20%22alice%22%20%7D";
    assert_eq!(send(&s.app, get(q)).await.status, StatusCode::BAD_REQUEST);
    // rebuilding needs an enabled index
    let rebuild = || {
        Request::post("/api/v1/datasets/ds/indexes/text/rebuild")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        send(&s.app, rebuild()).await.status,
        StatusCode::BAD_REQUEST
    );
    let r = send(
        &s.app,
        Request::put("/api/v1/datasets/ds/indexes/text")
            .body(Body::from(r#"{"predicates": "all"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let task = r.json()["id"].as_str().unwrap().to_string();
    for _ in 0..100 {
        let t = send(&s.app, get(&format!("/api/v1/server/tasks/{task}")))
            .await
            .json();
        if t["state"] != "running" {
            assert_eq!(t["state"], "done", "{t}");
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let st = send(&s.app, get("/api/v1/datasets/ds/indexes/text"))
        .await
        .json();
    assert_eq!(
        (st["enabled"].as_bool(), st["state"].as_str()),
        (Some(true), Some("ready"))
    );
    assert_eq!(st["seq"], st["storeSeq"]);
    assert!(st["docs"].as_u64().unwrap() >= 2, "{st}");
    let rows = send(
        &s.app,
        Request::get(q)
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .json();
    assert_eq!(
        rows["results"]["bindings"][0]["s"]["value"],
        "http://example.org/alice"
    );
    // an unparseable query string is a client error
    let bad = "/ds/sparql?query=PREFIX%20text%3A%20%3Chttp%3A%2F%2Fjena.apache.org%2Ftext%23%3E%20SELECT%20%3Fs%20%7B%20%3Fs%20text%3Aquery%20%22(alice%22%20%7D";
    assert_eq!(send(&s.app, get(bad)).await.status, StatusCode::BAD_REQUEST);
    let info = send(&s.app, get("/$/datasets/ds")).await.json();
    assert_eq!(info["text"]["state"], "ready");
    // disable
    let r = send(
        &s.app,
        Request::delete("/api/v1/datasets/ds/indexes/text")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        send(&s.app, get("/api/v1/datasets/ds/indexes/text"))
            .await
            .json()["enabled"],
        false
    );
}

#[cfg(feature = "text")]
#[tokio::test]
async fn datasets_created_with_full_text_search() {
    let s = server();
    let get = |p: &str| Request::get(p.to_string()).body(Body::empty()).unwrap();
    let create = |ct: &str, body: &str| {
        Request::post("/$/datasets")
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let json = "application/json";
    let r = send(
        &s.app,
        create(json, r#"{"dbName":"t1","dbType":"mem","text":true}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        r.json()["text"],
        serde_json::json!({ "state": "ready", "docs": 0 })
    );
    // a configuration, and a form flag
    let cfg = r#"{"dbName":"t2","dbType":"mem","text":{"predicates":["http://www.w3.org/2000/01/rdf-schema#label"]}}"#;
    let r = send(&s.app, create(json, cfg)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let st = send(&s.app, get("/api/v1/datasets/t2/indexes/text"))
        .await
        .json();
    assert_eq!(
        st["config"]["predicates"],
        serde_json::json!(["http://www.w3.org/2000/01/rdf-schema#label"])
    );
    let form = "application/x-www-form-urlencoded";
    let r = send(&s.app, create(form, "dbName=t3&dbType=mem&text=true")).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        send(&s.app, get("/api/v1/datasets/t3/indexes/text"))
            .await
            .json()["state"],
        "ready"
    );
    // the new index follows writes at once
    let r = send(
        &s.app,
        Request::post("/t3/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(
                r#"INSERT DATA { <urn:a> <urn:p> "a brown fox" }"#,
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let q = "/t3/sparql?query=PREFIX%20text%3A%20%3Chttp%3A%2F%2Fjena.apache.org%2Ftext%23%3E%20SELECT%20%3Fs%20%7B%20%3Fs%20text%3Aquery%20%22fox%22%20%7D";
    let rows = send(
        &s.app,
        Request::get(q)
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .json();
    assert_eq!(rows["results"]["bindings"][0]["s"]["value"], "urn:a");
    // without the option, no index
    let r = send(&s.app, create(json, r#"{"dbName":"t4","dbType":"mem"}"#)).await;
    assert!(r.json()["text"].is_null());
    // a bad option creates nothing
    for (name, ct, body) in [
        ("t5", json, r#"{"dbName":"t5","dbType":"mem","text":3}"#),
        (
            "t6",
            json,
            r#"{"dbName":"t6","dbType":"mem","text":{"predicates":7}}"#,
        ),
        ("t7", form, "dbName=t7&dbType=mem&text=yes"),
    ] {
        let r = send(&s.app, create(ct, body)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{name}: {}", r.text());
        assert_eq!(
            send(&s.app, get(&format!("/$/datasets/{name}")))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_reports_name_the_commit_they_validated() {
    let s = server();
    let (r, h) = sparql_update(&s.app, "INSERT DATA { <urn:v> <urn:p> 1 }", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let head = commit_header(&h);
    let req = Request::post("/ds/shacl")
        .header(header::CONTENT_TYPE, "text/turtle")
        .body(Body::from(NAME_SHAPES.to_string()))
        .unwrap();
    let (r, h) = send_h(&s.app, req).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(commit_header(&h), head);
    assert!(h.get("sparkles-dataset-id").is_some());
}

#[tokio::test]
async fn vector_status_lists_packed_predicates() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let nt = r#"<urn:v1> <urn:emb> "[1, 0]"^^<urn:x-sparkles:vector> .
<urn:v2> <urn:emb> "[0, 1]"^^<urn:x-sparkles:vector> .
<urn:v3> <urn:emb> "[1, 2, 3]"^^<urn:x-sparkles:vector> .
<urn:v4> <urn:emb> "[oops]"^^<urn:x-sparkles:vector> .
"#;
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.as_bytes().to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    // in the base index, which is what gets packed
    ds.store.compact().unwrap();
    let before = get_json(&s.app, "/api/v1/datasets/ds/indexes/vector").await;
    assert_eq!(before["predicates"], serde_json::json!([]));
    assert_eq!(before["budgetBytes"], sparkles::vector::budget());
    let q = "SELECT ?s { ?s <urn:x-sparkles:vectorSearch> (<urn:emb> <urn:v1> 2) }";
    let r = get_uri(
        &s.app,
        &format!(
            "/ds/sparql?query={}",
            percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC)
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = get_json(&s.app, "/api/v1/datasets/ds/indexes/vector").await;
    let p = &j["predicates"][0];
    assert_eq!(p["predicate"], "urn:emb");
    assert_eq!(p["malformed"], 1);
    assert_eq!(
        p["dimensions"],
        serde_json::json!([{ "dimension": 2, "vectors": 2 }, { "dimension": 3, "vectors": 1 }])
    );
    assert!(j["usedBytes"].as_u64().unwrap() > 0);
    assert_eq!(
        get_uri(&s.app, "/api/v1/datasets/nope/indexes/vector")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn vector_index_endpoints() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let mut nt = String::new();
    for i in 0..300 {
        let x = i as f32 / 10.0;
        nt += &format!(
            "<urn:v{i}> <urn:emb> \"[{}, {}, 1]\"^^<urn:x-sparkles:vector> .\n",
            x.sin(),
            x.cos()
        );
    }
    nt += "<urn:w> <urn:emb> \"[1, 2]\"^^<urn:x-sparkles:vector> .\n";
    nt += "<urn:x> <urn:emb> \"[oops]\"^^<urn:x-sparkles:vector> .\n";
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    ds.store.compact().unwrap();
    let get = |p: &str| Request::get(p.to_string()).body(Body::empty()).unwrap();
    let put = |name: &str, body: &str| {
        Request::put(format!("/api/v1/datasets/ds/indexes/vector/{name}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let post = |p: &str| Request::post(p.to_string()).body(Body::empty()).unwrap();
    let r = send(&s.app, put("e", r#"{"predicate":"urn:emb","dimension":0}"#)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("dimension"));
    let r = send(
        &s.app,
        put(
            "e",
            r#"{"predicate":"urn:emb","dimension":3,"hnsw":{"m":8},"exactThreshold":0}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert_eq!(j["index"]["name"], "e");
    let task = j["task"]["id"].as_str().unwrap().to_string();
    for _ in 0..500 {
        let t = send(&s.app, get(&format!("/api/v1/server/tasks/{task}")))
            .await
            .json();
        if t["state"] != "running" {
            assert_eq!(t["state"], "done", "{t}");
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let st = send(&s.app, get("/api/v1/datasets/ds/indexes/vector/e"))
        .await
        .json();
    assert_eq!(st["state"], "ready", "{st}");
    assert_eq!(st["rows"], 300);
    assert_eq!(st["skipped"]["wrongDimension"], 1);
    assert_eq!(st["skipped"]["malformed"], 1);
    assert_eq!(st["hnsw"]["m"], 8);
    let all = send(&s.app, get("/api/v1/datasets/ds/indexes/vector"))
        .await
        .json();
    assert_eq!(all["indexes"][0]["name"], "e");
    // one index per predicate
    let r = send(&s.app, put("f", r#"{"predicate":"urn:emb","dimension":3}"#)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // a new efSearch replaces the configuration
    let r = send(
        &s.app,
        put(
            "e",
            r#"{"predicate":"urn:emb","dimension":3,"hnsw":{"m":8,"efSearch":100},"exactThreshold":0}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rc = send(
        &s.app,
        post("/api/v1/datasets/ds/indexes/vector/e/recall?samples=50&k=5"),
    )
    .await;
    assert_eq!(rc.status, StatusCode::OK, "{}", rc.text());
    assert!(
        rc.json()["recall"].as_f64().unwrap() >= 0.9,
        "{}",
        rc.text()
    );
    // searches use the graph
    let q = "SELECT ?s { ?s <urn:x-sparkles:vectorSearch> (<urn:emb> <urn:v7> 3) }";
    let enc = |q: &str| {
        percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header(header::ACCEPT, "application/x-sparkles+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("\"method\":\"hnsw\""), "{}", r.text());
    let bad = "SELECT ?s { ?s <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0]\"^^<urn:x-sparkles:vector>) }";
    let r = send(&s.app, get(&format!("/ds/sparql?query={}", enc(bad)))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(
        send(&s.app, post("/api/v1/datasets/ds/indexes/vector/e/rebuild"))
            .await
            .status,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        send(&s.app, get("/api/v1/datasets/ds/indexes/vector/nope"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let del = |n: &str| {
        Request::delete(format!("/api/v1/datasets/ds/indexes/vector/{n}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        send(&s.app, del("nope")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(send(&s.app, del("e")).await.status, StatusCode::NO_CONTENT);
    assert_eq!(
        send(&s.app, get("/api/v1/datasets/ds/indexes/vector/e"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

async fn get_uri(app: &Router, uri: &str) -> Resp {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn get_json(app: &Router, uri: &str) -> J {
    let r = get_uri(app, uri).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

#[tokio::test]
async fn prefixes_can_be_set_read_and_removed() {
    let s = server();
    let post = |body: &'static str| {
        Request::post("/ds/prefixes")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap()
    };
    let r = send(&s.app, post("prefix=zz&uri=http%3A%2F%2Fzz.example%2F")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        get_json(&s.app, "/ds/prefixes?prefix=zz").await["uri"],
        "http://zz.example/"
    );
    let j = get_json(&s.app, "/ds/prefixes?uri=http%3A%2F%2Fzz.example%2F").await;
    assert_eq!(j["prefixes"], serde_json::json!(["zz"]));
    assert_eq!(
        get_json(&s.app, "/ds/prefixes").await["prefixes"]["zz"],
        "http://zz.example/"
    );
    // the UI's listing sees it too
    assert_eq!(
        get_json(&s.app, "/api/v1/datasets/ds/settings/prefixes").await["prefixes"]["zz"],
        "http://zz.example/"
    );
    // invalid names and IRIs
    let r = send(&s.app, post("prefix=1bad&uri=http%3A%2F%2Fx%2F")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = send(&s.app, post("prefix=ok&uri=not%20an%20iri")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let del = || {
        Request::delete("/ds/prefixes?prefix=zz")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&s.app, del()).await.status, StatusCode::NO_CONTENT);
    assert_eq!(send(&s.app, del()).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        get_uri(&s.app, "/ds/prefixes?prefix=zz").await.status,
        StatusCode::NOT_FOUND
    );
}

/// A form POST to `/ds/shacl{query}`.
#[cfg(feature = "shacl")]
async fn shacl_form(app: &Router, query: &str, form: &str) -> Resp {
    send(
        app,
        Request::post(format!("/ds/shacl{query}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ACCEPT, "application/json")
            .body(Body::from(form.to_string()))
            .unwrap(),
    )
    .await
}

/// Spec U07 §11.3: `target` repeated validates a set of nodes.
#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_repeated_targets() {
    let s = server();
    // alice conforms, bob is 200, carol is not a person
    let r = validate_json(
        &s.app,
        "?target=ex:alice&target=ex:bob&target=ex:carol",
        PERSON_SHAPES,
    )
    .await;
    assert_eq!(focus_nodes(&r), vec!["http://example.org/bob"], "{r}");
    let r = validate_json(
        &s.app,
        "?target=ex:alice&target=%3Chttp://example.org/carol%3E",
        PERSON_SHAPES,
    )
    .await;
    assert_eq!(r["conforms"], true, "{r}");
    // more than the limit
    let many: String = (0..=MAX_FOCUS_NODES)
        .map(|i| format!("&target=urn:n{i}"))
        .collect();
    let r = validate(&s.app, &format!("?x=1{many}"), PERSON_SHAPES, None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("too many targets"), "{}", r.text());
}

/// Spec U07 §11.3: `shapes=guard` and `shapes=<graph>` with an empty body, the targets
/// in the query string or in a form body.
#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_stored_shapes() {
    let s = server();
    // no guard
    let r = shacl_form(&s.app, "?shapes=guard", "target=ex:bob").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let put = Request::put("/api/v1/datasets/ds/settings/validation")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "mode": "warn", "shapes": { "inline": PERSON_SHAPES } }).to_string(),
        ))
        .unwrap();
    let r = send(&s.app, put).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let r = shacl_form(&s.app, "?shapes=guard", "target=ex:alice&target=ex:bob").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(focus_nodes(&r.json()), vec!["http://example.org/bob"]);
    // the query string, and an empty body of another type
    let r = validate(
        &s.app,
        "?shapes=guard&target=ex:alice",
        "",
        Some("application/json"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["conforms"], true);
    // a shapes graph of the dataset
    let ds = s.state.datasets().get("ds").cloned().unwrap();
    let trig = r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix ex: <http://example.org/> .
ex:shapes { ex:NameShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path foaf:name ; sh:minCount 1 ] . }"#;
    load_rdf(&ds.store, trig, oxrdfio::RdfFormat::TriG);
    let r = shacl_form(
        &s.app,
        "?shapes=http%3A%2F%2Fexample.org%2Fshapes&graph=http%3A%2F%2Fexample.org%2Fg1",
        "target=ex:dave",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(focus_nodes(&r.json()), vec!["http://example.org/dave"]);
    let r = shacl_form(&s.app, "?shapes=http%3A%2F%2Fexample.org%2Fnone", "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());

    // a source and a body, a source and graph, an invalid source
    let r = validate(&s.app, "?shapes=guard", PERSON_SHAPES, None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("not both"), "{}", r.text());
    let r = shacl_form(&s.app, "?shapes=guard&graph=default", "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = shacl_form(&s.app, "?shapes=not%20an%20iri", "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

/// Review round 1: a stored blank node named by `target` is the stored node, also when the
/// shapes come from the body (whose own blank nodes are local to the shapes).
#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_targets_name_stored_blank_nodes() {
    let s = server();
    let ds = s.state.datasets().get("ds").cloned().unwrap();
    load_rdf(
        &ds.store,
        "_:anon <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/Person> .",
        oxrdfio::RdfFormat::NTriples,
    );
    let full = validate_json(&s.app, "", NAME_SHAPES).await;
    let blank: Vec<&J> = full["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["focusNode"]["type"] == "bnode")
        .collect();
    assert_eq!(blank.len(), 1, "{full}");
    let label = blank[0]["focusNode"]["value"].as_str().unwrap().to_string();
    let one = validate_json(&s.app, &format!("?target=_:{label}"), NAME_SHAPES).await;
    assert_eq!(one["results"].as_array().unwrap().len(), 1, "{one}");
    assert_eq!(one["results"][0]["focusNode"]["value"], label.as_str());
    let many = validate_json(
        &s.app,
        &format!("?target=_:{label}&target=ex:alice"),
        NAME_SHAPES,
    )
    .await;
    assert_eq!(many["results"].as_array().unwrap().len(), 1, "{many}");
}

/// A visual draft carries exact stored blank constants without claiming its RDF has
/// already been written into the snapshot. Ordinary inline shapes remain document-local.
#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_inline_draft_preserves_stored_blank_constants() {
    let s = server_with_type(DbType::Persistent);
    let ds = s.state.datasets().get("ds").cloned().unwrap();
    load_rdf(
        &ds.store,
        "@prefix ex: <http://example.org/> . _:anon a ex:Person . ex:alice ex:knows _:anon . ex:data { ex:alice ex:knows _:anon . }",
        oxrdfio::RdfFormat::TriG,
    );
    let full = validate_json(&s.app, "", NAME_SHAPES).await;
    let label = full["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["focusNode"]["type"] == "bnode")
        .unwrap()["focusNode"]["value"]
        .as_str()
        .unwrap();
    let head = ds.store.snapshot().commit;
    let constants = format!(
        "@prefix ex: <http://example.org/> . @prefix sh: <http://www.w3.org/ns/shacl#> . ex:S sh:targetNode ex:alice; sh:property [ sh:path ex:knows; sh:hasValue _:{label}; sh:in (_:{label}) ] ."
    );
    let local = validate_json(&s.app, "?target=ex:alice", &constants).await;
    assert_eq!(local["conforms"], false, "{local}");
    let stored = validate_json(
        &s.app,
        &format!("?target=ex:alice&storedBlankNodes=true&at={head}&graph=default"),
        &constants,
    )
    .await;
    assert_eq!(stored["conforms"], true, "{stored}");
    let named = validate_json(
        &s.app,
        &format!("?target=ex:alice&storedBlankNodes=true&at={head}&graph=http://example.org/data"),
        &constants,
    )
    .await;
    assert_eq!(named["conforms"], true, "{named}");
    let explicit_default = validate_json(
        &s.app,
        "?target=ex:alice&storedBlankNodes=false",
        &constants,
    )
    .await;
    assert_eq!(explicit_default["conforms"], false, "{explicit_default}");
    let target = format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> sh:targetNode _:{label}; sh:nodeKind sh:IRI ."
    );
    let local = validate_json(&s.app, &format!("?target=_:{label}"), &target).await;
    assert_eq!(local["conforms"], true, "{local}");
    let stored = validate_json(
        &s.app,
        &format!("?target=_:{label}&storedBlankNodes=true&at={head}"),
        &target,
    )
    .await;
    assert_eq!(stored["conforms"], false, "{stored}");
    assert_eq!(stored["results"][0]["focusNode"]["value"], label);
    let unknown = target.replace(label, "visual_unknown");
    let fresh = validate_json(
        &s.app,
        &format!("?target=_:{label}&storedBlankNodes=true"),
        &unknown,
    )
    .await;
    assert_eq!(fresh["conforms"], true, "{fresh}");
    // A later data value must not leak into a draft checked at its original head.
    load_rdf(
        &ds.store,
        "@prefix ex: <http://example.org/> . ex:alice ex:knows _:new . ex:data { ex:alice ex:knows _:new . }",
        oxrdfio::RdfFormat::TriG,
    );
    for graph in ["default", "http://example.org/data"] {
        let pinned = validate_json(
            &s.app,
            &format!("?target=ex:alice&storedBlankNodes=true&at={head}&graph={graph}"),
            &constants,
        )
        .await;
        assert_eq!(pinned["conforms"], true, "{pinned}");
        let current = validate_json(
            &s.app,
            &format!("?target=ex:alice&storedBlankNodes=true&graph={graph}"),
            &constants,
        )
        .await;
        assert_eq!(current["conforms"], false, "{current}");
    }
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_inline_draft_refuses_incompatible_identity_options() {
    let s = server();
    for query in [
        "?storedBlankNodes=maybe",
        "?storedBlankNodes=true&shapes=guard",
    ] {
        let r = validate(&s.app, query, NAME_SHAPES, Some("application/json")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    }
    let r = send(
        &s.app,
        Request::post("/ds/shacl?storedBlankNodes=true")
            .header(header::CONTENT_TYPE, "text/shaclc")
            .body(Body::from(PERSON_SHAPES_SHACLC))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

/// Every ontology route retains the explicit feature-disabled response.
#[cfg(not(feature = "ontology"))]
#[tokio::test]
async fn ontology_routes_report_the_disabled_feature() {
    let s = server();
    for (method, suffix) in [
        ("GET", ""),
        ("GET", "/axioms"),
        ("POST", "/axioms"),
        ("GET", "/entities"),
        ("GET", "/entity"),
        ("DELETE", "/entity"),
        ("POST", "/check"),
        ("POST", "/classify"),
        ("POST", "/parse"),
        ("POST", "/dl-query"),
        ("POST", "/guards"),
        ("POST", "/module"),
        ("GET", "/diff"),
        ("GET", "/search"),
        ("GET", "/hierarchy"),
        ("GET", "/individuals"),
        ("GET", "/classification"),
        ("GET", "/term"),
    ] {
        let uri = format!("/$/ontology/ds{suffix}");
        let response = send(
            &s.app,
            Request::builder()
                .method(method)
                .uri(&uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(
            response.status,
            StatusCode::NOT_IMPLEMENTED,
            "{method} {uri}: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"],
            "built without the `ontology` feature"
        );
    }
}
