//! Integration tests for Ontology Workbench real-time co-editing (spec U12, item 629):
//! presence lifecycle and TTL, SSE broadcast and shutdown drain, concurrent non-conflicting
//! axiom merge, deterministic conflict refusal, memory/connection bounds, and auth/grant
//! isolation.

use super::*;
use crate::router;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::obs::Phase;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const DATA: &str = "@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology ; rdfs:label \"Teaching\" .
:Professor a owl:Class ; rdfs:label \"Professor\"@en .
:Course a owl:Class .
:Person a owl:Class .
:Student a owl:Class .
:Professor rdfs:subClassOf :Person .
";

struct TestServer {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server() -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let ds = state.attach("t", DbType::Persistent, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    TestServer {
        _dir: dir,
        state,
        app,
    }
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, J) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "invalid JSON ({status}): {e}: {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, json)
}

async fn next_sse_chunk(body: &mut Body) -> Option<String> {
    let frame = tokio::time::timeout(Duration::from_secs(3), body.frame())
        .await
        .expect("timed out waiting for SSE frame")?;
    let data = frame.ok()?.into_data().ok()?;
    Some(String::from_utf8_lossy(&data).into_owned())
}

#[tokio::test]
async fn presence_join_heartbeat_leave_and_ttl_expiry() {
    let s = server();
    s.state.coedit.set_limits(CoeditLimits {
        presence_ttl: Duration::from_millis(60),
        ..Default::default()
    });
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    // Join as two editors
    let (st, j1) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({
            "entity": entity,
            "sessionId": "sess-a",
            "displayName": "Alice",
            "mode": "editing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{j1}");
    assert_eq!(j1["editors"].as_array().unwrap().len(), 1);
    assert_eq!(j1["editors"][0]["displayName"], "Alice");
    assert_eq!(j1["editors"][0]["mode"], "editing");

    let (st, j2) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({
            "entity": entity,
            "sessionId": "sess-b",
            "displayName": "Bob",
            "mode": "viewing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{j2}");
    assert_eq!(j2["editors"].as_array().unwrap().len(), 2);

    // Explicit leave removes only sess-b
    let (st, jl) = send(
        &s.app,
        "DELETE",
        &format!(
            "/api/v1/datasets/t/ontology/coedit/presence?entity={enc_entity}&sessionId=sess-b"
        ),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jl}");
    assert_eq!(jl["removed"], true);
    assert_eq!(jl["editors"].as_array().unwrap().len(), 1);
    assert_eq!(jl["editors"][0]["sessionId"], "sess-a");

    // Wait past TTL and verify sess-a expires and room is cleaned up
    tokio::time::sleep(Duration::from_millis(80)).await;
    let (st, jg) = send(
        &s.app,
        "GET",
        &format!("/api/v1/datasets/t/ontology/coedit/presence?entity={enc_entity}"),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jg}");
    assert_eq!(jg["editors"].as_array().unwrap().len(), 0);
    assert_eq!(s.state.coedit.stats(), (0, 0, 0));
}

#[tokio::test]
async fn sse_stream_delivers_presence_deltas_and_drains_cleanly() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    // Join session bound to SSE stream
    let (st, _) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({
            "entity": entity,
            "sessionId": "stream-owner",
            "displayName": "Alice",
            "mode": "viewing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let res = s
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/datasets/t/ontology/coedit/stream?entity={enc_entity}&sessionId=stream-owner"
                ))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body();

    // 1. Initial presence snapshot
    let first = next_sse_chunk(&mut body).await.expect("initial presence");
    assert!(first.contains("event: presence"), "{first}");
    assert!(first.contains("\"action\":\"snapshot\""), "{first}");
    assert!(first.contains("Alice"), "{first}");

    // 2. Another editor joins -> presence event delivered
    let (st, _) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({
            "entity": entity,
            "sessionId": "sess-bob",
            "displayName": "Bob",
            "mode": "editing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let second = next_sse_chunk(&mut body).await.expect("join event");
    assert!(second.contains("event: presence"), "{second}");
    assert!(second.contains("\"action\":\"join\""), "{second}");
    assert!(second.contains("Bob"), "{second}");

    // 3. Commit an edit touching :Professor -> delta event delivered
    let (st, edit_resp) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "add": [
                {
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "Faculty member", "@language": "en" }
                }
            ],
            "message": "add comment"
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{edit_resp}");

    let third = next_sse_chunk(&mut body).await.expect("delta event");
    assert!(third.contains("event: delta"), "{third}");
    assert!(third.contains("Faculty member"), "{third}");
    assert!(third.contains("add comment"), "{third}");

    // 4. Clean shutdown drain closes the stream and releases the bound session + stream slot
    s.state.set_phase(Phase::Draining);
    let end = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = body.frame().await {
            if frame.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(end.is_ok(), "SSE stream did not drain on shutdown");
    drop(body);
    assert_eq!(s.state.coedit.stats().2, 0, "stream guard must release");
}

#[tokio::test]
async fn concurrent_non_conflicting_edits_merge_cleanly() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let base_head = s.state.get("t").unwrap().store.snapshot().commit;

    // Editor A adds rdfs:comment on :Professor (advances head to base_head + 1)
    let (st, ra) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "add": [
                {
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "From editor A", "@language": "en" }
                }
            ],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ra}");
    assert_eq!(ra["merged"], false);

    // Editor B, still based on `base_head`, adds a different axiom (SubClassOf :Professor :Student)
    let (st, rb) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "add": [
                {
                    "type": "SubClassOf",
                    "subClass": entity,
                    "superClass": "http://ex.org/Student"
                }
            ],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rb}");
    assert_eq!(rb["merged"], true);
    assert_eq!(rb["baseCommit"], base_head);
    assert_eq!(rb["remoteAdded"].as_array().unwrap().len(), 1);
    assert!(
        rb["remoteAdded"][0]["ofn"]
            .as_str()
            .unwrap()
            .contains("From editor A")
    );

    // Both A's comment and B's SubClassOf are present on :Professor
    let (st, ent) = send(
        &s.app,
        "GET",
        "/api/v1/datasets/t/ontology/entity?iri=http%3A%2F%2Fex.org%2FProfessor",
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ent}");
    let serialized = ent.to_string();
    assert!(serialized.contains("From editor A"), "{serialized}");
    assert!(serialized.contains("http://ex.org/Student"), "{serialized}");
}

#[tokio::test]
async fn concurrent_conflicting_edit_returns_409_without_writing() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let base_head = s.state.get("t").unwrap().store.snapshot().commit;
    let orig_label = json!({
        "type": "AnnotationAssertion",
        "property": "http://www.w3.org/2000/01/rdf-schema#label",
        "subject": entity,
        "value": { "@value": "Professor", "@language": "en" }
    });

    // Editor A edits the label from "Professor" to "Senior Professor"
    let (st, ra) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "remove": [orig_label],
            "add": [
                {
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#label",
                    "subject": entity,
                    "value": { "@value": "Senior Professor", "@language": "en" }
                }
            ],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ra}");
    let head_after_a = s.state.get("t").unwrap().store.snapshot().commit;

    // Editor B (from base_head) concurrently tries to edit the same label to "Associate Professor"
    let (st, rb) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "remove": [orig_label],
            "add": [
                {
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#label",
                    "subject": entity,
                    "value": { "@value": "Associate Professor", "@language": "en" }
                }
            ],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{rb}");
    assert_eq!(rb["code"], "coedit-conflict");
    assert_eq!(rb["baseCommit"], base_head);
    assert_eq!(rb["headCommit"], head_after_a);
    assert_eq!(rb["conflicts"][0]["kind"], "axiom-removed-remotely");
    assert!(
        rb["remoteAdded"][0]["ofn"]
            .as_str()
            .unwrap()
            .contains("Senior Professor")
    );
    // Store head did not advance
    assert_eq!(
        s.state.get("t").unwrap().store.snapshot().commit,
        head_after_a
    );
}

