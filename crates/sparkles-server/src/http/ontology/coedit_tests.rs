//! Integration tests for Ontology Workbench real-time co-editing (spec U12, item 629):
//! presence lifecycle and TTL, SSE broadcast and shutdown drain, concurrent non-conflicting
//! axiom merge, deterministic conflict refusal, memory/connection bounds, and auth/grant
//! isolation.

use super::*;
use crate::http::router;
use crate::obs::Phase;
use crate::state::{AppState, DbType};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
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
        "/$/ontology/t/coedit/presence",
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
        "/$/ontology/t/coedit/presence",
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
        &format!("/$/ontology/t/coedit/presence?entity={enc_entity}&sessionId=sess-b"),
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
        &format!("/$/ontology/t/coedit/presence?entity={enc_entity}"),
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
        "/$/ontology/t/coedit/presence",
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
                    "/$/ontology/t/coedit/stream?entity={enc_entity}&sessionId=stream-owner"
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
        "/$/ontology/t/coedit/presence",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/entity?iri=http%3A%2F%2Fex.org%2FProfessor",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/entity?iri=http%3A%2F%2Fex.org%2FCourse",
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Editor B tries to add an annotation to :Course from base_head
    let (st, rb) = send(
        &s.app,
        "POST",
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/coedit/presence",
        &[("content-type", "application/json")],
        &json!({ "entity": e1, "sessionId": "s1" }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Second session in same room exceeds max_total_sessions / max_editors_per_room
    let (st, j) = send(
        &s.app,
        "POST",
        "/$/ontology/t/coedit/presence",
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
        "/$/ontology/t/coedit/presence",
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
                .uri("/$/ontology/t/coedit/stream?entity=http%3A%2F%2Fex.org%2FProfessor")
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
        "/$/ontology/t/coedit/stream?entity=http%3A%2F%2Fex.org%2FProfessor",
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
    use crate::auth::{Auth, config::FileConfig, hash_password_with};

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
        &format!("/$/ontology/ont/coedit/presence?entity={enc_entity}"),
        &[("authorization", &basic("outsider"))],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Reader can join in viewing mode, and displayName cannot spoof another user
    let (st, jr) = send(
        &app,
        "POST",
        "/$/ontology/ont/coedit/presence",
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
        "/$/ontology/ont/coedit/presence",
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
        &format!("/$/ontology/ont/coedit/presence?entity={enc_entity}&sessionId=r1"),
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
            "/$/ontology/ont/coedit/presence?entity={enc_entity}&graph=http%3A%2F%2Fex.org%2Fopen"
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
            "/$/ontology/ont/coedit/presence?entity={enc_entity}&graph=http%3A%2F%2Fex.org%2Fsecret"
        ),
        &[("authorization", &basic("openonly"))],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{j}");
    assert_eq!(j["code"], "graph-forbidden");
}
