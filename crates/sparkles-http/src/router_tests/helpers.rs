//! Shared server, request, fixture, and task helpers for `http::router_tests`.
#![allow(dead_code)]

use super::{Resp, Server, router, send, send_h};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Form-urlencoded percent encoding for query-string values.
pub(super) fn enc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Load in-memory RDF text into `store`.
pub(super) fn load_rdf(store: &sparkles::store::Store, data: &str, format: oxrdfio::RdfFormat) {
    store
        .load(&[Source::from_bytes(data.as_bytes().to_vec(), format, None)])
        .unwrap();
}

/// Open an [`AppState`] in `dir` with the standard 30-second timeout and custom `tune`.
pub(super) fn open_app_state(
    dir: &Path,
    opts: StoreOptions,
    tune: impl FnOnce(&mut AppState),
) -> Arc<AppState> {
    let mut st = AppState::new(dir, opts, Duration::from_secs(30)).unwrap();
    tune(&mut st);
    Arc::new(st)
}

/// Start an in-process [`Server`] in a fresh temporary directory with custom `opts` and `tune`,
/// optionally attaching a dataset.
pub(super) fn server_with(
    opts: StoreOptions,
    tune: impl FnOnce(&mut AppState),
    attach: Option<(&str, DbType)>,
) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let state = open_app_state(dir.path(), opts, tune);
    if let Some((name, kind)) = attach {
        state.attach(name, kind, None).unwrap();
    }
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

/// Build an HTTP request with an optional `Content-Type` header and body.
pub(super) fn req(
    method: &str,
    uri: &str,
    ct: Option<&str>,
    body: impl AsRef<[u8]>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(ct) = ct {
        b = b.header(header::CONTENT_TYPE, ct);
    }
    b.body(Body::from(body.as_ref().to_vec())).unwrap()
}

/// Build an HTTP request with `Content-Type: application/json`.
pub(super) fn json_req(method: &str, uri: &str, body: impl AsRef<[u8]>) -> Request<Body> {
    req(method, uri, Some("application/json"), body)
}

/// Build an HTTP request with an empty body.
pub(super) fn empty_req(method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

/// Build a `multipart/form-data` `POST` request from `(field name, file name, content)` parts.
pub(super) fn multipart(uri: &str, parts: &[(&str, Option<&str>, &str)]) -> Request<Body> {
    let b = "sparkles-test-boundary";
    let mut body = String::new();
    for (name, file, content) in parts {
        body.push_str(&format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"{name}\""
        ));
        if let Some(f) = file {
            body.push_str(&format!("; filename=\"{f}\""));
        }
        body.push_str(&format!("\r\n\r\n{content}\r\n"));
    }
    body.push_str(&format!("--{b}--\r\n"));
    Request::post(uri)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={b}"),
        )
        .body(Body::from(body))
        .unwrap()
}

/// Send an HTTP request with optional `Content-Type` and body.
pub(super) async fn send_req(
    app: &Router,
    method: &str,
    uri: &str,
    ct: Option<&str>,
    body: impl AsRef<[u8]>,
) -> Resp {
    send(app, req(method, uri, ct, body)).await
}

/// Send an HTTP request with arbitrary headers and return both the response and response headers.
pub(super) async fn send_with_headers(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: impl AsRef<[u8]>,
) -> (Resp, HeaderMap) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    send_h(
        app,
        builder.body(Body::from(body.as_ref().to_vec())).unwrap(),
    )
    .await
}

/// Send a `POST` request with `Content-Type: application/json`.
pub(super) async fn post_json_body(app: &Router, uri: &str, body: impl AsRef<[u8]>) -> Resp {
    send(app, json_req("POST", uri, body)).await
}

/// Send a `GET` request with an optional `Accept` header.
pub(super) async fn get_accept(app: &Router, uri: &str, accept: Option<&str>) -> Resp {
    let mut builder = Request::get(uri);
    if let Some(a) = accept {
        builder = builder.header(header::ACCEPT, a);
    }
    send(app, builder.body(Body::empty()).unwrap()).await
}

/// Send a `GET` SPARQL `ASK` request with an optional `Accept` header and return its boolean
/// answer.
pub(super) async fn ask_bool(app: &Router, uri: &str, accept: Option<&str>) -> bool {
    let r = get_accept(app, uri, accept).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    r.json()["boolean"].as_bool().unwrap()
}

/// Poll a background task until it is no longer active (`queued` or `running`).
pub(super) async fn wait_task_done(
    st: &AppState,
    id: &str,
    timeout: Duration,
    poll_interval: Duration,
) -> sparkles_runtime::state::Task {
    let t0 = Instant::now();
    loop {
        let t = st
            .tasks
            .lock()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        if !t.active() {
            return t;
        }
        assert!(t0.elapsed() < timeout, "task {id} did not finish");
        tokio::time::sleep(poll_interval).await;
    }
}
