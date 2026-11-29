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

#[tokio::test]
async fn presence_carries_no_axiom_text() {
    let s = server();
    let entity = "http://ex.org/Professor";
    let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";

    // `editingAxiom` is refused as an unknown field.
    let (st, j) = send(
        &s.app,
        "POST",
        "/$/ontology/t/coedit/presence",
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
        "/$/ontology/t/coedit/presence",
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
        &format!("/$/ontology/t/coedit/presence?entity={enc_entity}"),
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
                .uri(format!("/$/ontology/t/coedit/stream?entity={enc_entity}"))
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/entity?iri=http%3A%2F%2Fex.org%2FGhost",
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
        "/$/ontology/t/coedit/presence",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
        &[("content-type", "application/json")],
        &json!({ "graph": g2, "remove": [g2_comment] }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rdel}");

    let (st, rc) = send(
        &app,
        "POST",
        "/$/ontology/t/axioms",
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
                .uri("/$/ontology/t")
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/axioms",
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
        "/$/ontology/t/coedit/presence",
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
                    "/$/ontology/t/coedit/stream?entity={enc_entity}&sessionId=s1"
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
        &format!("/$/ontology/t/coedit/presence?entity={enc_entity}"),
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
        &format!("/$/ontology/t/coedit/presence?entity={enc_entity}"),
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
        "/$/ontology/t/coedit/presence",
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
                .uri(format!("/$/ontology/t/coedit/stream?entity={enc_entity}"))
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
    use crate::auth::{Auth, hash_password_with};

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
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("auth.toml");
        std::fs::write(&cfg_path, toml).unwrap();
        let (auth, _) = Auth::open(&cfg_path, dir.path()).unwrap();
        let mut state =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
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
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}"),
            &basic("main_reader"),
        )
        .await;
        let mut feat_sse = open_sse(
            &s.app,
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}&branch=feat"),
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
            "/$/ontology/ont/coedit/presence?branch=feat",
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
            &format!("/$/ontology/ont/coedit/presence?entity={enc_entity}"),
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
            "/$/ontology/ont/axioms?branch=feat",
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
            "/$/ontology/ont/axioms",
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
            &format!("/$/ontology/ont/coedit/presence?entity={enc_entity}&branch=feat"),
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
        let (s, _) = auth_server(&toml, &trig, oxrdfio::RdfFormat::TriG);
        let entity = "http://ex.org/Professor";
        let enc_entity = "http%3A%2F%2Fex.org%2FProfessor";
        let enc_open = "http%3A%2F%2Fex.org%2Fopen";

        let mut open_reader_sse = open_sse(
            &s.app,
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}&graph={enc_open}"),
            &basic("open_reader"),
        )
        .await;
        let mut admin_sse = open_sse(
            &s.app,
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}&graph={enc_open}"),
            &basic("admin"),
        )
        .await;
        let _ = next_sse_chunk(&mut open_reader_sse).await.unwrap();
        let _ = next_sse_chunk(&mut admin_sse).await.unwrap();

        // Multi-graph edit removes both `open-note` (from open) and `secret-note` (from secret).
        let (st, r) = send(
            &s.app,
            "POST",
            "/$/ontology/ont/axioms",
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

        // Multi-graph DELETE /entity also publishes only `open`'s axioms to the `open` room.
        let enc_course = "http%3A%2F%2Fex.org%2FCourse";
        let mut course_sse = open_sse(
            &s.app,
            &format!("/$/ontology/ont/coedit/stream?entity={enc_course}&graph={enc_open}"),
            &basic("open_reader"),
        )
        .await;
        let _ = next_sse_chunk(&mut course_sse).await.unwrap();

        let (st, rd) = send(
            &s.app,
            "DELETE",
            &format!(
                "/$/ontology/ont/entity?iri={enc_course}&graph={enc_open}&graph=http%3A%2F%2Fex.org%2Fsecret"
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
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}"),
            &basic("reader"),
        )
        .await;
        let _snap = next_sse_chunk(&mut sse).await.expect("snapshot");

        // Revoke reader's policy while the stream is waiting in recv, then commit.
        std::fs::write(&cfg_path, revoked).unwrap();
        s.state.auth.as_ref().unwrap().reload().unwrap();

        let (st, r) = send(
            &s.app,
            "POST",
            "/$/ontology/ont/axioms",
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

        let ev = next_sse_chunk(&mut sse).await.expect("access-changed");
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
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}"),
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
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/entity?iri=http%3A%2F%2Fex.org%2FCourse",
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
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/axioms",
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
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}&graph={enc_open}"),
            &basic("open_reader"),
        )
        .await;
        let _ = next_sse_chunk(&mut sse).await.unwrap();

        let (st, r) = send(
            &s.app,
            "POST",
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/coedit/presence",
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
            "/$/ontology/ont/coedit/presence",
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
            "/$/ontology/ont/coedit/presence",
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
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}"),
            &basic("alice"),
        )
        .await;
        let _ = next_sse_chunk(&mut alice_sse).await.unwrap();

        let (st, js429) = send(
            &s.app,
            "GET",
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}"),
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
            &format!("/$/ontology/ont/coedit/stream?entity={enc_entity}"),
            &basic("bob"),
        )
        .await;
        let _ = next_sse_chunk(&mut bob_sse).await.unwrap();

        // Oversized delta exceeds max_delta_bytes (64) -> delivered with truncated: true and empty lists.
        let big = "x".repeat(300);
        let (st, r) = send(
            &s.app,
            "POST",
            "/$/ontology/ont/axioms",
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
            "/$/ontology/ont/axioms",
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
            &format!("/$/ontology/ont/coedit/presence?entity={enc_entity}&sessionId=a1"),
            &[("authorization", &basic("alice"))],
            "",
        )
        .await;
        let _ = send(
            &s.app,
            "DELETE",
            &format!("/$/ontology/ont/coedit/presence?entity={enc_entity}&sessionId=b1"),
            &[("authorization", &basic("bob"))],
            "",
        )
        .await;
        assert_eq!(s.state.coedit.stats(), (0, 0, 0));
        assert_eq!(s.state.coedit.retained_bytes(), 0);
    }
}
