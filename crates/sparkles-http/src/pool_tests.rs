//! Admission to the query memory pool (spec X08 §4): queueing, `503` with `Retry-After`,
//! grant release, `/api/v1/server/memory` and the metrics.

use super::router;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value as J;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::obs::Phase;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const MB: u64 = 1 << 20;
const Q: &str = "/ds/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D";

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server(pool_mb: u64, wait: Duration) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::with_memory(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
        Some(pool_mb * MB),
    )
    .unwrap();
    state.admission.wait = wait;
    let state = Arc::new(state);
    let ds = state.attach("ds", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .\n".to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    state.set_phase(Phase::Ready);
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

async fn get(app: &Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header(header::ACCEPT, "application/x-sparkles+json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

fn pool(s: &Server) -> &Arc<sparkles::sparql::pool::QueryPool> {
    s.state.catalog.pool().expect("a pool")
}

#[tokio::test]
async fn a_full_pool_answers_503_after_the_wait_and_serves_again_when_it_frees() {
    let s = server(64, Duration::from_millis(200));
    // other queries hold 56 of the 64 MiB, so the 16 MiB a request starts with is short
    let held = pool(&s).try_grant(56 * MB).unwrap();
    let started = std::time::Instant::now();
    let (status, headers, body) = get(&s.app, Q).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(headers[header::RETRY_AFTER], "1");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["budget"], "server-memory");
    assert_eq!(pool(&s).stats().rejected, 1);
    assert_eq!(pool(&s).waiting(), 0);
    let (_, _, m) = get(&s.app, "/$/metrics").await;
    assert!(
        m.contains("sparkles_query_admission_rejected_total 1"),
        "{m}"
    );
    assert!(m.contains("sparkles_query_pool_capacity_bytes 67108864"));
    drop(held);
    let (status, _, body) = get(&s.app, Q).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // the request's grant went back to the pool with the request
    assert_eq!(pool(&s).granted(), 0);
}

#[tokio::test]
async fn a_request_waits_for_memory_in_the_queue() {
    let s = server(64, Duration::from_secs(10));
    let held = pool(&s).try_grant(56 * MB).unwrap();
    let app = s.app.clone();
    let waiting = tokio::spawn(async move { get(&app, Q).await });
    for _ in 0..200 {
        if pool(&s).waiting() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(pool(&s).waiting(), 1);
    let (_, _, m) = get(&s.app, "/$/metrics").await;
    assert!(m.contains("sparkles_query_admission_waiting 1"), "{m}");
    let (_, _, mem) = get(&s.app, "/api/v1/server/memory").await;
    let j: J = serde_json::from_str(&mem).unwrap();
    assert_eq!(j["pool"]["waiting"], 1);
    assert_eq!(j["pool"]["grantedBytes"], 56 * MB);
    drop(held);
    let (status, _, body) = waiting.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pool(&s).waiting(), 0);
    assert_eq!(pool(&s).granted(), 0);
}

#[tokio::test]
async fn a_query_reports_the_memory_it_was_granted() {
    let s = server(256, Duration::from_secs(2));
    let (status, _, body) = get(&s.app, Q).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["meta"]["memory"]["grantedBytes"], 16 * MB, "{j}");
}

#[tokio::test]
async fn a_server_without_a_pool_reports_none() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.set_phase(Phase::Ready);
    let app = router(state);
    let (status, _, body) = get(&app, "/api/v1/server/memory").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["pool"]["enabled"], false);
    assert_eq!(j["caches"]["block"]["capacityBytes"], 1u64 << 30);
    let (_, _, m) = get(&app, "/$/metrics").await;
    assert!(!m.contains("sparkles_query_pool"));
}

#[tokio::test]
async fn server_memory_lists_the_caches_per_dataset() {
    let s = server(256, Duration::from_secs(2));
    s.state.attach("other", DbType::Mem, None).unwrap();
    let (status, _, body) = get(&s.app, "/api/v1/server/memory").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(
        j["sizingMemoryBytes"],
        sparkles_runtime::server_memory::available_memory().unwrap_or(512 * MB)
    );
    assert!(j.get("headroomBytes").is_some());
    if let Some(capacity) = j["detectedMemoryBytes"].as_u64() {
        assert!(j["headroomBytes"].as_u64().unwrap() <= capacity);
    }
    assert_eq!(j["pool"]["enabled"], true);
    assert_eq!(j["pool"]["capacityBytes"], 256 * MB);
    assert_eq!(j["caches"]["shared"], true);
    let names: Vec<_> = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["ds", "other"]);
}

