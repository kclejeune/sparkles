//! The description against real responses: a server with history, stored queries,
//! search indexes, reasoning, write-time validation and a backup answers the admin
//! routes, and each body must match its operation's `200` schema.

use super::*;
use crate::state::{AppState, DbType};
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use serde_json::{Value as J, json};
pub(crate) use sparkles_openapi::mismatch;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

#[cfg(feature = "ontology")]
#[tokio::test]
async fn kept_classification_and_projection_responses_match_typed_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let state =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let ds = state.attach("kept", DbType::Mem, None).unwrap();
    ds.dataset.update("PREFIX : <urn:> PREFIX owl: <http://www.w3.org/2002/07/owl#> INSERT DATA { :A a owl:Class ; owl:equivalentClass :B . :B a owl:Class . }").unwrap();
    let ds_excluded = state.attach("kept_excluded", DbType::Mem, None).unwrap();
    ds_excluded.dataset.update("PREFIX : <urn:> PREFIX owl: <http://www.w3.org/2002/07/owl#> INSERT DATA { :A a owl:Class ; owl:equivalentClass :B . :B a owl:Class . :x a :A . }").unwrap();
    let app = crate::http::router(state);
    let doc = build("test");
    let path = "/api/v1/datasets/{ds}/ontology/classification";
    let missing = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept/ontology/classification",
        None,
    )
    .await;
    assert_eq!(missing["status"], "unavailable");
    let frame = checked(
        &doc,
        &app,
        "POST",
        "/api/v1/datasets/{ds}/ontology/classify",
        "/api/v1/datasets/kept/ontology/classify",
        Some(json!({"projection":"frame","about":"urn:A","limit":1})),
    )
    .await;
    assert_eq!(frame["frame"]["equivalents"]["items"][0]["iri"], "urn:B");
    assert_eq!(frame["frame"]["result"]["assertions"], true);
    let terminology = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept/ontology/classification",
        None,
    )
    .await;
    assert_eq!(terminology["status"], "unavailable");
    let status = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept/ontology/classification?assertions=true&about=urn%3AA",
        None,
    )
    .await;
    assert_eq!(status["status"], "available");
    assert_eq!(status["entity"]["incomplete"], false);
    assert_eq!(
        status["result"]["resultId"],
        frame["frame"]["result"]["resultId"]
    );
    for part in ["parents", "equivalents", "sources", "excluded"] {
        let about = if matches!(part, "parents" | "equivalents") {
            "&about=urn%3AA"
        } else {
            ""
        };
        let reply = checked(
            &doc,
            &app,
            "GET",
            path,
            &format!("/api/v1/datasets/kept/ontology/classification?assertions=true&part={part}{about}&limit=1"),
            None,
        )
        .await;
        assert_eq!(reply["status"], "available");
        assert!(reply["page"].is_object());
    }
    let full = checked(
        &doc,
        &app,
        "POST",
        "/api/v1/datasets/{ds}/ontology/classify",
        "/api/v1/datasets/kept/ontology/classify",
        Some(json!({"about":"urn:A","nodes":true,"limit":10})),
    )
    .await;
    assert_eq!(full["class"]["incomplete"], false);
    assert!(full["nodes"].is_array());
    assert!(full["stats"]["unmapped"].is_u64());
    let elk = checked(
        &doc,
        &app,
        "POST",
        "/api/v1/datasets/{ds}/ontology/classify",
        "/api/v1/datasets/kept/ontology/classify",
        Some(json!({"about":"urn:A","elOnly":true})),
    )
    .await;
    assert_eq!(elk["classificationSource"]["producer"]["elOnly"], true);
    let kept_elk = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept/ontology/classification?elOnly=true&assertions=true",
        None,
    )
    .await;
    assert_eq!(kept_elk["status"], "available");
    assert_eq!(kept_elk["result"]["elOnly"], true);
    assert_eq!(kept_elk["result"]["resultId"], elk["resultId"]);
    let abox = checked(
        &doc,
        &app,
        "POST",
        "/api/v1/datasets/{ds}/ontology/classify",
        "/api/v1/datasets/kept_excluded/ontology/classify",
        Some(json!({"about":"urn:A","assertions":true})),
    )
    .await;
    assert_eq!(abox["classificationSource"]["producer"]["assertions"], true);
    let kept_abox = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept_excluded/ontology/classification?assertions=true",
        None,
    )
    .await;
    assert_eq!(kept_abox["status"], "available");
    assert_eq!(kept_abox["result"]["assertions"], true);
    assert_eq!(kept_abox["outcome"]["complete"], true);
    let receipt_schema = &doc["paths"]["/api/v1/datasets/{ds}/ontology/classify"]["post"]["responses"]
        ["200"]["content"]["application/x-sparkles+json"]["schema"];
    for (uri, accept, target) in [
        (
            "/api/v1/datasets/kept/ontology/classify?receipt=true",
            None,
            "urn:kept:tax-query",
        ),
        (
            "/api/v1/datasets/kept/ontology/classify",
            Some("application/x-sparkles+json"),
            "urn:kept:tax-accept",
        ),
    ] {
        let (code, headers, receipt_body) = call_as_with_headers(
            &app,
            "POST",
            uri,
            Some(json!({"target": target, "about": "urn:A"})),
            accept,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{uri}: {receipt_body}");
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/x-sparkles+json"),
            "{uri}: {headers:?}"
        );
        assert_eq!(
            mismatch(&doc, receipt_schema, &receipt_body, "$"),
            None,
            "{uri}: {receipt_body}"
        );
        assert!(receipt_body["commit"].is_object());
        assert!(receipt_body["written"]["committed"].is_boolean());
    }
    let excluded_full = checked(
        &doc,
        &app,
        "POST",
        "/api/v1/datasets/{ds}/ontology/classify",
        "/api/v1/datasets/kept_excluded/ontology/classify",
        Some(json!({"about":"urn:A","nodes":true,"limit":10,"assertions":false})),
    )
    .await;
    assert_eq!(excluded_full["complete"], false, "{excluded_full}");
    assert_eq!(excluded_full["partial"], false, "{excluded_full}");
    assert_eq!(excluded_full["consistency"], "unknown", "{excluded_full}");
    assert_eq!(
        excluded_full["class"]["incomplete"], true,
        "{excluded_full}"
    );
    assert!(
        excluded_full["excludedCount"].as_u64() >= Some(1),
        "{excluded_full}"
    );
    assert!(
        !excluded_full["excluded"].as_array().unwrap().is_empty(),
        "{excluded_full}"
    );
    assert_eq!(
        excluded_full["excluded"][0]["rule"], "assertion-not-read",
        "{excluded_full}"
    );
    let excluded_frame = checked(
        &doc,
        &app,
        "POST",
        "/api/v1/datasets/{ds}/ontology/classify",
        "/api/v1/datasets/kept_excluded/ontology/classify",
        Some(json!({"projection":"frame","about":"urn:A","limit":10,"assertions":false})),
    )
    .await;
    assert_eq!(
        excluded_frame["frame"]["incomplete"], true,
        "{excluded_frame}"
    );
    assert!(
        !excluded_frame["frame"]["excluded"]["items"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{excluded_frame}"
    );
    let excluded_status = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept_excluded/ontology/classification?about=urn%3AA",
        None,
    )
    .await;
    assert_eq!(excluded_status["status"], "available", "{excluded_status}");
    assert_eq!(
        excluded_status["outcome"]["partial"], false,
        "{excluded_status}"
    );
    assert_eq!(
        excluded_status["outcome"]["complete"], false,
        "{excluded_status}"
    );
    assert_eq!(
        excluded_status["entity"]["incomplete"], true,
        "{excluded_status}"
    );
    assert!(
        excluded_status["outcome"]["excludedCount"].as_u64() >= Some(1),
        "{excluded_status}"
    );
    let excluded_page = checked(
        &doc,
        &app,
        "GET",
        path,
        "/api/v1/datasets/kept_excluded/ontology/classification?part=excluded&limit=10",
        None,
    )
    .await;
    assert!(
        !excluded_page["page"]["items"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{excluded_page}"
    );
    assert_eq!(
        excluded_page["page"]["items"][0]["gap"]["kind"], "omitted",
        "{excluded_page}"
    );
}

