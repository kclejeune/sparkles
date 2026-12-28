use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::json;
use sparkles_client::{Client, Index, WaitOptions, WaitState};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

fn options() -> WaitOptions {
    WaitOptions {
        interval: Duration::from_millis(5),
        deadline: Instant::now() + Duration::from_secs(3),
        cancel: Default::default(),
    }
}

async fn fixture() -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let task = |state: &str| {
        json!({
            "id": "c", "kind": "compact", "dataset": "ds", "state": state,
            "startedAt": "now", "cancellable": true
        })
    };
    let text_calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/api/v1/datasets/ds/compact",
            post(move || async move { Json(task("queued")) }),
        )
        .route(
            "/api/v1/server/tasks/c",
            get(move || async move {
                let mut value = task("running");
                value["progress"] = json!(0.25);
                value["message"] = json!("building");
                Json(value)
            }),
        )
        .route(
            "/api/v1/datasets/ds/indexes/vector/gone",
            get(move || {
                let count = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if count == 0 {
                        (
                            StatusCode::OK,
                            Json(json!({"state":"building","progress":0.4})),
                        )
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"error":"gone"})))
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/indexes/vector/building",
            get(|| async { Json(json!({"state":"building","name":"building","progress":0.1})) }),
        )
        .route(
            "/api/v1/datasets/ds/indexes/vector/failed",
            get(|| async { Json(json!({"state":"over-budget","message":"index failed"})) }),
        )
        .route(
            "/api/v1/datasets/ds/indexes/geo",
            get(|| async { Json(json!({"enabled":false})) }),
        )
        .route(
            "/api/v1/datasets/ds/indexes/text",
            get(move || {
                let state = if text_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    "rebuilding"
                } else {
                    "ready"
                };
                async move { Json(json!({"enabled":true,"state":state})) }
            }),
        )
        .route(
            "/api/v1/datasets/ds/indexes/vector/stalled",
            get(|| async { std::future::pending::<String>().await }),
        );
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Client::new(url).unwrap()
}

#[tokio::test]
async fn missing_and_failed_indexes_preserve_their_last_state() {
    let ds = fixture().await.dataset("ds");
    let failed = ds
        .wait_for_index(&Index::Vector("failed".into()), &options(), |_| {})
        .await
        .unwrap();
    assert_eq!(failed.state, WaitState::Failed);
    assert_eq!(
        failed.last.unwrap().message.as_deref(),
        Some("index failed")
    );
    let gone = ds
        .wait_for_index(&Index::Vector("gone".into()), &options(), |_| {})
        .await
        .unwrap();
    assert_eq!(gone.state, WaitState::Missing);
    assert_eq!(gone.last.unwrap().progress, Some(0.4));
    let empty = ds
        .wait_for_index(&Index::Geo, &options(), |_| {})
        .await
        .unwrap();
    assert_eq!(empty.state, WaitState::Missing);
    assert!(empty.last.is_none());
    assert_eq!(
        ds.wait_for_index(&Index::Text, &options(), |_| {})
            .await
            .unwrap()
            .state,
        WaitState::Ready
    );
}

#[tokio::test]
async fn one_deadline_interrupts_in_flight_reads_and_intervals() {
    let client = fixture().await;
    let ds = client.dataset("ds");
    let mut opts = options();
    opts.deadline = Instant::now() + Duration::from_millis(60);
    let timeout = ds
        .wait_for_index(&Index::Vector("stalled".into()), &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(timeout.state, WaitState::TimedOut);
    assert!(timeout.last.is_none());
    let task = ds.compact().await.unwrap();
    let mut opts = options();
    opts.interval = Duration::from_secs(30);
    opts.deadline = Instant::now() + Duration::from_millis(300);
    let timed = client
        .wait_for_task_with(&task.id, &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(timed.state, WaitState::TimedOut);
    assert_eq!(timed.last.unwrap().progress, Some(0.25));
    let opts = options();
    let interrupted = client
        .wait_for_task_with(&task.id, &opts, |_| opts.cancel.cancel())
        .await
        .unwrap();
    assert_eq!(interrupted.state, WaitState::Cancelled);
    assert_eq!(interrupted.last.unwrap().state, "running");
    assert_eq!(client.task(&task.id).await.unwrap().state, "running");
}

#[tokio::test]
async fn stopping_an_index_wait_preserves_progress_and_leaves_the_job_running() {
    let ds = fixture().await.dataset("ds");
    let index = Index::Vector("building".into());
    let opts = options();
    let interrupted = ds
        .wait_for_index(&index, &opts, |_| opts.cancel.cancel())
        .await
        .unwrap();
    assert_eq!(interrupted.state, WaitState::Cancelled);
    assert_eq!(interrupted.last.unwrap().progress, Some(0.1));
    let mut opts = options();
    opts.interval = Duration::from_secs(10);
    opts.deadline = Instant::now() + Duration::from_millis(300);
    let expired = ds.wait_for_index(&index, &opts, |_| {}).await.unwrap();
    assert_eq!(expired.state, WaitState::TimedOut);
    assert_eq!(expired.last.unwrap().state.as_deref(), Some("building"));
}

#[tokio::test]
async fn text_recovery_is_pending_until_ready() {
    let ds = fixture().await.dataset("ds");
    let mut states = Vec::new();
    let result = ds
        .wait_for_index(&Index::Text, &options(), |s| {
            states.push(s.state.clone().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(result.state, WaitState::Ready);
    assert_eq!(states, ["rebuilding", "ready"]);
    assert_eq!(result.last.unwrap().state.as_deref(), Some("ready"));
    let ds = fixture().await.dataset("ds");
    let opts = options();
    let result = ds
        .wait_for_index(&Index::Text, &opts, |_| opts.cancel.cancel())
        .await
        .unwrap();
    assert_eq!(result.state, WaitState::Cancelled);
    assert_eq!(result.last.unwrap().state.as_deref(), Some("rebuilding"));
}
