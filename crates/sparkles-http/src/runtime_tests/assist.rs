use axum::body::Body;
use axum::http::Request;
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sparkles_runtime::assist::*;
use sparkles_runtime::state::AppState;
use std::sync::Arc;
use tower::ServiceExt;

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let s = res.status();
    let b = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn json_req(method: &str, uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_settings_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(
        AppState::new(
            dir.path(),
            sparkles::store::StoreOptions::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap(),
    );
    let ds = st
        .create("org", sparkles_runtime::state::DbType::Persistent)
        .unwrap();
    let app = crate::router(st.clone());
    let (s, v) = send(
        &app,
        Request::get("/api/v1/datasets/org/settings/memory")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["effective"], json!({"agentGraphs": [], "agents": {}}));
    let set = json!({
        "agentGraphs": ["https://example.org/memory/agents/*"],
        "consolidatedGraph": "https://example.org/memory/consolidated",
        "agents": {"agent-7": {"conversationFacts": "immediate"}}
    });
    let (s, v) = send(
        &app,
        json_req("PUT", "/api/v1/datasets/org/settings/memory", set.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["effective"], set);
    let (legacy_s, _) = send(&app, json_req("PUT", "/$/memory/org", set.clone())).await;
    assert_eq!(legacy_s, StatusCode::NOT_FOUND);
    assert!(ds.store.root().unwrap().join(MEMORY_FILE).exists());
    let m = memory_settings(&st, &ds);
    assert!(m.is_agent_graph("https://example.org/memory/agents/agent-7/sessions/s1"));
    assert!(!m.is_agent_graph("https://example.org/hr"));
    for bad in [
        json!({"agentGraphs": ["not an iri"]}),
        json!({"agentGraphs": [], "unknown": 1}),
        json!({"agentGraphs": ["https://x.example/*"], "consolidatedGraph": "https://x.example/c"}),
        json!({"agents": {"a": {"conversationFacts": "later"}}}),
        json!({"agents": {"a": {"sparqlUpdates": "later"}}}),
        json!({"redaction": {"personal": ["ssn"]}}),
        json!({"redaction": {"entropy": {"minLength": 4}}}),
        json!({"redaction": {"entropy": {"minLength": 1025}}}),
        json!({"redaction": {"entropy": {"minBitsPerChar": -0.1}}}),
        json!({"redaction": {"entropy": {"minBitsPerChar": 9.0}}}),
        json!({"redaction": {"allow": ["[invalid"]}}),
        json!({"redaction": {"serverIngest": "ignore"}}),
    ] {
        let (s, _) = send(
            &app,
            json_req("PUT", "/api/v1/datasets/org/settings/memory", bad.clone()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Without `redaction`, memory.json stays at format 1 for older releases.
    let disk: Value =
        serde_json::from_slice(&std::fs::read(ds.store.root().unwrap().join(MEMORY_FILE)).unwrap())
            .unwrap();
    assert_eq!(disk["format"], 1, "{disk}");
    // With `redaction`, memory.json stamps format 4.
    let with_red = json!({
        "agentGraphs": ["https://example.org/memory/agents/*"],
        "redaction": {
            "patterns": [{"name": "acme-id", "regex": "ACME-[0-9]{6}"}],
            "entropy": {"minLength": 20, "minBitsPerChar": 4.0},
            "personal": ["email", "iban"],
            "allow": ["ACME-000000"],
            "knownValues": true,
            "everywhere": true,
            "serverIngest": "refuse"
        }
    });
    let (s, v) = send(
        &app,
        json_req("PUT", "/api/v1/datasets/org/settings/memory", with_red),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["effective"]["redaction"]["serverIngest"], "refuse", "{v}");
    let disk: Value =
        serde_json::from_slice(&std::fs::read(ds.store.root().unwrap().join(MEMORY_FILE)).unwrap())
            .unwrap();
    assert_eq!(disk["format"], 4, "{disk}");
    // With `sparqlUpdates: "review"`, memory.json stamps format 5.
    let with_review_updates = json!({
        "agents": {"agent-7": {"sparqlUpdates": "review"}}
    });
    let (s, v) = send(
        &app,
        json_req(
            "PUT",
            "/api/v1/datasets/org/settings/memory",
            with_review_updates,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v["effective"]["agents"]["agent-7"]["sparqlUpdates"], "review",
        "{v}"
    );
    let disk: Value =
        serde_json::from_slice(&std::fs::read(ds.store.root().unwrap().join(MEMORY_FILE)).unwrap())
            .unwrap();
    assert_eq!(disk["format"], 5, "{disk}");
    for entropy in [
        json!({"minLength": 8, "minBitsPerChar": 8.0}),
        json!({"minLength": 1024, "minBitsPerChar": 0.0}),
    ] {
        let (s, v) = send(
            &app,
            json_req(
                "PUT",
                "/api/v1/datasets/org/settings/memory",
                json!({
                    "redaction": { "entropy": entropy }
                }),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["effective"]["redaction"]["entropy"], entropy, "{v}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn suggestions() {
    let st = Arc::new(AppState::standalone(
        sparkles::store::StoreOptions::default(),
        std::time::Duration::from_secs(30),
    ));
    st.attach("org", sparkles_runtime::state::DbType::Mem, None)
        .unwrap();
    let app = crate::router(st.clone());
    let q = "SELECT ?p WHERE { ?p ?q ?o }";
    let (s, v) = send(
        &app,
        json_req(
            "POST",
            "/api/v1/datasets/org/query-suggestions",
            json!({"question": "Who is on the payments team?", "query": q}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["by"], "local");
    let id = v["id"].as_str().unwrap().to_string();
    let (s, v) = send(
        &app,
        json_req(
            "POST",
            "/api/v1/datasets/org/query-suggestions",
            json!({"question": "x", "query": "INSERT DATA { <urn:a> <urn:b> <urn:c> }"}),
        ),
    )
    .await;
    assert_eq!(
        (s, v["code"].clone()),
        (StatusCode::BAD_REQUEST, json!("not-a-query"))
    );
    let (s, _) = send(
        &app,
        json_req(
            "POST",
            "/api/v1/datasets/org/query-suggestions",
            json!({"question": "", "query": q}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = send(
        &app,
        Request::get("/api/v1/datasets/org/query-suggestions")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v["suggestions"][0]["question"],
        "Who is on the payments team?"
    );
    let (s, _) = send(
        &app,
        Request::delete(format!("/api/v1/datasets/org/query-suggestions?id={id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = send(
        &app,
        Request::delete(format!("/api/v1/datasets/org/query-suggestions?id={id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // the cap
    let ds = st.get("org").unwrap();
    let many: Vec<Suggestion> = (0..MAX_SUGGESTIONS)
        .map(|i| Suggestion {
            id: format!("{i}"),
            question: "q".into(),
            query: q.into(),
            explanation: None,
            by: "x".into(),
            at: "2026-10-09T00:00:00Z".into(),
        })
        .collect();
    store_suggestions(&st, &ds, &many).unwrap();
    let (s, v) = send(
        &app,
        json_req(
            "POST",
            "/api/v1/datasets/org/query-suggestions",
            json!({"question": "q", "query": q}),
        ),
    )
    .await;
    assert_eq!(
        (s, v["code"].clone()),
        (StatusCode::CONFLICT, json!("too-many-suggestions"))
    );
}
