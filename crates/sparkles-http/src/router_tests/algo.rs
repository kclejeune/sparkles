//! Graph algorithms over HTTP: `POST /api/v1/datasets/{ds}/algorithms/runs` (rows, summary, write-back as a
//! task) and the named projections of `/api/v1/datasets/{ds}/algorithms/projections`.

use super::*;
use sparkles_runtime::state::task_state;

const GRAPH: &str = "@prefix ex: <http://ex/> .
ex:a ex:p ex:b . ex:b ex:p ex:c . ex:c ex:p ex:a . ex:d ex:p ex:e .";

fn algo_server() -> Server {
    let s = server();
    s.state.create("g", DbType::Persistent).unwrap();
    s.state
        .get("g")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            GRAPH.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    s
}

fn json_req(method: &str, path: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn graphalytics_clustering_request_rows_and_summary() {
    let s = algo_server();
    let body = r#"{"algorithm":"clustering","projection":{"predicates":["http://ex/p"]},"params":{"graphalytics":true}}"#;
    let r = send(
        &s.app,
        json_req("POST", "/api/v1/datasets/g/algorithms/runs", body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        j["head"]["vars"],
        serde_json::json!(["node", "coefficient"])
    );
    assert_eq!(j["results"]["bindings"].as_array().unwrap().len(), 5);
    let r = send(
        &s.app,
        json_req(
            "POST",
            "/api/v1/datasets/g/algorithms/runs?summary=true",
            body,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["results"]["bindings"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn projections_are_managed_and_used() {
    let s = algo_server();
    let r = send(
        &s.app,
        json_req(
            "PUT",
            "/api/v1/datasets/g/algorithms/projections/p",
            r#"{"predicates": ["http://ex/p"], "direction": "undirected"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert_eq!(j["revision"], 1);
    assert_eq!(j["definition"]["predicates"][0]["iri"], "http://ex/p");
    // a stale revision is refused, a current one replaces
    let mut stale = json_req(
        "PUT",
        "/api/v1/datasets/g/algorithms/projections/p",
        r#"{"direction":"forward"}"#,
    );
    stale
        .headers_mut()
        .insert(header::IF_MATCH, "\"r7\"".parse().unwrap());
    assert_eq!(
        send(&s.app, stale).await.status,
        StatusCode::PRECONDITION_FAILED
    );
    let mut ok = json_req(
        "PUT",
        "/api/v1/datasets/g/algorithms/projections/p",
        r#"{"predicates": ["http://ex/p"], "direction": "undirected"}"#,
    );
    ok.headers_mut()
        .insert(header::IF_MATCH, "\"r1\"".parse().unwrap());
    assert_eq!(send(&s.app, ok).await.status, StatusCode::OK);
    let r = send(
        &s.app,
        json_req(
            "PUT",
            "/api/v1/datasets/g/algorithms/projections/bad",
            r#"{"predicates": []}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let l = send(
        &s.app,
        json_req("GET", "/api/v1/datasets/g/algorithms/projections", ""),
    )
    .await
    .json();
    assert_eq!(l["projections"].as_array().unwrap().len(), 1, "{l}");
    // a run by name over two components
    let r = send(
        &s.app,
        json_req(
            "POST",
            "/api/v1/datasets/g/algorithms/runs",
            r#"{"algorithm": "wcc", "projection": "p"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rows = r.json()["results"]["bindings"].as_array().unwrap().len();
    assert_eq!(rows, 5);
    // the summary alone
    let r = send(
        &s.app,
        json_req(
            "POST",
            "/api/v1/datasets/g/algorithms/runs?summary=true",
            r#"{"algorithm": "wcc", "projection": "p"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("nodes"), "{}", r.text());
    // an unknown algorithm
    let r = send(
        &s.app,
        json_req(
            "POST",
            "/api/v1/datasets/g/algorithms/runs",
            r#"{"algorithm": "nope"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = send(
        &s.app,
        json_req("DELETE", "/api/v1/datasets/g/algorithms/projections/p", ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(
        &s.app,
        json_req("DELETE", "/api/v1/datasets/g/algorithms/projections/p", ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_run_that_writes_is_a_task() {
    let s = algo_server();
    let r = send(
        &s.app,
        json_req(
            "POST",
            "/api/v1/datasets/g/algorithms/runs",
            r#"{"algorithm": "pageRank", "projection": {"predicates": ["http://ex/p"]},
                "write": {"graph": "http://ex/out", "predicates": {"score": "http://ex/rank"},
                          "batchSize": 2}}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = r.json();
    assert_eq!(t["kind"], "algo-run", "{t}");
    let done = super::tasks::wait_done(&s.state, t["id"].as_str().unwrap()).await;
    assert_eq!(done.state, task_state::DONE, "{:?}", done.message);
    let q = "/g/sparql?query=SELECT%20%3Fn%20%7B%20GRAPH%20%3Chttp%3A%2F%2Fex%2Fout%3E%20%7B%20%3Fn%20%3Chttp%3A%2F%2Fex%2Frank%3E%20%3Fr%20%7D%20%7D";
    let r = send(
        &s.app,
        Request::get(q)
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.json()["results"]["bindings"].as_array().unwrap().len(), 5);
}

/// A write-back run is an update: the query timeout does not apply to it, and the
/// `timeout` parameter and `--update-timeout` do.
#[tokio::test]
async fn a_run_that_writes_has_the_update_timeout() {
    let body = r#"{"algorithm": "pageRank", "projection": {"predicates": ["http://ex/p"]},
                   "write": {"graph": "http://ex/out", "predicates": {"score": "http://ex/rank"}}}"#;
    let server = |configure: &dyn Fn(&mut AppState)| {
        let dir = tempfile::tempdir().unwrap();
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        configure(&mut st);
        let state = Arc::new(st);
        let ds = state.attach("g", DbType::Mem, None).unwrap();
        ds.store
            .load(&[Source::from_bytes(
                GRAPH.as_bytes().to_vec(),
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
    };
    let run = |s: Server, uri: &'static str| async move {
        let r = send(&s.app, json_req("POST", uri, body)).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let id = r.json()["id"].as_str().unwrap().to_string();
        super::tasks::wait_done(&s.state, &id).await
    };
    // the query timeout is far too short for the run, and the run is not a query
    let done = run(
        server(&|st| st.default_timeout = Duration::from_nanos(1)),
        "/api/v1/datasets/g/algorithms/runs",
    )
    .await;
    assert_eq!(done.state, task_state::DONE, "{:?}", done.message);
    // --update-timeout does apply
    let done = run(
        server(&|st| st.limits.update_timeout = Some(Duration::from_nanos(1))),
        "/api/v1/datasets/g/algorithms/runs",
    )
    .await;
    assert_ne!(done.state, task_state::DONE, "{:?}", done.message);
    // and an explicit timeout parameter overrides it
    let done = run(
        server(&|st| st.limits.update_timeout = Some(Duration::from_nanos(1))),
        "/api/v1/datasets/g/algorithms/runs?timeout=30",
    )
    .await;
    assert_eq!(done.state, task_state::DONE, "{:?}", done.message);
}

mod admission;
mod export;
mod view;