#[test]
fn the_validator_checks_what_it_reads() {
    let doc = json!({ "components": { "schemas": { "N": { "type": "integer" } } } });
    let s = json!({
        "type": "object",
        "required": ["a"],
        "properties": {
            "a": { "$ref": "#/components/schemas/N" },
            "b": { "oneOf": [{ "const": "all" }, { "type": "array", "items": { "type": "string" } }] },
            "c": { "type": ["string", "null"] },
        },
    });
    assert!(mismatch(&doc, &s, &json!({ "a": 1, "b": "all", "c": null }), "$").is_none());
    assert!(mismatch(&doc, &s, &json!({ "a": 1, "b": ["x"] }), "$").is_none());
    assert!(mismatch(&doc, &s, &json!({ "b": "all" }), "$").is_some());
    assert!(mismatch(&doc, &s, &json!({ "a": 1.5 }), "$").is_some());
    assert!(mismatch(&doc, &s, &json!({ "a": 1, "b": "some" }), "$").is_some());
    assert!(mismatch(&doc, &s, &json!({ "a": 1, "b": [1] }), "$").is_some());
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<J>) -> (StatusCode, J) {
    call_as(app, method, uri, body, None).await
}

#[test]
fn commit_schema_preserves_hidden_counts_without_accepting_invalid_counts() {
    let doc = build("test");
    let schema = &doc["components"]["schemas"]["Commit"];
    let mut commit = json!({
        "seq": 2, "parent": 1, "ref": "commit:2", "kind": "update",
        "generation": "gen-0001", "bulk": false
    });
    assert_eq!(mismatch(&doc, schema, &commit, "$"), None);
    for (field, value) in [
        ("inserted", json!(0)),
        ("deleted", json!(1)),
        ("quads", json!(10)),
        ("exact", json!(false)),
    ] {
        commit[field] = value;
    }
    assert_eq!(mismatch(&doc, schema, &commit, "$"), None);
    commit["quads"] = json!("hidden");
    assert!(mismatch(&doc, schema, &commit, "$").is_some());
    commit.as_object_mut().unwrap().remove("quads");
    commit.as_object_mut().unwrap().remove("seq");
    assert!(mismatch(&doc, schema, &commit, "$").is_some());
}

