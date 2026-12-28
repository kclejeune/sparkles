//! Public router tests.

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

#[path = "../../src/router_tests/fixtures.rs"]
mod fixtures;
#[path = "../../src/router_tests/helpers.rs"]
mod helpers;
use fixtures::*;
use helpers::*;

#[cfg(feature = "auth")]
mod auth;
#[cfg(feature = "backup")]
mod backup;
mod clone;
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
mod index_admin;
mod query_defaults;
mod recreate;
mod rename;
mod sd;
mod startup;
mod tabular;
#[path = "../../src/router_tests/tasks.rs"]
mod task_helpers;
mod task_lifecycle;
mod tasks;
mod temporal;
mod views;
mod wire;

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
