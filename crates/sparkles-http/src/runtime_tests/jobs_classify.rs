//! Durable and automatic classification over HTTP (spec F24, item 589): submission through
//! the jobs routes, the built-in worker's claim, the automatic classification's debounce,
//! its coalescing of commits and its settings route.

#[allow(unused_imports)]
mod parent_imports {
    pub use axum::http::StatusCode;
    pub use serde::Serialize;
    pub use serde_json::{Value as J, json};
    pub use sparkles::jobs::{
        BUILTIN_WORKER, ClassifyCheckpoint, ClassifyPayload, ClassifyRun, KIND_CLASSIFY, Settings,
    };
    pub use sparkles::jobs::{Caller, ListFilter, Publication, State as RunState, Submission};
    pub use sparkles_runtime::jobs::*;
    pub use sparkles_runtime::state::Dataset;
    pub use std::collections::HashMap;
    pub use std::sync::Arc;
    pub use std::sync::atomic::{AtomicBool, Ordering};
    pub use std::time::Duration;
    pub use std::time::Instant;
    pub use uuid::Uuid;
}
#[allow(unused_imports)]
use parent_imports::*;

use crate::router;
use axum::body::Body;
use axum::extract::Request;
use sparkles::store::StoreOptions;
use sparkles_runtime::jobs::classify::*;
use sparkles_runtime::state::{AppState, DbType};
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
        "/api/v1/datasets/d/settings/jobs",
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
        "/api/v1/datasets/d/jobs",
        Some(
            json!({"definition": "classify", "idempotencyKey": "k1", "payload": {"elOnly": false}}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let (s, j) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        Some(json!({"definition": "classify", "idempotencyKey": "k2", "payload": {"graph": [TAXONOMY]}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    // an external worker never claims a classify run
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs/claim",
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let st2 = st.clone();
    let ds2 = ds.clone();
    tokio::task::spawn_blocking(move || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert!(waiting(&ds2, now));
        run_once(&st2, &ds2, &Arc::new(AtomicBool::new(false)));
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
    let (s, j) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], false);
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "definition": "collect"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "debounceSeconds": 10, "maxDelaySeconds": 30, "unknown": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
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
        run_once(&st, &ds, &Arc::new(AtomicBool::new(false)));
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
    let (s, j) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], true);
    assert!(j["classified"]["commit"].is_u64(), "{j}");
    let (s, j) = call(
        &app,
        "DELETE",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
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

#[cfg(feature = "auth")]
#[tokio::test]
async fn a_classify_run_needs_a_submitter_who_reads_every_graph() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("auth.toml");
    let hash = sparkles_runtime::auth::hash_password_with("pw", 8, 1, 1).unwrap();
    std::fs::write(
        &cfg,
        format!(
            "version = 1\n\
             [[users]]\nname = \"full\"\npassword = \"{hash}\"\n\
             [[users.grants]]\ndataset = \"d\"\nlevel = \"write\"\n\
             [[users]]\nname = \"narrow\"\npassword = \"{hash}\"\n\
             [[users.grants]]\ndataset = \"d\"\nlevel = \"write\"\ngraphs = [\"urn:open\"]\n\
             [[users]]\nname = \"split\"\npassword = \"{hash}\"\n\
             [[users.grants]]\ndataset = \"d\"\nlevel = \"read\"\n\
             [[users.grants]]\ndataset = \"d\"\nlevel = \"write\"\nendpoints = [\"update\"]\ngraphs = [\"urn:scratch\"]\n"
        ),
    )
    .unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.auth = Some(Arc::new(
        sparkles_runtime::auth::Auth::open(&cfg, dir.path())
            .unwrap()
            .0,
    ));
    state.attach("d", DbType::Persistent, None).unwrap();
    let st = Arc::new(state);
    let app = router(st.clone());
    let ds = st.get("d").unwrap();
    let mut settings = Settings {
        enabled: true,
        ..Settings::default()
    };
    settings.definitions.insert(
        "classify".into(),
        sparkles::jobs::Definition::classify(Some(TAXONOMY.into())),
    );
    ds.dataset.jobs().configure(&settings).unwrap();
    ontology(&ds, "");
    let as_user = |user: &str, method: &str, uri: &str, body: Option<J>| {
        let credential = base64::engine::general_purpose::STANDARD.encode(format!("{user}:pw"));
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Basic {credential}"));
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let app = app.clone();
        async move {
            let res = app.oneshot(req.body(body).unwrap()).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<J>(&bytes).unwrap_or(J::Null),
            )
        }
    };
    let submission = |key: &str| json!({"definition": "classify", "idempotencyKey": key});
    let (s, j) = as_user(
        "narrow",
        "POST",
        "/api/v1/datasets/d/jobs",
        Some(submission("n")),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
    // a submitter who reads every graph but does not write the taxonomy's graph
    let (s, j) = as_user(
        "split",
        "POST",
        "/api/v1/datasets/d/jobs",
        Some(submission("s")),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
    let (s, j) = as_user(
        "full",
        "POST",
        "/api/v1/datasets/d/jobs",
        Some(submission("f")),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    // the same submitter through the library, whose write grant the claim checks
    let split = Caller::admin(oxrdf::NamedNode::new_unchecked(
        "urn:x-sparkles:principal:user:split",
    ));
    let split_run = ds
        .dataset
        .jobs()
        .submit(&Submission::new("classify", J::Null, "s"), &split)
        .unwrap()
        .run;
    // a submitter whose grants no longer resolve is refused when the worker claims the run
    let ghost = Caller::admin(oxrdf::NamedNode::new_unchecked(
        "urn:x-sparkles:principal:user:ghost",
    ));
    let ghost_run = ds
        .dataset
        .jobs()
        .submit(&Submission::new("classify", J::Null, "g"), &ghost)
        .unwrap()
        .run;
    let (st2, ds2) = (st.clone(), ds.clone());
    tokio::task::spawn_blocking(move || {
        run_once(&st2, &ds2, &Arc::new(AtomicBool::new(false)));
        run_once(&st2, &ds2, &Arc::new(AtomicBool::new(false)));
        run_once(&st2, &ds2, &Arc::new(AtomicBool::new(false)));
    })
    .await
    .unwrap();
    let all = runs(&ds);
    let ghost_view = all.iter().find(|r| r.id == ghost_run).unwrap();
    assert_eq!(ghost_view.state, RunState::Failed, "{ghost_view:?}");
    assert!(
        ghost_view
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("submitter"),
        "{ghost_view:?}"
    );
    let split_view = all.iter().find(|r| r.id == split_run).unwrap();
    assert_eq!(split_view.state, RunState::Failed, "{split_view:?}");
    assert!(
        split_view
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("submitter"),
        "{split_view:?}"
    );
    let full = all
        .iter()
        .find(|r| r.id != ghost_run && r.id != split_run)
        .unwrap();
    assert_eq!(full.state, RunState::Succeeded, "{full:?}");
    // a reader of some graphs sees the setting without the payload or the counts
    let setting = AutoSetting {
        definition: "classify".into(),
        payload: json!({"graph": ["urn:private"]}),
        debounce_seconds: None,
        max_delay_seconds: None,
        activation: None,
    };
    sparkles_runtime::assist::write_file(&st, &ds, FILE, &serde_json::to_value(&setting).unwrap())
        .unwrap();
    let (s, j) = as_user(
        "narrow",
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], true);
    assert!(
        j.get("payload").is_none() && j.get("classified").is_none(),
        "{j}"
    );
    let (s, j) = as_user(
        "full",
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["payload"]["graph"][0], "urn:private");
    assert!(j["classified"]["commit"].is_u64(), "{j}");
}

// Round 1 review regressions.

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

async fn put_settings(app: &axum::Router, extra: J) {
    let mut body = json!({
        "format": 1, "profile": 1, "enabled": true,
        "definitions": {
            "classify": {"kind": "classify", "graphs": [TAXONOMY]},
            "collect": {"kind": "quads", "graphs": ["urn:g"]}
        }
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    let (s, j) = call(app, "PUT", "/api/v1/datasets/d/settings/jobs", Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{j}");
}

fn classify_runs(ds: &Dataset) -> usize {
    runs(ds)
        .iter()
        .filter(|r| r.definition == "classify")
        .count()
}

#[tokio::test]
async fn a_refused_automatic_submission_is_tried_again() {
    let (_dir, st, app, ds) = served().await;
    put_settings(&app, json!({"maxQueued": 1})).await;
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "debounceSeconds": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    ontology(&ds, "");
    tokio::task::spawn_blocking(move || {
        let jobs = ds.dataset.jobs();
        let other = jobs
            .submit(
                &Submission::new("collect", J::Null, "other"),
                &Caller::builtin(),
            )
            .unwrap()
            .run;
        let mut pending = HashMap::new();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        auto_tick(&st, &mut pending, at(0));
        auto_tick(&st, &mut pending, at(2));
        assert_eq!(classify_runs(&ds), 0, "the dataset's queue is full");
        // a cancellation changes no commit, and the head is still unclassified
        jobs.cancel(other, &Caller::builtin()).unwrap();
        let head = ds.store.head_commit().seq;
        for t in 3..30 {
            auto_tick(&st, &mut pending, at(t));
        }
        assert_eq!(ds.store.head_commit().seq, head);
        assert_eq!(classify_runs(&ds), 1, "the refused head is submitted again");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_changed_setting_classifies_the_head_again() {
    let (_dir, st, app, ds) = served().await;
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "debounceSeconds": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    ontology(&ds, "");
    let (st2, ds2) = (st.clone(), ds.clone());
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let p2 = pending.clone();
    let t0 = Instant::now();
    tokio::task::spawn_blocking(move || {
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut pending = p2.lock();
        auto_tick(&st2, &mut pending, at(0));
        auto_tick(&st2, &mut pending, at(2));
        run_once(&st2, &ds2, &Arc::new(AtomicBool::new(false)));
        auto_tick(&st2, &mut pending, at(3));
        auto_tick(&st2, &mut pending, at(20));
        assert_eq!(classify_runs(&ds2), 1, "the head is classified");
    })
    .await
    .unwrap();
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "debounceSeconds": 1, "payload": {"elOnly": true}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    tokio::task::spawn_blocking(move || {
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut pending = pending.lock();
        for t in 21..40 {
            auto_tick(&st, &mut pending, at(t));
        }
        assert_eq!(classify_runs(&ds), 2, "the new setting classifies the head");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_malformed_timing_on_disk_is_refused_without_a_panic() {
    let (_dir, st, _app, ds) = served().await;
    ontology(&ds, "");
    sparkles_runtime::assist::write_file(
        &st,
        &ds,
        FILE,
        &json!({"definition": "classify", "debounceSeconds": -1.0}),
    )
    .unwrap();
    tokio::task::spawn_blocking(move || {
        assert!(read_setting(&st, &ds).is_err());
        let mut pending = HashMap::new();
        let t0 = Instant::now();
        auto_tick(&st, &mut pending, t0);
        auto_tick(&st, &mut pending, t0 + Duration::from_secs(3600));
        assert_eq!(classify_runs(&ds), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_status_names_an_empty_payload_as_an_object() {
    let (_dir, _st, app, _ds) = served().await;
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["payload"], json!({}), "{j}");
    let (s, j) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["payload"], json!({}), "{j}");
}

#[tokio::test]
async fn waiting_finds_an_older_due_retry_and_skips_fenced_runs() {
    let (_dir, _st, _app, ds) = served().await;
    let ds2 = ds.clone();
    tokio::task::spawn_blocking(move || {
        let ds = ds2;
        let jobs = ds.dataset.jobs();
        let worker = Caller::builtin();
        let fail = |claimed: &sparkles::jobs::Claimed, after: u64| {
            let f = sparkles::jobs::Failure {
                transient: true,
                reason: "test".into(),
                retry_after_ms: Some(after),
            };
            jobs.fail(claimed.run, &claimed.token, &f, None, &worker)
                .unwrap();
        };
        jobs.submit(&Submission::new("classify", J::Null, "k0"), &worker)
            .unwrap();
        let first = jobs.claim_builtin(&[], &worker).unwrap().unwrap();
        fail(&first, 60_000);
        for i in 1..=17 {
            jobs.submit(
                &Submission::new("classify", J::Null, &format!("k{i}")),
                &worker,
            )
            .unwrap();
            let c = jobs.claim_builtin(&[], &worker).unwrap().unwrap();
            assert_ne!(c.run, first.run);
            fail(&c, 3_600_000);
        }
        let now = now_ms();
        assert!(!waiting(&ds, now), "no retry is due yet");
        assert!(
            waiting(&ds, now + 120_000),
            "the oldest retry is due behind newer ones"
        );
    })
    .await
    .unwrap();
    // a queued run of an earlier revision of the definition is fenced, so it waits for
    // no claim
    let (_dir, _st, app2, ds) = served().await;
    ds.dataset
        .jobs()
        .submit(
            &Submission::new("classify", J::Null, "old"),
            &Caller::builtin(),
        )
        .unwrap();
    assert!(waiting(&ds, now_ms()));
    let (s, j) = call(
        &app2,
        "PUT",
        "/api/v1/datasets/d/settings/jobs",
        Some(json!({
            "format": 1, "profile": 1, "enabled": true,
            "definitions": {
                "classify": {"kind": "classify", "graphs": [TAXONOMY], "leaseMs": 120000},
                "collect": {"kind": "quads", "graphs": ["urn:g"]}
            }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert!(!waiting(&ds, now_ms()), "the fenced run waits for no claim");
}

#[tokio::test]
async fn a_shutdown_stops_a_running_classification_before_the_drain() {
    let (_dir, st, _app, ds) = served().await;
    ontology(&ds, "");
    let jobs = ds.dataset.jobs();
    let run = jobs
        .submit(
            &Submission::new("classify", J::Null, "k"),
            &Caller::builtin(),
        )
        .unwrap()
        .run;
    jobs.set_classify_pause(Some(Duration::from_secs(60)));
    let stop = st.builtin_stops.register();
    let (st2, ds2) = (st.clone(), ds.clone());
    let started = Instant::now();
    let runner = std::thread::spawn(move || run_once(&st2, &ds2, &stop));
    // the run is leased and works before the shutdown starts
    while jobs.get(run, &Caller::builtin()).unwrap().unwrap().state != RunState::Leased {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the run never started"
        );
        std::thread::yield_now();
    }
    sparkles_runtime::startup::begin_shutdown(&st, &sparkles_runtime::startup::StopFlag::unset());
    runner.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the shutdown stopped the run"
    );
    let view = jobs.get(run, &Caller::builtin()).unwrap().unwrap();
    assert_eq!(view.state, RunState::RetryWait, "{view:?}");
    assert!(
        view.reason.as_deref().unwrap_or("").contains("stopped"),
        "{view:?}"
    );
    // work registered after the shutdown started is stopped at once, and claims nothing
    let late = st.builtin_stops.register();
    assert!(late.load(Ordering::Acquire));
    let queued = jobs
        .submit(
            &Submission::new("classify", J::Null, "late"),
            &Caller::builtin(),
        )
        .unwrap()
        .run;
    run_once(&st, &ds, &late);
    let view = jobs.get(queued, &Caller::builtin()).unwrap().unwrap();
    assert_eq!(view.state, RunState::Queued, "{view:?}");
    assert_eq!(view.attempts, 0, "{view:?}");
}

// Round 2 review regressions.

async fn put_definitions(app: &axum::Router, definitions: J) {
    let (s, j) = call(
        app,
        "PUT",
        "/api/v1/datasets/d/settings/jobs",
        Some(json!({"format": 1, "profile": 1, "enabled": true, "definitions": definitions})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
}

async fn put_auto(app: &axum::Router, body: J) {
    let (s, j) = call(
        app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
}

#[tokio::test]
async fn a_setting_that_returns_to_an_earlier_value_runs_again() {
    let (_dir, st, app, ds) = served().await;
    // a definition without a graph publishes its checkpoint alone, so the head stays
    put_definitions(&app, json!({"classify": {"kind": "classify"}})).await;
    ontology(&ds, "");
    let head = ds.store.head_commit().seq;
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    let mut t = 0;
    for payload in [
        json!({"elOnly": false}),
        json!({"elOnly": true}),
        json!({"elOnly": false}),
    ] {
        put_auto(
            &app,
            json!({"enabled": true, "debounceSeconds": 1, "payload": payload}),
        )
        .await;
        let (st2, ds2, p2) = (st.clone(), ds.clone(), pending.clone());
        t = tokio::task::spawn_blocking(move || {
            let mut pending = p2.lock();
            let at = |s: u64| t0 + Duration::from_secs(s);
            for _ in 0..4 {
                auto_tick(&st2, &mut pending, at(t));
                run_once(&st2, &ds2, &Arc::new(AtomicBool::new(false)));
                t += 2;
            }
            t
        })
        .await
        .unwrap();
    }
    assert_eq!(ds.store.head_commit().seq, head, "no run made a commit");
    let all = runs(&ds);
    assert_eq!(all.len(), 3, "each activation runs once: {all:?}");
    assert!(
        all.iter().all(|r| r.state == RunState::Succeeded),
        "{all:?}"
    );
}

#[tokio::test]
async fn a_fenced_run_does_not_hold_automatic_classification_back() {
    let (_dir, st, app, ds) = served().await;
    put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
    ontology(&ds, "");
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    let (st2, p2) = (st.clone(), pending.clone());
    let fenced = tokio::task::spawn_blocking(move || {
        let mut pending = p2.lock();
        auto_tick(&st2, &mut pending, t0);
        auto_tick(&st2, &mut pending, t0 + Duration::from_secs(2));
        pending
            .values()
            .next()
            .and_then(|p| p.run)
            .map(|(run, _)| run)
    })
    .await
    .unwrap()
    .expect("an automatic run was submitted");
    // an edit of the definition fences the queued run
    put_definitions(
        &app,
        json!({
            "classify": {"kind": "classify", "graphs": [TAXONOMY], "leaseMs": 120000},
            "collect": {"kind": "quads", "graphs": ["urn:g"]}
        }),
    )
    .await;
    ds.dataset
        .update("INSERT DATA { <urn:x> <urn:p> 1 }")
        .unwrap();
    let ds2 = ds.clone();
    tokio::task::spawn_blocking(move || {
        let mut pending = pending.lock();
        for t in 3..8 {
            auto_tick(&st, &mut pending, t0 + Duration::from_secs(t));
            run_once(&st, &ds2, &Arc::new(AtomicBool::new(false)));
        }
    })
    .await
    .unwrap();
    let all = runs(&ds);
    let old = all.iter().find(|r| r.id == fenced).unwrap();
    assert_eq!(old.state, RunState::Queued, "the fenced run stays: {old:?}");
    assert!(
        all.iter()
            .any(|r| r.id != fenced && r.state == RunState::Succeeded),
        "a run of the current revision classified the head: {all:?}"
    );
}

#[tokio::test]
async fn the_status_leaves_out_null_payload_members() {
    let (_dir, _st, app, _ds) = served().await;
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "payload": {"elOnly": null, "threads": 2}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["payload"], json!({"threads": 2}), "{j}");
    let (s, j) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["payload"], json!({"threads": 2}), "{j}");
}

// Round 3 review regressions.

/// Tick the automatic classification of `st` at the seconds `from..to` after `t0`, with
/// a worker pass after each tick when `work` is set.
async fn ticks(
    st: &Arc<AppState>,
    ds: &Arc<Dataset>,
    pending: &Arc<parking_lot::Mutex<HashMap<String, Pending>>>,
    t0: Instant,
    from: u64,
    to: u64,
    work: bool,
) {
    let (st, ds, pending) = (st.clone(), ds.clone(), pending.clone());
    tokio::task::spawn_blocking(move || {
        let mut pending = pending.lock();
        for t in from..to {
            auto_tick(&st, &mut pending, t0 + Duration::from_secs(t));
            if work {
                run_once(&st, &ds, &Arc::new(AtomicBool::new(false)));
            }
        }
    })
    .await
    .unwrap();
}

fn tracked(pending: &Arc<parking_lot::Mutex<HashMap<String, Pending>>>) -> uuid::Uuid {
    pending
        .lock()
        .values()
        .next()
        .and_then(|p| p.run)
        .map(|(run, _)| run)
        .expect("an automatic run was submitted")
}

fn runs_of(ds: &Dataset, definition: &str) -> Vec<sparkles::jobs::RunView> {
    ds.dataset
        .jobs()
        .list(
            &ListFilter {
                definition: Some(definition.into()),
                limit: Some(1000),
                ..Default::default()
            },
            &Caller::builtin(),
        )
        .unwrap()
}

#[tokio::test]
async fn cancelling_a_fenced_run_leaves_the_head_to_the_edited_definition() {
    let (_dir, st, app, ds) = served().await;
    put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
    ontology(&ds, "");
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    ticks(&st, &ds, &pending, t0, 0, 3, false).await;
    let fenced = tracked(&pending);
    let head = ds.store.head_commit().seq;
    // an edit of the definition fences the queued run, and its cancellation is a control
    // change that leaves the head where it was
    put_definitions(
        &app,
        json!({
            "classify": {"kind": "classify", "graphs": [TAXONOMY], "leaseMs": 120000},
            "collect": {"kind": "quads", "graphs": ["urn:g"]}
        }),
    )
    .await;
    ds.dataset
        .jobs()
        .cancel(fenced, &Caller::builtin())
        .unwrap();
    assert_eq!(ds.store.head_commit().seq, head);
    ticks(&st, &ds, &pending, t0, 3, 8, true).await;
    let all = runs(&ds);
    assert!(
        all.iter()
            .any(|r| r.id != fenced && r.state == RunState::Succeeded),
        "the edited definition classified the head: {all:?}"
    );
}

#[tokio::test]
async fn a_definition_replaced_by_another_kind_takes_no_automatic_run() {
    let (_dir, st, app, ds) = served().await;
    put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
    ontology(&ds, "");
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    ticks(&st, &ds, &pending, t0, 0, 3, false).await;
    let queued = tracked(&pending);
    // the same name now registers an ordinary definition that anyone may submit to
    put_definitions(
        &app,
        json!({
            "classify": {"kind": "quads", "graphs": [TAXONOMY]},
            "collect": {"kind": "quads", "graphs": ["urn:g"]}
        }),
    )
    .await;
    ds.dataset
        .update("INSERT DATA { <urn:x> <urn:p> 1 }")
        .unwrap();
    ticks(&st, &ds, &pending, t0, 3, 8, false).await;
    let all = runs_of(&ds, "classify");
    assert_eq!(all.len(), 1, "no ordinary run was submitted: {all:?}");
    assert_eq!(all[0].id, queued);
}

#[tokio::test]
async fn two_setting_changes_between_ticks_classify_again() {
    let (_dir, st, app, ds) = served().await;
    // a definition without a graph publishes its checkpoint alone, so the head stays
    put_definitions(&app, json!({"classify": {"kind": "classify"}})).await;
    ontology(&ds, "");
    let head = ds.store.head_commit().seq;
    let a = json!({"enabled": true, "debounceSeconds": 1, "payload": {"elOnly": false}});
    let b = json!({"enabled": true, "debounceSeconds": 1, "payload": {"elOnly": true}});
    put_auto(&app, a.clone()).await;
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    ticks(&st, &ds, &pending, t0, 0, 6, true).await;
    assert_eq!(runs(&ds).len(), 1);
    // B and then A again, with no pass of the worker between them
    put_auto(&app, b).await;
    put_auto(&app, a).await;
    ticks(&st, &ds, &pending, t0, 6, 12, true).await;
    assert_eq!(ds.store.head_commit().seq, head, "no run made a commit");
    let all = runs(&ds);
    assert_eq!(all.len(), 2, "the last change ran: {all:?}");
    assert!(
        all.iter().all(|r| r.state == RunState::Succeeded),
        "{all:?}"
    );
    // a change of the timing alone keeps the activation
    put_auto(
        &app,
        json!({"enabled": true, "debounceSeconds": 2, "payload": {"elOnly": false}}),
    )
    .await;
    ticks(&st, &ds, &pending, t0, 12, 18, true).await;
    assert_eq!(runs(&ds).len(), 2, "the timing alone runs nothing");
    let (s, j) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/ontology-auto",
        Some(json!({"enabled": true, "activation": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
}

#[tokio::test]
async fn an_older_current_run_behind_fenced_runs_holds_the_tick_back() {
    let (_dir, st, app, ds) = served().await;
    put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
    ontology(&ds, "");
    let first = json!({
        "classify": {"kind": "classify", "graphs": [TAXONOMY]},
        "collect": {"kind": "quads", "graphs": ["urn:g"]}
    });
    let jobs = ds.dataset.jobs();
    let older = jobs
        .submit(
            &Submission::new("classify", J::Null, "older"),
            &Caller::builtin(),
        )
        .unwrap()
        .run;
    put_definitions(
        &app,
        json!({
            "classify": {"kind": "classify", "graphs": [TAXONOMY], "leaseMs": 120000},
            "collect": {"kind": "quads", "graphs": ["urn:g"]}
        }),
    )
    .await;
    let ds2 = ds.clone();
    tokio::task::spawn_blocking(move || {
        let jobs = ds2.dataset.jobs();
        for i in 0..256 {
            jobs.submit(
                &Submission::new("classify", J::Null, &format!("newer-{i}")),
                &Caller::builtin(),
            )
            .unwrap();
        }
    })
    .await
    .unwrap();
    // the first revision returns, and its older run is eligible again
    put_definitions(&app, first).await;
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    ticks(&st, &ds, &pending, Instant::now(), 0, 4, false).await;
    let all = runs_of(&ds, "classify");
    assert_eq!(
        all.len(),
        257,
        "the tick submitted no run beside the older one"
    );
    assert!(
        all.iter()
            .any(|r| r.id == older && r.state == RunState::Queued)
    );
}

#[tokio::test]
async fn auto_classify_status_preserves_stored_checkpoint_assertions() {
    let (_dir, _st, app, ds) = served().await;
    put_auto(&app, json!({"enabled": true})).await;
    let jobs = ds.dataset.jobs();
    let worker = Caller::builtin();
    for (i, assertions) in [None, Some(true), Some(false)].into_iter().enumerate() {
        ontology(&ds, &format!(":x{i} a :A ."));
        let commit = ds.store.head_commit().seq;
        let mut checkpoint = json!({
            "commit": commit,
            "elOnly": false,
            "complete": true,
            "consistency": "consistent",
            "classes": 5,
            "unsatisfiable": 0,
            "retained": true,
            "reused": false,
            "graph": TAXONOMY,
        });
        if let Some(assertions) = assertions {
            checkpoint["assertions"] = json!(assertions);
        }
        let submitted = jobs
            .submit(
                &Submission::new("classify", J::Null, &format!("checkpoint-{i}")),
                &worker,
            )
            .unwrap();
        let claimed = jobs.claim_builtin(&[], &worker).unwrap().unwrap();
        assert_eq!(claimed.run, submitted.run);
        let mut publication = Publication::new(Uuid::new_v4());
        publication.checkpoint = Some(checkpoint.to_string());
        jobs.publish(claimed.run, &claimed.token, &publication, &worker)
            .unwrap();
        let run = jobs.get(claimed.run, &worker).unwrap().unwrap();
        assert_eq!(run.state, RunState::Succeeded);

        let (status, body) = call(
            &app,
            "GET",
            "/api/v1/datasets/d/settings/ontology-auto",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["classified"], checkpoint);
    }
}

#[tokio::test]
async fn automatic_classification_skips_redundant_run_after_restart_when_kept_reloads() {
    for with_graph in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let def = if with_graph {
            json!({"classify": {"kind": "classify", "graphs": [TAXONOMY]}})
        } else {
            json!({"classify": {"kind": "classify"}})
        };
        let classified_commit = {
            let st = Arc::new(
                AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30))
                    .unwrap(),
            );
            st.attach("d", DbType::Persistent, None).unwrap();
            let app = router(st.clone());
            put_definitions(&app, def).await;
            put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
            let ds = st.get("d").unwrap();
            ontology(&ds, "");
            let commit_before_run = ds.store.head_commit().seq;
            let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
            ticks(&st, &ds, &pending, Instant::now(), 0, 4, true).await;
            let all = runs(&ds);
            assert_eq!(all.len(), 1, "initial automatic run completed");
            assert_eq!(all[0].state, RunState::Succeeded);
            commit_before_run
        };

        // Restart the server from the same directory with a fresh boot epoch and empty pending map.
        let st2 = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st2.attach("d", DbType::Persistent, None).unwrap();
        let app2 = router(st2.clone());
        let ds2 = st2.get("d").unwrap();
        let pending2 = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        ticks(&st2, &ds2, &pending2, Instant::now(), 0, 20, true).await;
        assert_eq!(
            runs(&ds2).len(),
            1,
            "with_graph={with_graph}: restart must not submit a redundant automatic run"
        );

        // Kept classification HTTP read serves immediately without reclassifying.
        let uri = if with_graph {
            format!(
                "/api/v1/datasets/d/ontology/classification?assertions=true&at=commit:{classified_commit}"
            )
        } else {
            "/api/v1/datasets/d/ontology/classification?assertions=true".to_string()
        };
        let (s, j) = call(&app2, "GET", &uri, None).await;
        assert_eq!(s, StatusCode::OK, "{j}");
        assert_eq!(j["status"], "available", "{j}");

        // A new data commit still triggers automatic classification normally.
        ontology(&ds2, ":D a owl:Class ; rdfs:subClassOf :C .");
        ticks(&st2, &ds2, &pending2, Instant::now(), 25, 30, true).await;
        assert_eq!(
            runs(&ds2).len(),
            2,
            "with_graph={with_graph}: new commit after restart triggers classification"
        );
    }
}

#[tokio::test]
async fn durable_and_automatic_classification_keeps_and_updates_assertions() {
    let (_dir, st, app, ds) = served().await;
    ontology(&ds, ":D a owl:Class . :A owl:disjointWith :D . :x a :A .");
    put_auto(
        &app,
        json!({"enabled": true, "debounceSeconds": 0, "payload": {"assertions": true}}),
    )
    .await;
    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    ticks(&st, &ds, &pending, t0, 0, 2, true).await;

    // First automatic run classifies with assertions=true, keeps the (true, false) slot,
    // and reports assertions=true & retained=true in its checkpoint.
    let (s, auto_status) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{auto_status}");
    assert_eq!(auto_status["classified"]["assertions"], true);
    assert_eq!(auto_status["classified"]["retained"], true);
    assert_eq!(auto_status["classified"]["consistency"], "consistent");
    assert_eq!(auto_status["classified"]["complete"], true);

    // Kept classification GET with assertions=true is available at the classified commit,
    // while terminology-only GET remains unavailable.
    let classified_commit = auto_status["classified"]["commit"].as_u64().unwrap();
    let (s_tbox, j_tbox) = call(
        &app,
        "GET",
        &format!("/api/v1/datasets/d/ontology/classification?at=commit:{classified_commit}"),
        None,
    )
    .await;
    assert_eq!(s_tbox, StatusCode::OK, "{j_tbox}");
    assert_eq!(j_tbox["status"], "unavailable");
    let (s_abox, j_abox) = call(
        &app,
        "GET",
        &format!("/api/v1/datasets/d/ontology/classification?assertions=true&at=commit:{classified_commit}"),
        None,
    )
    .await;
    assert_eq!(s_abox, StatusCode::OK, "{j_abox}");
    assert_eq!(j_abox["status"], "available");
    assert_eq!(j_abox["result"]["assertions"], true);
    assert_eq!(j_abox["outcome"]["consistency"], "consistent");

    // An assertion edit triggers automatic reclassification, detecting inconsistency.
    ds.dataset
        .update(
            "PREFIX : <http://ex.org/>
             INSERT DATA { :x a :D . }",
        )
        .unwrap();
    ticks(&st, &ds, &pending, t0, 3, 6, true).await;
    let (s2, auto_status2) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s2, StatusCode::OK, "{auto_status2}");
    assert_eq!(auto_status2["classified"]["assertions"], true);
    assert_eq!(auto_status2["classified"]["retained"], true);
    assert_eq!(auto_status2["classified"]["consistency"], "inconsistent");
}

#[tokio::test]
async fn automatic_classification_reclassifies_after_restart_if_persisted_file_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let ds_root = {
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.attach("d", DbType::Persistent, None).unwrap();
        let app = router(st.clone());
        put_definitions(&app, json!({"classify": {"kind": "classify"}})).await;
        put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
        let ds = st.get("d").unwrap();
        ontology(&ds, "");
        let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        ticks(&st, &ds, &pending, Instant::now(), 0, 4, true).await;
        assert_eq!(runs(&ds).len(), 1);
        ds.store.root().unwrap().to_path_buf()
    };

    // Remove the persisted kept classification before restart.
    let kept_file = ds_root
        .join("kept-classification")
        .join("assertions-default.bin");
    assert!(kept_file.is_file());
    std::fs::remove_file(&kept_file).unwrap();

    let st2 = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    st2.attach("d", DbType::Persistent, None).unwrap();
    let ds2 = st2.get("d").unwrap();
    let pending2 = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    ticks(&st2, &ds2, &pending2, Instant::now(), 0, 6, true).await;
    assert_eq!(
        runs(&ds2).len(),
        2,
        "missing persisted file must trigger automatic run to restore kept classification"
    );
    assert!(
        kept_file.is_file(),
        "reclassification restored persisted file"
    );
}

#[tokio::test]
async fn r1_p2_9_re_enabling_same_definition_and_payload_runs_again() {
    let (_dir, st, app, ds) = served().await;
    // Graphless definition so successful runs do not advance the RDF head commit.
    put_definitions(&app, json!({"classify": {"kind": "classify"}})).await;
    ontology(&ds, "");
    let head = ds.store.head_commit().seq;
    put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;

    let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let t0 = Instant::now();
    ticks(&st, &ds, &pending, t0, 0, 4, true).await;
    assert_eq!(runs(&ds).len(), 1, "initial activation ran once");
    assert_eq!(ds.store.head_commit().seq, head);

    // Disable automatic classification and run a tick so the in-memory `Pending` entry clears.
    let (s, j) = call(
        &app,
        "DELETE",
        "/api/v1/datasets/d/settings/ontology-auto",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    ticks(&st, &ds, &pending, t0, 10, 11, false).await;

    // Re-enable the exact same graphless definition and payload with an unchanged head.
    put_auto(&app, json!({"enabled": true, "debounceSeconds": 1})).await;
    ticks(&st, &ds, &pending, t0, 20, 24, true).await;
    assert_eq!(
        runs(&ds).len(),
        2,
        "re-enabling automatic classification must start a new activation run"
    );
}

#[tokio::test]
async fn r1_p2_9_payload_returning_to_earlier_value_across_restart_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    {
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.attach("d", DbType::Persistent, None).unwrap();
        let app = router(st.clone());
        put_definitions(&app, json!({"classify": {"kind": "classify"}})).await;
        let ds = st.get("d").unwrap();
        ontology(&ds, "");
        put_auto(
            &app,
            json!({"enabled": true, "debounceSeconds": 1, "payload": {"elOnly": false}}),
        )
        .await;
        let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        ticks(&st, &ds, &pending, Instant::now(), 0, 4, true).await;
        assert_eq!(runs(&ds).len(), 1);

        // Change payload away and back to the earlier value, minting a new durable activation,
        // before restarting the server.
        put_auto(
            &app,
            json!({"enabled": true, "debounceSeconds": 1, "payload": {"elOnly": true}}),
        )
        .await;
        put_auto(
            &app,
            json!({"enabled": true, "debounceSeconds": 1, "payload": {"elOnly": false}}),
        )
        .await;
    }

    let st2 = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    st2.attach("d", DbType::Persistent, None).unwrap();
    let ds2 = st2.get("d").unwrap();
    let pending2 = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    ticks(&st2, &ds2, &pending2, Instant::now(), 0, 6, true).await;
    assert_eq!(
        runs(&ds2).len(),
        2,
        "returning to an earlier payload across a restart must trigger a run for the new activation"
    );
}
