//! In-process HTTP router tests exercising `sparkles-runtime` internal test hooks.

use super::router;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value as J;
#[cfg(feature = "shacl")]
use serde_json::json;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

mod algo;
#[cfg(feature = "auth")]
mod auth;
#[cfg(feature = "backup")]
mod backup;
mod branch_ops;
mod branches;
mod clone;
mod clone_transfer;
mod cost;
mod embeddings;
#[cfg(feature = "fmt")]
mod format;
mod fuseki;
#[cfg(feature = "geo")]
mod geo;
#[cfg(feature = "geo")]
mod geo_convert;
mod group_commit;
mod handoff;
mod helpers;
mod temporal;
use helpers::*;
mod index_admin;
mod inline;
mod jsonld;
mod loads;
mod mappings;
mod query_defaults;
mod read_receipt;
#[cfg(feature = "reasoning")]
pub(super) mod reasoning;
mod recreate;
mod rename;
mod sd;
mod startup;
mod tabular;
mod task_lifecycle;
mod tasks;
mod views;
mod wire;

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

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

#[tokio::test]
async fn handler_panic_returns_an_internal_error_and_counts_once() {
    async fn fail() {
        panic!("private panic detail");
    }

    let s = server();
    let extra = Router::new().route("/{ds}/panic", axum::routing::get(fail));
    let app = super::router_with_extra(s.state.clone(), super::ExtraRoutes::new(extra));
    let (response, headers) = send_h(&app, empty_req("GET", "/ds/panic")).await;
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(response.json()["code"], "internal");
    assert_eq!(
        response.json()["requestId"],
        headers["x-request-id"].to_str().unwrap()
    );
    assert!(!response.text().contains("private panic detail"));

    let metrics = send(&app, empty_req("GET", "/$/metrics")).await;
    assert!(metrics.text().lines().any(|line| line
        == r#"sparkles_requests_total{dataset="ds",operation="other",outcome="error"} 1"#));
}

#[tokio::test]
async fn service_cache_setting_can_be_replaced_and_reset() {
    let s = server_with_type(DbType::Persistent);
    let uri = "/api/v1/datasets/ds/settings/service-cache";
    let body = r#"{"disk":true,"diskMb":2,"ttlSeconds":17}"#;
    let r = send(&s.app, req("PUT", uri, Some("application/json"), body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["diskCapacityBytes"], 2 << 20);
    assert_eq!(get_json(&s.app, uri).await["ttlSeconds"], 17);
    let stats = get_json(&s.app, "/$/stats/ds").await;
    let service = &stats["serviceCache"];
    assert_eq!(service["diskCapacityBytes"], 2 << 20);
    assert_eq!(service["diskEntries"], 0);
    assert_eq!(service["diskBytes"], 0);
    let r = send(&s.app, req("DELETE", uri, None, "")).await;
    assert_eq!(r.json()["disk"], false);
    assert_eq!(get_json(&s.app, uri).await["diskEntries"], 0);
}

fn server() -> Server {
    server_with_type(DbType::Mem)
}

fn server_with_type(kind: DbType) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    };
    let state = Arc::new(AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap());
    let ds = state.attach("ds", kind, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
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

async fn get_uri(app: &Router, uri: &str) -> Resp {
    send(app, empty_req("GET", uri)).await
}

async fn get_json(app: &Router, uri: &str) -> J {
    let r = get_uri(app, uri).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    r.json()
}

#[tokio::test]
async fn replication_snapshots_require_a_peer_even_on_an_open_server() {
    let s = server();
    for suffix in [
        "settings/replication",
        "settings/%72eplication",
        "replication",
        "replication/commits",
    ] {
        let r = get_uri(&s.app, &format!("/api/v1/datasets/ds/{suffix}")).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{suffix}");
    }
}
