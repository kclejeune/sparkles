//! Stored queries over HTTP: definitions, versions, preconditions and runs.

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

const DATA: &str = r#"@prefix ex: <http://ex.org/> .
ex:a ex:name "Ann" ; ex:age 30 ; ex:knows ex:b .
ex:b ex:name "Bob" ; ex:age 17 .
ex:c ex:name "Cy" ; ex:age 45 ; ex:knows ex:a .
"#;

const ADULTS: &str = "PREFIX ex: <http://ex.org/>\nSELECT ?name WHERE { ?p ex:name ?name ; ex:age ?age FILTER(?age >= ?minAge) } ORDER BY ?name";

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server() -> Server {
    server_with(|_| {})
}

fn server_with(change: impl FnOnce(&mut AppState)) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    change(&mut state);
    let state = Arc::new(state);
    let ds = state.create("t", DbType::Persistent).unwrap();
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
        state,
        app,
    }
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
    fn header(&self, h: &str) -> String {
        self.headers
            .get(h)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

async fn put(app: &Router, name: &str, def: J, extra: &[(&str, &str)]) -> Resp {
    let mut r = Request::put(format!("/api/v1/datasets/t/stored-queries/{name}"))
        .header(header::CONTENT_TYPE, "application/json");
    for (k, v) in extra {
        r = r.header(*k, *v);
    }
    send(app, r.body(Body::from(def.to_string())).unwrap()).await
}

async fn get(app: &Router, path: &str, accept: &str) -> Resp {
    send(
        app,
        Request::get(path)
            .header(header::ACCEPT, accept)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

/// The first column of a CSV result, without the header.
fn column(r: &Resp) -> Vec<String> {
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body
        .lines()
        .skip(1)
        .map(|l| l.trim().to_string())
        .collect()
}

fn adults() -> J {
    json!({
        "query": ADULTS,
        "description": "People at least minAge years old",
        "parameters": { "minAge": { "type": "integer", "default": 18, "description": "Youngest age" } }
    })
}

#[tokio::test]
async fn define_and_run() {
    let s = server();
    let r = put(
        &s.app,
        "adults",
        adults(),
        &[("sparkles-commit-message", "first")],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let j = r.json();
    assert_eq!(j["version"]["version"], 1);
    assert_eq!(j["version"]["message"], "first");
    assert_eq!(j["version"]["datasetCommit"], 1);
    assert_eq!(j["kind"], "SELECT");
    assert_eq!(j["changed"], true);
    assert_eq!(r.header("etag"), "\"v1\"");
    // runs, with the default and with a value
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run",
        "text/csv",
    )
    .await;
    assert_eq!(column(&r), ["Ann", "Cy"]);
    assert_eq!(r.header("sparkles-query-version"), "1");
    assert!(!r.header("sparkles-commit").is_empty());
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run?minAge=40",
        "text/csv",
    )
    .await;
    assert_eq!(column(&r), ["Cy"]);
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run?%24minAge=0",
        "text/csv",
    )
    .await;
    assert_eq!(column(&r), ["Ann", "Bob", "Cy"]);
    // SPARQL JSON by default
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run",
        "*/*",
    )
    .await;
    assert_eq!(r.json()["results"]["bindings"].as_array().unwrap().len(), 2);
    // a form body and a JSON body
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/t/stored-queries/adults/run")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ACCEPT, "text/csv")
            .body(Body::from("minAge=40"))
            .unwrap(),
    )
    .await;
    assert_eq!(column(&r), ["Cy"]);
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/t/stored-queries/adults/run")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "text/csv")
            .body(Body::from(r#"{"minAge": 20}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(column(&r), ["Ann", "Cy"]);
    // the listing and the definition
    let l = get(&s.app, "/api/v1/datasets/t/stored-queries", "*/*")
        .await
        .json();
    assert_eq!(l["queries"][0]["name"], "adults");
    assert_eq!(l["queries"][0]["parameters"]["minAge"]["type"], "integer");
    assert!(l["queries"][0].get("query").is_none());
    let d = get(&s.app, "/api/v1/datasets/t/stored-queries/adults", "*/*").await;
    assert_eq!(d.json()["query"], ADULTS);
    assert_eq!(d.header("etag"), "\"v1\"");
    // the file is in the database directory
    let root = s.state.datasets()["t"].store.root().unwrap().to_path_buf();
    assert!(root.join(sparkles::stored::FILE).exists());
}

#[tokio::test]
async fn values_are_checked_and_never_change_the_query() {
    let s = server();
    put(&s.app, "adults", adults(), &[]).await;
    for (q, want) in [
        ("minAge=old", "parameter 'minAge'"),
        ("minAge=1.5", "parameter 'minAge'"),
        ("nope=1", "unknown parameter 'nope'"),
        ("minAge=1&%24minAge=2", "list"),
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/stored-queries/adults/run?{q}"),
            "*/*",
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.body);
        assert!(r.body.contains(want), "{q}: {}", r.body);
    }
    let by_name = json!({
        "query": "PREFIX ex: <http://ex.org/>\nSELECT ?p WHERE { ?p ex:name ?name }",
        "parameters": { "name": { "type": "string" } }
    });
    assert_eq!(
        put(&s.app, "byname", by_name, &[]).await.status,
        StatusCode::CREATED
    );
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/byname/run?name=Ann",
        "text/csv",
    )
    .await;
    assert_eq!(column(&r), ["http://ex.org/a"]);
    let evil = "Ann\" } UNION { ?p ?q ?r } #";
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/t/stored-queries/byname/run?name={}",
            form_urlencoded::byte_serialize(evil.as_bytes()).collect::<String>()
        ),
        "text/csv",
    )
    .await;
    assert!(column(&r).is_empty(), "{}", r.body);
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/byname/run",
        "*/*",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("missing parameter 'name'"), "{}", r.body);
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/missing/run",
        "*/*",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn versions_and_preconditions() {
    let s = server();
    let first = put(&s.app, "adults", adults(), &[]).await.json();
    let mut d2 = adults();
    d2["description"] = "Grown-ups".into();
    // only when absent
    let r = put(&s.app, "adults", d2.clone(), &[("if-none-match", "*")]).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    let r = put(&s.app, "adults", d2.clone(), &[("if-match", "\"v1\"")]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let j = r.json();
    assert_eq!(j["version"]["version"], 2);
    assert_eq!(j["version"]["parent"], 1);
    assert_ne!(j["version"]["digest"], first["version"]["digest"]);
    // unchanged: no new version
    let r = put(&s.app, "adults", d2.clone(), &[]).await.json();
    assert_eq!(r["changed"], false);
    assert_eq!(r["version"]["version"], 2);
    // a stale tag
    let r = put(&s.app, "adults", adults(), &[("if-match", "\"v1\"")]).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    // a GET answer can be sent back
    let back = get(&s.app, "/api/v1/datasets/t/stored-queries/adults", "*/*")
        .await
        .json();
    let r = put(&s.app, "adults", back, &[]).await.json();
    assert_eq!(r["changed"], false, "{r}");
    let v = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/versions",
        "*/*",
    )
    .await
    .json();
    let nums: Vec<u64> = v["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["version"].as_u64().unwrap())
        .collect();
    assert_eq!(nums, [2, 1]);
    let old = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults?version=1",
        "*/*",
    )
    .await
    .json();
    assert_eq!(old["description"], "People at least minAge years old");
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run?version=1&minAge=40",
        "text/csv",
    )
    .await;
    assert_eq!(r.header("sparkles-query-version"), "1");
    assert_eq!(
        r.header("sparkles-query-digest"),
        first["version"]["digest"]
    );
    // delete, conditionally
    let r = send(
        &s.app,
        Request::delete("/api/v1/datasets/t/stored-queries/adults")
            .header("if-match", "\"v1\"")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    let r = send(
        &s.app,
        Request::delete("/api/v1/datasets/t/stored-queries/adults")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/t/stored-queries/adults", "*/*")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn definitions_are_checked() {
    let s = server();
    for (def, want) in [
        (
            json!({"query": "INSERT DATA { <a:a> <a:b> <a:c> }"}),
            "updates",
        ),
        (
            json!({"query": "SELECT ?x WHERE { BIND(1 AS ?x) }", "parameters": {"x": {"type": "integer"}}}),
            "assigns",
        ),
        (
            json!({"query": ADULTS, "parameters": {"minAge": {"type": "number"}}}),
            "invalid definition",
        ),
        (json!({"query": ADULTS, "extra": 1}), "invalid definition"),
        (json!({"query": ADULTS, "results": "turtle"}), "results"),
    ] {
        let r = put(&s.app, "q", def, &[]).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{want}: {}", r.body);
        assert!(r.body.contains(want), "{want}: {}", r.body);
    }
    let r = put(&s.app, "bad%20name", adults(), &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
}

#[tokio::test]
async fn the_definition_names_the_default_format() {
    let s = server();
    let mut d = adults();
    d["results"] = "csv".into();
    put(&s.app, "adults", d, &[]).await;
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run",
        "*/*",
    )
    .await;
    assert!(
        r.header("content-type").starts_with("text/csv"),
        "{}",
        r.header("content-type")
    );
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run",
        "application/sparql-results+json",
    )
    .await;
    assert!(r.header("content-type").contains("json"));
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/adults/run?format=tsv",
        "*/*",
    )
    .await;
    assert!(
        r.header("content-type")
            .starts_with("text/tab-separated-values")
    );
    // a graph query
    let g = json!({
        "query": "PREFIX ex: <http://ex.org/>\nCONSTRUCT { ?p ex:knows ?q } WHERE { ?p ex:knows ?q FILTER(?p = ?who) }",
        "parameters": { "who": { "type": "iri" } },
        "results": "ntriples"
    });
    assert_eq!(
        put(&s.app, "knows", g, &[]).await.status,
        StatusCode::CREATED
    );
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/knows/run?who=ex:a",
        "*/*",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body.trim(),
        "<http://ex.org/a> <http://ex.org/knows> <http://ex.org/b> ."
    );
}

