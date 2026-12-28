//! The Cypher endpoint over HTTP: requests, result formats, status codes, budgets, past
//! states and the settings of a dataset.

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

const DATA: &str = r#"PREFIX ex: <http://example.org/>
ex:alice a ex:Person ; ex:name "Alice" ; ex:age 34 .
ex:bob   a ex:Person ; ex:name "Bob" , "Robert" ; ex:age 41 .
ex:carol a ex:Person , ex:Manager ; ex:name "Carol" .
ex:acme  a ex:Company ; ex:name "ACME"@en , "ACME GmbH"@de .
ex:alice ex:KNOWS ex:bob {| ex:since 2019 |} .
ex:bob   ex:KNOWS ex:carol .
ex:carol ex:WORKS_FOR ex:acme ~ ex:job1 {| ex:role "Engineer" |} .
ex:carol ex:WORKS_FOR ex:acme ~ ex:job2 {| ex:role "Advisor" |} .
"#;

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server_with(set: impl FnOnce(&mut AppState)) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    set(&mut state);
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

fn server() -> Server {
    server_with(|_| {})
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
    fn header(&self, h: &str) -> &str {
        self.headers.get(h).map_or("", |v| v.to_str().unwrap())
    }
    fn values(&self) -> J {
        assert_eq!(self.status, StatusCode::OK, "{}", self.body);
        self.json()["data"]["values"].clone()
    }
    /// The body of a refusal with `status` and `code`.
    fn refusal(&self, status: StatusCode, code: &str) -> J {
        assert_eq!(self.status, status, "{}", self.body);
        let j = self.json();
        assert_eq!(j["code"], code, "{j}");
        j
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

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn with_body(app: &Router, method: &str, uri: &str, ct: &str, body: String) -> Resp {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, ct)
        .body(Body::from(body))
        .unwrap();
    send(app, req).await
}

async fn post(app: &Router, body: J) -> Resp {
    with_body(
        app,
        "POST",
        "/api/v1/datasets/t/cypher",
        "application/json",
        body.to_string(),
    )
    .await
}

async fn ask(app: &Router, query: &str) -> Resp {
    post(app, json!({ "query": query })).await
}

fn encoded(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

const OLDER: &str = "MATCH (p:Person) WHERE p.age > $min RETURN elementId(p) AS id";

#[tokio::test]
async fn requests_take_json_a_form_or_a_url() {
    let s = server();
    let want = json!([["http://example.org/bob"]]);
    let r = post(
        &s.app,
        json!({ "query": OLDER, "parameters": { "min": 35 } }),
    )
    .await;
    assert_eq!(r.values(), want);
    assert_eq!(r.header("content-type"), "application/json");
    let j = r.json();
    assert_eq!(j["data"]["fields"], json!(["id"]));
    assert_eq!(j["notifications"], json!([]));
    assert_eq!(j["meta"]["commit"], 1, "{j}");
    assert!(j["meta"]["timing"]["compileMs"].is_number(), "{j}");
    assert!(!r.header("sparkles-query-id").is_empty());

    let r = post(
        &s.app,
        json!({ "statement": OLDER, "parameters": { "min": 35 } }),
    )
    .await;
    assert_eq!(r.values(), want);

    let form = encoded(&[("query", OLDER), ("parameters", r#"{"min": 35}"#)]);
    let r = get(&s.app, &format!("/api/v1/datasets/t/cypher?{form}")).await;
    assert_eq!(r.values(), want);
    let r = with_body(
        &s.app,
        "POST",
        "/api/v1/datasets/t/cypher",
        "application/x-www-form-urlencoded",
        form,
    )
    .await;
    assert_eq!(r.values(), want);
}

#[tokio::test]
async fn malformed_requests_are_refused() {
    let s = server();
    for body in [
        json!({}),
        json!({ "query": 1 }),
        json!({ "query": "RETURN 1", "statement": "RETURN 1" }),
        json!({ "query": "RETURN 1", "params": {} }),
        json!({ "query": "RETURN 1", "parameters": [1] }),
        json!({ "query": "RETURN 1", "multi-valued": "all" }),
        json!({ "query": "RETURN 1", "namespace": "not an iri" }),
        json!([1]),
    ] {
        let r = post(&s.app, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.body);
    }
    let r = with_body(
        &s.app,
        "POST",
        "/api/v1/datasets/t/cypher",
        "text/plain",
        "RETURN 1".into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let r = post(&s.app, json!({ "query": "RETURN 1", "format": "turtle" })).await;
    assert_eq!(r.status, StatusCode::NOT_ACCEPTABLE);
    let r = with_body(
        &s.app,
        "POST",
        "/api/v1/datasets/none/cypher",
        "application/json",
        r#"{"query":"RETURN 1"}"#.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn refused_queries_name_their_error() {
    let s = server();
    let before = s.state.get("t").unwrap().store.snapshot().commit;
    let bad = StatusCode::BAD_REQUEST;
    // A13
    let j = ask(&s.app, "CREATE (n:Person {name: 'Eve'})")
        .await
        .refusal(bad, "cypher-unsupported");
    assert_eq!(j["feature"], "CREATE");
    assert_eq!(s.state.get("t").unwrap().store.snapshot().commit, before);
    let j = ask(&s.app, "MATCH (n) RETURN m")
        .await
        .refusal(bad, "cypher-semantic");
    assert_eq!(
        j["openCypher"],
        json!({ "type": "SyntaxError", "detail": "UndefinedVariable" })
    );
    assert_eq!((&j["line"], &j["column"]), (&json!(1), &json!(18)));
    ask(&s.app, "MATCH (n RETURN n")
        .await
        .refusal(bad, "cypher-syntax");
    ask(&s.app, "MATCH (n:zz::Person) RETURN n")
        .await
        .refusal(bad, "cypher-unknown-prefix");
    ask(&s.app, OLDER).await.refusal(bad, "cypher-parameter");
    let strict = json!({
        "query": "MATCH (a)-[:KNOWS*]->(b) RETURN elementId(b)", "strict": true
    });
    post(&s.app, strict)
        .await
        .refusal(bad, "cypher-unbounded-path");
    let several = json!({ "query": "MATCH (p:Person) RETURN p.name", "multi-valued": "error" });
    post(&s.app, several).await.refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        "cypher-multi-valued-property",
    );
}

/// A17: the SPARQL formats keep the term of each relationship.
#[tokio::test]
async fn sparql_formats_carry_terms() {
    let s = server();
    let query = "MATCH (:Person {name: 'Carol'})-[w:WORKS_FOR]->(c) RETURN w ORDER BY w.role";
    let req = Request::post("/api/v1/datasets/t/cypher")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::from(json!({ "query": query }).to_string()))
        .unwrap();
    let r = send(&s.app, req).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.header("content-type"), "application/sparql-results+json");
    let j = r.json();
    let bindings = j["results"]["bindings"].as_array().unwrap();
    let subjects: Vec<&J> = bindings
        .iter()
        .map(|b| {
            assert_eq!(b["w"]["type"], "triple", "{b}");
            assert_eq!(b["w"]["value"]["object"]["type"], "triple", "{b}");
            &b["w"]["value"]["subject"]["value"]
        })
        .collect();
    assert_eq!(
        subjects,
        ["http://example.org/job2", "http://example.org/job1"]
    );

    let q = "MATCH (p:Person) WHERE p.age = 34 RETURN elementId(p) AS id, p.age AS age";
    let r = post(&s.app, json!({ "query": q, "format": "csv" })).await;
    assert!(r.header("content-type").starts_with("text/csv"));
    assert_eq!(r.body, "id,age\r\nhttp://example.org/alice,34\r\n");

    let r = post(&s.app, json!({ "query": q, "format": "sparkles" })).await;
    assert_eq!(r.header("content-type"), "application/x-sparkles+json");
    let j = r.json();
    assert_eq!(j["results"]["bindings"][0]["age"]["value"], "34", "{j}");
    assert!(j["plan"].is_object() && j["sparql"].is_string(), "{j}");
}

#[tokio::test]
async fn explain_plans_and_profile_runs() {
    let s = server();
    let q = "MATCH (p:Person) RETURN p.age";
    let j = ask(&s.app, &format!("EXPLAIN {q}")).await.json();
    assert!(j["sparql"].as_str().unwrap().contains("SELECT"), "{j}");
    assert!(j["algebra"].is_string() && j["plan"].is_object(), "{j}");
    assert!(j.get("data").is_none(), "{j}");
    let r = ask(&s.app, &format!("PROFILE {q}")).await;
    assert_eq!(r.values().as_array().unwrap().len(), 3);
    assert!(r.json()["plan"].is_object(), "{}", r.body);
}

/// A18: budgets and the timeout answer as they do for SPARQL.
#[tokio::test]
async fn budgets_and_timeouts() {
    let s = server();
    let q = "MATCH (a), (b), (c) RETURN elementId(a), elementId(b), elementId(c)";
    for (parameter, budget) in [("max-rows", "rows"), ("max-rows-produced", "rows-produced")] {
        let r = post(&s.app, json!({ "query": q, parameter: 3 })).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.body);
        let j = r.json();
        assert_eq!(j["budget"], budget, "{j}");
        assert_eq!(j["limit"], 3, "{j}");
        let sparql = encoded(&[
            ("query", "SELECT * { ?a ?b ?c . ?d ?e ?f }"),
            (parameter, "3"),
        ]);
        let other = get(&s.app, &format!("/t/sparql?{sparql}")).await;
        assert_eq!(other.status, r.status);
        let members = |j: &J| j.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(members(&other.json()), members(&j));
    }
    let r = post(&s.app, json!({ "query": q, "timeout": 0.000001 })).await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.body);
}

#[tokio::test]
async fn the_result_size_limit_covers_the_shaped_body() {
    let s = server_with(|st| st.limits.max_result_bytes = Some(64));
    let r = ask(&s.app, "MATCH (p:Person) RETURN p").await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.body);
    assert_eq!(r.json()["budget"], "result-bytes");
}

#[tokio::test]
async fn at_reads_a_past_state() {
    let s = server();
    let ds = s.state.get("t").unwrap();
    ds.dataset
        .update("INSERT DATA { <http://example.org/eve> a <http://example.org/Person> }")
        .unwrap();
    let q = "MATCH (p:Person) RETURN count(p)";
    assert_eq!(ask(&s.app, q).await.values(), json!([[4]]));
    let r = post(&s.app, json!({ "query": q, "at": "commit:1" })).await;
    assert_eq!(r.values(), json!([[3]]));
    assert_eq!(r.json()["meta"]["commit"], 1);
}

/// Reading a past state spends the time and the memory of its request.
#[tokio::test]
async fn a_past_state_is_read_within_the_limits() {
    let s = server_with(|st| st.limits.query_memory_bytes = Some(1 << 20));
    let ds = s.state.get("t").unwrap();
    let mut bulk = String::new();
    for i in 0..60_000 {
        bulk += &format!("<http://example.org/b{i}> <http://example.org/bulk> {i} .\n");
    }
    ds.store
        .load(&[Source::from_bytes(
            bulk.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let full = ds.dataset.head_commit().seq;
    ds.dataset
        .update("DELETE WHERE { ?s <http://example.org/bulk> ?o }")
        .unwrap();
    let q = "MATCH (p:Person) RETURN count(p)";
    assert_eq!(ask(&s.app, q).await.values(), json!([[3]]));
    let r = post(
        &s.app,
        json!({ "query": q, "at": format!("commit:{full}") }),
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.body);
    assert_eq!(r.json()["budget"], "memory");

    // an absolute deadline holds beside a timeout that would allow more
    let at = sparkles::history::At::Commit(full);
    let options = sparkles::sparql::QueryOptions {
        timeout: Some(Duration::from_secs(3600)),
        deadline: Some(std::time::Instant::now()),
        ..Default::default()
    };
    let late = crate::history::snapshot_for(&ds, Some(&at), &options);
    assert!(matches!(late, Err(sparkles::Error::Timeout)));
}

#[tokio::test]
async fn settings_are_stored_and_used() {
    let s = server();
    let uri = "/api/v1/datasets/t/settings/cypher";
    assert_eq!(get(&s.app, uri).await.json(), json!({}));
    let settings = json!({
        "namespace": "http://example.org/",
        "names": { "labels": { "Human": "http://example.org/Person" } },
        "languages": ["de"],
        "multiValued": "first",
        "maxPathLength": 5,
    });
    let before = s.state.get("t").unwrap().store.snapshot().commit;
    let r = with_body(&s.app, "PUT", uri, "application/json", settings.to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(get(&s.app, uri).await.json(), settings);
    assert_eq!(s.state.get("t").unwrap().store.snapshot().commit, before);
    let r = ask(&s.app, "MATCH (p:Human) RETURN count(p)").await;
    assert_eq!(r.values(), json!([[3]]));
    let company = "MATCH (c:Company) RETURN c.name";
    assert_eq!(ask(&s.app, company).await.values(), json!([["ACME GmbH"]]));
    let r = post(&s.app, json!({ "query": company, "languages": ["en"] })).await;
    assert_eq!(r.values(), json!([["ACME"]]));
    ask(&s.app, "MATCH (a)-[:KNOWS*1..6]->(b) RETURN count(b)")
        .await
        .refusal(StatusCode::BAD_REQUEST, "cypher-path-too-long");

    for refused in [
        json!({ "maxPathLength": 11 }),
        json!({ "nameSpace": "http://example.org/" }),
        json!({ "namespace": "no iri" }),
        json!({ "languages": ["not a tag"] }),
    ] {
        let r = with_body(&s.app, "PUT", uri, "application/json", refused.to_string()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{refused}: {}", r.body);
    }
    assert_eq!(get(&s.app, uri).await.json(), settings);
}

/// The header says what `/t/sparql` says of the same read.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn an_answer_from_stale_inferences_says_so() {
    let s = server();
    let ds = s.state.get("t").unwrap();
    let load = |text: &str| {
        let source = Source::from_bytes(text.as_bytes().to_vec(), oxrdfio::RdfFormat::Turtle, None);
        ds.store.load(&[source]).unwrap();
    };
    load(
        "PREFIX ex: <http://example.org/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
ex:Manager rdfs:subClassOf ex:Employee .",
    );
    let request = sparkles::reasoning::ReasonRequest::default();
    ds.dataset.reasoning().run(&request).unwrap();
    let query = "MATCH (e:Employee) RETURN elementId(e) AS id";
    let r = ask(&s.app, query).await;
    assert_eq!(r.values(), json!([["http://example.org/carol"]]));
    assert_eq!(r.header("sparkles-inferences"), "");

    load("<http://example.org/dave> a <http://example.org/Manager> .");
    let r = ask(&s.app, query).await;
    assert_eq!(r.values(), json!([["http://example.org/carol"]]));
    assert_eq!(
        r.header("sparkles-inferences"),
        "stale; commits-since=1",
        "{}",
        r.body
    );
    let r = post(&s.app, json!({ "query": query, "reasoning": false })).await;
    assert_eq!(r.values(), json!([]));
    assert_eq!(r.header("sparkles-inferences"), "");
}
