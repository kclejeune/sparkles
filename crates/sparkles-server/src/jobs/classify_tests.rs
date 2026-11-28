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

#[cfg(feature = "auth")]
#[tokio::test]
async fn a_classify_run_needs_a_submitter_who_reads_every_graph() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("auth.toml");
    let hash = crate::auth::hash_password_with("pw", 8, 1, 1).unwrap();
    std::fs::write(
        &cfg,
        format!(
            "version = 1\n\
             [[users]]\nname = \"full\"\npassword = \"{hash}\"\n\
             [[users.grants]]\ndataset = \"d\"\nlevel = \"write\"\n\
             [[users]]\nname = \"narrow\"\npassword = \"{hash}\"\n\
             [[users.grants]]\ndataset = \"d\"\nlevel = \"write\"\ngraphs = [\"urn:open\"]\n"
        ),
    )
    .unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.auth = Some(Arc::new(
        crate::auth::Auth::open(&cfg, dir.path()).unwrap().0,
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
    let (s, j) = as_user("narrow", "POST", "/$/jobs/d", Some(submission("n"))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
    let (s, j) = as_user("full", "POST", "/$/jobs/d", Some(submission("f"))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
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
        run_once(&st2, &ds2, &AtomicBool::new(false));
        run_once(&st2, &ds2, &AtomicBool::new(false));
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
    let full = all.iter().find(|r| r.id != ghost_run).unwrap();
    assert_eq!(full.state, RunState::Succeeded, "{full:?}");
    // a reader of some graphs sees the setting without the payload or the counts
    let setting = AutoSetting {
        definition: "classify".into(),
        payload: json!({"graph": ["urn:private"]}),
        debounce_seconds: None,
        max_delay_seconds: None,
    };
    crate::assist::write_file(&st, &ds, FILE, &serde_json::to_value(&setting).unwrap()).unwrap();
    let (s, j) = as_user("narrow", "GET", "/$/ontology/d/auto", None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["enabled"], true);
    assert!(
        j.get("payload").is_none() && j.get("classified").is_none(),
        "{j}"
    );
    let (s, j) = as_user("full", "GET", "/$/ontology/d/auto", None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["payload"]["graph"][0], "urn:private");
    assert!(j["classified"]["commit"].is_u64(), "{j}");
}