/// `call` with an `Accept` header, returning the status, headers and JSON body.
async fn call_as_with_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<J>,
    accept: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, J) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(a) = accept {
        req = req.header("accept", a);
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
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let j = serde_json::from_slice(&bytes).unwrap_or(J::Null);
    (status, headers, j)
}

/// `call` with an `Accept` header.
async fn call_as(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<J>,
    accept: Option<&str>,
) -> (StatusCode, J) {
    let (status, _, j) = call_as_with_headers(app, method, uri, body, accept).await;
    (status, j)
}

fn operation(doc: &J, template: &str, method: &str) -> J {
    let method = method.to_ascii_lowercase();
    if let Some(kind) = template.strip_prefix("/api/v1/datasets/{ds}/settings/")
        && kind != "history"
        && kind != "{kind}"
    {
        let mut operation = doc["paths"]["/api/v1/datasets/{ds}/settings/{kind}"][&method].clone();
        let spec = &operation["x-sparkles-kinds"][kind];
        assert!(spec.is_object(), "{method} {template}");
        let request = spec["requestVariant"].as_u64();
        let response = spec["responseVariant"].as_u64();
        if let Some(i) = request {
            let schema = &mut operation["requestBody"]["content"]["application/json"]["schema"];
            *schema = schema["anyOf"][i as usize].take();
        }
        if let Some(i) = response {
            let schema =
                &mut operation["responses"]["200"]["content"]["application/json"]["schema"];
            *schema = schema["anyOf"][i as usize].take();
        }
        return operation;
    }
    doc["paths"][template][method].clone()
}

/// Send `method uri` with a JSON `body`, and check the body against the operation's JSON
/// request schema and the answer against the JSON schema of its status, which must be a
/// success. The answer's body.
async fn checked(
    doc: &J,
    app: &axum::Router,
    method: &str,
    template: &str,
    uri: &str,
    body: Option<J>,
) -> J {
    let op = operation(doc, template, method);
    assert!(!op.is_null(), "no {method} {template}");
    if let Some(b) = &body {
        let sch = &op["requestBody"]["content"]["application/json"]["schema"];
        assert!(
            !sch.is_null(),
            "{method} {template} has no JSON request schema"
        );
        if let Some(m) = mismatch(doc, sch, b, "$") {
            panic!("the request of {method} {uri} does not match its schema: {m}\n{b}");
        }
    }
    let (s, j) = call_as(app, method, uri, body, Some("application/json")).await;
    assert!(s.is_success(), "{method} {uri}: {s} {j}");
    let mut resp = &op["responses"][s.as_str()];
    if let Some(r) = resp.get("$ref").and_then(J::as_str) {
        resp = &doc["components"]["responses"][r.trim_start_matches("#/components/responses/")];
    }
    let sch = &resp["content"]["application/json"]["schema"];
    assert!(!sch.is_null(), "{method} {template} has no {s} JSON schema");
    if let Some(m) = mismatch(doc, sch, &j, "$") {
        panic!("{method} {uri} does not match the {s} schema of {template}: {m}\n{j}");
    }
    j
}