#[tokio::test]
async fn clones_keep_the_queries() {
    let s = server();
    put(&s.app, "adults", adults(), &[]).await;
    let ds = s.state.datasets()["t"].clone();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().join("copy");
    ds.store
        .clone_to(&dir, &sparkles::store::CloneOptions::default())
        .unwrap();
    let copy = sparkles::stored::Catalog::open(Some(&dir)).unwrap();
    assert_eq!(copy.list()[0].0, "adults");
}

#[test]
fn the_preview_controls_of_an_update_are_reserved() {
    use crate::dry_run::{ANALYSIS_JSON_CONTROLS, ANALYSIS_TEXT_CONTROLS};
    use sparkles::stored::{RESERVED, RESERVED_UPDATE};
    for k in ANALYSIS_TEXT_CONTROLS.iter().chain(ANALYSIS_JSON_CONTROLS) {
        assert!(
            RESERVED.contains(k) || RESERVED_UPDATE.contains(k),
            "{k} is read by a stored update's run but may name a parameter"
        );
    }
}

#[tokio::test]
async fn a_stored_run_reads_its_body_under_the_limit_of_its_kind() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.limits.max_query_body_bytes = Some(256);
    st.limits.max_update_body_bytes = Some(1 << 20);
    let state = Arc::new(st);
    let ds = state.create("t", DbType::Persistent).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    let who = json!({ "who": { "type": "iri", "list": true } });
    let r = put(
        &app,
        "rename",
        json!({
            "kind": "update",
            "query": "PREFIX ex: <http://ex.org/>\nDELETE { ?who ex:name ?n } WHERE { ?who ex:name ?n }",
            "parameters": who,
        }),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let r = put(
        &app,
        "names",
        json!({
            "query": "PREFIX ex: <http://ex.org/>\nSELECT ?n WHERE { ?who ex:name ?n }",
            "parameters": who,
        }),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    // a body past the query limit and within the update limit
    let mut values: Vec<String> = (0..20)
        .map(|i| format!("<http://ex.org/none{i}>"))
        .collect();
    values.push("<http://ex.org/a>".into());
    let body = json!({ "who": values }).to_string();
    assert!(body.len() > 256);
    let run = |name: &str, query: &str| {
        Request::post(format!(
            "/api/v1/datasets/t/stored-queries/{name}/run{query}"
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.clone()))
        .unwrap()
    };
    let r = send(&app, run("names", "")).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    // a preview with an analysis control reads it as a control, not a parameter
    let named = || async {
        get(
            &app,
            "/t/sparql?query=ASK%7B%3Chttp%3A%2F%2Fex.org%2Fa%3E%20%3Chttp%3A%2F%2Fex.org%2Fname%3E%20%3Fn%7D",
            "application/sparql-results+json",
        )
        .await
        .json()["boolean"]
            .clone()
    };
    let r = send(&app, run("rename", "?dryRun=true&profile=rdfs")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(named().await, true);
    let r = send(&app, run("rename", "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(named().await, false);
}

/// A stored update that retires a person, guarded by an ASK over its parameter.
fn retire() -> J {
    json!({
        "kind": "update",
        "query": "PREFIX ex: <http://ex.org/>\nINSERT { ?who ex:retired true } WHERE { ?who ex:name ?name }",
        "parameters": { "who": { "type": "iri" } },
        "preconditions": [{
            "ask": "PREFIX ex: <http://ex.org/>\nASK { ?who ex:age ?age FILTER(?age >= 18) }",
            "message": "only an adult can be retired"
        }]
    })
}

async fn run_retire(app: &Router, query: &str) -> Resp {
    send(
        app,
        Request::post(format!(
            "/api/v1/datasets/t/stored-queries/retire/run?{query}"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await
}

const ANN: &str = "who=%3Chttp%3A%2F%2Fex.org%2Fa%3E";
const BOB: &str = "who=%3Chttp%3A%2F%2Fex.org%2Fb%3E";

#[tokio::test]
async fn a_precondition_refuses_a_stored_update() {
    let s = server();
    let r = put(&s.app, "retire", retire(), &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(
        r.json()["preconditions"][0]["message"],
        "only an adult can be retired"
    );
    let head = || s.state.datasets()["t"].store.head_commit().seq;
    let before = head();
    let r = run_retire(&s.app, BOB).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    assert_eq!(r.json()["code"], "precondition-failed");
    assert!(r.body.contains("only an adult"), "{}", r.body);
    assert_eq!(head(), before);
    // a preview reports the refusal and the changes that would be made
    let r = run_retire(&s.app, &format!("{BOB}&dryRun=true")).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    assert_eq!(r.json()["outcome"], "precondition-failed", "{}", r.body);
    let r = run_retire(&s.app, &format!("{ANN}&dryRun=true&changes=5")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(head(), before);
    let r = run_retire(&s.app, &format!("{ANN}&receipt=true")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(head(), before + 1);
    assert_eq!(r.header("sparkles-query-version"), "1");
    assert_eq!(r.header("sparkles-query-digest").len(), 64);
    // the commit names the definition that made it
    let log = get(&s.app, "/api/v1/datasets/t/commits", "*/*").await;
    assert!(
        log.body.contains("stored update retire (version 1)"),
        "{}",
        log.body
    );
}

#[tokio::test]
async fn a_data_only_update_checks_its_preconditions() {
    let s = server();
    let def = json!({
        "kind": "update",
        "query": "INSERT DATA { <http://ex.org/x> <http://ex.org/y> 1 }",
        "preconditions": [{
            "ask": "ASK { <http://ex.org/none> ?p ?o }",
            "message": "not yet"
        }]
    });
    put(&s.app, "retire", def, &[]).await;
    let before = s.state.datasets()["t"].store.head_commit().seq;
    let r = run_retire(&s.app, "").await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    assert_eq!(s.state.datasets()["t"].store.head_commit().seq, before);
}

#[tokio::test]
async fn a_stored_update_pins_its_definition_and_head() {
    let s = server();
    let first = put(&s.app, "retire", retire(), &[]).await.json();
    let digest = first["version"]["digest"].as_str().unwrap().to_string();
    let head = s.state.datasets()["t"].store.head_commit().seq;
    for (pin, status) in [
        ("ifVersion=2".to_string(), StatusCode::PRECONDITION_FAILED),
        ("ifVersion=x".to_string(), StatusCode::BAD_REQUEST),
        ("ifDigest=abc".to_string(), StatusCode::PRECONDITION_FAILED),
        (
            format!("ifHead={}", head + 1),
            StatusCode::PRECONDITION_FAILED,
        ),
    ] {
        let r = run_retire(&s.app, &format!("{ANN}&{pin}")).await;
        assert_eq!(r.status, status, "{pin}: {}", r.body);
        assert_eq!(s.state.datasets()["t"].store.head_commit().seq, head);
    }
    let r = run_retire(
        &s.app,
        &format!("{ANN}&ifVersion=1&ifDigest={digest}&ifHead={head}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test]
async fn a_reviewed_update_is_refused_on_main() {
    let s = server();
    let mut def = retire();
    def["review"] = true.into();
    put(&s.app, "retire", def, &[]).await;
    let main = s.state.get("t").unwrap();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let before = main.store.head_commit().seq;
    let r = run_retire(&s.app, ANN).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.json()["code"], "review-required");
    let r = run_retire(&s.app, &format!("{ANN}&dryRun=true")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = send(
        &s.app,
        Request::post(format!(
            "/api/v1/datasets/t/stored-queries/retire/run?branch=dev&{ANN}"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    // the branch has no definition of its own, so it runs the one of main
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(main.store.head_commit().seq, before);
    // a stored query stays with its branch
    put(
        &s.app,
        "all",
        json!({"query": "SELECT * WHERE { ?s ?p ?o }"}),
        &[],
    )
    .await;
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/t/stored-queries/all/run?branch=dev")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
}

/// The ages of the people, each person one fact.
fn ages(status: &str) -> J {
    json!({
        "query": "PREFIX ex: <http://ex.org/>\nSELECT ?p ?age ?knows WHERE { ?p ex:age ?age BIND(EXISTS { ?p ex:knows ?o } AS ?knows) }",
        "description": "The total age",
        "metric": {
            "aggregate": "sum", "measure": "age", "unit": "years", "grain": ["p"],
            "dimensions": ["knows"], "status": status
        }
    })
}

#[tokio::test]
async fn a_metric_answers_its_approved_version() {
    let s = server();
    let r = put(&s.app, "ages", ages("draft"), &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.json()["metric"]["fanOut"], "refuse");
    let r = get(&s.app, "/api/v1/datasets/t/stored-queries/ages/run", "*/*").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.json()["code"], "metric-not-approved");
    // a named version runs as it is, so that a reviewer can check it
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/ages/run?version=1",
        "*/*",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["status"], "draft");
    put(&s.app, "ages", ages("approved"), &[]).await;
    // a later draft changes no answer
    let mut draft = ages("draft");
    draft["metric"]["unit"] = "months".into();
    put(&s.app, "ages", draft, &[]).await;
    let r = get(&s.app, "/api/v1/datasets/t/stored-queries/ages/run", "*/*").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let head = s.state.datasets()["t"].store.head_commit().seq;
    assert_eq!(r.header("content-type"), "application/json");
    assert_eq!(r.header("sparkles-query-version"), "2");
    assert_eq!(r.header("sparkles-commit"), head.to_string());
    let j = r.json();
    assert_eq!(r.header("sparkles-query-digest"), j["digest"]);
    assert_eq!(j["dataset"], "t");
    assert_eq!(j["metric"], "ages");
    assert_eq!(j["version"], 2);
    assert_eq!(j["commit"], head);
    assert_eq!(j["unit"], "years");
    assert_eq!(j["rows"][0]["value"], "92");
    assert_eq!(j["rows"][0]["facts"], 3);
}

#[tokio::test]
async fn a_metric_groups_by_its_dimensions() {
    let s = server();
    put(&s.app, "ages", ages("approved"), &[]).await;
    let json_run = |body: J| {
        send(
            &s.app,
            Request::post("/api/v1/datasets/t/stored-queries/ages/run")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let r = get(
        &s.app,
        "/api/v1/datasets/t/stored-queries/ages/run?by=knows",
        "*/*",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let j = r.json();
    let rows: Vec<(&J, &J)> = j["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (&r["dimensions"]["knows"]["value"], &r["value"]))
        .collect();
    assert_eq!(
        rows,
        [
            (&json!("false"), &json!("17")),
            (&json!("true"), &json!("75"))
        ]
    );
    assert_eq!(
        json_run(json!({"by": ["knows"]})).await.json()["rows"],
        j["rows"]
    );
    for (query, status, code) in [
        ("by=p", StatusCode::BAD_REQUEST, "metric-dimension"),
        (
            "by=knows,knows",
            StatusCode::BAD_REQUEST,
            "metric-dimension",
        ),
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/stored-queries/ages/run?{query}"),
            "*/*",
        )
        .await;
        assert_eq!(r.status, status, "{query}: {}", r.body);
        assert_eq!(r.json()["code"], code, "{query}");
    }
    for query in [
        "format=csv",
        "reasoning=false",
        "default-graph-uri=http://ex.org/g",
        "nope=1",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/t/stored-queries/ages/run?{query}"),
            "*/*",
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query}: {}", r.body);
    }
    assert_eq!(
        json_run(json!({"by": [1]})).await.status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn a_metric_refuses_a_fact_it_would_count_twice() {
    let s = server();
    put(&s.app, "ages", ages("approved"), &[]).await;
    let ds = s.state.datasets()["t"].clone();
    let before = ds.store.head_commit().seq;
    ds.dataset
        .update("INSERT DATA { <http://ex.org/a> <http://ex.org/age> 31 }")
        .unwrap();
    let r = get(&s.app, "/api/v1/datasets/t/stored-queries/ages/run", "*/*").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.json()["code"], "metric-fan-out");
    // the earlier commit still answers
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/t/stored-queries/ages/run?at={before}"),
        "*/*",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["commit"], before);
}

#[tokio::test]
async fn a_metric_keeps_to_the_result_byte_limit() {
    let s = server();
    put(&s.app, "ages", ages("approved"), &[]).await;
    let r = get(&s.app, "/api/v1/datasets/t/stored-queries/ages/run", "*/*").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let size = r.body.len();
    for (limit, status) in [
        (size, StatusCode::OK),
        (size - 1, StatusCode::INSUFFICIENT_STORAGE),
    ] {
        let s = server_with(|st| st.limits.max_result_bytes = Some(limit as u64));
        put(&s.app, "ages", ages("approved"), &[]).await;
        // a request lowers the server's limit and never raises it
        for uri in [
            "/api/v1/datasets/t/stored-queries/ages/run",
            "/api/v1/datasets/t/stored-queries/ages/run?max-result-mb=1",
        ] {
            let r = get(&s.app, uri, "*/*").await;
            assert_eq!(r.status, status, "{uri}: {}", r.body);
        }
    }
}

#[tokio::test]
async fn a_metric_with_volatile_facts_is_not_stored() {
    let s = server();
    let mut def = ages("approved");
    def["query"] = "PREFIX ex: <http://ex.org/>\nSELECT ?p ?age ?knows WHERE { ?p ex:age ?a BIND(?a * RAND() AS ?age) BIND(true AS ?knows) }".into();
    let r = put(&s.app, "ages", def, &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert!(r.body.contains("the same facts"), "{}", r.body);
}

#[tokio::test]
async fn stored_updates_bind_declared_replication_parameters_from_the_uri() {
    let s = server();
    let def = json!({
        "kind": "update",
        "query": "INSERT { <urn:run> <urn:commit> ?minCommit ; <urn:wait> ?minCommitWait } WHERE {}",
        "parameters": {
            "minCommit": { "type": "integer", "default": 1 },
            "minCommitWait": { "type": "integer", "default": 2 }
        }
    });
    let r = put(&s.app, "record", def, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let r = send(
        &s.app,
        Request::post(
            "/api/v1/datasets/t/stored-queries/record/run?minCommit=999999&minCommitWait=0",
        )
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.body);
    assert!(
        s.state.datasets()["t"]
            .dataset
            .ask("ASK { <urn:run> <urn:commit> 999999 ; <urn:wait> 0 }")
            .unwrap()
    );
}

#[tokio::test]
async fn resolved_stored_runs_wait_on_reads_and_fence_updates() {
    let s = server();
    assert_eq!(
        put(&s.app, "retire", retire(), &[]).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        put(
            &s.app,
            "all",
            json!({"query":"SELECT * WHERE { ?s ?p ?o }"}),
            &[]
        )
        .await
        .status,
        StatusCode::CREATED
    );
    let wait = "minCommit=999999&minCommitWait=0";
    let read = |seq| {
        send(
            &s.app,
            Request::post(format!(
                "/api/v1/datasets/t/stored-queries/all/run?minCommit={seq}&minCommitWait=0"
            ))
            .body(Body::empty())
            .unwrap(),
        )
    };
    let r = read(999999).await;
    assert_eq!(r.json()["code"], "commit-not-visible", "{}", r.body);
    let r = read(0).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = run_retire(&s.app, &format!("{ANN}&{wait}")).await;
    assert!(r.status.is_success(), "{}", r.body);
    s.state.replication.inject_startup_fence("t");
    let r = run_retire(&s.app, &format!("{ANN}&{wait}")).await;
    assert_eq!(r.json()["code"], "replica-conversion-failed");
    s.state.replication.clear_startup_fence("t");
    s.state
        .get("t")
        .unwrap()
        .store
        .set_role(sparkles::replication::Role::Demoted)
        .unwrap();
    let r = run_retire(&s.app, &format!("{ANN}&{wait}")).await;
    assert_eq!(r.json()["code"], "demoted", "{}", r.body);
}
