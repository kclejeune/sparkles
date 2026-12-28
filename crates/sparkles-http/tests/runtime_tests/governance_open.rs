//! Governance on a server without authentication, in builds with and without the
//! `auth` feature: every caller is the server's operator, so no branch is governed.

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{Value as J, json};
use sparkles_runtime::auth::Peer;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

async fn call(app: &axum::Router, method: &str, uri: &str, body: J) -> (StatusCode, J) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .extension(ConnectInfo(Peer::Tcp("127.0.0.1:1".parse().unwrap())));
    if !body.is_null() {
        req = req.header("content-type", "application/json");
    }
    let b = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let res = app
        .clone()
        .oneshot(req.body(Body::from(b)).unwrap())
        .await
        .unwrap();
    let s = res.status();
    let b = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(J::Null))
}

#[tokio::test]
async fn an_open_server_governs_no_branch() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(
        &dir.path().join("data"),
        sparkles::store::StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let st = Arc::new(st);
    st.create("ds", DbType::Persistent).unwrap();
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    st.get("ds")
        .unwrap()
        .store
        .set_branch_protected("main", true)
        .unwrap();
    let app = crate::router(st.clone());
    let (code, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/ds/vocabularies/onto",
        json!({ "branch": "main", "approvers": ["local"] }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "governance-needs-auth");
    assert!(!st.get("ds").unwrap().store.change_requests("main").unwrap());
    // the routes still read
    let (code, j) = call(&app, "GET", "/api/v1/datasets/ds/vocabularies", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["vocabularies"], json!([]));
    let (code, j) = call(&app, "GET", "/api/v1/datasets/ds/change-requests", J::Null).await;
    assert_eq!(code, StatusCode::OK, "{j}");
    assert_eq!(j["changeRequests"], json!([]));
    // plain merges into the protected branch work as before
    let (code, j) = call(
        &app,
        "POST",
        "/api/v1/datasets/ds/branches",
        json!({ "name": "dev" }),
    )
    .await;
    assert!(code.is_success(), "{code} {j}");
    let (code, j) = call(
        &app,
        "POST",
        "/api/v1/datasets/ds/merge",
        json!({ "source": "dev" }),
    )
    .await;
    assert!(code.is_success(), "{code} {j}");
}
