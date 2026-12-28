//! File-to-admin compatibility differs for each auxiliary index.
use super::*;

async fn put(s: &Server, path: &str, body: &str, expected: StatusCode) -> J {
    let r = send(&s.app, json_req("PUT", path, body)).await;
    assert_eq!(r.status, expected, "{path}: {}", r.text());
    let doc = r.json();
    if expected.is_success() {
        // Text and spatial return a task directly. A vector response wraps it.
        let task = if expected == StatusCode::ACCEPTED {
            &doc
        } else {
            &doc["task"]
        };
        let t = tasks::wait_done(&s.state, task["id"].as_str().unwrap()).await;
        assert_eq!(
            t.state,
            sparkles_runtime::state::task_state::DONE,
            "{:?}",
            t.message
        );
    }
    doc
}

#[cfg(feature = "text")]
#[tokio::test]
async fn text_legacy_and_versioned_inputs_keep_omitted_languages_unstemmed() {
    let s = server();
    let path = "/api/v1/datasets/ds/indexes/text";
    for body in [r#"{"maxHits":42}"#, r#"{"format":1,"maxHits":42}"#] {
        put(&s, path, body, StatusCode::ACCEPTED).await;
        let status = get_json(&s.app, path).await;
        assert_eq!(status["config"]["maxHits"], 42);
        assert!(status["config"].get("languages").is_none());
    }
    for body in [r#"{"format":2}"#, r#"{"format":"1"}"#] {
        let bad = put(&s, path, body, StatusCode::BAD_REQUEST).await;
        assert!(bad["error"].as_str().unwrap().contains("format"));
    }
    assert_eq!(get_json(&s.app, path).await["config"]["maxHits"], 42);
}

#[cfg(feature = "geo")]
#[tokio::test]
async fn spatial_migration_preserves_explicit_legacy_wgs84_setting() {
    let s = server();
    let path = "/api/v1/datasets/ds/indexes/geo";
    put(&s, path, "{}", StatusCode::ACCEPTED).await;
    assert_eq!(get_json(&s.app, path).await["config"]["wgs84"], true);
    let legacy: sparkles::geo::GeoConfig = serde_json::from_str(r#"{"formatVersion":1}"#).unwrap();
    assert!(!legacy.wgs84);
    put(
        &s,
        path,
        &serde_json::to_string(&legacy).unwrap(),
        StatusCode::ACCEPTED,
    )
    .await;
    let bad = put(&s, path, r#"{"formatVersion":2}"#, StatusCode::BAD_REQUEST).await;
    assert!(bad["error"].as_str().unwrap().contains("formatVersion"));
    assert_eq!(get_json(&s.app, path).await["config"]["wgs84"], false);
}

#[tokio::test]
async fn vector_admin_accepts_named_definitions_and_refuses_a_whole_file() {
    let s = server();
    let path = "/api/v1/datasets/ds/indexes/vector/example";
    let definition = r#"{"predicate":"urn:vector","dimension":3}"#;
    let created = put(&s, path, definition, StatusCode::CREATED).await;
    assert_eq!(created["index"]["name"], "example");
    let file = format!(r#"{{"formatVersion":1,"indexes":{{"example":{definition}}}}}"#);
    let bad = put(&s, path, &file, StatusCode::BAD_REQUEST).await;
    assert!(
        bad["error"]
            .as_str()
            .unwrap()
            .contains("one index definition")
    );
    assert_eq!(get_json(&s.app, path).await["dimension"], 3);
    let replaced = put(
        &s,
        path,
        r#"{"predicate":"urn:vector","dimension":3,"exactThreshold":11}"#,
        StatusCode::OK,
    )
    .await;
    assert_eq!(replaced["index"]["exactThreshold"], 11);
}
