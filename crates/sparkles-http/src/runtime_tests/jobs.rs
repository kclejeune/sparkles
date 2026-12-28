//! Durable jobs over HTTP: the submission receipt and its `Location`, the claim's lease
//! token, publication with N-Quads, replay by operation id and the fencing of a finished
//! lease.

use crate::router;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use serde_json::{Value as J, json};
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    lease: Option<&str>,
    body: Option<J>,
) -> (StatusCode, J, Option<String>) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = lease {
        req = req.header(sparkles_runtime::jobs::LEASE_HEADER, t);
    }
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let location = res
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(J::Null),
        location,
    )
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn settings() -> J {
    json!({
        "format": 1, "profile": 1, "enabled": true,
        "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}}
    })
}

#[tokio::test]
async fn submit_claim_publish_and_fence_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("d", DbType::Persistent, None).unwrap();
    let app = router(state.clone());

    let (s, j, _) = call(&app, "GET", "/api/v1/datasets/d/settings/jobs", None, None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["settings"]["enabled"], false);
    let (s, j, _) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/jobs",
        None,
        Some(settings()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["control"], true);
    assert!(
        j["revisions"]["collect"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );

    // a newer request format is refused before anything is read
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(json!({"format": 2, "definition": "collect", "idempotencyKey": "k"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    assert_eq!(j["code"], "unsupported-format");

    let submission = json!({
        "definition": "collect", "payload": {"page": 1}, "idempotencyKey": "adv-1",
        "checkpoint": "start"
    });
    let (s, j, location) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(submission.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let run = j["run"].as_str().unwrap().to_string();
    assert_eq!(
        location.as_deref(),
        Some(format!("/api/v1/datasets/d/jobs/{run}").as_str())
    );
    assert_eq!(j["replayed"], false);
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(submission),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["replayed"], true);
    assert_eq!(j["run"], run);
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(json!({"definition": "collect", "payload": {"page": 2}, "idempotencyKey": "adv-1"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "idempotency-conflict");

    // the ledger is no graph, so the query, Graph Store and listing views have none
    // under the IRI the ledger graph once had (C26 §2.3)
    let ledger = "urn:x-sparkles:jobs:ledger";
    let ask = format!("ASK {{ GRAPH <{ledger}> {{ ?s ?p ?o }} }}");
    let (s, j, _) = call(
        &app,
        "GET",
        &format!("/d/query?query={}", enc(&ask)),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["boolean"], false);
    let (s, j, _) = call(
        &app,
        "GET",
        &format!(
            "/d/query?query={}",
            enc("SELECT ?g { GRAPH ?g { ?s ?p ?o } }")
        ),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["results"]["bindings"].as_array().unwrap().len(), 0);
    let (s, _, _) = call(
        &app,
        "GET",
        &format!("/d/data?graph={}", enc(ledger)),
        None,
        None,
    )
    .await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "a hidden graph answers as a missing one"
    );
    let (s, j, _) = call(
        &app,
        "GET",
        &format!("/api/v1/datasets/d/jobs/{run}"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["state"], "queued");
    assert_eq!(j["checkpoint"], "start");
    let (s, j, _) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/jobs?state=queued",
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["runs"].as_array().unwrap().len(), 1);
    // a static segment is never a run id, and an unknown id is not found
    let (s, _, _) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/jobs/not-a-uuid",
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(
        &app,
        "GET",
        &format!("/api/v1/datasets/d/jobs/{}", uuid::Uuid::new_v4()),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, j, _) = call(&app, "POST", "/api/v1/datasets/d/jobs/claim", None, None).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["run"], run);
    assert_eq!(j["payload"], json!({"page": 1}));
    assert_eq!(j["generation"], 1);
    let token = j["token"].as_str().unwrap().to_string();
    let version = j["version"].as_u64().unwrap();
    let (s, _, _) = call(&app, "POST", "/api/v1/datasets/d/jobs/claim", None, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "nothing else is eligible");
    // the inspection never shows the token or its verifier
    let (_, j, _) = call(
        &app,
        "GET",
        &format!("/api/v1/datasets/d/jobs/{run}"),
        None,
        None,
    )
    .await;
    assert_eq!(j["state"], "leased");
    assert!(j["attempt"].get("token").is_none());
    assert!(!j.to_string().contains(&token));

    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/renew"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{j}");
    assert_eq!(j["code"], "lease-missing");
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/renew"),
        Some(&token),
        Some(json!({"extendMs": 10000, "expectedVersion": version})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["version"], version + 1);
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/renew"),
        Some("wrong"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "lease-lost");

    let op = uuid::Uuid::new_v4().to_string();
    let publication = json!({
        "operation": op,
        "insert": ["<urn:s> <urn:p> \"v\" <urn:g> ."],
        "checkpoint": "page-1-done"
    });
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/publish"),
        Some(&token),
        Some(json!({
            "operation": op,
            "insert": ["<urn:s> <urn:p> \"v\" <urn:elsewhere> ."]
        })),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::FORBIDDEN,
        "a graph outside the definition: {j}"
    );
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/publish"),
        Some(&token),
        Some(publication.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["replayed"], false);
    let commit = j["commit"].as_u64().unwrap();
    let ds = state.get("d").unwrap();
    assert!(
        ds.dataset
            .ask("ASK { GRAPH <urn:g> { <urn:s> <urn:p> \"v\" } }")
            .unwrap()
    );
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/publish"),
        Some(&token),
        Some(publication),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["replayed"], true);
    assert_eq!(j["commit"], commit);
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/publish"),
        Some(&token),
        Some(json!({"operation": op, "insert": ["<urn:s2> <urn:p> \"v\" <urn:g> ."]})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "publication-conflict");
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/fail"),
        Some(&token),
        Some(json!({"transient": true, "reason": "late"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "lease-lost");
    let (_, j, _) = call(
        &app,
        "GET",
        &format!("/api/v1/datasets/d/jobs/{run}"),
        None,
        None,
    )
    .await;
    assert_eq!(j["state"], "succeeded");
    assert_eq!(j["checkpoint"], "page-1-done");
    assert_eq!(j["publication"]["commit"], commit);
    let (s, j, _) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/cancel"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "a terminal run is immutable: {j}");
    let (s, j, location) = call(
        &app,
        "POST",
        &format!("/api/v1/datasets/d/jobs/{run}/retry"),
        None,
        Some(json!({"idempotencyKey": "adv-1-again"})),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::CONFLICT,
        "only failed or cancelled runs retry: {j} {location:?}"
    );
}

/// The recovery route of a dataset that was not restored reports no recovery, and it
/// refuses to resume a run that no recovery paused (spec C26 §6 and §7.3).
#[tokio::test]
async fn the_recovery_route_resumes_only_paused_restored_work() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("d", DbType::Persistent, None).unwrap();
    let app = router(state.clone());
    let (s, j, _) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/jobs",
        None,
        Some(settings()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs/recover",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j, json!({"recovery": null, "resumed": []}));
    let body = json!({"definition": "collect", "idempotencyKey": "k1", "payload": {}});
    let (s, j, _) = call(&app, "POST", "/api/v1/datasets/d/jobs", None, Some(body)).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let run = j["run"].as_str().unwrap().to_string();
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs/recover",
        None,
        Some(json!({"resume": [run]})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    let (s, _, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs/recover",
        None,
        Some(json!({"resume": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// A clone copies the job records only when asked, and its recovery route releases them
/// (spec C26 §7.3).
#[tokio::test]
async fn a_clone_copies_job_records_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("d", DbType::Persistent, None).unwrap();
    let app = router(state.clone());
    let (s, j, _) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/jobs",
        None,
        Some(settings()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let body = json!({"definition": "collect", "idempotencyKey": "k1", "payload": {}});
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let run = j["run"].as_str().unwrap().to_string();

    let head = format!("commit:{}", state.get("d").unwrap().store.head_commit().seq);
    for refused in [
        json!({"name": "x", "jobs": "maybe"}),
        json!({"name": "x", "jobs": "copy", "at": head}),
        json!({"name": "x", "jobs": "copy", "graphs": ["default"]}),
        json!({"name": "x", "jobs": "copy", "inferences": "drop"}),
        json!({"name": "x", "jobs": "copy", "remote": {"url": "http://localhost/d"}}),
        json!({"name": "x", "jobs": true, "remote": {"url": "http://localhost/d"}}),
    ] {
        let (s, j, _) = call(
            &app,
            "POST",
            "/api/v1/datasets/d/clone",
            None,
            Some(refused),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    }
    // the query string asks for them as well as the body does
    let remote = json!({"name": "x", "remote": {"url": "http://localhost/d"}});
    let uri = "/api/v1/datasets/d/clone?jobs=copy";
    let (s, j, _) = call(&app, "POST", uri, None, Some(remote)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    assert!(j["error"].as_str().unwrap().contains("job records"), "{j}");

    let detail = |name: &'static str, body: J| {
        let app = app.clone();
        async move {
            let (s, j, _) = call(&app, "POST", "/api/v1/datasets/d/clone", None, Some(body)).await;
            assert_eq!(s, StatusCode::ACCEPTED, "{name}: {j}");
            let task = format!("/api/v1/server/tasks/{}", j["id"].as_str().unwrap());
            for _ in 0..3000 {
                let (_, j, _) = call(&app, "GET", &task, None, None).await;
                match j["state"].as_str() {
                    Some("done") => return j["detail"].clone(),
                    Some("failed" | "cancelled") => panic!("{name}: {j}"),
                    _ => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
            panic!("the clone {name} did not finish")
        }
    };
    let plain = detail("plain", json!({"name": "plain"})).await;
    assert!(plain.get("jobs").is_none(), "{plain}");
    for (name, body) in [
        ("disk", json!({"name": "disk", "jobs": "copy"})),
        (
            "memory",
            json!({"name": "memory", "type": "mem", "jobs": "copy"}),
        ),
    ] {
        let copied = detail(name, body).await;
        assert_eq!(
            copied["jobs"],
            json!({"runs": 1, "paused": 1, "deliveries": 0, "schedules": 0, "skipped": 0})
        );
    }

    // the repeated key finds the copied run, which waits for the recovery route
    let (s, j, _) = call(&app, "POST", "/api/v1/datasets/disk/jobs", None, Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(
        (&j["replayed"], &j["state"]),
        (&json!(true), &json!("paused"))
    );
    let copied = j["run"].as_str().unwrap().to_string();
    assert_ne!(copied, run);
    let recover = "/api/v1/datasets/disk/jobs/recover";
    let (s, j, _) = call(
        &app,
        "POST",
        recover,
        None,
        Some(json!({"resume": [copied]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["resumed"], json!([copied]));
    assert_eq!(j["recovery"]["ended"], true);
}

#[tokio::test]
async fn manages_recurring_jobs_and_redacts_outbox_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("d", DbType::Persistent, None).unwrap();
    let app = router(state.clone());
    let mut config = settings();
    config["profile"] = json!(2);
    config["destinations"] = json!({
        "sink": {"channel": "signed", "recipient": "urn:x-sparkles:principal:local", "definitions": ["collect"]}
    });
    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/v1/datasets/d/settings/jobs",
            None,
            Some(config)
        )
        .await
        .0,
        StatusCode::OK
    );

    let uri = "/api/v1/datasets/d/jobs/recurring/collector";
    let def = json!({"definition": {
        "definition": "collect",
        "principal": "urn:x-sparkles:principal:local",
        "schedule": {"kind": "interval", "everyMs": 1000}
    }});
    let (status, created, _) = call(&app, "PUT", uri, None, Some(def.clone())).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["updatedBy"], "urn:x-sparkles:principal:local");
    let (_, repeated, _) = call(&app, "PUT", uri, None, Some(def)).await;
    assert_eq!(created, repeated);
    let (_, paused, _) = call(&app, "POST", uri, None, Some(json!({"paused": true}))).await;
    assert_eq!(paused["paused"], true);
    let (_, list, _) = call(&app, "GET", "/api/v1/datasets/d/jobs/recurring", None, None).await;
    assert_eq!(list[0]["name"], "collector");
    assert_eq!(
        call(&app, "DELETE", uri, None, None).await.0,
        StatusCode::NO_CONTENT
    );

    let (status, job, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(json!({"definition": "collect", "idempotencyKey": "delivery"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{job}");
    let (_, claim, _) = call(&app, "POST", "/api/v1/datasets/d/jobs/claim", None, None).await;
    let publish = format!(
        "/api/v1/datasets/d/jobs/{}/publish",
        job["run"].as_str().unwrap()
    );
    let (status, receipt, _) = call(&app, "POST", &publish, claim["token"].as_str(), Some(json!({
        "operation": uuid::Uuid::new_v4(),
        "deliveries": [{"destination": "sink", "eventType": "collector.done", "schemaVersion": 1, "payload": {"message": "private value"}}]
    }))).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let (status, entries, _) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/jobs/deliveries",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(entries[0]["state"], "pending");
    assert!(entries[0].get("payload").is_none());
    assert!(!entries.to_string().contains("private value"));
    let (status, invalid, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs/deliveries/not-a-uuid",
        None,
        Some(json!({"discard": true})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["code"], "invalid-request");
    assert!(invalid["requestId"].is_string());
    let (_, minimum, _) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/jobs/deliveries?limit=0",
        None,
        None,
    )
    .await;
    assert_eq!(minimum, entries);
    let ds = state.get("d").unwrap();
    sparkles_runtime::jobs::dispatch_delivery(&state, "d", &ds.dataset.jobs()).unwrap();
    let (_, entries, _) = call(
        &app,
        "GET",
        "/api/v1/datasets/d/jobs/deliveries",
        None,
        None,
    )
    .await;
    assert_eq!(entries[0]["state"], "paused");
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn durable_work_routes_require_dataset_admin() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("auth.toml");
    let hash = sparkles_runtime::auth::hash_password_with("reader-pw", 8, 1, 1).unwrap();
    std::fs::write(&cfg, format!(
        "version = 1\n[[users]]\nname = \"reader\"\npassword = \"{hash}\"\ndatasets = {{ d = \"write\" }}\n"
    )).unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.auth = Some(Arc::new(
        sparkles_runtime::auth::Auth::open(&cfg, dir.path())
            .unwrap()
            .0,
    ));
    state.attach("d", DbType::Persistent, None).unwrap();
    let app = router(Arc::new(state));
    let credential = base64::engine::general_purpose::STANDARD.encode("reader:reader-pw");
    for (method, path) in [
        ("GET", "/api/v1/datasets/d/jobs/deliveries"),
        ("GET", "/api/v1/datasets/d/jobs/recurring"),
        ("PUT", "/api/v1/datasets/d/jobs/recurring/name"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Basic {credential}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn scoped_token_and_token_session_cannot_upgrade_to_durable_authority() {
    use axum::http::{HeaderMap, header};
    use base64::Engine as _;
    use sparkles::jobs::{DeliveryInput, Publication, Settings, Submission};
    use sparkles_runtime::auth::Scheme;

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("auth.toml");
    let hash = sparkles_runtime::auth::hash_password_with("worker-pw", 8, 1, 1).unwrap();
    std::fs::write(&cfg, format!(
        "version = 1\n[session]\ntoken_login = true\n[[users]]\nname = \"worker\"\npassword = \"{hash}\"\ndatasets = {{ d = \"write\" }}\n"
    )).unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let auth = Arc::new(
        sparkles_runtime::auth::Auth::open(&cfg, dir.path())
            .unwrap()
            .0,
    );
    state.auth = Some(auth.clone());
    state.attach("d", DbType::Persistent, None).unwrap();
    let state = Arc::new(state);
    let app = router(state.clone());
    let basic = base64::engine::general_purpose::STANDARD.encode("worker:worker-pw");
    let mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/tokens")
                .header(header::AUTHORIZATION, format!("Basic {basic}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "scoped", "datasets": {"d": "write"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mint.status(), StatusCode::CREATED);
    let body: J = serde_json::from_slice(
        &axum::body::to_bytes(mint.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let id = body["id"].as_str().unwrap();
    let token = body["token"].as_str().unwrap();
    let p = auth
        .token_principal(&auth.policy(), token, Scheme::Bearer)
        .unwrap()
        .with_guard(state.graphrag_guard.clone(), state.access_epoch());
    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"token": token}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::NO_CONTENT);
    let mut headers = HeaderMap::new();
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let session = auth
        .authenticate(&headers, None, None, None, None, None)
        .await
        .unwrap()
        .principal;
    assert_eq!(session.scheme, Scheme::Session);

    let jobs = state.get("d").unwrap().dataset.jobs();
    let mut config = settings();
    config["profile"] = json!(2);
    config["definitions"]["collect"]["concurrency"] = json!(2);
    let owner_iri = "urn:x-sparkles:principal:user:worker";
    config["definitions"]["collect"]["submitters"] = json!([owner_iri]);
    config["definitions"]["collect"]["workers"] = json!([owner_iri]);
    config["destinations"] = json!({
        "sink": {"channel": "hook", "recipient": "urn:x-sparkles:principal:user:worker", "definitions": ["collect"]}
    });
    jobs.configure(&serde_json::from_value::<Settings>(config).unwrap())
        .unwrap();
    let c = sparkles_runtime::jobs::caller(&state, "d", &p);
    assert_eq!(c.principal.as_str(), owner_iri);
    assert_eq!(
        sparkles_runtime::jobs::caller(&state, "d", &session).principal,
        c.principal
    );
    assert!(!sparkles_runtime::jobs::has_durable_identity(&p));
    assert!(!sparkles_runtime::jobs::has_durable_identity(&session));

    let run = jobs
        .submit(&Submission::new("collect", J::Null, "owner-run"), &c)
        .unwrap();
    let lease = jobs.claim(&[], &c).unwrap().unwrap();
    let mut publication = Publication::new(uuid::Uuid::new_v4());
    publication.deliveries.push(DeliveryInput {
        destination: "sink".into(),
        event_type: "collection.changed".into(),
        schema_version: 1,
        payload: json!({"scope": "token"}),
        stream: None,
    });
    for credential in [&p, &session] {
        assert!(matches!(
            jobs.publish_with_delivery_fence(
                run.run,
                &lease.token,
                &publication,
                &c,
                &sparkles_runtime::jobs::delivery_read_access(credential, "d"),
                |submitter| sparkles_runtime::jobs::publication_authority(
                    &state, "d", credential, true, submitter
                ),
            ),
            Err(sparkles::Error::NotPermitted(_))
        ));
    }

    let request = || {
        Request::builder()
            .method("POST")
            .uri("/api/v1/datasets/d/jobs")
            .header(header::CONTENT_TYPE, "application/json")
    };
    let submission =
        || Body::from(json!({"definition": "collect", "idempotencyKey": "token-run"}).to_string());
    let submitted = app
        .clone()
        .oneshot(
            request()
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(submission())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(submitted.status(), StatusCode::ACCEPTED);
    let location = submitted.headers()[header::LOCATION].clone();
    let replay = app
        .oneshot(
            request()
                .header(header::AUTHORIZATION, format!("Basic {basic}"))
                .body(submission())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(replay.headers()[header::LOCATION], location);

    let owner = auth.user_principal("worker").unwrap();
    let owner_caller = sparkles_runtime::jobs::caller(&state, "d", &owner);
    let owner_lease = jobs.claim(&[], &owner_caller).unwrap().unwrap();
    assert_eq!(
        location,
        format!("/api/v1/datasets/d/jobs/{}", owner_lease.run).as_str()
    );
    assert!(jobs.get(owner_lease.run, &owner_caller).unwrap().is_some());
    assert_eq!(auth.tokens.remove(&[id.to_owned()]).unwrap(), 1);
    assert!(
        auth.user_principal("worker")
            .unwrap()
            .can("d", sparkles_runtime::auth::Level::Write)
    );
    assert!(matches!(
        jobs.publish_with_delivery_fence(
            owner_lease.run,
            &owner_lease.token,
            &publication,
            &owner_caller,
            &sparkles_runtime::jobs::delivery_read_access(&owner, "d"),
            |submitter| sparkles_runtime::jobs::publication_authority(
                &state, "d", &owner, true, submitter
            ),
        ),
        Err(sparkles::Error::NotPermitted(_))
    ));
    publication.deliveries.clear();
    let error = jobs
        .publish_with_delivery_fence(
            run.run,
            &lease.token,
            &publication,
            &c,
            &sparkles_runtime::jobs::delivery_read_access(&p, "d"),
            |submitter| {
                sparkles_runtime::jobs::publication_authority(&state, "d", &p, false, submitter)
            },
        )
        .unwrap_err();
    assert_eq!(error.code(), "authority-changed");
    assert_eq!(
        jobs.get(run.run, &c).unwrap().unwrap().state,
        sparkles::jobs::State::Leased
    );
    assert!(
        jobs.deliveries(None, 1, &sparkles::jobs::Caller::admin(c.principal))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn external_principals_cannot_authorize_durable_publication() {
    use sparkles_runtime::auth::{Kind, Principal};

    let dir = tempfile::tempdir().unwrap();
    let state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let mut principal = Principal::local();
    for kind in [Kind::Oidc, Kind::Proxy] {
        principal.kind = kind;
        assert!(matches!(
            sparkles_runtime::jobs::publication_authority(&state, "d", &principal, true, None),
            Err(sparkles::Error::NotPermitted(_))
        ));
        assert!(
            sparkles_runtime::jobs::publication_authority(&state, "d", &principal, false, None)
                .is_ok()
        );
    }
}

#[cfg(feature = "auth")]
mod submitter {
    use super::*;
    use crate::auth_test_support::{
        AuthServer, Fixture, b, call, call_from, config_text, default_app_state, get_as,
        open_state_with, post_json_user,
    };
    use sparkles_runtime::auth::{Endpoint, Peer};

    const JOBS: &str = "/api/v1/datasets/wiki/jobs";

    fn server() -> AuthServer {
        let s = AuthServer::build(
            Fixture {
                extra: r#"
[proxy]
preset = "authelia"
trusted = ["127.0.0.1/32"]
"#
                .into(),
                ..Default::default()
            },
            |dir, cfg, f| {
                open_state_with(
                    dir,
                    cfg,
                    f,
                    |d| default_app_state(d, StoreOptions::default()),
                    |_, _| {},
                    router,
                )
            },
        );
        let mut config = settings();
        config["maxQueued"] = json!(1);
        s.state
            .get("wiki")
            .unwrap()
            .dataset
            .jobs()
            .configure(&serde_json::from_value(config).unwrap())
            .unwrap();
        s
    }

    async fn submit_as(s: &AuthServer, user: &str, key: &str) -> String {
        let body = json!({"definition":"collect", "idempotencyKey":key});
        let r = post_json_user(&s.app, user, JOBS, &body.to_string()).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        r.header("location")
    }

    #[tokio::test]
    async fn a_proxy_with_write_access_cannot_submit_or_retry() {
        let s = server();
        let peer = || Peer::Tcp("127.0.0.1:40000".parse().unwrap());
        let mut headers = vec![
            ("remote-user", "dave"),
            ("remote-groups", "sparkles,kg-editors"),
        ];
        let who = call_from(&s.app, peer(), "GET", "/api/v1/auth/me", &headers, "")
            .await
            .json();
        assert_eq!(who["principal"]["kind"], "proxy");
        assert_eq!(who["datasets"]["wiki"], "write");
        headers.push(("x-sparkles-csrf", who["csrfToken"].as_str().unwrap()));
        headers.push(("content-type", "application/json"));
        let location = submit_as(&s, "bob", "cancel").await;
        let cancelled = post_json_user(&s.app, "bob", &format!("{location}/cancel"), "").await;
        assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
        for (uri, body) in [
            (
                JOBS.to_owned(),
                json!({"definition":"collect","idempotencyKey":"submit"}),
            ),
            (
                format!("{location}/retry"),
                json!({"idempotencyKey":"retry"}),
            ),
        ] {
            let r = call_from(&s.app, peer(), "POST", &uri, &headers, &body.to_string()).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
            assert_eq!(r.json()["code"], "not-permitted");
            assert!(
                r.json()["error"]
                    .as_str()
                    .unwrap()
                    .contains("resolve the submitter")
            );
        }
        submit_as(&s, "bob", "still-free").await;
    }

    fn reload(s: &AuthServer, protected: bool) {
        if protected {
            // Reading lifts the protection everywhere. Writing never lifts it.
            let policy = config_text(&s.fixture).replace(
                "[[users]]\nname = \"carol\"",
                r#"
[[users.grants]]
dataset = "wiki"
level = "read"
lifts = ["secret"]

[[protections]]
name = "secret"
dataset = "wiki"
predicates = ["urn:secret"]

[[users]]
name = "carol""#,
            );
            std::fs::write(&s.config, policy).unwrap();
        } else {
            s.write_config(&Fixture {
                bob_wiki: false,
                ..s.fixture.clone()
            });
        }
        s.auth().reload().unwrap();
        let p = s.auth().user_principal("bob").unwrap();
        if protected {
            let view = p.view("wiki", Endpoint::Update).unwrap();
            assert!(view.writable_iri("urn:g"));
            assert!(!view.hides_triples());
            assert!(view.triples.is_some());
        } else {
            assert!(!p.can_at(
                "wiki",
                Endpoint::Update,
                sparkles_runtime::auth::Level::Write
            ));
        }
    }

    async fn denied_at_claim_and_publish(protected: bool) {
        let s = server();
        let location = submit_as(&s, "bob", "before-claim").await;
        reload(&s, protected);
        let r = post_json_user(&s.app, "carol", "/api/v1/datasets/wiki/jobs/claim", "{}").await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        let run = get_as(&s.app, &location, Some(&b("carol"))).await.json();
        assert_eq!(run["state"], "failed", "{run}");
        assert_eq!(run["attempts"], 0);
        assert!(run["reason"].as_str().unwrap().contains("submitter"));

        // The failed run no longer consumes the single waiting slot.
        s.write_config(&s.fixture);
        s.auth().reload().unwrap();
        let location = submit_as(&s, "bob", "before-publish").await;
        let r = post_json_user(&s.app, "carol", "/api/v1/datasets/wiki/jobs/claim", "{}").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let lease = r.json();
        reload(&s, protected);
        let body = json!({
            "operation":uuid::Uuid::new_v4(),
            "insert":["<urn:s> <urn:secret> <urn:o> <urn:g> ."]
        });
        let r = call(
            &s.app,
            "POST",
            &format!("{location}/publish"),
            &[
                ("authorization", &b("carol")),
                ("content-type", "application/json"),
                (
                    sparkles_runtime::jobs::LEASE_HEADER,
                    lease["token"].as_str().unwrap(),
                ),
            ],
            &body.to_string(),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
        assert!(r.text().contains("submitter"), "{}", r.text());
        let run = get_as(&s.app, &location, Some(&b("carol"))).await.json();
        assert_eq!(run["state"], "leased", "{run}");
        assert!(
            !s.state
                .get("wiki")
                .unwrap()
                .dataset
                .ask("ASK { GRAPH <urn:g> { <urn:s> <urn:secret> <urn:o> } }")
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_revoked_grant_fails_queued_work_and_blocks_publication() {
        denied_at_claim_and_publish(false).await;
    }

    #[tokio::test]
    async fn write_only_triple_protections_block_claim_and_publication() {
        denied_at_claim_and_publish(true).await;
    }
}

fn reopen(dir: &tempfile::TempDir) -> (Arc<AppState>, Router) {
    let st = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let app = router(st.clone());
    (st, app)
}

async fn leased_run(dir: &tempfile::TempDir, submission: &J) -> (Arc<AppState>, Router, J) {
    let (st, app) = reopen(dir);
    st.create("d", DbType::Persistent).unwrap();
    let (s, j, _) = call(
        &app,
        "PUT",
        "/api/v1/datasets/d/settings/jobs",
        None,
        Some(settings()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let (s, j, _) = call(
        &app,
        "POST",
        "/api/v1/datasets/d/jobs",
        None,
        Some(submission.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{j}");
    let (s, lease, _) = call(&app, "POST", "/api/v1/datasets/d/jobs/claim", None, None).await;
    assert_eq!(s, StatusCode::OK, "{lease}");
    assert_eq!(lease["run"], j["run"]);
    (st, app, lease)
}

#[tokio::test]
async fn restart_interrupts_a_live_lease_once_and_fences_the_old_worker() {
    let dir = tempfile::tempdir().unwrap();
    let submission = json!({"definition":"collect", "idempotencyKey":"first", "payload":{}});
    let lease = {
        let (_st, _app, lease) = leased_run(&dir, &submission).await;
        lease
    };
    let path = format!("/api/v1/datasets/d/jobs/{}", lease["run"].as_str().unwrap());
    let (st, app) = reopen(&dir);
    // The first lease operation installs the new boot epoch. No expiry timer is needed.
    let token = lease["token"].as_str().unwrap();
    let (s, j, _) = call(&app, "POST", &format!("{path}/renew"), Some(token), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{j}");
    assert_eq!(j["code"], "lease-lost");
    let (_, interrupted, _) = call(&app, "GET", &path, None, None).await;
    assert_eq!(interrupted["state"], "retry-wait", "{interrupted}");
    assert_eq!(interrupted["attempt"]["state"], "interrupted");
    assert_eq!(
        interrupted["version"],
        lease["version"].as_u64().unwrap() + 1
    );
    let (s, cancelled, _) = call(&app, "POST", &format!("{path}/cancel"), None, None).await;
    assert_eq!(s, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["state"], "cancelled");
    drop((app, st));

    let (_st, app) = reopen(&dir);
    let next = json!({"definition":"collect", "idempotencyKey":"next", "payload":{}});
    let (s, receipt, _) = call(&app, "POST", "/api/v1/datasets/d/jobs", None, Some(next)).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{receipt}");
    let (s, claim, _) = call(&app, "POST", "/api/v1/datasets/d/jobs/claim", None, None).await;
    assert_eq!(s, StatusCode::OK, "{claim}");
    assert_eq!(claim["run"], receipt["run"]);
    let next = format!(
        "/api/v1/datasets/d/jobs/{}/cancel",
        claim["run"].as_str().unwrap()
    );
    assert_eq!(
        call(&app, "POST", &next, None, None).await.0,
        StatusCode::OK
    );
    assert_eq!(call(&app, "GET", &path, None, None).await.1, cancelled);
}

#[tokio::test]
async fn replay_cancel_inspect_and_publish_agree_on_one_durable_result() {
    let dir = tempfile::tempdir().unwrap();
    let submission = json!({"definition":"collect", "idempotencyKey":"race", "payload":{}});
    let (st, app, lease) = leased_run(&dir, &submission).await;
    let run = lease["run"].as_str().unwrap();
    let path = format!("/api/v1/datasets/d/jobs/{run}");
    let cancel = format!("{path}/cancel");
    let publish = format!("{path}/publish");
    let token = lease["token"].as_str().unwrap();
    let output = json!({
        "operation": uuid::Uuid::new_v4(),
        "insert": ["<urn:s> <urn:p> <urn:o> <urn:g> ."]
    });
    // Hold each handler on its own blocking thread until all five have arrived.
    // The read may see either side of the one winning terminal transition.
    use sparkles_runtime::http::probe::{CURRENT, Gate, Probe};
    let gates: [Arc<Gate>; 5] = std::array::from_fn(|_| Arc::default());
    let probe = |i: usize| Probe {
        blocking: Some(gates[i].clone()),
        ..Default::default()
    };
    let rendezvous = async {
        for gate in &gates {
            gate.entered.notified().await;
        }
        for gate in &gates {
            gate.release();
        }
    };
    let (replay, first, second, read, write, ()) = tokio::join!(
        CURRENT.scope(
            probe(0),
            call(
                &app,
                "POST",
                "/api/v1/datasets/d/jobs",
                None,
                Some(submission)
            )
        ),
        CURRENT.scope(probe(1), call(&app, "POST", &cancel, None, None)),
        CURRENT.scope(probe(2), call(&app, "POST", &cancel, None, None)),
        CURRENT.scope(probe(3), call(&app, "GET", &path, None, None)),
        CURRENT.scope(
            probe(4),
            call(&app, "POST", &publish, Some(token), Some(output))
        ),
        async {
            tokio::time::timeout(Duration::from_secs(10), rendezvous)
                .await
                .expect("not all job requests reached the blocking pool")
        },
    );
    assert!(
        gates
            .iter()
            .all(|gate| !gate.timed_out.load(std::sync::atomic::Ordering::Relaxed))
    );
    assert_eq!(replay.0, StatusCode::OK, "{replay:?}");
    assert_eq!(replay.1["run"], run);
    assert_eq!(replay.1["replayed"], true);
    let mut results = [first.0, second.0, write.0];
    results.sort();
    assert_eq!(
        results,
        [StatusCode::OK, StatusCode::CONFLICT, StatusCode::CONFLICT]
    );
    let published = write.0 == StatusCode::OK;
    let (s, result, _) = call(&app, "GET", &path, None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        result["state"],
        if published { "succeeded" } else { "cancelled" }
    );
    assert_eq!(result["version"], lease["version"].as_u64().unwrap() + 1);
    assert_eq!(read.0, StatusCode::OK);
    assert!(
        read.1 == result || (read.1["state"] == "leased" && read.1["version"] == lease["version"])
    );
    drop((app, st));

    let (st, app) = reopen(&dir);
    let (_, list, _) = call(&app, "GET", "/api/v1/datasets/d/jobs", None, None).await;
    assert_eq!(list["runs"], json!([result]));
    assert_eq!(
        st.get("d")
            .unwrap()
            .dataset
            .ask("ASK { GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> } }")
            .unwrap(),
        published
    );
}