#[tokio::test]
async fn concurrent_edit_after_remote_entity_delete_conflicts() {
    let s = server();
    let entity = "http://ex.org/Course";
    let base_head = s.state.get("t").unwrap().store.snapshot().commit;

    // Editor A deletes :Course
    let (st, _) = send(
        &s.app,
        "DELETE",
        "/api/v1/datasets/t/ontology/entity?iri=http%3A%2F%2Fex.org%2FCourse",
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Editor B tries to add an annotation to :Course from base_head
    let (st, rb) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "add": [
                {
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#label",
                    "subject": entity,
                    "value": { "@value": "Course", "@language": "en" }
                }
            ],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{rb}");
    assert_eq!(rb["code"], "coedit-conflict");
    assert_eq!(rb["conflicts"][0]["kind"], "entity-removed-remotely");
}

#[tokio::test]
async fn coedit_enforces_room_session_and_stream_bounds() {
    let s = server();
    s.state.coedit.set_limits(CoeditLimits {
        max_rooms: 1,
        max_editors_per_room: 1,
        max_total_sessions: 1,
        max_streams: 1,
        max_streams_per_room: 1,
        ..Default::default()
    });
    let e1 = "http://ex.org/Professor";
    let e2 = "http://ex.org/Course";

    // First session succeeds
    let (st, _) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": e1, "sessionId": "s1" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Second session in same room exceeds max_total_sessions / max_editors_per_room
    let (st, j) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": e1, "sessionId": "s2" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{j}");
    assert_eq!(j["code"], "too-many-coedit-sessions");

    // Second room exceeds max_rooms
    let (st, j) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": e2, "sessionId": "s3" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{j}");
    assert_eq!(j["code"], "too-many-coedit-rooms");

    // First stream succeeds
    let res1 = s
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/datasets/t/ontology/coedit/stream?entity=http%3A%2F%2Fex.org%2FProfessor")
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res1.status(), StatusCode::OK);

    // Second stream exceeds max_streams
    let (st, j) = send(
        &s.app,
        "GET",
        "/api/v1/datasets/t/ontology/coedit/stream?entity=http%3A%2F%2Fex.org%2FProfessor",
        &[("accept", "text/event-stream")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{j}");
    assert_eq!(j["code"], "too-many-coedit-streams");

    // Dropping res1 releases the stream slot
    drop(res1);
    assert_eq!(s.state.coedit.stats().2, 0);
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn coedit_enforces_auth_write_and_graph_isolation() {
    use sparkles_runtime::auth::{Auth, config::FileConfig, hash_password_with};

    let dir = tempfile::tempdir().unwrap();
    let pw = hash_password_with("p", 8, 1, 1).unwrap();
    let cfg = FileConfig::parse(&format!(
        r#"
version = 1

[[users]]
name = "reader"
password = "{pw}"
datasets = {{ ont = "read" }}

[[users]]
name = "writer"
password = "{pw}"
datasets = {{ ont = "write" }}

[[users]]
name = "openonly"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
graphs = ["http://ex.org/open"]

[[users]]
name = "outsider"
password = "{pw}"
datasets = {{ other = "read" }}
"#
    ))
    .unwrap();
    let auth = Arc::new(Auth::from_config(&cfg, dir.path()).unwrap());
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.auth = Some(auth);
    let state = Arc::new(state);
    let ds = state.attach("ont", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());

    let basic = |u: &str| {
        use base64::Engine;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{u}:p"))
        )
    };
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    // Outsider cannot read presence (C09 hides dataset existence with 404)
    let (st, _) = send(
        &app,
        "GET",
        &format!("/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}"),
        &[("authorization", &basic("outsider"))],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Reader can join in viewing mode, and displayName cannot spoof another user
    let (st, jr) = send(
        &app,
        "POST",
        "/api/v1/datasets/ont/ontology/coedit/presence",
        &[
            ("authorization", &basic("reader")),
            ("content-type", "application/json"),
        ],
        &json!({
            "entity": entity,
            "sessionId": "r1",
            "displayName": "SpoofedAdmin",
            "mode": "viewing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jr}");
    assert_eq!(jr["editors"][0]["displayName"], "reader");

    // Reader is forbidden from announcing editing mode
    let (st, j) = send(
        &app,
        "POST",
        "/api/v1/datasets/ont/ontology/coedit/presence",
        &[
            ("authorization", &basic("reader")),
            ("content-type", "application/json"),
        ],
        &json!({
            "entity": entity,
            "sessionId": "r1",
            "mode": "editing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{j}");

    // Writer cannot hijack or delete reader's session
    let (st, j) = send(
        &app,
        "DELETE",
        &format!("/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}&sessionId=r1"),
        &[("authorization", &basic("writer"))],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{j}");
    assert_eq!(j["code"], "session-owned-by-other");

    // Graph-restricted caller can read `open` graph presence, forbidden on `secret` graph
    let (st, _) = send(
        &app,
        "GET",
        &format!(
            "/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}&graph=http%3A%2F%2Fex.org%2Fopen"
        ),
        &[("authorization", &basic("openonly"))],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, j) = send(
        &app,
        "GET",
        &format!(
            "/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}&graph=http%3A%2F%2Fex.org%2Fsecret"
        ),
        &[("authorization", &basic("openonly"))],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{j}");
    assert_eq!(j["code"], "graph-forbidden");
}

#[tokio::test]
async fn presence_carries_no_axiom_text() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    // `editingAxiom` is refused as an unknown field.
    let (st, j) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({
            "entity": entity,
            "sessionId": "s1",
            "mode": "editing",
            "editingAxiom": "AnnotationAssertion(rdfs:comment :Professor \"secret\")",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{j}");

    // Valid presence views contain no `editingAxiom` field.
    let (st, jp) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({
            "entity": entity,
            "sessionId": "s1",
            "displayName": "Alice",
            "mode": "editing",
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jp}");
    assert!(jp["editors"][0].get("editingAxiom").is_none(), "{jp}");

    let (st, jg) = send(
        &s.app,
        "GET",
        &format!("/api/v1/datasets/t/ontology/coedit/presence?entity={enc_entity}"),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jg}");
    assert!(jg["editors"][0].get("editingAxiom").is_none(), "{jg}");
}

#[tokio::test]
async fn no_op_edit_publishes_nothing() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    let res = s
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/datasets/t/ontology/coedit/stream?entity={enc_entity}"
                ))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body();
    let _snap = next_sse_chunk(&mut body).await.expect("snapshot");

    let comment = json!({
        "type": "AnnotationAssertion",
        "property": "http://www.w3.org/2000/01/rdf-schema#comment",
        "subject": entity,
        "value": { "@value": "real-edit", "@language": "en" }
    });
    // First edit commits and publishes one delta.
    let (st, r1) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({ "add": [comment], "entity": entity, "message": "first" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{r1}");
    assert_eq!(r1["committed"], true);
    let ev1 = next_sse_chunk(&mut body).await.expect("first delta");
    assert!(ev1.contains("event: delta"), "{ev1}");
    assert!(ev1.contains("real-edit"), "{ev1}");

    // Second identical edit makes no commit -> must publish no delta.
    let (st, r2) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({ "add": [comment], "entity": entity, "message": "noop-msg" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{r2}");
    assert_eq!(r2["committed"], false);

    // Deleting an entity not present makes no commit -> must publish no delta.
    let (st, r3) = send(
        &s.app,
        "DELETE",
        "/api/v1/datasets/t/ontology/entity?iri=http%3A%2F%2Fex.org%2FGhost",
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{r3}");
    assert_eq!(r3["committed"], false);

    // Follow with a presence join: the very next event on the stream must be presence, not a
    // second delta.
    let (st, _) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": entity, "sessionId": "sentinel", "displayName": "Marker" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ev2 = next_sse_chunk(&mut body).await.expect("sentinel presence");
    assert!(
        ev2.contains("event: presence") && ev2.contains("Marker"),
        "expected presence sentinel with no intervening delta, got: {ev2}"
    );
}

#[tokio::test]
async fn merge_scope_and_absent_removal() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let ds = state.attach("t", DbType::Persistent, None).unwrap();
    let g1 = "http://ex.org/g1";
    let g2 = "http://ex.org/g2";
    let trig = format!(
        r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<{g1}> {{
    :o a owl:Ontology .
    :Professor a owl:Class .
    :Course a owl:Class .
    :Person a owl:Class .
    :Student a owl:Class .
}}
<{g2}> {{
    :Professor rdfs:subClassOf :Person .
    :Professor rdfs:comment "in-g2"@en .
}}
"#
    );
    ds.store
        .load(&[Source::from_bytes(
            trig.into_bytes(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    let entity = "http://ex.org/Professor";
    let base_head = ds.store.snapshot().commit;

    // Advance head with an unrelated edit in g1 so base_head < head.
    let (st, r) = send(
        &app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "graph": g1,
            "add": [{
                "type": "AnnotationAssertion",
                "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                "subject": "http://ex.org/Course",
                "value": { "@value": "unrelated", "@language": "en" }
            }]
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{r}");

    // Case A: removal lives in g2 (still present at head) while target is g1 -> merges cleanly.
    let (st, ra) = send(
        &app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "graph": [g1, g2],
            "target": g1,
            "remove": [{
                "type": "SubClassOf",
                "subClass": entity,
                "superClass": "http://ex.org/Person"
            }],
            "add": [{
                "type": "SubClassOf",
                "subClass": entity,
                "superClass": "http://ex.org/Student"
            }],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ra}");
    assert_eq!(ra["merged"], true);

    // Case B: removal absent at both base and head stays an ordinary `absent` outcome, not 409.
    let (st, rb) = send(
        &app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "graph": [g1, g2],
            "target": g1,
            "remove": [{
                "type": "AnnotationAssertion",
                "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                "subject": entity,
                "value": { "@value": "never-existed", "@language": "en" }
            }],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rb}");
    assert_eq!(rb["merged"], true);
    assert_eq!(rb["absent"].as_array().unwrap().len(), 1, "{rb}");

    // Case C: genuinely removed in g2 between base_head and head -> 409 axiom-removed-remotely.
    let g2_comment = json!({
        "type": "AnnotationAssertion",
        "property": "http://www.w3.org/2000/01/rdf-schema#comment",
        "subject": entity,
        "value": { "@value": "in-g2", "@language": "en" }
    });
    let (st, rdel) = send(
        &app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({ "graph": g2, "remove": [g2_comment] }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rdel}");

    let (st, rc) = send(
        &app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "graph": [g1, g2],
            "target": g1,
            "remove": [g2_comment],
            "ifHead": base_head,
            "merge": true,
            "entity": entity,
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{rc}");
    assert_eq!(rc["code"], "coedit-conflict");
    assert_eq!(rc["conflicts"][0]["kind"], "axiom-removed-remotely");
}

#[tokio::test]
async fn non_merge_edit_with_stale_if_match_returns_412() {
    let s = server();
    let entity = "http://ex.org/Professor";

    let res = s
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/datasets/t/ontology")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let stale_etag = res
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Advance head with another commit.
    let (st, r) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[("content-type", "application/json")],
        &json!({
            "add": [{
                "type": "AnnotationAssertion",
                "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                "subject": entity,
                "value": { "@value": "concurrent", "@language": "en" }
            }]
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{r}");

    // Without `merge: true`, stale `If-Match` must still return 412 Precondition Failed.
    let (st, r412) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/axioms",
        &[
            ("content-type", "application/json"),
            ("if-match", &stale_etag),
        ],
        &json!({
            "add": [{
                "type": "SubClassOf",
                "subClass": entity,
                "superClass": "http://ex.org/Student"
            }]
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{r412}");
}

#[tokio::test]
async fn stale_stream_guard_keeps_newer_binding_and_idle_stream_sees_expiry() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    // Join session s1, bind stream A, then replace with stream B.
    let (st, _) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": entity, "sessionId": "s1", "displayName": "Alice" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let open_bound = || {
        s.app.clone().oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/datasets/t/ontology/coedit/stream?entity={enc_entity}&sessionId=s1"
                ))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let stream_a = open_bound().await.unwrap();
    assert_eq!(stream_a.status(), StatusCode::OK);
    let stream_b = open_bound().await.unwrap();
    assert_eq!(stream_b.status(), StatusCode::OK);

    // Dropping the older stream A must not remove s1 while stream B holds the newer binding.
    drop(stream_a);
    let (st, jg) = send(
        &s.app,
        "GET",
        &format!("/api/v1/datasets/t/ontology/coedit/presence?entity={enc_entity}"),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jg}");
    assert_eq!(jg["editors"].as_array().unwrap().len(), 1, "{jg}");

    // Dropping stream B removes s1.
    drop(stream_b);
    let (st, jg2) = send(
        &s.app,
        "GET",
        &format!("/api/v1/datasets/t/ontology/coedit/presence?entity={enc_entity}"),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{jg2}");
    assert_eq!(jg2["editors"].as_array().unwrap().len(), 0, "{jg2}");

    // Idle stream receives `expired` via the 1 s tick without any follow-up HTTP request.
    s.state.coedit.set_limits(CoeditLimits {
        presence_ttl: Duration::from_millis(80),
        ..Default::default()
    });
    let (st, _) = send(
        &s.app,
        "POST",
        "/api/v1/datasets/t/ontology/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": entity, "sessionId": "expiring", "displayName": "Bob" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let res = s
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/datasets/t/ontology/coedit/stream?entity={enc_entity}"
                ))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body();
    let snap = next_sse_chunk(&mut body).await.expect("snapshot");
    assert!(snap.contains("Bob"), "{snap}");

    let expired = next_sse_chunk(&mut body).await.expect("expired event");
    assert!(expired.contains("event: presence"), "{expired}");
    assert!(expired.contains("\"action\":\"expired\""), "{expired}");
    assert!(expired.contains("\"editors\":[]"), "{expired}");
}

#[cfg(feature = "auth")]
mod auth_regressions {
    use super::*;
    use sparkles_runtime::auth::{Auth, hash_password_with};

    fn basic(u: &str) -> String {
        use base64::Engine;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{u}:p"))
        )
    }

    async fn open_sse(app: &Router, uri: &str, auth: &str) -> Body {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("accept", "text/event-stream")
                    .header("authorization", auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "open_sse {uri}");
        res.into_body()
    }

    fn auth_server(
        toml: &str,
        data: &str,
        fmt: oxrdfio::RdfFormat,
    ) -> (TestServer, std::path::PathBuf) {
        auth_server_with_pool(toml, data, fmt, None)
    }

    fn auth_server_with_pool(
        toml: &str,
        data: &str,
        fmt: oxrdfio::RdfFormat,
        capacity: Option<u64>,
    ) -> (TestServer, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("auth.toml");
        std::fs::write(&cfg_path, toml).unwrap();
        let (auth, _) = Auth::open(&cfg_path, dir.path()).unwrap();
        let mut state = AppState::with_memory(
            dir.path(),
            StoreOptions::default(),
            Duration::from_secs(30),
            capacity,
        )
        .unwrap();
        state.auth = Some(Arc::new(auth));
        let state = Arc::new(state);
        let ds = state.attach("ont", DbType::Persistent, None).unwrap();
        ds.store
            .load(&[Source::from_bytes(data.as_bytes().to_vec(), fmt, None)])
            .unwrap();
        let app = router(state.clone());
        (
            TestServer {
                _dir: dir,
                state,
                app,
            },
            cfg_path,
        )
    }

    #[tokio::test]
    async fn branch_rooms_are_isolated() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let toml = format!(
            r#"
version = 1

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "main_reader"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
branches = ["main"]

[[users]]
name = "feat_reader"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
branches = ["feat"]
"#
        );
        let (s, _) = auth_server(&toml, DATA, oxrdfio::RdfFormat::Turtle);
        s.state
            .get("ont")
            .unwrap()
            .dataset
            .create_branch("feat", &sparkles::branch::BranchOptions::default())
            .unwrap();

        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        let mut main_sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}"),
            &basic("main_reader"),
        )
        .await;
        let mut feat_sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&branch=feat"),
            &basic("feat_reader"),
        )
        .await;

        let main_snap = next_sse_chunk(&mut main_sse).await.expect("main snap");
        let feat_snap = next_sse_chunk(&mut feat_sse).await.expect("feat snap");
        assert!(main_snap.contains("\"branch\":\"main\""), "{main_snap}");
        assert!(feat_snap.contains("\"branch\":\"feat\""), "{feat_snap}");

        // Presence posted on `feat` is visible only on `feat`.
        let (st, jp) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence?branch=feat",
            &[
                ("authorization", &basic("feat_reader")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "f1", "mode": "viewing" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jp}");
        assert_eq!(jp["branch"], "feat");
        let feat_join = next_sse_chunk(&mut feat_sse).await.expect("feat join");
        assert!(feat_join.contains("\"branch\":\"feat\""), "{feat_join}");

        let (st, jm) = send(
            &s.app,
            "GET",
            &format!("/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}"),
            &[("authorization", &basic("main_reader"))],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jm}");
        assert_eq!(jm["editors"].as_array().unwrap().len(), 0, "{jm}");

        // Commit on `feat` delivers delta only to `feat`, never to `main`.
        let (st, rf) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms?branch=feat",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "private-feat-change", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{rf}");
        let feat_delta = next_sse_chunk(&mut feat_sse).await.expect("feat delta");
        assert!(
            feat_delta.contains("private-feat-change")
                && feat_delta.contains("\"branch\":\"feat\""),
            "{feat_delta}"
        );

        // Commit on `main` delivers delta to `main` (proving main never saw feat's delta first).
        let (st, rm) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "public-main-change", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{rm}");
        let main_delta = next_sse_chunk(&mut main_sse).await.expect("main delta");
        assert!(
            main_delta.contains("public-main-change")
                && !main_delta.contains("private-feat-change")
                && main_delta.contains("\"branch\":\"main\""),
            "{main_delta}"
        );

        // Deleting and recreating branch `feat` gets a new branch_id and an empty room.
        drop(feat_sse);
        s.state
            .get("ont")
            .unwrap()
            .dataset
            .delete_branch("feat", true)
            .unwrap();
        s.state
            .get("ont")
            .unwrap()
            .dataset
            .create_branch("feat", &sparkles::branch::BranchOptions::default())
            .unwrap();
        let (st, jf2) = send(
            &s.app,
            "GET",
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}&branch=feat"
            ),
            &[("authorization", &basic("feat_reader"))],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jf2}");
        assert_eq!(jf2["editors"].as_array().unwrap().len(), 0, "{jf2}");
    }

    #[tokio::test]
    async fn multi_graph_removal_does_not_leak_other_graph() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let g_open = "http://ex.org/open";
        let g_secret = "http://ex.org/secret";
        let toml = format!(
            r#"
version = 1

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "open_reader"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
graphs = ["{g_open}"]
"#
        );
        let trig = format!(
            r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<{g_open}> {{
    :o a owl:Ontology .
    :Professor a owl:Class ; rdfs:comment "open-note"@en .
    :Course a owl:Class ; rdfs:comment "open-course"@en .
}}
<{g_secret}> {{
    :Professor a owl:Class ; rdfs:comment "secret-note"@en .
    :Course a owl:Class ; rdfs:comment "secret-course"@en .
}}
"#
        );
        let (s, _) = auth_server_with_pool(&toml, &trig, oxrdfio::RdfFormat::TriG, Some(128 << 20));
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";
        let enc_open = "http%3A%2F%2Fex.org%2Fopen";

        let mut open_reader_sse = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&graph={enc_open}"
            ),
            &basic("open_reader"),
        )
        .await;
        let mut admin_sse = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&graph={enc_open}"
            ),
            &basic("admin"),
        )
        .await;
        let _ = next_sse_chunk(&mut open_reader_sse).await.unwrap();
        let _ = next_sse_chunk(&mut admin_sse).await.unwrap();

        // Multi-graph edit removes both `open-note` (from open) and `secret-note` (from secret).
        let (st, r) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "graph": [g_open, g_secret],
                "target": g_open,
                "remove": [
                    {
                        "type": "AnnotationAssertion",
                        "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                        "subject": entity,
                        "value": { "@value": "open-note", "@language": "en" }
                    },
                    {
                        "type": "AnnotationAssertion",
                        "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                        "subject": entity,
                        "value": { "@value": "secret-note", "@language": "en" }
                    }
                ],
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "open-added", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r}");

        let pool = s.state.catalog.pool().unwrap();
        let admitted = pool.stats().admitted;
        for (who, sse) in [
            ("open_reader", &mut open_reader_sse),
            ("admin", &mut admin_sse),
        ] {
            let ev = next_sse_chunk(sse).await.expect(who);
            assert!(ev.contains("event: delta"), "{who}: {ev}");
            assert!(
                ev.contains("open-note"),
                "{who} must see open removal: {ev}"
            );
            assert!(
                ev.contains("open-added"),
                "{who} must see open addition: {ev}"
            );
            assert!(
                !ev.contains("secret-note"),
                "{who} must not see secret graph removal: {ev}"
            );
        }

        assert!(
            pool.stats().admitted >= admitted + 2,
            "each stream admits its own comparison"
        );
        assert_eq!(pool.waiting(), 0);

        // Multi-graph DELETE /entity also publishes only `open`'s axioms to the `open` room.
        let enc_course = "http%3A%2F%2Fex.org%2FCourse";
        let mut course_sse = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_course}&graph={enc_open}"
            ),
            &basic("open_reader"),
        )
        .await;
        let _ = next_sse_chunk(&mut course_sse).await.unwrap();

        let (st, rd) = send(
            &s.app,
            "DELETE",
            &format!(
                "/api/v1/datasets/ont/ontology/entity?iri={enc_course}&graph={enc_open}&graph=http%3A%2F%2Fex.org%2Fsecret"
            ),
            &[("authorization", &basic("admin"))],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{rd}");
        let cev = next_sse_chunk(&mut course_sse).await.expect("course delta");
        assert!(cev.contains("open-course"), "{cev}");
        assert!(!cev.contains("secret-course"), "{cev}");
    }

    #[tokio::test]
    async fn stream_ends_on_revocation_while_waiting() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let initial = format!(
            r#"
version = 1

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "reader"
password = "{pw}"
datasets = {{ ont = "read" }}
"#
        );
        let revoked = format!(
            r#"
version = 1

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "reader"
password = "{pw}"
datasets = {{ other = "read" }}
"#
        );
        let (s, cfg_path) = auth_server(&initial, DATA, oxrdfio::RdfFormat::Turtle);
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        let mut sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}"),
            &basic("reader"),
        )
        .await;
        let _snap = next_sse_chunk(&mut sse).await.expect("snapshot");

        // Drive CoeditStream::next into a genuinely pending rx.recv() state before revoking
        // policy, so this test proves post-receive revocation rather than only loop-entry.
        let mut pending_next = Box::pin(next_sse_chunk(&mut sse));
        assert!(
            futures_util::poll!(&mut pending_next).is_pending(),
            "stream must be suspended inside rx.recv() before policy revocation"
        );

        // Revoke reader's policy while the stream is waiting in recv, then commit.
        std::fs::write(&cfg_path, revoked).unwrap();
        s.state.auth.as_ref().unwrap().reload().unwrap();

        let (st, r) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "post-revocation-secret", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r}");

        let ev = pending_next.await.expect("access-changed");
        assert!(ev.contains("event: error"), "{ev}");
        assert!(ev.contains("access-changed"), "{ev}");
        assert!(!ev.contains("post-revocation-secret"), "{ev}");
        assert!(next_sse_chunk(&mut sse).await.is_none());
    }

    #[tokio::test]
    async fn stream_ends_on_revocation_during_recompute() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let initial = format!(
            r#"
version = 1

[[protections]]
name = "secret"
dataset = "ont"
predicates = ["http://ex.org/secretNote"]

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "reader"
password = "{pw}"
datasets = {{ ont = "read" }}
"#
        );
        let revoked = format!(
            r#"
version = 1

[[protections]]
name = "secret"
dataset = "ont"
predicates = ["http://ex.org/secretNote"]

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "reader"
password = "{pw}"
datasets = {{ other = "read" }}
"#
        );
        let (s, cfg_path) = auth_server(&initial, DATA, oxrdfio::RdfFormat::Turtle);
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        let mut sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}"),
            &basic("reader"),
        )
        .await;
        let _snap = next_sse_chunk(&mut sse).await.expect("snapshot");

        // Fire policy revocation right after masked recomputation finishes, before emitting.
        let path_for_hook = cfg_path.clone();
        s.state.auth.as_ref().unwrap().hooks.lock().coedit_emit = Some(Box::new(move |auth| {
            std::fs::write(&path_for_hook, &revoked).unwrap();
            auth.reload().unwrap();
        }));

        let (st, r) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "visible-before-hook", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r}");

        let ev = next_sse_chunk(&mut sse).await.expect("access-changed");
        assert!(ev.contains("event: error"), "{ev}");
        assert!(ev.contains("access-changed"), "{ev}");
        assert!(!ev.contains("visible-before-hook"), "{ev}");
        assert!(next_sse_chunk(&mut sse).await.is_none());
    }

    #[tokio::test]
    async fn merge_reply_uses_diff_view() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let toml = format!(
            r#"
version = 1

[[protections]]
name = "secret"
dataset = "ont"
predicates = ["http://ex.org/secretNote"]

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "writer"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "write"
endpoints = ["update"]
lifts = ["secret"]
[[users.grants]]
dataset = "ont"
level = "read"
endpoints = ["query", "diff"]

[[users]]
name = "nodiff"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "write"
endpoints = ["update"]
lifts = ["secret"]
[[users.grants]]
dataset = "ont"
level = "read"
endpoints = ["query"]
"#
        );
        let (s, _) = auth_server(&toml, DATA, oxrdfio::RdfFormat::Turtle);
        let entity = "http://ex.org/Professor";
        let base_head = s.state.get("ont").unwrap().store.snapshot().commit;

        // Admin adds both a visible comment and a protected secretNote on :Professor,
        // and also removes :Course so we can test the conflict branch.
        let (st, r1) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [
                    {
                        "type": "AnnotationAssertion",
                        "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                        "subject": entity,
                        "value": { "@value": "visible-remote", "@language": "en" }
                    },
                    {
                        "type": "AnnotationAssertion",
                        "property": "http://ex.org/secretNote",
                        "subject": entity,
                        "value": { "@value": "classified-remote", "@language": "en" }
                    }
                ]
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r1}");

        // Success branch for `writer`: Update lifts `secret`, Diff does not.
        let (st, rw) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("writer")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "SubClassOf",
                    "subClass": entity,
                    "superClass": "http://ex.org/Student"
                }],
                "ifHead": base_head,
                "merge": true,
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{rw}");
        assert_eq!(rw["merged"], true);
        let rw_str = rw["remoteAdded"].to_string();
        assert!(rw_str.contains("visible-remote"), "{rw}");
        assert!(!rw_str.contains("classified-remote"), "{rw}");

        // Success branch for `nodiff`: no Diff read grant -> remote lists are empty.
        let (st, rn) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("nodiff")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "nodiff-addition", "@language": "en" }
                }],
                "ifHead": base_head,
                "merge": true,
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{rn}");
        assert_eq!(rn["merged"], true);
        assert_eq!(rn["remoteAdded"].as_array().unwrap().len(), 0, "{rn}");
        assert_eq!(rn["remoteRemoved"].as_array().unwrap().len(), 0, "{rn}");

        // Conflict branch: admin deletes :Course, then `writer` and `nodiff` conflict from base_head.
        let (st, _) = send(
            &s.app,
            "DELETE",
            "/api/v1/datasets/ont/ontology/entity?iri=http%3A%2F%2Fex.org%2FCourse",
            &[("authorization", &basic("admin"))],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Writer triggers conflict on :Professor (removing original label after admin removes it)
        let orig_label = json!({
            "type": "AnnotationAssertion",
            "property": "http://www.w3.org/2000/01/rdf-schema#label",
            "subject": entity,
            "value": { "@value": "Professor", "@language": "en" }
        });
        let (st, _) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({ "remove": [orig_label] }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, rcw) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("writer")),
                ("content-type", "application/json"),
            ],
            &json!({
                "remove": [orig_label],
                "ifHead": base_head,
                "merge": true,
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{rcw}");
        assert_eq!(rcw["code"], "coedit-conflict");
        assert!(
            rcw["remoteAdded"].to_string().contains("visible-remote"),
            "{rcw}"
        );
        assert!(
            !rcw.to_string().contains("classified-remote"),
            "conflict reply leaked protected axiom: {rcw}"
        );

        // `nodiff` triggers entity-removed-remotely conflict: no remote lists and no axiom content.
        let (st, rcn) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("nodiff")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": "http://ex.org/Course",
                    "value": { "@value": "late", "@language": "en" }
                }],
                "ifHead": base_head,
                "merge": true,
                "entity": "http://ex.org/Course",
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{rcn}");
        assert_eq!(rcn["code"], "coedit-conflict");
        assert_eq!(rcn["conflicts"][0]["kind"], "entity-removed-remotely");
        assert!(rcn["conflicts"][0].get("axiom").is_none(), "{rcn}");
        assert!(rcn["conflicts"][0].get("ofn").is_none(), "{rcn}");
        assert_eq!(rcn["remoteAdded"].as_array().unwrap().len(), 0, "{rcn}");
        assert_eq!(rcn["remoteRemoved"].as_array().unwrap().len(), 0, "{rcn}");
    }

    #[tokio::test]
    async fn graph_restricted_subscriber_is_masked() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let g_open = "http://ex.org/open";
        let toml = format!(
            r#"
version = 1

[[protections]]
name = "secret"
dataset = "ont"
predicates = ["http://ex.org/secretNote"]

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "open_reader"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
graphs = ["{g_open}"]
"#
        );
        let trig = format!(
            r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
<{g_open}> {{
    :o a owl:Ontology .
    :Professor a owl:Class .
}}
"#
        );
        let (s, _) = auth_server(&toml, &trig, oxrdfio::RdfFormat::TriG);
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";
        let enc_open = "http%3A%2F%2Fex.org%2Fopen";

        let mut sse = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&graph={enc_open}"
            ),
            &basic("open_reader"),
        )
        .await;
        let _ = next_sse_chunk(&mut sse).await.unwrap();

        let (st, r) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "graph": g_open,
                "add": [
                    {
                        "type": "AnnotationAssertion",
                        "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                        "subject": entity,
                        "value": { "@value": "public-change", "@language": "en" }
                    },
                    {
                        "type": "AnnotationAssertion",
                        "property": "http://ex.org/secretNote",
                        "subject": entity,
                        "value": { "@value": "hidden-change", "@language": "en" }
                    }
                ],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r}");

        let ev = next_sse_chunk(&mut sse).await.expect("masked delta");
        assert!(ev.contains("event: delta"), "{ev}");
        assert!(ev.contains("public-change"), "{ev}");
        assert!(!ev.contains("hidden-change"), "{ev}");
    }

    #[tokio::test]
    async fn per_principal_caps_and_byte_budget() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let toml = format!(
            r#"
version = 1

[[users]]
name = "alice"
password = "{pw}"
datasets = {{ ont = "write" }}

[[users]]
name = "bob"
password = "{pw}"
datasets = {{ ont = "read" }}
"#
        );
        let (s, _) = auth_server(&toml, DATA, oxrdfio::RdfFormat::Turtle);
        s.state.coedit.set_limits(CoeditLimits {
            max_sessions_per_principal: 1,
            max_streams_per_principal: 1,
            max_delta_bytes: 64,
            ..Default::default()
        });
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        // Alice takes her 1 session; a 2nd fails with 429 while Bob can still join.
        let (st, _) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence",
            &[
                ("authorization", &basic("alice")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "a1" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, j429) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence",
            &[
                ("authorization", &basic("alice")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "a2" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{j429}");
        assert_eq!(j429["code"], "too-many-coedit-sessions");

        let (st, _) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence",
            &[
                ("authorization", &basic("bob")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "b1" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Alice takes her 1 stream; a 2nd fails with 429 while Bob can still open one.
        let mut alice_sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}"),
            &basic("alice"),
        )
        .await;
        let _ = next_sse_chunk(&mut alice_sse).await.unwrap();

        let (st, js429) = send(
            &s.app,
            "GET",
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}"),
            &[
                ("authorization", &basic("alice")),
                ("accept", "text/event-stream"),
            ],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{js429}");
        assert_eq!(js429["code"], "too-many-coedit-streams");

        let mut bob_sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}"),
            &basic("bob"),
        )
        .await;
        let _ = next_sse_chunk(&mut bob_sse).await.unwrap();

        // Oversized delta exceeds max_delta_bytes (64) -> delivered with truncated: true and empty lists.
        let big = "x".repeat(300);
        let (st, r) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("alice")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": big, "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r}");

        let ev = next_sse_chunk(&mut bob_sse).await.expect("truncated delta");
        assert!(ev.contains("event: delta"), "{ev}");
        assert!(ev.contains("\"truncated\":true"), "{ev}");
        assert!(ev.contains("\"added\":[]"), "{ev}");

        // Now allow a normal delta so bytes are actually retained in the ring, then verify
        // dropping streams and sessions releases every retained byte back to 0.
        s.state.coedit.set_limits(CoeditLimits {
            max_sessions_per_principal: 1,
            max_streams_per_principal: 1,
            max_delta_bytes: 8192,
            max_retained_bytes: 8192,
            ..Default::default()
        });
        let (st, r2) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms",
            &[
                ("authorization", &basic("alice")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "retained-note", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r2}");
        assert!(
            s.state.coedit.retained_bytes() > 0,
            "retained bytes should be charged while the event sits in the room ring"
        );
        let ev2 = next_sse_chunk(&mut bob_sse).await.expect("retained delta");
        assert!(ev2.contains("retained-note"), "{ev2}");

        // Leave sessions and drop streams so rooms drop; retained bytes must return to 0.
        drop(alice_sse);
        drop(bob_sse);
        let _ = send(
            &s.app,
            "DELETE",
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}&sessionId=a1"
            ),
            &[("authorization", &basic("alice"))],
            "",
        )
        .await;
        let _ = send(
            &s.app,
            "DELETE",
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}&sessionId=b1"
            ),
            &[("authorization", &basic("bob"))],
            "",
        )
        .await;
        assert_eq!(s.state.coedit.stats(), (0, 0, 0));
        assert_eq!(s.state.coedit.retained_bytes(), 0);
    }

    #[tokio::test]
    async fn branch_rename_closes_stream_and_denies_reconnect() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let toml = format!(
            r#"
version = 1

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "feat_reader"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
branches = ["feat"]
"#
        );
        let (s, _) = auth_server(&toml, DATA, oxrdfio::RdfFormat::Turtle);
        s.state
            .get("ont")
            .unwrap()
            .dataset
            .create_branch("feat", &sparkles::branch::BranchOptions::default())
            .unwrap();

        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        let mut feat_sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&branch=feat"),
            &basic("feat_reader"),
        )
        .await;
        let snap = next_sse_chunk(&mut feat_sse).await.expect("feat snap");
        assert!(snap.contains("\"branch\":\"feat\""), "{snap}");

        // Put the stream into a pending rx.recv() before renaming the branch.
        let mut pending_next = Box::pin(next_sse_chunk(&mut feat_sse));
        assert!(
            futures_util::poll!(&mut pending_next).is_pending(),
            "stream must be suspended in rx.recv() before branch rename"
        );

        // Admin renames `feat` -> `secret`, which `feat_reader` has no grant to read.
        let (st, jr) = send(
            &s.app,
            "PATCH",
            "/api/v1/datasets/ont/branches/feat",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({ "name": "secret" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jr}");

        // Post presence and a commit on the renamed branch.
        let (st, jp) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence?branch=secret",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "adm1", "mode": "editing" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jp}");

        let (st, ra) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms?branch=secret",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "post-rename-secret", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{ra}");

        // The old stream must emit access-changed and close before delivering any post-rename event.
        let ev = pending_next.await.expect("access-changed");
        assert!(ev.contains("event: error"), "{ev}");
        assert!(ev.contains("access-changed"), "{ev}");
        assert!(!ev.contains("adm1"), "{ev}");
        assert!(!ev.contains("post-rename-secret"), "{ev}");
        assert!(next_sse_chunk(&mut feat_sse).await.is_none());

        // New subscription to the renamed branch is denied (hidden as 404 no-such-branch
        // by auth middleware because `feat_reader` has no grant on `secret`).
        let (st, denied) = send(
            &s.app,
            "GET",
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&branch=secret"
            ),
            &[
                ("authorization", &basic("feat_reader")),
                ("accept", "text/event-stream"),
            ],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{denied}");
        assert_eq!(denied["code"], "no-such-branch");
    }

    #[tokio::test]
    async fn branch_rename_back_with_cancelled_patch_closes_suspended_stream() {
        use crate::algo::probe::{CURRENT, Gate, Probe, Release};

        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let toml = format!(
            r#"
version = 1

[[users]]
name = "admin"
password = "{pw}"
datasets = {{ ont = "admin" }}

[[users]]
name = "feat_reader"
password = "{pw}"
[[users.grants]]
dataset = "ont"
level = "read"
branches = ["feat"]
"#
        );
        let (s, _) = auth_server(&toml, DATA, oxrdfio::RdfFormat::Turtle);
        s.state
            .get("ont")
            .unwrap()
            .dataset
            .create_branch("feat", &sparkles::branch::BranchOptions::default())
            .unwrap();

        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        let mut feat_sse = open_sse(
            &s.app,
            &format!("/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&branch=feat"),
            &basic("feat_reader"),
        )
        .await;
        let snap = next_sse_chunk(&mut feat_sse).await.expect("feat snap");
        assert!(snap.contains("\"branch\":\"feat\""), "{snap}");

        // Suspend the stream in rx.recv() before the rename-and-rename-back sequence.
        let mut pending_next = Box::pin(next_sse_chunk(&mut feat_sse));
        assert!(
            futures_util::poll!(&mut pending_next).is_pending(),
            "stream must be suspended in rx.recv() before cancelled rename-back"
        );

        async fn cancelled_patch_rename(app: &Router, from: &str, to: &str) {
            let gate = Arc::new(Gate::default());
            let release = Release(gate.clone());
            let probe = Probe {
                blocking: Some(gate.clone()),
                ..Default::default()
            };
            let app = app.clone();
            let uri = format!("/api/v1/datasets/ont/branches/{from}");
            let body = json!({ "name": to }).to_string();
            let entered = gate.entered.notified();
            tokio::pin!(entered);
            let handle = tokio::spawn(CURRENT.scope(probe, async move {
                let req = Request::builder()
                    .method("PATCH")
                    .uri(uri)
                    .header("authorization", basic("admin"))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap();
                let _ = app.oneshot(req).await;
            }));
            entered.await;
            // Cancel the PATCH request future before its blocking worker returns so the
            // handler's continuation after `blocking(...).await` never executes.
            handle.abort();
            let _ = handle.await;
            // Release the blocking worker and wait until it commits the rename.
            drop(release);
        }

        // Rename `feat` -> `secret` with the initiating PATCH future cancelled mid-flight.
        cancelled_patch_rename(&s.app, "feat", "secret").await;

        // Produce presence and an axiom commit while the branch is named `secret`.
        let (st, jp) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence?branch=secret",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "adm1", "mode": "editing" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jp}");

        let (st, ra) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/axioms?branch=secret",
            &[
                ("authorization", &basic("admin")),
                ("content-type", "application/json"),
            ],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": "secret-during-rename-back", "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{ra}");

        // Rename `secret` -> `feat` back to the original name, again cancelling the PATCH future.
        cancelled_patch_rename(&s.app, "secret", "feat").await;

        // The suspended stream must observe the monotonic rename generation fence, emit
        // access-changed, leak no events queued while named `secret`, and close.
        let ev = pending_next.await.expect("access-changed");
        assert!(ev.contains("event: error"), "{ev}");
        assert!(ev.contains("access-changed"), "{ev}");
        assert!(!ev.contains("adm1"), "{ev}");
        assert!(!ev.contains("secret-during-rename-back"), "{ev}");
        assert!(next_sse_chunk(&mut feat_sse).await.is_none());
    }

    #[tokio::test]
    async fn foreign_principal_cannot_hijack_stream_binding() {
        let pw = hash_password_with("p", 8, 1, 1).unwrap();
        let toml = format!(
            r#"
version = 1

[[users]]
name = "alice"
password = "{pw}"
datasets = {{ ont = "write" }}

[[users]]
name = "bob"
password = "{pw}"
datasets = {{ ont = "read" }}
"#
        );
        let (s, _) = auth_server(&toml, DATA, oxrdfio::RdfFormat::Turtle);
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        // Case 1: Stream-first join before POST /presence.
        // Alice opens a stream bound to `sf1`, then Bob opens a stream with the same `sessionId=sf1`,
        // then Alice joins `sf1`. Dropping Alice's stream must eagerly remove `sf1` even though Bob
        // opened a later stream with `sessionId=sf1`.
        let alice_sf = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&sessionId=sf1"
            ),
            &basic("alice"),
        )
        .await;
        let bob_sf = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&sessionId=sf1"
            ),
            &basic("bob"),
        )
        .await;
        let (st, j1) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence",
            &[
                ("authorization", &basic("alice")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "sf1", "mode": "editing" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{j1}");

        drop(alice_sf);
        let (st, jg) = send(
            &s.app,
            "GET",
            &format!("/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}"),
            &[("authorization", &basic("alice"))],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jg}");
        assert_eq!(
            jg["editors"].as_array().unwrap().len(),
            0,
            "foreign stream-first binding must not block Alice's eager cleanup: {jg}"
        );
        drop(bob_sf);

        // Case 2: Post-join foreign binding.
        // Alice joins `a1` and binds a stream; Bob tries to open a stream with `sessionId=a1`.
        let (st, _) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/ont/ontology/coedit/presence",
            &[
                ("authorization", &basic("alice")),
                ("content-type", "application/json"),
            ],
            &json!({ "entity": entity, "sessionId": "a1", "mode": "editing" }).to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let alice_stream = open_sse(
            &s.app,
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&sessionId=a1"
            ),
            &basic("alice"),
        )
        .await;
        let (st, jforb) = send(
            &s.app,
            "GET",
            &format!(
                "/api/v1/datasets/ont/ontology/coedit/stream?entity={enc_entity}&sessionId=a1"
            ),
            &[
                ("authorization", &basic("bob")),
                ("accept", "text/event-stream"),
            ],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{jforb}");
        assert_eq!(jforb["code"], "session-owned-by-other");

        drop(alice_stream);
        let (st, jg2) = send(
            &s.app,
            "GET",
            &format!("/api/v1/datasets/ont/ontology/coedit/presence?entity={enc_entity}"),
            &[("authorization", &basic("alice"))],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{jg2}");
        assert_eq!(jg2["editors"].as_array().unwrap().len(), 0, "{jg2}");
    }

    #[tokio::test]
    async fn escaped_ofn_byte_cap_enforces_encoded_size() {
        let s = server();
        // Control chars `\x01` are 1 byte in raw OFN, 6 bytes (`\u0001`) in JSON.
        // Choose a budget that raw `ofn.len() + axiom_json.len() + 32` (~1602 B) fits under,
        // while the true JSON-encoded AxiomSummary (~2095 B) exceeds `max_delta_bytes`.
        let cap = 1800;
        s.state.coedit.set_limits(CoeditLimits {
            max_delta_bytes: cap,
            ..Default::default()
        });
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

        let res = s
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/v1/datasets/t/ontology/coedit/stream?entity={enc_entity}"
                    ))
                    .header("accept", "text/event-stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let mut body = res.into_body();
        let _ = next_sse_chunk(&mut body).await.expect("snapshot");

        let ctrl = "\u{0001}".repeat(100);
        let (st, r) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/t/ontology/axioms",
            &[("content-type", "application/json")],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": ctrl, "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r}");

        let ev = next_sse_chunk(&mut body).await.expect("delta");
        let data_line = ev
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .expect("SSE data line");
        let payload: J = serde_json::from_str(data_line).expect("delta JSON");
        let encoded_added = serde_json::to_vec(&payload["added"]).unwrap().len();
        assert!(
            payload["truncated"] == true && payload["added"].as_array().unwrap().is_empty(),
            "escaped OFN summary ({encoded_added} wire bytes > cap {cap}) must truncate: {payload}"
        );

        // When the budget does allow the escaped summary, retained_bytes charges at least
        // the exact encoded JSON wire size of the summary (quotes, backslashes, control chars).
        s.state.coedit.set_limits(CoeditLimits {
            max_delta_bytes: 8192,
            max_retained_bytes: 8192,
            ..Default::default()
        });
        let escaped = "\"\\\u{0001}".repeat(20);
        let (st, r2) = send(
            &s.app,
            "POST",
            "/api/v1/datasets/t/ontology/axioms",
            &[("content-type", "application/json")],
            &json!({
                "add": [{
                    "type": "AnnotationAssertion",
                    "property": "http://www.w3.org/2000/01/rdf-schema#comment",
                    "subject": entity,
                    "value": { "@value": escaped, "@language": "en" }
                }],
                "entity": entity,
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{r2}");
        let charged = s.state.coedit.retained_bytes();
        let ev2 = next_sse_chunk(&mut body).await.expect("escaped delta");
        let data2 = ev2
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .expect("SSE data line");
        let payload2: J = serde_json::from_str(data2).expect("delta2 JSON");
        assert_eq!(payload2["truncated"], false, "{payload2}");
        let encoded_item = serde_json::to_vec(&payload2["added"][0]).unwrap().len();
        assert!(
            charged >= encoded_item,
            "retained_bytes ({charged}) must charge at least the encoded summary ({encoded_item})"
        );
        drop(body);
        assert_eq!(s.state.coedit.retained_bytes(), 0);
    }
}

#[test]
fn post_diff_filtering_and_merge_index_respect_cancellation() {
    use sparkles::owl::{Class, Entity};

    let target = "http://ex.org/Target";
    let mut axioms: Vec<Axiom> = (0..200)
        .map(|i| {
            Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(format!(
                "http://ex.org/Other{i}"
            )))))
        })
        .collect();
    axioms.push(Axiom::new(AxiomKind::Declaration(Entity::Class(
        Class::new(target),
    ))));

    let r = Renderer::default();
    let limits = CoeditLimits::default();

    // 1. Cancellation during unrelated-tail filtering stops without finishing the scan.
    let mut polls = 0usize;
    let res = build_delta_checked(
        axioms.iter(),
        std::iter::empty(),
        Some(target),
        &r,
        &limits,
        &mut || {
            polls += 1;
            polls >= 2
        },
    );
    assert!(
        res.is_none(),
        "cancellation during post-diff entity filtering must stop immediately"
    );

    // 2. Cancellation during bounded OFN rendering stops inside axiom_controlled.
    let target_ax = Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(target))));
    let mut render_polls = 0usize;
    let res2 = build_delta_checked(
        std::iter::once(&target_ax),
        std::iter::empty(),
        Some(target),
        &r,
        &limits,
        &mut || {
            render_polls += 1;
            render_polls >= 4
        },
    );
    assert!(
        res2.is_none(),
        "cancellation during bounded axiom rendering must stop immediately"
    );

    // 3. Merge addition index (`index_remote_added`) checks cancellation while indexing.
    let cancel = Arc::new(AtomicBool::new(true));
    let opts = QueryOptions {
        cancel: Some(cancel),
        ..Default::default()
    };
    match index_remote_added(&axioms, &opts) {
        Err(MergePlanError::Store(Error::Cancelled)) => {}
        Ok(_) => panic!("cancelled index_remote_added must fail"),
        Err(_) => panic!("expected Error::Cancelled from index_remote_added"),
    }
}