/// Poll `uri` until `done` holds for its body.
async fn until(app: &axum::Router, uri: &str, done: impl Fn(&J) -> bool) {
    for _ in 0..3000 {
        let (s, j) = call(app, "GET", uri, None).await;
        if s == StatusCode::OK && done(&j) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{uri} did not get ready");
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn automatic_routing_decision_and_budget_error_match_query_setting_schema() {
    let doc = build("test");
    for limit in [None, Some(1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
        state.limits.query_memory_bytes = limit;
        let state = Arc::new(state);
        let ds = state.attach("r", DbType::Mem, None).unwrap();
        ds.dataset
            .update(
                "INSERT DATA { <urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> }",
            )
            .unwrap();
        ds.dataset
            .set_query_reasoning(Some(sparkles::reasoning::QuerySetting {
                default: Some("demand".into()),
                profile: Some("auto".into()),
                ..Default::default()
            }))
            .unwrap();
        let app = crate::http::router(state);
        let response = checked(
            &doc,
            &app,
            "GET",
            "/api/v1/datasets/{ds}/settings/reason-query",
            "/api/v1/datasets/r/settings/reason-query",
            None,
        )
        .await;
        let routing = &response["routing"];
        if limit.is_some() {
            assert_eq!(routing.as_object().unwrap().len(), 1);
            assert!(
                routing["error"]
                    .as_str()
                    .unwrap()
                    .to_ascii_lowercase()
                    .contains("memory"),
                "{response}"
            );
        } else {
            assert_eq!(routing["resolvedProfile"], "rdfs-simple", "{response}");
        }
    }
}

#[tokio::test]
async fn admin_responses_match_their_schemas() {
    let dir = tempfile::tempdir().unwrap();
    // mutable for the backup state, in builds that have it
    #[cfg_attr(not(feature = "backup"), allow(unused_mut))]
    let mut st = AppState::new(
        &dir.path().join("data"),
        Default::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    #[cfg(feature = "backup")]
    {
        st.backup = Some(Arc::new(
            crate::backup::BackupState::new(&dir.path().join("data"), None, 2).unwrap(),
        ));
    }
    let st = Arc::new(st);
    st.attach("h", DbType::Persistent, None).unwrap();
    let app = crate::http::router(st.clone());
    let update = "PREFIX ex: <http://example.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
        PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
        INSERT DATA { ex:a a rdfs:Class ; rdfs:label \"alpha\"@en ; ex:emb \"[1,0,0]\"^^<urn:x-sparkles:vector> . \
        ex:b rdfs:subClassOf ex:a ; rdfs:label \"beta\" . ex:x a ex:b ; geo:hasGeometry ex:gx . \
        ex:gx geo:asWKT \"POINT(1 2)\"^^geo:wktLiteral }";
    let res = app
        .clone()
        .oneshot(
            Request::post("/h/update")
                .header("content-type", "application/sparql-update")
                .body(Body::from(update))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(res.status().is_success());
    // the routes to check, after the features they report on are set up
    #[cfg_attr(
        not(any(
            feature = "text",
            feature = "geo",
            feature = "reasoning",
            feature = "backup",
            feature = "shacl"
        )),
        allow(unused_mut)
    )]
    let mut routes: Vec<(&str, &str)> = vec![
        (
            "/api/v1/datasets/{ds}/settings/retention",
            "/api/v1/datasets/h/settings/retention",
        ),
        (
            "/api/v1/datasets/{ds}/snapshots",
            "/api/v1/datasets/h/snapshots",
        ),
        (
            "/api/v1/datasets/{ds}/snapshots/{name}",
            "/api/v1/datasets/h/snapshots/v1",
        ),
        (
            "/api/v1/datasets/{ds}/changes",
            "/api/v1/datasets/h/changes?subject=http://example.org/a",
        ),
        (
            "/api/v1/datasets/{ds}/stored-queries",
            "/api/v1/datasets/h/stored-queries",
        ),
        (
            "/api/v1/datasets/{ds}/stored-queries/{name}",
            "/api/v1/datasets/h/stored-queries/labels",
        ),
        (
            "/api/v1/datasets/{ds}/indexes/vector",
            "/api/v1/datasets/h/indexes/vector",
        ),
        (
            "/api/v1/datasets/{ds}/indexes/vector/{name}",
            "/api/v1/datasets/h/indexes/vector/v1",
        ),
        (
            "/api/v1/datasets/{ds}/settings/evidence",
            "/api/v1/datasets/h/settings/evidence",
        ),
        (
            "/api/v1/datasets/{ds}/evidence/holds",
            "/api/v1/datasets/h/evidence/holds",
        ),
    ];
    let put = |uri: &'static str, body: J| {
        let app = app.clone();
        async move {
            let (s, j) = call(&app, "PUT", uri, Some(body)).await;
            assert!(s.is_success(), "{uri}: {s} {j}");
        }
    };
    let post = |uri: &'static str, body: J| {
        let app = app.clone();
        async move {
            let (s, j) = call(&app, "POST", uri, Some(body)).await;
            assert!(s.is_success(), "{uri}: {s} {j}");
        }
    };
    let doc = build("0.0.0");
    let schema = |template: &str| {
        operation(&doc,template,"get")["responses"]["200"]["content"]["application/json"]["schema"]
            .clone()
    };
    // validation is off first: {config: null}. A build without SHACL answers `501`.
    #[cfg(feature = "shacl")]
    {
        let (_, j) = call(&app, "GET", "/api/v1/datasets/h/settings/validation", None).await;
        assert_eq!(
            mismatch(
                &doc,
                &schema("/api/v1/datasets/{ds}/settings/validation"),
                &j,
                "$"
            ),
            None
        );
    }
    put(
        "/api/v1/datasets/h/stored-queries/labels",
        json!({ "query": "SELECT ?s ?l WHERE { ?s <http://www.w3.org/2000/01/rdf-schema#label> ?l }", "description": "labels" }),
    )
    .await;
    post(
        "/api/v1/datasets/h/snapshots",
        json!({ "name": "v1", "note": "first" }),
    )
    .await;
    put(
        "/api/v1/datasets/h/indexes/vector/v1",
        json!({ "predicate": "http://example.org/emb", "dimension": 3 }),
    )
    .await;
    until(&app, "/api/v1/datasets/h/indexes/vector/v1", |j| {
        j["state"] == "ready"
    })
    .await;
    put(
        "/api/v1/datasets/h/settings/evidence",
        json!({ "format": 1, "profile": 1, "enabled": true,
                "sourceRecords": ["urn:ev:s"], "proposals": ["urn:ev:p"] }),
    )
    .await;
    #[cfg(feature = "shacl")]
    {
        put(
            "/api/v1/datasets/h/settings/validation",
            json!({ "mode": "warn", "shapes": { "inline": "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://example.org/> . ex:S a sh:NodeShape ; sh:targetClass ex:Thing ; sh:property [ sh:path ex:p ; sh:maxCount 1 ] ." } }),
        )
        .await;
        routes.push((
            "/api/v1/datasets/{ds}/settings/validation",
            "/api/v1/datasets/h/settings/validation",
        ));
    }
    #[cfg(feature = "text")]
    {
        put(
            "/api/v1/datasets/h/indexes/text",
            json!({ "languages": ["en", "ja"] }),
        )
        .await;
        until(&app, "/api/v1/datasets/h/indexes/text", |j| {
            j["state"] == "ready"
        })
        .await;
        routes.push((
            "/api/v1/datasets/{ds}/indexes/text",
            "/api/v1/datasets/h/indexes/text",
        ));
    }
    #[cfg(feature = "geo")]
    {
        put("/api/v1/datasets/h/indexes/geo", json!({})).await;
        until(&app, "/api/v1/datasets/h/indexes/geo", |j| {
            j["state"] == "ready"
        })
        .await;
        routes.push((
            "/api/v1/datasets/{ds}/indexes/geo",
            "/api/v1/datasets/h/indexes/geo",
        ));
    }
    #[cfg(feature = "reasoning")]
    {
        post("/api/v1/datasets/h/reasoning", json!({ "profile": "rdfs" })).await;
        until(&app, "/api/v1/datasets/h/reasoning", |j| {
            j["inferred"].as_u64() > Some(0)
        })
        .await;
        routes.push((
            "/api/v1/datasets/{ds}/reasoning",
            "/api/v1/datasets/h/reasoning",
        ));
    }
    #[cfg(feature = "backup")]
    {
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let (s, j) = call(
            &app,
            "POST",
            "/api/v1/server/backups/repositories",
            Some(json!({ "name": "r1", "type": "fs", "path": repo })),
        )
        .await;
        assert!(s.is_success(), "{s} {j}");
        assert_eq!(
            mismatch(&doc, &sref("Repository"), &j, "$"),
            None,
            "the created repository"
        );
        post(
            "/api/v1/datasets/h/backups",
            json!({ "repository": "r1", "note": "n" }),
        )
        .await;
        until(&app, "/api/v1/datasets/h/backups", |j| {
            j["backups"].as_array().is_some_and(|b| !b.is_empty())
        })
        .await;
        let (_, list) = call(&app, "GET", "/api/v1/datasets/h/backups", None).await;
        let name = list["backups"][0]["name"].as_str().unwrap().to_string();
        let one = format!("/api/v1/datasets/h/backups/r1/{name}");
        let (s, j) = call(&app, "GET", &one, None).await;
        assert_eq!(s, StatusCode::OK, "{j}");
        assert_eq!(
            mismatch(
                &doc,
                &schema("/api/v1/datasets/{ds}/backups/{repo}/{backup}"),
                &j,
                "$"
            ),
            None
        );
        routes.extend([
            (
                "/api/v1/server/backups/repositories",
                "/api/v1/server/backups/repositories",
            ),
            (
                "/api/v1/server/backups/repositories/{repo}",
                "/api/v1/server/backups/repositories/r1",
            ),
            (
                "/api/v1/datasets/{ds}/backups",
                "/api/v1/datasets/h/backups",
            ),
            (
                "/api/v1/server/backups/repositories/{repo}/backups",
                "/api/v1/server/backups/repositories/r1/backups",
            ),
        ]);
    }
    more_answers(&doc, &app).await;
    for (template, uri) in routes {
        let (s, j) = call(&app, "GET", uri, None).await;
        assert_eq!(s, StatusCode::OK, "{uri}: {j}");
        let sch = schema(template);
        assert!(!sch.is_null(), "{template} has no 200 JSON schema");
        if let Some(m) = mismatch(&doc, &sch, &j, "$") {
            panic!("{uri} does not match the schema of {template}: {m}\n{j}");
        }
    }
}

/// Wait for a task to end, and require that it did its work.
#[cfg(feature = "backup")]
async fn finished(app: &axum::Router, task: &J) {
    let id = task["id"].as_str().expect("a task id");
    let uri = format!("/api/v1/server/tasks/{id}");
    for _ in 0..3000 {
        let (s, j) = call(app, "GET", &uri, None).await;
        assert_eq!(s, StatusCode::OK, "{uri}: {j}");
        match j["state"].as_str() {
            Some("done") => return,
            Some("failed" | "cancelled") => panic!("{uri}: {j}"),
            _ => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    panic!("{uri} did not finish");
}

/// The answers of the routes beyond the admin `GET`s: Fuseki's services, compaction,
/// diffs, the change feed, write previews and the feature routes, with their requests.
async fn more_answers(doc: &J, app: &axum::Router) {
    let c = |m: &'static str, t: &'static str, u: &'static str, b: Option<J>| {
        let (doc, app) = (doc.clone(), app.clone());
        async move { checked(&doc, &app, m, t, u, b).await }
    };
    c("GET", "/$/metrics", "/$/metrics?format=json", None).await;
    c("GET", "/$/stats", "/$/stats", None).await;
    c("GET", "/$/stats/{ds}", "/$/stats/h", None).await;
    c("GET", "/$/backups-list", "/$/backups-list", None).await;
    for (t, u) in [
        (
            "/$/validate/query",
            "/$/validate/query?query=SELECT%20*%20WHERE%20%7B%7D",
        ),
        ("/$/validate/query", "/$/validate/query?query=SELEC"),
        (
            "/$/validate/update",
            "/$/validate/update?update=CLEAR%20ALL",
        ),
        ("/$/validate/iri", "/$/validate/iri?iri=http://e/x&iri=rel"),
        (
            "/$/validate/data",
            "/$/validate/data?data=%3Curn:a%3E%20%3Curn:b%3E%20.",
        ),
        (
            "/$/validate/langtag",
            "/$/validate/langtag?langtag=en-Latn-US&langtag=en%20US",
        ),
    ] {
        c("GET", t, u, None).await;
    }
    c(
        "GET",
        "/api/v1/datasets/{ds}/settings/compaction",
        "/api/v1/datasets/h/settings/compaction",
        None,
    )
    .await;
    c(
        "GET",
        "/api/v1/datasets/{ds}/tiering",
        "/api/v1/datasets/h/tiering",
        None,
    )
    .await;
    let j = c(
        "GET",
        "/api/v1/datasets/{ds}/commit-graph",
        "/api/v1/datasets/h/commit-graph",
        None,
    )
    .await;
    assert_eq!(j["branches"][0]["name"], "main", "{j}");
    c(
        "PUT",
        "/api/v1/datasets/{ds}/settings/compaction",
        "/api/v1/datasets/h/settings/compaction",
        Some(json!({ "deltaRatio": 0.5, "partial": "off" })),
    )
    .await;
    let j = c(
        "GET",
        "/api/v1/datasets/{ds}/diff",
        "/api/v1/datasets/h/diff?from=0&quads=true",
        None,
    )
    .await;
    assert!(j["added"].as_u64() > Some(0), "{j}");
    let j = c(
        "GET",
        "/api/v1/datasets/{ds}/change-feed",
        "/api/v1/datasets/h/change-feed?after=0",
        None,
    )
    .await;
    assert!(!j["commits"].as_array().unwrap().is_empty(), "{j}");
    c(
        "GET",
        "/api/v1/datasets/{ds}/stored-queries/{name}/versions",
        "/api/v1/datasets/h/stored-queries/labels/versions",
        None,
    )
    .await;
    c(
        "POST",
        "/api/v1/datasets/{ds}/indexes/vector/{name}/recall",
        "/api/v1/datasets/h/indexes/vector/v1/recall?samples=1&k=1",
        None,
    )
    .await;
    c(
        "PUT",
        "/api/v1/datasets/{ds}/settings/retention",
        "/api/v1/datasets/h/settings/retention",
        Some(json!({
            "keepCommits": 100, "keepAge": "7d",
            "schedules": [{ "prefix": "daily", "every": "1d", "keepLast": 3 }],
            "catalog": { "keepCommits": 1000 },
            "changeLog": { "enabled": true, "maxBytes": "1GiB" },
        })),
    )
    .await;
    c(
        "POST",
        "/api/v1/datasets/{ds}/snapshots",
        "/api/v1/datasets/h/snapshots",
        Some(json!({ "name": "v2", "at": 1, "note": "n", "expires": "1d", "warm": false })),
    )
    .await;
    c(
        "GET",
        "/api/v1/datasets/{ds}/settings/rdfs",
        "/api/v1/datasets/h/settings/rdfs",
        None,
    )
    .await;
    let j = c(
        "PUT",
        "/api/v1/datasets/{ds}/settings/rdfs",
        "/api/v1/datasets/h/settings/rdfs",
        Some(json!({ "graph": "default" })),
    )
    .await;
    assert_eq!(j["enabled"], true, "{j}");
    c(
        "DELETE",
        "/api/v1/datasets/{ds}/settings/rdfs",
        "/api/v1/datasets/h/settings/rdfs",
        None,
    )
    .await;
    // a dry run answers in JSON whatever the update's media type
    let res = app
        .clone()
        .oneshot(
            Request::post("/h/update?dryRun=true&changes=5")
                .header("content-type", "application/sparql-update")
                .body(Body::from(
                    "INSERT DATA { <http://example.org/c> <http://example.org/p> 1 }",
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let j: J = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(mismatch(doc, &sref("DryRunReport"), &j, "$"), None, "{j}");
    // the report names the guard that /$/validation installed above
    #[cfg(feature = "shacl")]
    assert!(j["validation"].is_object(), "{j}");
    #[cfg(feature = "shacl")]
    {
        let j = c(
            "GET",
            "/api/v1/datasets/{ds}/schema/constraints",
            "/api/v1/datasets/h/schema/constraints?shapes=guard",
            None,
        )
        .await;
        assert_eq!(j["constraints"]["sources"][0]["kind"], "guard", "{j}");
    }
    #[cfg(feature = "reasoning")]
    {
        c(
            "GET",
            "/api/v1/datasets/{ds}/reasoning/diagnostics",
            "/api/v1/datasets/h/reasoning/diagnostics",
            None,
        )
        .await;
        c(
            "PUT",
            "/api/v1/datasets/{ds}/settings/reason-auto",
            "/api/v1/datasets/h/settings/reason-auto",
            Some(json!({ "enabled": true, "debounceSeconds": 5 })),
        )
        .await;
    }
    #[cfg(feature = "text")]
    {
        let j = c(
            "GET",
            "/api/v1/datasets/{ds}/search/text",
            "/api/v1/datasets/h/search/text?q=alpha&highlight=true",
            None,
        )
        .await;
        assert!(!j["hits"].as_array().unwrap().is_empty(), "{j}");
    }
    #[cfg(feature = "geo")]
    c(
        "POST",
        "/api/v1/tools/geo/convert",
        "/api/v1/tools/geo/convert",
        Some(json!({ "literals": [
            { "value": "POINT(1 2)", "datatype": "http://www.opengis.net/ont/geosparql#wktLiteral" },
            { "value": "POINT(", "datatype": "http://www.opengis.net/ont/geosparql#wktLiteral" },
        ] })),
    )
    .await;
    #[cfg(feature = "shex")]
    {
        let envelope = json!({
            "schema": "PREFIX ex: <http://example.org/> ex:S { ex:p . }",
            "map": "<http://example.org/x>@<http://example.org/S>",
        });
        let j = c(
            "POST",
            "/api/v1/datasets/{ds}/validation/shex",
            "/api/v1/datasets/h/validation/shex",
            Some(envelope.clone()),
        )
        .await;
        assert_eq!(j["conforms"], false, "{j}");
        let j = c(
            "POST",
            "/api/v1/datasets/{ds}/validation/shex",
            "/api/v1/datasets/h/validation/shex?format=shapemap",
            Some(envelope),
        )
        .await;
        assert!(j.is_array(), "{j}");
    }
    #[cfg(feature = "backup")]
    backup_answers(doc, app).await;
}

/// The backup routes beyond listings: requests that start tasks, locks and policies.
#[cfg(feature = "backup")]
async fn backup_answers(doc: &J, app: &axum::Router) {
    let c = |m: &'static str, t: &'static str, u: &'static str, b: Option<J>| {
        let (doc, app) = (doc.clone(), app.clone());
        async move { checked(&doc, &app, m, t, u, b).await }
    };
    let t = c(
        "POST",
        "/api/v1/datasets/{ds}/backups",
        "/api/v1/datasets/h/backups",
        Some(json!({ "repository": "r1", "name": "b2", "note": "second" })),
    )
    .await;
    finished(app, &t).await;
    let t = c(
        "POST",
        "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify",
        "/api/v1/datasets/h/backups/r1/b2/verify",
        Some(json!({ "level": "data" })),
    )
    .await;
    finished(app, &t).await;
    let t = c(
        "POST",
        "/api/v1/server/backups/repositories/{repo}/gc",
        "/api/v1/server/backups/repositories/r1/gc",
        Some(json!({ "dryRun": true, "graceHours": 1 })),
    )
    .await;
    finished(app, &t).await;
    c(
        "GET",
        "/api/v1/server/backups/repositories/{repo}/locks",
        "/api/v1/server/backups/repositories/r1/locks",
        None,
    )
    .await;
    let t = c(
        "POST",
        "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore",
        "/api/v1/datasets/h/backups/r1/b2/restore",
        Some(json!({ "target": "h2", "identity": "new", "check": "quick" })),
    )
    .await;
    finished(app, &t).await;
    c(
        "POST",
        "/api/v1/server/backups/policies",
        "/api/v1/server/backups/policies",
        Some(json!({
            "name": "p1", "repository": "r1", "datasets": ["h"], "schedule": "every 1h",
            "retention": { "expireAfter": null, "minCount": 1, "maxCount": 5 },
        })),
    )
    .await;
    c(
        "POST",
        "/api/v1/server/backups/policies/preview",
        "/api/v1/server/backups/policies/preview",
        Some(json!({
            "schedule": "0 2 * * *", "timezone": "Europe/Berlin", "count": 2,
            "nameTemplate": "{policy}-{dataset}", "dataset": "h",
        })),
    )
    .await;
    let t = c(
        "POST",
        "/api/v1/server/backups/policies/{policy}/run",
        "/api/v1/server/backups/policies/p1/run",
        None,
    )
    .await;
    finished(app, &t).await;
    let j = c(
        "GET",
        "/api/v1/server/backups/policies/{policy}/runs",
        "/api/v1/server/backups/policies/p1/runs",
        None,
    )
    .await;
    assert!(!j["runs"].as_array().unwrap().is_empty(), "{j}");
    c(
        "POST",
        "/api/v1/server/backups/policies/{policy}/retention",
        "/api/v1/server/backups/policies/p1/retention?dryRun=true",
        None,
    )
    .await;
    c(
        "PUT",
        "/api/v1/server/backups/policies/{policy}",
        "/api/v1/server/backups/policies/p1",
        Some(json!({ "repository": "r1", "schedule": "every 2h", "enabled": false })),
    )
    .await;
    let j = c(
        "GET",
        "/api/v1/server/backups/policies/{policy}",
        "/api/v1/server/backups/policies/p1",
        None,
    )
    .await;
    assert!(j["state"]["lastRun"].is_object(), "{j}");
    c(
        "GET",
        "/api/v1/server/backups/policies",
        "/api/v1/server/backups/policies",
        None,
    )
    .await;
}

#[cfg(feature = "backup")]
#[tokio::test]
async fn backup_runs_and_copy_match_their_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut state = AppState::new(&data, Default::default(), Duration::from_secs(30)).unwrap();
    state.backup = Some(Arc::new(
        crate::backup::BackupState::new(&data, None, 2).unwrap(),
    ));
    let state = Arc::new(state);
    for name in ["alpha", "beta"] {
        state.attach(name, DbType::Persistent, None).unwrap();
    }
    let app = crate::http::router(state);
    let doc = build("0.0.0");
    for name in ["src", "dst"] {
        checked(&doc, &app, "POST", "/api/v1/server/backups/repositories", "/api/v1/server/backups/repositories", Some(json!({
            "name": name, "type": "fs", "path": dir.path().join(name), "contentDefinedChunking": true
        }))).await;
    }
    for (route, path, body) in [
        (
            "/api/v1/server/backups/repositories/{repo}/backups",
            "/api/v1/server/backups/repositories/src/backups",
            json!({
                "datasets": ["alpha", "beta"], "name": "pair", "message": "selected", "includeHistory": true
            }),
        ),
        (
            "/api/v1/server/backups",
            "/api/v1/server/backups",
            json!({
                "repository": "src", "datasets": "*", "name": "whole"
            }),
        ),
        (
            "/api/v1/server/backups/repositories/{repo}/copy",
            "/api/v1/server/backups/repositories/src/copy",
            json!({
                "destination": "dst", "names": ["pair", "whole"]
            }),
        ),
    ] {
        let task = checked(&doc, &app, "POST", route, path, Some(body)).await;
        finished(&app, &task).await;
    }
    let list = checked(
        &doc,
        &app,
        "GET",
        "/api/v1/server/backups/repositories/{repo}/backups",
        "/api/v1/server/backups/repositories/dst/backups",
        None,
    )
    .await;
    assert_eq!(list["backups"].as_array().unwrap().len(), 2);
    for (kind, name) in [("multi", "pair"), ("server", "whole")] {
        let detail = checked(
            &doc,
            &app,
            "GET",
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}",
            &format!("/api/v1/datasets/{kind}/backups/dst/{name}"),
            None,
        )
        .await;
        assert_eq!(detail["dataset"]["type"], "persistent");
        assert_eq!(detail["dataset"]["runKind"], kind);
        assert_eq!(detail["members"].as_array().unwrap().len(), 2);
        for member in detail["members"].as_array().unwrap() {
            assert_eq!(member["retained"].is_array(), kind == "multi");
            assert_eq!(member["dataset"]["type"], "persistent");
        }
        let decoded: sparkles_backup::Backup = serde_json::from_value(detail).unwrap();
        assert_eq!(decoded.summary.dataset.kind, kind);
    }
}

#[tokio::test]
async fn rename_response_matches_the_corrected_media_schema() {
    let dir = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let ds = st
        .catalog
        .create(
            "old",
            &sparkles::catalog::CreateDataset {
                kind: DbType::Persistent,
                ..Default::default()
            },
        )
        .unwrap();
    // As in the rename route tests, exclude temporary view-maintenance handles.
    ds.inner_state().views.close(ds.store());
    drop(ds);
    let app = crate::http::router(st);
    let answer = checked(
        &build("0.0.0"),
        &app,
        "PATCH",
        "/api/v1/datasets/{ds}",
        "/api/v1/datasets/old",
        Some(json!({"name": "new"})),
    )
    .await;
    assert_eq!(answer["name"], "new");
    assert_eq!(answer["renamedFrom"], "old");
}