async fn post_update(app: &Router, body: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app
        .clone()
        .oneshot(
            Request::post("/ds/update")
                .header(header::CONTENT_TYPE, "application/sparql-update")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn an_update_outgrowing_its_admission_grant_answers_503() {
    let s = server(64, Duration::from_millis(200));
    let mut data = String::new();
    for i in 0..600 {
        data.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\" .\n"));
    }
    s.state
        .get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    // ORDER BY forces the 1M-row WHERE clause to materialize and sort past its 16 MiB grant
    // even with streaming UPDATE execution, while deleting 0 triples once retried.
    const U: &str = "DELETE { ?a <urn:none> ?b } WHERE { SELECT ?a ?b WHERE { ?a <urn:p> ?x . ?b <urn:p> ?y } ORDER BY ?a ?b }";
    // other requests hold 40 of the 64 MiB, so the update cannot grow past its 16 MiB
    let held = pool(&s).try_grant(40 * MB).unwrap();
    let (status, headers, body) = post_update(&s.app, U).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(headers[header::RETRY_AFTER], "1");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["budget"], "server-memory", "{body}");
    assert_eq!(pool(&s).granted(), 40 * MB);
    drop(held);
    let (status, _, body) = post_update(&s.app, U).await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(pool(&s).granted(), 0);
}