#[test]
fn single_large_axiom_mentions_respects_cancellation_in_push_capped() {
    use sparkles::owl::{Class, ClassExpression};

    let target = "http://ex.org/Target";
    let huge = Axiom::disjoint_classes(
        (0..500).map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/Bulk{i}")))),
    );
    let r = Renderer::default();
    let limits = CoeditLimits::default();
    let mut polls = 0usize;
    let res = build_delta_checked(
        std::iter::once(&huge),
        std::iter::empty(),
        Some(target),
        &r,
        &limits,
        &mut || {
            polls += 1;
            polls >= 3
        },
    );
    assert!(
        res.is_none(),
        "cancellation must interrupt a single large axiom walk inside push_capped (polls={polls})"
    );
    assert_eq!(
        polls, 3,
        "walk must stop as soon as cancellation triggers instead of scanning the full axiom"
    );
}

#[test]
fn merge_planner_inner_scans_and_diff_collection_respect_cancellation() {
    use sparkles::owl::{Class, ClassExpression, Entity};

    // 1. `collect_axioms_polled` stops mid-diff collection instead of copying/draining everything.
    let raw: Vec<Axiom> = (0..100)
        .map(|i| {
            Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(format!(
                "http://ex.org/Diff{i}"
            )))))
        })
        .collect();
    let mut collect_polls = 0usize;
    let res = collect_axioms_polled(raw, |a| a, &mut || {
        collect_polls += 1;
        if collect_polls >= 4 {
            Err(MergePlanError::Store(Error::Cancelled))
        } else {
            Ok(())
        }
    });
    assert!(matches!(res, Err(MergePlanError::Store(Error::Cancelled))));
    assert_eq!(collect_polls, 4);

    // 2. `remote_added_conflicts` polls inside the inner scan over matching remote additions.
    let shared_kind = AxiomKind::Declaration(Entity::Class(Class::new("http://ex.org/Shared")));
    let local_ax = Axiom::new(shared_kind.clone());
    let matching_remote: Vec<Axiom> = (0..50).map(|_| Axiom::new(shared_kind.clone())).collect();
    let by_kind = index_remote_added(&matching_remote, &QueryOptions::default())
        .ok()
        .expect("index remote added");
    let mut inner_add_polls = 0usize;
    let res = remote_added_conflicts(&by_kind, std::slice::from_ref(&local_ax), &mut || {
        inner_add_polls += 1;
        if inner_add_polls >= 10 {
            Err(MergePlanError::Store(Error::Cancelled))
        } else {
            Ok(())
        }
    });
    assert!(matches!(res, Err(MergePlanError::Store(Error::Cancelled))));
    assert_eq!(
        inner_add_polls, 10,
        "cancellation must interrupt inside the matching remote-additions scan"
    );

    // 3. `remote_removed_declaration_conflicts` polls inside both the inner local-additions
    //    scan and inside a single large local axiom's `try_mentions` walk.
    let removed_decl = Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(
        "http://ex.org/Removed",
    ))));
    let huge_local = Axiom::disjoint_classes(
        (0..500).map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/Local{i}")))),
    );
    let empty_redeclared: HashSet<&str> = HashSet::new();
    let mut inner_rem_polls = 0usize;
    let res = remote_removed_declaration_conflicts(
        std::slice::from_ref(&removed_decl),
        std::slice::from_ref(&huge_local),
        &empty_redeclared,
        None,
        &mut || {
            inner_rem_polls += 1;
            if inner_rem_polls >= 5 {
                Err(MergePlanError::Store(Error::Cancelled))
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(res, Err(MergePlanError::Store(Error::Cancelled))));
    assert_eq!(
        inner_rem_polls, 5,
        "cancellation must interrupt inside the local-additions / large-axiom mention scan"
    );
}

#[test]
fn remote_added_conflicts_respects_cancellation_inside_large_core_and_annotations() {
    use sparkles::owl::{
        Annotation, AnnotationProperty, AnnotationValue, Class, ClassExpression, Entity, Literal,
    };

    // 1. Single large matching axiom core (500-class DisjointClasses): cancellation must
    //    interrupt both mid-hash and mid-core-equality rather than completing in 2 polls.
    let huge_core = Axiom::disjoint_classes(
        (0..500).map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/Wide{i}")))),
    );
    let remote_huge = huge_core.clone().annotated(Annotation::comment("remote"));
    let local_huge = huge_core.clone().annotated(Annotation::comment("local"));
    let by_huge = index_remote_added(std::slice::from_ref(&remote_huge), &QueryOptions::default())
        .ok()
        .expect("index remote huge");

    let mut hash_polls = 0usize;
    let res_hash = remote_added_conflicts(&by_huge, std::slice::from_ref(&local_huge), &mut || {
        hash_polls += 1;
        if hash_polls >= 10 {
            Err(MergePlanError::Store(Error::Cancelled))
        } else {
            Ok(())
        }
    });
    assert!(
        matches!(res_hash, Err(MergePlanError::Store(Error::Cancelled))),
        "cancellation must interrupt mid-hash on a single large axiom core (polls={hash_polls})"
    );
    assert_eq!(hash_polls, 10);

    // Let core hashing finish (~502 polls) and cancel inside the core structural equality walk.
    let mut eq_polls = 0usize;
    let res_eq = remote_added_conflicts(&by_huge, std::slice::from_ref(&local_huge), &mut || {
        eq_polls += 1;
        if eq_polls >= 520 {
            Err(MergePlanError::Store(Error::Cancelled))
        } else {
            Ok(())
        }
    });
    assert!(
        matches!(res_eq, Err(MergePlanError::Store(Error::Cancelled))),
        "cancellation must interrupt mid-equality on a single large matching core (polls={eq_polls})"
    );
    assert_eq!(eq_polls, 520);

    // 2. Small matching core with 500 shared annotations: cancellation must interrupt
    //    inside the annotation-set comparison instead of traversing the entire tree.
    let mut shared_ann_ax = Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(
        "http://ex.org/AnnHeavy",
    ))));
    for i in 0..500 {
        shared_ann_ax = shared_ann_ax.annotated(Annotation::new(
            AnnotationProperty::new(format!("http://ex.org/p{i:04}")),
            AnnotationValue::Literal(Literal::simple(format!("val-{i}"))),
        ));
    }
    let remote_ann = shared_ann_ax.clone();
    let local_ann = shared_ann_ax;
    let by_ann = index_remote_added(std::slice::from_ref(&remote_ann), &QueryOptions::default())
        .ok()
        .expect("index remote ann");

    let mut ann_polls = 0usize;
    let res_ann = remote_added_conflicts(&by_ann, std::slice::from_ref(&local_ann), &mut || {
        ann_polls += 1;
        if ann_polls >= 20 {
            Err(MergePlanError::Store(Error::Cancelled))
        } else {
            Ok(())
        }
    });
    assert!(
        matches!(res_ann, Err(MergePlanError::Store(Error::Cancelled))),
        "cancellation must interrupt inside a large shared annotation-set comparison (polls={ann_polls})"
    );
    assert_eq!(ann_polls, 20);
}

