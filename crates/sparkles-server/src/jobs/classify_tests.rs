//! Durable and automatic classification over HTTP (spec F24, item 589): submission through
//! the jobs routes, the built-in worker's claim, the automatic classification's debounce,
//! its coalescing of commits and its settings route.

use super::*;
use crate::http::router;
use crate::state::{AppState, DbType};
use axum::body::Body;
use axum::extract::Request;
use sparkles::store::StoreOptions;
use tower::ServiceExt;

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<J>) -> (StatusCode, J) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(J::Null))
}

const TAXONOMY: &str = "urn:taxonomy";

fn ontology(ds: &Dataset, extra: &str) {
    ds.dataset
        .update(&format!(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             PREFIX : <http://ex.org/>
             INSERT DATA {{
               :A a owl:Class . :B a owl:Class . :C a owl:Class .
               :A rdfs:subClassOf :B . :B rdfs:subClassOf :C . {extra}
             }}"
        ))
        .unwrap();
}

fn runs(ds: &Dataset) -> Vec<sparkles::jobs::RunView> {
    ds.dataset
        .jobs()
        .list(&ListFilter::default(), &Caller::builtin())
        .unwrap()
}

async fn served() -> (tempfile::TempDir, Arc<AppState>, axum::Router, Arc<Dataset>) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("d", DbType::Persistent, None).unwrap();
    let app = router(state.clone());
    let (s, j) = call(
        &app,
        "PUT",
        "/$/jobs/d/settings",
        Some(json!({
            "format": 1, "profile": 1, "enabled": true,
            "definitions": {
                "classify": {"kind": "classify", "graphs": [TAXONOMY]},
                "collect": {"kind": "quads", "graphs": ["urn:g"]}
            }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let ds = state.get("d").unwrap();
    (dir, state, app, ds)
}

#[tokio::test]
async fn a_submitted_classification_runs_on_the_builtin_worker_alone() {
    let (_dir, st, app, ds) = served().await;
    ontology(&ds, "");
    let (s, j) = call(
        &app,
        "POST",
        "/$/jobs/d",
        Some(
            json!({"definition": "classify", "idempotencyKey": "k1", "payload": {"elOnly": false}}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let (s, j) = call(
        &app,
        "POST",
        "/$/jobs/d",
        Some(json!({"definition": "classify", "idempotencyKey": "k2", "payload": {"graph": [TAXONOMY]}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    // an external worker never claims a classify run
    let (s, _) = call(&app, "POST", "/$/jobs/d/claim", Some(json!({}))).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let st2 = st.clone();
    let ds2 = ds.clone();
    tokio::task::spawn_blocking(move || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert!(waiting(&ds2, now));
        run_once(&st2, &ds2, &AtomicBool::new(false));
        assert!(!waiting(&ds2, now));
    })
    .await
    .unwrap();
    let run = &runs(&ds)[0];
    assert_eq!(run.state, RunState::Succeeded, "{run:?}");
    assert!(
        ds.dataset
            .ask(&format!(
                "ASK {{ GRAPH <{TAXONOMY}> {{ <http://ex.org/A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/B> }} }}"
            ))
            .unwrap()
    );
}

#[tokio::test]
async fn automatic_classification_debounces_and_coalesces_commits() {
    let (_dir, st, app, ds) = served().await;
    let (s, j) = call(&app, "GET", "/$/ontology/d/auto", None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], false);
    let (s, j) = call(
        &app,
        "PUT",
        "/$/ontology/d/auto",
        Some(json!({"enabled": true, "definition": "collect"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    let (s, j) = call(
        &app,
        "PUT",
        "/$/ontology/d/auto",
        Some(json!({"enabled": true, "debounceSeconds": 10, "maxDelaySeconds": 30, "unknown": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    let (s, j) = call(
        &app,
        "PUT",
        "/$/ontology/d/auto",
        Some(json!({"enabled": true, "debounceSeconds": 10, "maxDelaySeconds": 30})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["definition"], "classify");
    ontology(&ds, "");
    let st2 = st.clone();
    let ds2 = ds.clone();
    tokio::task::spawn_blocking(move || {
        let (st, ds) = (st2, ds2);
        let mut pending = HashMap::new();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        auto_tick(&st, &mut pending, at(0));
        assert!(runs(&ds).is_empty(), "the debounce waits");
        auto_tick(&st, &mut pending, at(11));
        assert_eq!(runs(&ds).len(), 1, "a quiet head is classified");
        auto_tick(&st, &mut pending, at(12));
        assert_eq!(runs(&ds).len(), 1, "one run at a time");
        // a commit that arrives while the run waits is classified by it
        ontology(&ds, ":C rdfs:subClassOf :D .");
        let head = ds.store.head_commit().seq;
        run_once(&st, &ds, &AtomicBool::new(false));
        let checkpoint: ClassifyCheckpoint =
            serde_json::from_str(runs(&ds)[0].checkpoint.as_deref().unwrap()).unwrap();
        assert_eq!(checkpoint.commit, head);
        // the taxonomy's own commit is not classified again
        auto_tick(&st, &mut pending, at(13));
        auto_tick(&st, &mut pending, at(40));
        assert_eq!(runs(&ds).len(), 1);
        // writes that never pause run at the maximum delay
        auto_tick(&st, &mut pending, at(99));
        let before = runs(&ds).len();
        let mut t = 100;
        while t < 145 {
            ds.dataset
                .update(&format!("INSERT DATA {{ <urn:x{t}> <urn:p> {t} }}"))
                .unwrap();
            auto_tick(&st, &mut pending, at(t));
            let expected = if t >= 129 { before + 1 } else { before };
            assert_eq!(runs(&ds).len(), expected, "at {t}");
            t += 5;
        }
    })
    .await
    .unwrap();
    let (s, j) = call(&app, "GET", "/$/ontology/d/auto", None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], true);
    assert!(j["classified"]["commit"].is_u64(), "{j}");
    let (s, j) = call(&app, "DELETE", "/$/ontology/d/auto", None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], false);
    let before = runs(&ds).len();
    tokio::task::spawn_blocking(move || {
        let mut pending = HashMap::new();
        ds.dataset
            .update("INSERT DATA { <urn:y> <urn:p> 1 }")
            .unwrap();
        let t0 = Instant::now();
        auto_tick(&st, &mut pending, t0);
        auto_tick(&st, &mut pending, t0 + Duration::from_secs(3600));
        assert!(pending.is_empty());
        assert_eq!(runs(&ds).len(), before);
    })
    .await
    .unwrap();
}