// X07 metadata and X08 grants must survive the same serialization paths.
#[tokio::test]
async fn native_io_and_grant_metadata_survive_auto_streaming_and_early_stop() {
    let s = server(256, Duration::from_secs(2));
    for (mode, send, status, rows) in [
        ("auto", "", "complete", 1),
        ("streaming", "", "complete", 1),
        ("streaming", "&send=0", "stopped", 0),
    ] {
        let (code, _, body) = get(
            &s.app,
            &format!("{Q}&profile=io&format=sparkles&execution={mode}{send}"),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let j: J = serde_json::from_str(&body).unwrap();
        assert_eq!(j["meta"]["status"], status, "{j}");
        assert_eq!(j["meta"]["sentRows"], rows, "{j}");
        assert_eq!(j["meta"]["memory"]["grantedBytes"], 16 * MB, "{j}");
        assert!(j["meta"]["io"].is_object(), "{j}");
        assert!(j["meta"]["io"]["pagesTruncated"].is_boolean(), "{j}");
        assert!(j["meta"]["io"]["minorFaults"].is_number(), "{j}");
        assert_eq!(pool(&s).granted(), 0);
    }
}

#[tokio::test]
async fn dropping_profiled_streaming_body_releases_its_query_grant() {
    let s = server(256, Duration::from_secs(2));
    // A large literal makes one row exceed the serialization threshold. The producer
    // cannot finish through the bounded channel while this response remains unpolled.
    let payload = "x".repeat(super::stream::STREAM_AFTER + 16 * super::stream::CHUNK);
    s.state
        .get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            format!("<urn:large> <urn:p> \"{payload}\" .\n").into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let response = s
        .app
        .clone()
        .oneshot(
            Request::get(format!(
                "{Q}&profile=io&format=sparkles&execution=streaming"
            ))
            .header(header::ACCEPT, "application/x-sparkles+json")
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        pool(&s).granted() >= 16 * MB,
        "unconsumed producer retains its grant"
    );
    drop(response);
    tokio::time::timeout(Duration::from_secs(5), async {
        while pool(&s).granted() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled serializer releases its grant");
}

#[tokio::test]
async fn dropping_a_default_streamed_body_releases_its_query_grant() {
    let s = server(256, Duration::from_secs(2));
    // Automatic execution streams the 1,200 rows, and a
    // shared 3 KiB literal yields ~3.7 MiB of TSV, filling the 1 MiB switch buffer and
    // bounded channel so the producer holds its grant while the response stays unpolled.
    let payload = "x".repeat(3 << 10);
    let mut data = String::with_capacity(1_200 * ((3 << 10) + 32));
    for i in 0..1_200 {
        data.push_str(&format!("<urn:s{i}> <urn:q> \"{payload}\" .\n"));
    }
    s.state
        .get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let response = s
        .app
        .clone()
        .oneshot(
            Request::get("/ds/sparql?query=SELECT%20%3Fs%20%3Fo%20WHERE%20%7B%3Fs%20%3Curn%3Aq%3E%20%3Fo%7D&format=tsv")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        pool(&s).granted() > 0,
        "a default stream that nobody reads retains its grant"
    );
    drop(response);
    tokio::time::timeout(Duration::from_secs(5), async {
        while pool(&s).granted() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled serializer releases its grant");
}

async fn algorithm(app: &Router, body: &str) -> (StatusCode, String) {
    let res = app
        .clone()
        .oneshot(
            Request::post("/api/v1/datasets/ds/algorithms/runs")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/sparql-results+json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// An export takes its grant from the pool as a query does, and gives it back once its
/// body is read or dropped.
#[tokio::test]
async fn a_projection_export_waits_for_the_memory_pool_and_returns_its_grant() {
    let s = server(64, Duration::from_millis(200));
    let export = || {
        s.app.clone().oneshot(
            Request::post("/api/v1/datasets/ds/algorithms/export")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
    };
    let held = pool(&s).try_grant(56 * MB).unwrap();
    let refused = export().await.unwrap();
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    drop(held);
    let response = export().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while pool(&s).granted() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a finished export returns its grant");
}

async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    let t0 = std::time::Instant::now();
    loop {
        let t = st
            .tasks
            .lock()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        if t.state != "running" {
            return t;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "task {id} did not finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn task_id(body: &str) -> String {
    serde_json::from_str::<J>(body).unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string()
}

/// An algorithm run selects its class from its body, so the admission layer cannot
/// classify it by route. A read run waits for its initial grant as a query does, and a
/// write-back run takes its grant when its task starts.
#[tokio::test]
async fn algorithm_runs_wait_for_the_memory_pool() {
    const READ: &str = r#"{"algorithm":"wcc","projection":{"predicates":["urn:p"]}}"#;
    const WRITE: &str = r#"{"algorithm":"wcc","projection":{"predicates":["urn:p"]},"write":{"graph":"urn:out","predicates":{"component":"urn:component"}}}"#;
    let s = server(64, Duration::from_millis(200));
    let held = pool(&s).try_grant(56 * MB).unwrap();
    let (status, body) = algorithm(&s.app, READ).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["budget"], "server-memory");
    assert_eq!(pool(&s).stats().rejected, 1);
    let (status, body) = algorithm(&s.app, WRITE).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let task = wait_task(&s.state, &task_id(&body)).await;
    assert_eq!(task.state, "failed", "{:?}", task.message);
    assert_eq!(pool(&s).stats().rejected, 2);
    drop(held);
    let (status, body) = algorithm(&s.app, READ).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = algorithm(&s.app, WRITE).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let task = wait_task(&s.state, &task_id(&body)).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(pool(&s).granted(), 0);
}

#[tokio::test]
async fn a_query_is_admitted_after_its_body_arrives() {
    let s = server(64, Duration::from_secs(10));
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(4);
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    let app = s.app.clone();
    let sent = tokio::spawn(async move {
        let res = app
            .oneshot(
                Request::post("/ds/sparql")
                    .header(header::CONTENT_TYPE, "application/sparql-query")
                    .header(header::ACCEPT, "application/x-sparkles+json")
                    .body(Body::from_stream(stream))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    });
    tx.send(Ok("SELECT * WHERE ".into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // a client that is still sending holds no pool memory and no place in the queue
    assert_eq!(pool(&s).granted(), 0);
    assert_eq!(pool(&s).waiting(), 0);
    assert!(!sent.is_finished());
    tx.send(Ok("{ ?s ?p ?o }".into())).await.unwrap();
    drop(tx);
    let (status, body) = sent.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("urn:a"), "{body}");
    assert_eq!(pool(&s).granted(), 0);
}

#[tokio::test]
async fn uploads_and_graph_store_writes_take_no_initial_grant() {
    let s = server(64, Duration::from_millis(200));
    // the whole pool is held, so a request that asks for an initial grant would answer 503
    let held = pool(&s).try_grant(64 * MB).unwrap();
    let send = |method: &str, uri: &str, ct: &str| {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from("<urn:c> <urn:p> <urn:d> .\n"))
            .unwrap();
        let app = s.app.clone();
        async move {
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let body = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    for (method, uri) in [
        ("PUT", "/ds/data?graph=urn:g"),
        ("POST", "/ds/data?default"),
        ("POST", "/ds"),
    ] {
        let (status, body) = send(method, uri, "application/n-triples").await;
        assert!(status.is_success(), "{method} {uri}: {status} {body}");
    }
    assert_eq!(pool(&s).stats().rejected, 0);
    // a SPARQL update still asks for its initial grant and waits for it
    let (status, _, body) = post_update(&s.app, "INSERT DATA { <urn:e> <urn:p> <urn:f> }").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    drop(held);
    assert_eq!(pool(&s).granted(), 0);
}

#[tokio::test]
async fn a_body_read_ahead_is_not_copied_again() {
    // admission hands a body that ended within its limit on as one frame, which the
    // body extractor keeps instead of copying, so the body is not held twice
    let bytes = axum::body::Bytes::from(vec![b'x'; 1 << 20]);
    let at = bytes.as_ptr();
    let read = super::read_body(Body::from(bytes), Some(2 << 20), "--max-query-body-mb")
        .await
        .ok()
        .unwrap();
    assert_eq!(read.as_ptr(), at);
    assert_eq!(read.len(), 1 << 20);
    // a body of several frames is still joined, and its limit still holds
    let frames = futures_util::stream::iter(
        ["ab", "cd", "ef"].map(|s| Ok::<_, std::io::Error>(axum::body::Bytes::from(s))),
    );
    let read = super::read_body(Body::from_stream(frames), Some(6), "x")
        .await
        .ok()
        .unwrap();
    assert_eq!(&read[..], b"abcdef");
    let frames = futures_util::stream::iter(
        ["ab", "cd", "ef"].map(|s| Ok::<_, std::io::Error>(axum::body::Bytes::from(s))),
    );
    assert!(
        super::read_body(Body::from_stream(frames), Some(5), "x")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_query_larger_than_the_whole_pool_answers_507_without_retry_after() {
    let s = server(64, Duration::from_millis(200));
    let ds = s.state.get("ds").unwrap();
    let nt: String = (0..3000)
        .map(|i| format!("<urn:s{i}> <urn:q> <urn:o{i}> .\n"))
        .collect();
    ds.store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    // a sorted product of 9 million rows needs far more than the 64 MiB pool
    let q = "SELECT * WHERE { ?a <urn:q> ?b . ?c <urn:q> ?d } ORDER BY ?a ?b ?c ?d";
    let uri = format!(
        "/ds/sparql?execution=auto&query={}",
        percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC)
    );
    let (status, headers, body) = get(&s.app, &uri).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert!(headers.get(header::RETRY_AFTER).is_none(), "{headers:?}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["budget"], "server-memory");
    assert!(
        j["error"]
            .as_str()
            .unwrap()
            .contains("more than the server's whole query memory pool"),
        "{body}"
    );
    assert_eq!(pool(&s).granted(), 0);
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn kept_axiom_pages_are_admitted_to_the_query_memory_pool() {
    use sparkles::handles::ontology::OntologyRequest;
    use sparkles::handles::ontology::classify::ClassifyRequest;
    const TTL: &str = "@prefix : <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
        :A a owl:Class . :B a owl:Class ; rdfs:subClassOf :A . :C a owl:Class ; owl:equivalentClass :B .";
    let classified = |state: &AppState| {
        let ds = state.datasets()["ds"].clone();
        ds.store
            .load(&[Source::from_bytes(
                TTL.as_bytes().to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        ds.dataset
            .ontology()
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest {
                    assertions: false,
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
    };
    const KEPT: &str = "/api/v1/datasets/ds/ontology/axioms?classification=kept";
    let s = server(64, Duration::from_millis(200));
    classified(&s.state);
    let before_first = pool(&s).granted();
    let (status, headers, body) = get(&s.app, KEPT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["status"], "available", "{j}");
    assert!(j["total"].as_u64().unwrap() >= 2, "{j}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let admitted = pool(&s).stats().admitted;
    assert!(admitted >= 1);
    let after_first = pool(&s).granted();
    assert_eq!(
        after_first, before_first,
        "the page read must release its own charge"
    );
    // a busy pool refuses the same page for now, and a retry can pass
    let held = pool(&s).try_grant(56 * MB).unwrap();
    let (status, headers, body) = get(&s.app, KEPT).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(headers.contains_key(header::RETRY_AFTER));
    // the pool's refusal answers before the route, and is not cached either
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["budget"], "server-memory");
    drop(held);
    let before_retry = pool(&s).granted();
    let (status, _, body) = get(&s.app, KEPT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["status"], "available", "{j}");
    let after_retry = pool(&s).granted();
    assert_eq!(
        after_retry, before_retry,
        "the retry must release its own charge"
    );
    // the asserted listing is not admitted to the pool, and keeps its own caching
    let before = pool(&s).stats().admitted;
    let (status, headers, body) = get(&s.app, "/api/v1/datasets/ds/ontology/axioms").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pool(&s).stats().admitted, before);
    assert!(
        headers
            .get(header::CACHE_CONTROL)
            .is_none_or(|v| v.as_bytes() != b"no-store")
    );
    // a page past the request's memory limit cannot pass on a retry
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::with_memory(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
        Some(64 * MB),
    )
    .unwrap();
    state.limits.query_memory_bytes = Some(64);
    let state = Arc::new(state);
    state.attach("ds", DbType::Mem, None).unwrap();
    classified(&state);
    state.set_phase(Phase::Ready);
    let app = router(state.clone());
    let before_budget = state.catalog.pool().unwrap().granted();
    let (status, headers, body) = get(&app, KEPT).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert!(!headers.contains_key(header::RETRY_AFTER));
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(state.catalog.pool().unwrap().granted(), before_budget);
}

#[test]
fn stalled_wide_response_leaves_the_only_blocking_worker_for_fast_requests() {
    use futures_util::StreamExt;
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(1)
        .enable_all().build().unwrap().block_on(async {
        let s = server(128, Duration::from_secs(2));
        let ds = s.state.get("ds").unwrap();
        let value = "x".repeat(3 << 20);
        ds.store.load(&[Source::from_bytes(
            format!(r#"<urn:s> <urn:wide> "{value}" ."#).into_bytes(),
            oxrdfio::RdfFormat::NTriples, None)]).unwrap();
        let response = s.app.clone().oneshot(Request::get(
            "/ds/sparql?query=SELECT%20%3Fo%20WHERE%20%7B%3Fs%20%3Curn%3Awide%3E%20%3Fo%7D&format=tsv&execution=streaming"
        ).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(2), body.next()).await.unwrap().unwrap().unwrap();
        assert!(first.len() <= super::stream::FIRST_BYTES_AFTER + 1);
        let queued = || sparkles_runtime::server_memory::report(&s.state)["http"]["responseBytes"].as_u64().unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while queued() < (super::stream::CHANNEL_CAP * super::stream::CHUNK) as u64 {
                tokio::task::yield_now().await;
            }
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            let (status, _, _) = get(&s.app, "/ds/sparql?query=ASK%20%7B%7D&execution=streaming").await;
            assert_eq!(status, StatusCode::OK);
        }).await.expect("a fast query can start while a response is full");
        drop(body);
        drop(first);
        tokio::time::timeout(Duration::from_secs(3), async {
            while queued() != 0 || pool(&s).granted() != 0 { tokio::task::yield_now().await; }
        }).await.unwrap();
    });
}

#[tokio::test]
async fn a_disconnected_upload_releases_its_queue_while_a_fast_response_is_held() {
    use axum::body::Bytes;
    let s = server(64, Duration::from_secs(2));
    let usage = |key: &str| {
        sparkles_runtime::server_memory::report(&s.state)["http"][key]
            .as_u64()
            .unwrap()
    };
    let prefix = Bytes::from_static(b"ASK WHERE { ");
    let body = Body::from_stream(futures_util::StreamExt::chain(
        futures_util::stream::iter([Ok::<_, std::io::Error>(prefix.clone())]),
        futures_util::stream::pending(),
    ));
    let upload = tokio::spawn(
        s.app.clone().oneshot(
            Request::post("/ds/sparql")
                .header(header::CONTENT_TYPE, "application/sparql-query")
                .body(body)
                .unwrap(),
        ),
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while usage("queuedBodyBytes") == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(usage("queuedBodyBytes"), prefix.len() as u64);
    assert_eq!(usage("decodedBodyBytes"), 0);
    assert_eq!(pool(&s).granted(), 0);
    let fast = s
        .app
        .clone()
        .oneshot(
            Request::get(Q)
                .header(header::ACCEPT, "application/sparql-results+json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fast.status(), StatusCode::OK);
    assert!(usage("responseBytes") > 0);
    upload.abort();
    assert!(upload.await.unwrap_err().is_cancelled());
    assert_eq!(usage("queuedBodyBytes"), 0);
    assert!(usage("responseBytes") > 0);
    drop(fast);
    assert_eq!(usage("responseBytes"), 0);
}

fn http_bytes(s: &Server, key: &str) -> usize {
    sparkles_runtime::server_memory::report(&s.state)["http"][key]
        .as_u64()
        .unwrap() as usize
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_stream_waits_for_credit_and_resumes_without_losing_bytes() {
    use futures_util::StreamExt;
    let s = server(128, Duration::from_secs(2));
    let value = "x".repeat(3 << 20);
    s.state
        .get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            format!(r#"<urn:s> <urn:wide> "{value}" ."#).into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let meter = s.state.admission.response_meter();
    let held = meter
        .reserve(http_bytes(&s, "capacityBytesPerClass") - super::stream::FIRST_BYTES_AFTER - 1)
        .unwrap();
    let response = s.app.clone().oneshot(Request::get(
        "/ds/sparql?query=SELECT%20%3Fo%20WHERE%20%7B%3Fs%20%3Curn%3Awide%3E%20%3Fo%7D&format=tsv&execution=streaming"
    ).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first = body.next().await.unwrap().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), body.next())
            .await
            .is_err()
    );
    drop(held);
    let mut bytes = first.to_vec();
    drop(first);
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        format!("?o\n\"{value}\"\n")
    );
    assert_eq!(http_bytes(&s, "responseBytes"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_whole_serializer_reserves_before_headers_and_charges_until_body_drop() {
    let s = server(128, Duration::from_secs(2));
    let meter = s.state.admission.response_meter();
    for (uri, accept) in [
        ("/ds/data?default", "application/n-triples"),
        (
            "/api/v1/datasets/ds/diff?from=0&quads=true",
            "application/json",
        ),
        (
            "/api/v1/datasets/ds/change-feed?after=0",
            "application/json",
        ),
        (Q, "application/sparql-results+json"),
        (
            &format!("{Q}&execution=auto"),
            "application/sparql-results+json",
        ),
        (
            &format!("{Q}&execution=streaming"),
            "application/sparql-results+json",
        ),
    ] {
        let request = || {
            s.app.clone().oneshot(
                Request::get(uri)
                    .header(header::ACCEPT, accept)
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let held = meter
            .reserve(http_bytes(&s, "capacityBytesPerClass"))
            .unwrap();
        let refused = request().await.unwrap();
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        drop(held);
        let response = request().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert!(http_bytes(&s, "responseBytes") > 0, "{uri}");
        drop(response);
        tokio::time::timeout(Duration::from_secs(3), async {
            while http_bytes(&s, "responseBytes") != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

#[test]
fn a_busy_bulk_pool_is_retryable_only_when_the_builder_can_fit() {
    use axum::response::IntoResponse;
    for (mb, status) in [
        (64, StatusCode::INSUFFICIENT_STORAGE),
        (256, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = sparkles::store::Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let source = || {
            Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .\n".repeat(300),
                oxrdfio::RdfFormat::NTriples,
                None,
            )
        };
        store.load(&[source()]).unwrap();
        let pool = sparkles::sparql::pool::QueryPool::new(mb * MB);
        store.bind_bulk_pool(&pool);
        let _held = pool.work_parent().reserve(mb * MB).unwrap();
        let response = super::ApiError::from(store.load(&[source()]).unwrap_err()).into_response();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers().contains_key(header::RETRY_AFTER),
            mb == 256
        );
    }
}

// A current-thread runtime always sends the parser to the blocking
// pool, even if the server would normally try a first query in place.
#[tokio::test]
async fn disconnected_sparql_parsers_hold_decoded_body_credit_through_blocking_handoff() {
    use sparkles_runtime::http::probe::{CURRENT, Gate, Probe, Release};
    let s = server(128, Duration::from_secs(2));
    for (uri, content_type, text) in [
        (
            "/ds/update",
            "application/sparql-update",
            "INSERT DATA { <urn:new> <urn:p> 1 }",
        ),
        (
            "/ds/update",
            "application/x-www-form-urlencoded",
            "update=INSERT+DATA+%7B+%7D",
        ),
        (
            "/ds/sparql?execution=auto",
            "application/sparql-query",
            "ASK {}",
        ),
        (
            "/api/v1/datasets/ds/sparql/plan",
            "application/sparql-query",
            "SELECT * WHERE { ?s ?p ?o }",
        ),
        (
            "/$/validate/query",
            "application/x-www-form-urlencoded",
            "query=ASK+%7B%7D",
        ),
        (
            "/$/validate/update",
            "application/x-www-form-urlencoded",
            "update=CLEAR+ALL",
        ),
    ] {
        let body = format!(
            "{text}{}",
            " ".repeat(super::inline::QUICK_UPDATE_BYTES + 1)
        );
        let len = body.len();
        let gate = Arc::new(Gate::default());
        let probe = Probe {
            blocking: Some(gate.clone()),
            ..Default::default()
        };
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap();
        let task = tokio::spawn(CURRENT.scope(probe, s.app.clone().oneshot(request)));
        tokio::time::timeout(Duration::from_secs(4), gate.entered.notified())
            .await
            .unwrap_or_else(|_| panic!("parser never entered for {uri}"));
        let release = Release(gate.clone());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(http_bytes(&s, "decodedBodyBytes"), len, "{uri}");
        drop(release);
        assert_eq!(http_bytes(&s, "decodedBodyBytes"), 0, "{uri}");
    }
}

#[tokio::test]
async fn feed_admission_leaves_the_rest_of_the_pool_for_readers() {
    let s = server(64, Duration::from_secs(30));
    let busy = pool(&s).try_grant(32 * MB).unwrap();
    let request = Request::post("/ds/update")
        .header("sparkles-write-source", "station-7")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .body(Body::from("INSERT DATA { <urn:a> <urn:time> 42 }"))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), s.app.clone().oneshot(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<J>(&body).unwrap()["code"],
        "write-backpressure"
    );
    assert_eq!(pool(&s).waiting(), 0);
    assert_eq!(pool(&s).granted(), 32 * MB);
    assert_eq!(get(&s.app, Q).await.0, StatusCode::OK);
    drop(busy);
    assert_eq!(pool(&s).granted(), 0);
}

#[tokio::test]
async fn malformed_feed_identifier_precedes_backpressure() {
    let s = server(64, Duration::ZERO);
    let _busy = pool(&s).try_grant(32 * MB).unwrap();
    for path in ["/ds", "/ds/update"] {
        for (values, expected) in [
            (vec![""], StatusCode::BAD_REQUEST),
            (vec!["a", "b"], StatusCode::BAD_REQUEST),
            (vec!["a,b"], StatusCode::BAD_REQUEST),
            (vec!["x y"], StatusCode::BAD_REQUEST),
            (vec![&"x".repeat(129)], StatusCode::BAD_REQUEST),
            (
                vec![&"A1.b_c:-".repeat(16)],
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let mut req =
                Request::post(path).header(header::CONTENT_TYPE, "application/sparql-update");
            for value in values {
                req = req.header("Sparkles-Write-Source", value);
            }
            let response = s
                .app
                .clone()
                .oneshot(req.body(Body::from("INSERT DATA {}")).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{path}");
        }
    }
    assert_eq!(pool(&s).stats().rejected, 2);
    assert_eq!(pool(&s).granted(), 32 * MB);
}