#[test]
fn index_remote_added_polled_interrupts_single_large_axiom_core() {
    use sparkles::owl::{Class, ClassExpression};

    let huge = Axiom::disjoint_classes(
        (0..500).map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/Idx{i}")))),
    );
    let mut polls = 0usize;
    let res = index_remote_added_polled(std::slice::from_ref(&huge), &mut || {
        polls += 1;
        if polls >= 8 {
            Err(MergePlanError::Store(Error::Cancelled))
        } else {
            Ok(())
        }
    });
    assert!(matches!(res, Err(MergePlanError::Store(Error::Cancelled))));
    assert_eq!(polls, 8);
}

#[test]
fn build_delta_checked_checks_stop_after_json_summary_sizing() {
    use sparkles::owl::{Class, Entity};

    let target = "http://ex.org/Target";
    let ax = Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(target))));
    let r = Renderer::default();
    let limits = CoeditLimits::default();

    // Count exact callbacks `r.axiom_controlled` performs for this single Declaration axiom.
    // Pre-JSON checks in `build_delta_checked` are:
    //   1 (push_capped loop) + 1 (try_mentions) + 1 (push_capped pre-render)
    //   + 1 (render_summary_bounded entry) + ofn_callbacks + 1 (post-OFN check)
    // = ofn_callbacks + 5.
    let mut ofn_callbacks = 0usize;
    let _ = r.axiom_controlled::<()>(&ax, &mut |_| {
        ofn_callbacks += 1;
        Ok(())
    });
    let pre_json_polls = ofn_callbacks + 5;

    // Flip stop strictly after the post-OFN check (simulating deadline/cancel arriving
    // during JSON summary construction and wire-size serialization).
    let mut polls = 0usize;
    let cancelled = build_delta_checked(
        std::iter::once(&ax),
        std::iter::empty(),
        Some(target),
        &r,
        &limits,
        &mut || {
            polls += 1;
            polls > pre_json_polls
        },
    );
    assert!(
        cancelled.is_none(),
        "build_delta_checked must reject the delta if stop fires during or after JSON summary sizing (polls={polls}, pre_json_polls={pre_json_polls})"
    );
    assert!(
        polls > pre_json_polls,
        "at least one post-JSON/post-build stop check must run (polls={polls}, pre_json_polls={pre_json_polls})"
    );
}

#[test]
fn historical_recompute_rejects_delta_when_deadline_expires_between_clock_samples() {
    use sparkles::owl::{Class, Entity};

    let target = "http://ex.org/Target";
    let ax = Axiom::new(AxiomKind::Declaration(Entity::Class(Class::new(target))));
    let r = Renderer::default();
    let limits = CoeditLimits::default();
    let cancel = AtomicBool::new(false);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(20);

    // Advance the clock past `deadline` immediately after the first sampled check (tick 1)
    // while the short delta finishes well before the next sample (tick 65).
    let mut clock_reads = 0usize;
    let expired = build_delta_with_deadline(
        std::iter::once(&ax),
        std::iter::empty(),
        Some(target),
        &r,
        &limits,
        &cancel,
        deadline,
        || {
            clock_reads += 1;
            if clock_reads == 1 {
                start
            } else {
                deadline + Duration::from_millis(1)
            }
        },
    );
    assert!(
        expired.is_none(),
        "completed short delta must be rejected when deadline expires between samples (clock_reads={clock_reads})"
    );
    assert_eq!(
        clock_reads, 2,
        "hot traversal should sample once and the unconditional post-build check should read the clock once more"
    );

    // When the clock remains before the deadline, the delta is accepted with the same 2 reads.
    let mut ok_reads = 0usize;
    let accepted = build_delta_with_deadline(
        std::iter::once(&ax),
        std::iter::empty(),
        Some(target),
        &r,
        &limits,
        &cancel,
        deadline,
        || {
            ok_reads += 1;
            start + Duration::from_secs(1)
        },
    );
    assert!(accepted.is_some());
    assert_eq!(accepted.unwrap().added.len(), 1);
    assert_eq!(ok_reads, 2);
}
