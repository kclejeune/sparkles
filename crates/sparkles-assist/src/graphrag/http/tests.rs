//! The GraphRAG routes against a stub model provider (C22 §2.2, §2.3, §4).

use super::super::build::tests::{Fixture, ORG, fixture, patch};
use super::super::guard::gr;
use crate::state::DbType;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    let res = app
        .clone()
        .oneshot(
            b.body(body.map(|v| Body::from(v.to_string())).unwrap_or_default())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn enable(app: &axum::Router) {
    let s = json!({
        "enabled": true,
        "principal": "reports",
        "projection": { "graphs": [ORG] },
        "levels": 1,
        "minCommunitySize": 2
    });
    assert_eq!(
        patch(app, "/api/v1/datasets/org/settings/graphrag", s).await,
        StatusCode::OK
    );
}

/// Wait for a task to leave `running`, and return it.
async fn finished(app: &axum::Router, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (_, t) = call(app, "GET", &format!("/api/v1/server/tasks/{id}"), None).await;
        let state = t["state"].as_str().unwrap_or("").to_string();
        if state != "running" && state != "queued" {
            return t;
        }
        assert!(Instant::now() < deadline, "the task never finished: {t}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_runs_as_a_task_and_its_reports_can_be_read_and_reviewed() {
    let f = fixture(4);
    f.allow_rows().await;
    // not enabled yet
    let (s, b) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    assert_eq!(b["code"], "not-enabled", "{b}");
    enable(&f.app).await;
    let (s, task) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{task}");
    assert_eq!(task["kind"], "graphrag");
    let t = finished(&f.app, task["id"].as_str().unwrap()).await;
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["detail"]["written"], 2, "{t}");

    let (s, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(st["available"], true, "{st}");
    assert_eq!(st["reports"]["unreviewed"], 2, "{st}");
    assert_eq!(st["levels"][0]["communities"], 2, "{st}");
    assert!(st["lastBuild"]["sourceCommit"].is_u64(), "{st}");
    assert!(st["budget"]["usedToday"].as_u64().unwrap() > 0, "{st}");

    let (_, list) = call(
        &f.app,
        "GET",
        "/api/v1/datasets/org/ai/graphrag/communities",
        None,
    )
    .await;
    let cs = list["communities"].as_array().unwrap();
    assert_eq!(cs.len(), 2, "{list}");
    let c = cs[0]["iri"].as_str().unwrap().to_string();
    let rep = cs[0]["report"]["iri"].as_str().unwrap().to_string();
    assert_eq!(cs[0]["report"]["title"], "A community");

    let uri = format!(
        "/api/v1/datasets/org/ai/graphrag/community?iri={}",
        percent_encoding::utf8_percent_encode(&c, percent_encoding::NON_ALPHANUMERIC)
    );
    let (s, one) = call(&f.app, "GET", &uri, None).await;
    assert_eq!(s, StatusCode::OK, "{one}");
    assert_eq!(one["memberCount"], 4, "{one}");
    assert_eq!(one["members"].as_array().unwrap().len(), 4);
    // the memberships of the community's members, for the colour lens (U10 §2.3)
    let members: Vec<Value> = one["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["iri"].clone())
        .chain([json!("http://ex/not-a-member")])
        .collect();
    let (s, m) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/memberships",
        Some(json!({ "nodes": members, "level": 0 })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["available"], true, "{m}");
    let ms = m["memberships"].as_array().unwrap();
    assert_eq!(ms.len(), 4, "{m}");
    assert!(
        ms.iter()
            .all(|r| r["community"] == c.as_str() && r["level"] == 0),
        "{m}"
    );
    assert_eq!(m["communities"][0]["memberCount"], 4, "{m}");
    assert_eq!(m["communities"][0]["title"], "A community", "{m}");
    let (s, m) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/memberships",
        Some(json!({ "nodes": members, "level": 7 })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert!(m["memberships"].as_array().unwrap().is_empty(), "{m}");
    let (s, _) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/memberships",
        Some(json!({ "nodes": ["not an iri"] })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let findings = one["report"]["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{one}");
    assert_eq!(findings[0]["cites"].as_array().unwrap().len(), 1, "{one}");
    assert_eq!(one["report"]["activity"]["model"], "p/m", "{one}");
    let (s, _) = call(
        &f.app,
        "GET",
        "/api/v1/datasets/org/ai/graphrag/community?iri=urn:nope",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (_, inbox) = call(&f.app, "GET", "/api/v1/datasets/org/memory/inbox", None).await;
    assert_eq!(inbox["communities"]["unreviewed"], 2, "{inbox}");
    assert_eq!(
        inbox["communities"]["reports"].as_array().map(Vec::len),
        Some(2),
        "{inbox}"
    );
    // a status review
    let (s, r) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/review",
        Some(json!({ "report": rep, "status": "rejected" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    assert_eq!(st["reports"]["rejected"], 1, "{st}");
    assert_eq!(st["reports"]["unreviewed"], 1, "{st}");
    let (s, _) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/review",
        Some(json!({ "report": rep, "status": "stale" })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // an edit supersedes the report, keeps its findings and is reviewed
    let (s, r) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/review",
        Some(json!({ "report": rep, "title": "The x team" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (_, one) = call(&f.app, "GET", &uri, None).await;
    let new = &one["report"];
    assert_ne!(new["iri"], rep.as_str(), "{one}");
    assert_eq!(new["title"], "The x team");
    assert_eq!(new["summary"], "People who know each other.");
    assert_eq!(new["status"], "reviewed");
    assert_eq!(new["revisionOf"], rep.as_str());
    assert_eq!(new["findings"].as_array().unwrap().len(), 1, "{one}");
    assert!(
        new["activity"].is_null(),
        "a person's edit has no model activity: {one}"
    );
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    assert_eq!(st["reports"]["reviewed"], 1, "{st}");
    assert_eq!(
        st["reports"]["rejected"], 0,
        "the superseded report is not current: {st}"
    );
    // the new report's finding is its own, so the old report can go without it
    let own = f.rows(&format!(
        "SELECT ?f WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ <{}> <{}> ?f FILTER(STRSTARTS(STR(?f), \"{}#\")) }} }}",
        new["iri"].as_str().unwrap(),
        gr("finding"),
        new["iri"].as_str().unwrap(),
    ));
    assert_eq!(own.len(), 1);

    // Regression (P2 #1): invoking a non-assist MCP REST tool constructs an `McpServer`;
    // it must NOT overwrite the combined MCP+GraphRAG metrics callback before the scrape
    // (tested here WITHOUT calling `/api/v1/datasets/org/memory/inbox` in between).
    let (s, checked) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/sparql/check",
        Some(json!({ "query": "SELECT * WHERE { ?s ?p ?o } LIMIT 1" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{checked}");
    let m_after_check = crate::obs::render_prometheus(&f.st);
    assert!(
        m_after_check.contains("sparkles_graphrag_reports{dataset=\"org\",status=\"reviewed\"} 1"),
        "GraphRAG metrics disappeared after POST /org/check:\n{m_after_check}"
    );
    assert!(
        m_after_check.contains("sparkles_graphrag_tokens_total{dataset=\"org\",phase=\"build\"}"),
        "GraphRAG token metrics disappeared after POST /org/check:\n{m_after_check}"
    );

    // the inbox lists the report that waits, and the metrics count the statuses
    let (s, inbox) = call(&f.app, "GET", "/api/v1/datasets/org/memory/inbox", None).await;
    assert_eq!(s, StatusCode::OK, "{inbox}");
    let c = &inbox["communities"];
    assert_eq!(c["available"], true, "{inbox}");
    assert_eq!(
        c["unreviewed"], 1,
        "the other community still waits: {inbox}"
    );
    assert_eq!(c["anomalies"], json!([]), "{inbox}");
    let m = crate::obs::render_prometheus(&f.st);
    assert!(
        m.contains("sparkles_graphrag_reports{dataset=\"org\",status=\"reviewed\"} 1"),
        "{m}"
    );
    assert!(
        m.contains("sparkles_graphrag_tokens_total{dataset=\"org\",phase=\"build\"}"),
        "{m}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_waits_for_its_confirmation() {
    let f = fixture(3);
    f.allow_rows().await;
    enable(&f.app).await;
    let (s, task) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{task}");
    let id = task["id"].as_str().unwrap().to_string();
    // a second build of the dataset is refused while the first runs
    let (s, _) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/refresh",
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/confirm",
        Some(json!({ "task": "nope" })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    // the estimate shows in the task while it waits
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (_, t) = call(&f.app, "GET", &format!("/api/v1/server/tasks/{id}"), None).await;
        if t["detail"]["phase"] == "awaiting-confirmation" {
            assert!(t["detail"]["estimate"].is_object(), "{t}");
            break;
        }
        assert!(Instant::now() < deadline, "{t}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(f.mock.requests().is_empty());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (s, _) = call(
            &f.app,
            "POST",
            "/api/v1/datasets/org/ai/graphrag/confirm",
            Some(json!({ "task": id })),
        )
        .await;
        if s == StatusCode::OK {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let t = finished(&f.app, &id).await;
    assert_eq!(t["state"], "done", "{t}");
    assert!(!f.mock.requests().is_empty());
}

/// The record of the last run describes the graph that run wrote: once the settings
/// name another reports graph, the status leaves it out (round 6, finding 6).
#[tokio::test(flavor = "multi_thread")]
async fn the_last_run_shows_only_for_its_own_graph() {
    let f = fixture(3);
    f.allow_rows().await;
    enable(&f.app).await;
    let (_, task) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        Some(json!({ "confirm": true })),
    )
    .await;
    let t = finished(&f.app, task["id"].as_str().unwrap()).await;
    assert_eq!(t["state"], "done", "{t}");
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    assert!(st["lastBuild"].is_object(), "{st}");
    assert_eq!(
        patch(
            &f.app,
            "/api/v1/datasets/org/settings/graphrag",
            json!({ "reportsGraph": "urn:x-sparkles:graphrag:other" })
        )
        .await,
        StatusCode::OK
    );
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    assert!(st.get("lastBuild").is_none(), "{st}");
}

/// The Explore overview groups the dataset by the hierarchy a build wrote (U06 with C22
/// §4): its groups are the stored communities of the level with their report titles,
/// statuses and member counts, the links between groups are the data's links between
/// their members, and each community opens into its members. The settings' reports graph
/// is the one read.
#[tokio::test(flavor = "multi_thread")]
async fn the_overview_groups_the_dataset_by_a_built_hierarchy() {
    let f = fixture(4);
    f.allow_rows().await;
    enable(&f.app).await;
    let (_, task) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        Some(json!({ "confirm": true })),
    )
    .await;
    let t = finished(&f.app, task["id"].as_str().unwrap()).await;
    assert_eq!(t["state"], "done", "{t}");
    let requests = f.mock.requests().len();

    let (_, list) = call(
        &f.app,
        "GET",
        "/api/v1/datasets/org/ai/graphrag/communities",
        None,
    )
    .await;
    let stored: Vec<&Value> = list["communities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["level"] == 0)
        .collect();
    assert_eq!(stored.len(), 2, "{list}");
    let (s, top) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/graph/groups",
        Some(json!({ "by": { "reports": {} } })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{top}");
    assert_eq!(top["available"], true, "{top}");
    assert_eq!(
        top["within"]["reports"]["graph"],
        "urn:x-sparkles:graphrag:reports"
    );
    assert_eq!(top["within"]["size"], 8, "{top}");
    let groups = top["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{top}");
    let mut members_of: Vec<(String, Vec<String>)> = Vec::new();
    for g in groups {
        let c = stored
            .iter()
            .find(|c| c["iri"] == g["community"])
            .unwrap_or_else(|| panic!("{g} is not a stored community: {list}"));
        assert_eq!(g["size"], c["memberCount"], "{g}");
        assert_eq!(g["label"], c["report"]["title"], "{g}");
        assert_eq!(g["report"]["status"], c["report"]["status"], "{g}");
        assert_eq!(g["report"]["status"], "unreviewed", "{g}");
        let (s, m) = call(
            &f.app,
            "POST",
            "/api/v1/datasets/org/graph/groups",
            Some(json!({ "within": { "group": g["id"] } })),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{m}");
        assert_eq!(m["grouping"]["kind"], "members", "{m}");
        let iris: Vec<String> = m["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["iri"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(iris.len() as u64, g["size"].as_u64().unwrap(), "{m}");
        members_of.push((format!("g:{}", g["id"].as_str().unwrap()), iris));
    }
    // each cluster is a community, and x0 knows y0 between them
    let cluster = |iris: &[String]| iris[0].rsplit('/').next().unwrap()[..1].to_string();
    for (_, iris) in &members_of {
        let c = cluster(iris);
        assert!(
            iris.iter().all(|i| cluster(std::slice::from_ref(i)) == c),
            "{iris:?}"
        );
    }
    let between: Vec<(&str, &str, u64)> = top["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source"] != e["target"])
        .map(|e| {
            (
                e["source"].as_str().unwrap(),
                e["target"].as_str().unwrap(),
                e["count"].as_u64().unwrap(),
            )
        })
        .collect();
    let x = members_of.iter().find(|(_, m)| cluster(m) == "x").unwrap();
    let y = members_of.iter().find(|(_, m)| cluster(m) == "y").unwrap();
    assert_eq!(between, [(x.0.as_str(), y.0.as_str(), 1)], "{top}");
    // six links inside each cluster of four
    for (key, _) in &members_of {
        let inside = top["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["source"] == key.as_str() && e["target"] == key.as_str())
            .unwrap();
        assert_eq!(inside["count"], 6, "{top}");
    }
    // the overview reads triples only: no model request
    assert_eq!(f.mock.requests().len(), requests);

    // another reports graph in the settings holds no communities yet
    assert_eq!(
        patch(
            &f.app,
            "/api/v1/datasets/org/settings/graphrag",
            json!({ "reportsGraph": "urn:x-sparkles:graphrag:other" })
        )
        .await,
        StatusCode::OK
    );
    let (_, other) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/graph/groups",
        Some(json!({ "by": { "reports": {} } })),
    )
    .await;
    assert_eq!(other["available"], false, "{other}");
    assert_eq!(other["unavailable"], "none", "{other}");
}

#[tokio::test]
async fn memberships_on_a_branch_say_they_are_not_available() {
    let f = fixture(4);
    let (s, b) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/branches",
        Some(json!({ "name": "dev" })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, m) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/memberships?branch=dev",
        Some(json!({ "nodes": ["http://ex/a"] })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["available"], false, "{m}");
}

/// A dataset on disk with GraphRAG on.
async fn on_disk(f: &Fixture, db: &std::path::Path) -> std::sync::Arc<crate::state::Dataset> {
    let ds = f.st.attach("disk", DbType::Persistent, Some(db)).unwrap();
    let s = json!({
        "enabled": true,
        "principal": "reports",
        "projection": { "graphs": [ORG] }
    });
    // a request is refused while the owner of the reports graph cannot be read
    crate::settings::store_runtime(&f.st, &ds, &crate::settings::GRAPHRAG, &s).unwrap();
    ds
}

/// A ledger or a build record that cannot be read is named in `errors`. It is not shown
/// as a day without use, a ledger without anomalies or a dataset never built.
#[tokio::test(flavor = "multi_thread")]
async fn unreadable_records_are_reported_and_not_shown_as_empty() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let f = fixture(3);
    on_disk(&f, &db).await;
    let status = || call(&f.app, "GET", "/api/v1/datasets/disk/ai/graphrag", None);
    let inbox = || call(&f.app, "GET", "/api/v1/datasets/disk/memory/inbox", None);
    let (_, st) = status().await;
    assert_eq!(st["budget"]["usedToday"], 0, "{st}");
    assert_eq!(st["anomalies"], json!([]), "{st}");
    assert!(st.get("errors").is_none(), "{st}");
    let (_, i) = inbox().await;
    assert!(i["communities"].get("errors").is_none(), "{i}");
    // a directory in place of each file makes its read fail
    for file in ["ledger.json", "state.json"] {
        std::fs::create_dir_all(db.join("graphrag").join(file)).unwrap();
    }
    let (s, st) = status().await;
    assert_eq!(s, StatusCode::OK, "{st}");
    assert_eq!(
        st["errors"],
        json!([super::STATE_UNREADABLE, super::LEDGER_UNREADABLE]),
        "{st}"
    );
    assert!(st["budget"].get("usedToday").is_none(), "{st}");
    assert!(st["budget"]["tokensPerDay"].is_number(), "{st}");
    assert!(st.get("anomalies").is_none(), "{st}");
    let (s, i) = inbox().await;
    assert_eq!(s, StatusCode::OK, "{i}");
    let c = &i["communities"];
    assert_eq!(c["errors"], json!([super::LEDGER_UNREADABLE]), "{i}");
    assert!(c.get("anomalies").is_none(), "{i}");
    assert_eq!(c["unreviewed"], 0, "{i}");
}

/// When the reports cannot be read, the inbox member stays, without the lists and with
/// the reason, rather than disappearing as if GraphRAG were off.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_inbox_reports_community_reports_it_cannot_read() {
    use sparkles::io::{RdfFormat, Source};
    use sparkles::store::{Store, StoreOptions};
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let bulk = StoreOptions {
        // zero asks for the index builder. With any other threshold a short text goes to
        // the write-ahead log, and no read touches the index files.
        bulk_threshold: 0,
        // the damage below names the files of the flat layout
        build: sparkles::builder::BuildOptions::default()
            .with_index_format(sparkles::builder::IndexFormat::Flat),
        ..StoreOptions::default()
    };
    let store = Store::open(&db, bulk).unwrap();
    let graph = super::GraphragSettings::default().reports_graph;
    store
        .load(&[Source::from_bytes(
            format!(
                "<{graph}> {{ <urn:c> <{}> <urn:r> ; <{}> 0 . <urn:r> <{}> \"unreviewed\" }}",
                gr("report"),
                gr("level"),
                gr("status"),
            )
            .into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    drop(store);
    let current = std::fs::read_to_string(db.join("CURRENT")).unwrap();
    for index in ["spo", "sop", "pso", "pos", "osp", "ops", "gspo"] {
        let path = db.join(current.trim()).join(format!("{index}.dat"));
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        assert!(file.metadata().unwrap().len() > 4, "{index} holds no block");
        file.write_all_at(&[255; 4], 0).unwrap();
    }
    let f = fixture(3);
    let ds = on_disk(&f, &db).await;
    let member = tokio::task::spawn_blocking(move || {
        super::inbox_member(&f.st, &ds, &crate::auth::Principal::local())
    })
    .await
    .unwrap()
    .expect("GraphRAG is on");
    assert_eq!(member["reportsGraph"], graph.as_str(), "{member}");
    assert_eq!(member["anomalies"], json!([]), "{member}");
    assert_eq!(
        member["errors"],
        json!([super::REPORTS_UNREADABLE]),
        "{member}"
    );
    assert!(member.get("unreviewed").is_none(), "{member}");
}

/// Two configurations of the `org` dataset, `external` by default.
fn two(budget: Value, internal: Value) -> Value {
    let entry = |graph: &str, extra: &Value| {
        let mut v = json!({
            "principal": "reports",
            "projection": { "graphs": [ORG] },
            "levels": 1,
            "minCommunitySize": 2,
            "reportsGraph": graph,
        });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    json!({
        "defaultConfiguration": "external",
        "budget": budget,
        "configurations": {
            "external": entry("urn:x-sparkles:graphrag:external", &json!({})),
            "internal": entry("urn:x-sparkles:graphrag:internal", &internal),
        }
    })
}

async fn put(app: &axum::Router, v: Value) -> (StatusCode, Value) {
    call(
        app,
        "PUT",
        "/api/v1/datasets/org/settings/graphrag",
        Some(v),
    )
    .await
}

async fn build(app: &axum::Router, query: &str) -> Value {
    let (s, task) = call(
        app,
        "POST",
        &format!("/api/v1/datasets/org/ai/graphrag/build{query}"),
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{task}");
    finished(app, task["id"].as_str().unwrap()).await
}

/// Every configuration charges one daily budget, and a configuration's own cap holds
/// within it (spec C22b §4, A4).
#[tokio::test(flavor = "multi_thread")]
async fn configurations_share_the_datasets_daily_budget() {
    let f = fixture(4);
    f.allow_rows().await;
    let (s, b) = put(&f.app, two(json!({ "tokensPerDay": 2_000_000 }), json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let t = build(&f.app, "").await;
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["detail"]["configuration"]["name"], "external", "{t}");
    assert_eq!(t["detail"]["written"], 2, "{t}");
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    let used = st["budget"]["usedToday"].as_u64().unwrap();
    assert!(used > 0, "{st}");
    assert_eq!(st["budget"]["configuration"]["usedToday"], used, "{st}");

    // the day is spent for the other configuration as well, though it has used nothing
    let (s, b) = put(&f.app, two(json!({ "tokensPerDay": used + 1 }), json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let sent = f.mock.requests().len();
    let t = build(&f.app, "?config=internal").await;
    assert_eq!(t["detail"]["written"], 0, "{t}");
    let why = t["detail"]["stopped"].as_str().unwrap();
    assert!(
        why.contains("budget.tokensPerDay") && !why.contains("configuration's"),
        "{why}"
    );
    assert_eq!(f.mock.requests().len(), sent, "nothing was sent");

    // the dataset has room again, and the configuration's own cap stops it
    let own = json!({ "budget": { "tokensPerDay": 1 } });
    put(&f.app, two(json!({ "tokensPerDay": 2_000_000 }), own)).await;
    let t = build(&f.app, "?config=internal").await;
    let why = t["detail"]["stopped"].as_str().unwrap();
    assert!(
        why.contains("the configuration's budget.tokensPerDay"),
        "{why}"
    );
    assert_eq!(f.mock.requests().len(), sent);

    // with room in both, its charges add to the dataset's and stay apart from the other's
    put(&f.app, two(json!({ "tokensPerDay": 2_000_000 }), json!({}))).await;
    let t = build(&f.app, "?config=internal").await;
    assert_eq!(t["detail"]["written"], 2, "{t}");
    let (_, i) = call(
        &f.app,
        "GET",
        "/api/v1/datasets/org/ai/graphrag?config=internal",
        None,
    )
    .await;
    let (_, e) = call(
        &f.app,
        "GET",
        "/api/v1/datasets/org/ai/graphrag?config=external",
        None,
    )
    .await;
    let own = |v: &Value| v["budget"]["configuration"]["usedToday"].as_u64().unwrap();
    assert_eq!(own(&e), used);
    assert!(own(&i) > 0);
    assert_eq!(i["budget"]["usedToday"], own(&i) + own(&e));
    assert_eq!(e["budget"]["usedToday"], i["budget"]["usedToday"]);
}

/// A run keeps the configuration it was started for while that one is renamed and
/// another becomes the default (spec C22b §3, §6).
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_run_keeps_its_configuration_through_a_rename() {
    let f = fixture(4);
    f.allow_rows().await;
    put(&f.app, two(json!({}), json!({}))).await;
    let (s, task) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{task}");
    let id = task["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(60);
    let before = loop {
        let (_, t) = call(&f.app, "GET", &format!("/api/v1/server/tasks/{id}"), None).await;
        if t["detail"]["phase"] == "awaiting-confirmation" {
            break t["detail"]["configuration"].clone();
        }
        assert!(Instant::now() < deadline, "{t}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(before["name"], "external");
    // external becomes partners with its id, internal takes over as the default, and a
    // third configuration takes the freed name
    let mut v = two(json!({}), json!({}));
    let mut moved = v["configurations"]["external"].clone();
    moved["id"] = before["id"].clone();
    let mut fresh = moved.clone();
    fresh["id"] = json!("6f1e4e0c-8f0e-4a53-9a57-0a3f0f6f2f11");
    fresh["reportsGraph"] = json!("urn:x-sparkles:graphrag:fresh");
    v["configurations"]["external"] = fresh;
    v["configurations"]["partners"] = moved;
    v["defaultConfiguration"] = json!("internal");
    let (s, b) = put(&f.app, v).await;
    assert_eq!(s, StatusCode::OK, "{b}");

    let confirm = |q: &'static str| {
        let (app, id) = (f.app.clone(), id.clone());
        async move {
            let uri = format!("/api/v1/datasets/org/ai/graphrag/confirm{q}");
            call(&app, "POST", &uri, Some(json!({ "task": id }))).await
        }
    };
    // a name that is now another configuration's does not reach the run
    for (q, status, code) in [
        ("?config=external", StatusCode::CONFLICT, "not-waiting"),
        ("?config=internal", StatusCode::CONFLICT, "not-waiting"),
        (
            "?config=gone",
            StatusCode::NOT_FOUND,
            "unknown-configuration",
        ),
    ] {
        let (s, b) = confirm(q).await;
        assert_eq!((s, b["code"].as_str()), (status, Some(code)), "{q}: {b}");
    }
    let (s, b) = confirm("?config=partners").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let t = finished(&f.app, &id).await;
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["detail"]["configuration"]["id"], before["id"], "{t}");
    for (q, n) in [("?config=partners", 2), ("", 0), ("?config=external", 0)] {
        let (_, v) = call(
            &f.app,
            "GET",
            &format!("/api/v1/datasets/org/ai/graphrag/communities{q}"),
            None,
        )
        .await;
        assert_eq!(v["communities"].as_array().unwrap().len(), n, "{q}: {v}");
    }
}

/// An edit of the configuration under a waiting run ends the run, and an edit of
/// another configuration does not.
#[tokio::test(flavor = "multi_thread")]
async fn only_an_edit_of_its_own_configuration_ends_a_run() {
    let f = fixture(4);
    f.allow_rows().await;
    for (extra, state) in [(json!({ "language": "fr" }), "done"), (json!({}), "failed")] {
        put(&f.app, two(json!({}), json!({}))).await;
        let (_, task) = call(
            &f.app,
            "POST",
            "/api/v1/datasets/org/ai/graphrag/build",
            None,
        )
        .await;
        let id = task["id"].as_str().unwrap().to_string();
        let mut v = two(json!({}), extra);
        if state == "failed" {
            v["configurations"]["external"]["language"] = json!("fr");
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (_, t) = call(&f.app, "GET", &format!("/api/v1/server/tasks/{id}"), None).await;
            if t["detail"]["phase"] == "awaiting-confirmation" {
                break;
            }
            assert!(Instant::now() < deadline, "{t}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (s, b) = put(&f.app, v).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let body = json!({ "task": id });
        call(
            &f.app,
            "POST",
            "/api/v1/datasets/org/ai/graphrag/confirm",
            Some(body),
        )
        .await;
        let t = finished(&f.app, &id).await;
        assert_eq!(t["state"], state, "{t}");
    }
}

/// Settings that would mix two audiences are refused before anything reads them.
#[tokio::test(flavor = "multi_thread")]
async fn ambiguous_configurations_are_refused() {
    let f = fixture(4);
    let mut v = two(json!({}), json!({}));
    v["configurations"]["internal"]["reportsGraph"] = json!("urn:x-sparkles:graphrag:external");
    let (s, b) = put(&f.app, v).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["code"], "report-graph-conflict", "{b}");
    let mut v = two(json!({}), json!({}));
    v["defaultConfiguration"] = json!("nobody");
    let (s, b) = put(&f.app, v).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    let (s, b) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build?config=external",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    assert_eq!(b["code"], "unknown-configuration", "{b}");
}

/// A build of another configuration covers none of the changes that the default
/// configuration's automatic refresh has counted.
#[tokio::test(flavor = "multi_thread")]
async fn another_configurations_build_leaves_the_automatic_refresh_due() {
    use crate::graphrag::refresh::{Watch, tick_once};
    let f = fixture(5);
    f.allow_rows().await;
    let mut v = two(json!({}), json!({}));
    v["configurations"]["external"]["refresh"] =
        json!({ "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.1 });
    let (s, b) = put(&f.app, v).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    build(&f.app, "").await;
    let mut now = Instant::now();
    let mut w: std::collections::HashMap<String, Watch> = Default::default();
    tick_once(&f.st, &mut w, now);
    let mut t = format!("<{ORG}> {{\n");
    for i in 0..9 {
        t.push_str(&format!("<http://ex/x1> <http://ex/note> \"n {i}\" .\n"));
    }
    t.push_str("}\n");
    let ds = f.st.get("org").unwrap();
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            t.into_bytes(),
            sparkles::io::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let t = build(&f.app, "?config=internal").await;
    assert_eq!(t["detail"]["written"], 2, "{t}");
    let st = f.st.clone();
    tokio::task::spawn_blocking(move || {
        for _ in 0..4 {
            tick_once(&st, &mut w, now);
            now += Duration::from_secs(1);
        }
    })
    .await
    .unwrap();
    let auto =
        f.st.tasks
            .lock()
            .iter()
            .filter(|t| t.kind == "graphrag")
            .map(|t| t.id.clone())
            .next_back()
            .unwrap();
    let t = finished(&f.app, &auto).await;
    assert!(t["detail"]["trigger"].is_string(), "{t}");
    assert_eq!(t["detail"]["configuration"]["name"], "external", "{t}");
    assert_eq!(t["detail"]["written"], 1, "{t}");
}

/// The settings as they may come to stand without a settings request, such as from a
/// restored file.
fn store(f: &super::super::build::tests::Fixture, v: &Value) {
    let ds = f.st.datasets().get("org").cloned().unwrap();
    crate::settings::store_runtime(&f.st, &ds, &crate::settings::GRAPHRAG, v).unwrap();
}

async fn communities(app: &axum::Router, query: &str) -> Value {
    let uri = format!("/api/v1/datasets/org/ai/graphrag/communities{query}");
    call(app, "GET", &uri, None).await.1
}

/// Every statement of a reports graph.
fn triples(f: &super::super::build::tests::Fixture, graph: &str) -> Vec<Vec<String>> {
    f.rows(&format!(
        "SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} }}"
    ))
}

const EXTERNAL: &str = "urn:x-sparkles:graphrag:external";
const INTERNAL: &str = "urn:x-sparkles:graphrag:internal";

/// A reports graph with one configuration's reports is never another one's, whichever
/// way the settings come to name it (spec C22b §3, A10).
#[tokio::test(flavor = "multi_thread")]
async fn a_reports_graph_stays_with_its_configuration() {
    let f = fixture(4);
    f.allow_rows().await;
    let both = two(json!({}), json!({}));
    put(&f.app, both.clone()).await;
    build(&f.app, "").await;
    build(&f.app, "?config=internal").await;
    let list = communities(&f.app, "").await;
    let rep = list["communities"][0]["report"]["iri"].clone();
    let review = json!({ "report": rep, "status": "reviewed" });
    let (s, b) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/review",
        Some(review),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (external, internal) = (triples(&f, EXTERNAL), triples(&f, INTERNAL));

    // a rename that does not state the id would start an empty history on these reports
    let mut renamed = both.clone();
    let entry = renamed["configurations"]
        .as_object_mut()
        .unwrap()
        .remove("external")
        .unwrap();
    renamed["configurations"]["partners"] = entry;
    renamed["defaultConfiguration"] = json!("partners");
    // each of two configurations would show the other one's reports
    let mut swapped = both.clone();
    swapped["configurations"]["external"]["reportsGraph"] = json!(INTERNAL);
    swapped["configurations"]["internal"]["reportsGraph"] = json!(EXTERNAL);
    // and so would the single form
    let mut single = both["configurations"]["external"].clone();
    single["enabled"] = json!(true);
    for (v, queries) in [
        (&renamed, vec!["", "?config=partners"]),
        (&swapped, vec!["", "?config=external", "?config=internal"]),
        (&single, vec!["", "?config=default"]),
    ] {
        store(&f, &both);
        let (s, b) = put(&f.app, v.clone()).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert_eq!(b["code"], "report-graph-conflict", "{b}");
        let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
        assert_eq!(
            st["reports"]["reviewed"], 1,
            "the settings are unchanged: {st}"
        );
        // settings that a request did not write mix nothing either
        store(&f, v);
        for q in queries {
            let list = communities(&f.app, q).await;
            assert_eq!(list["available"], false, "{q}: {list}");
            let (_, st) = call(
                &f.app,
                "GET",
                &format!("/api/v1/datasets/org/ai/graphrag{q}"),
                None,
            )
            .await;
            assert_eq!(st["available"], false, "{q}: {st}");
            assert_eq!(st["enabled"], false, "{q}: {st}");
            let why = st["reason"].as_str().unwrap();
            assert!(why.starts_with("report-graph-conflict"), "{why}");
            for route in ["build", "refresh"] {
                let uri = format!("/api/v1/datasets/org/ai/graphrag/{route}{q}");
                let (s, b) = call(&f.app, "POST", &uri, Some(json!({ "confirm": true }))).await;
                assert_eq!(s, StatusCode::CONFLICT, "{b}");
                assert_eq!(b["code"], "report-graph-conflict", "{b}");
            }
            let review = json!({ "report": rep, "status": "rejected" });
            let uri = format!("/api/v1/datasets/org/ai/graphrag/review{q}");
            let (s, _) = call(&f.app, "POST", &uri, Some(review)).await;
            assert_eq!(s, StatusCode::NOT_FOUND);
        }
        let (_, inbox) = call(&f.app, "GET", "/api/v1/datasets/org/memory/inbox", None).await;
        assert!(inbox["communities"].is_null(), "{inbox}");
        assert_eq!(triples(&f, EXTERNAL), external);
        assert_eq!(triples(&f, INTERNAL), internal);
    }

    // with the id, the rename keeps the reports and their reviews
    store(&f, &both);
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    renamed["configurations"]["partners"]["id"] = st["configuration"]["id"].clone();
    let (s, b) = put(&f.app, renamed.clone()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (_, st) = call(
        &f.app,
        "GET",
        "/api/v1/datasets/org/ai/graphrag?config=partners",
        None,
    )
    .await;
    assert_eq!(st["reports"]["reviewed"], 1, "{st}");

    // a new configuration takes the graph once its reports are dropped
    let mut fresh = renamed;
    let id = "6f1e4e0c-8f0e-4a53-9a57-0a3f0f6f2f11";
    fresh["configurations"]["partners"]["id"] = json!(id);
    let (s, _) = put(&f.app, fresh.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let ds = f.st.datasets().get("org").cloned().unwrap();
    sparkles::sparql::update::update(
        &ds.store,
        &format!("DROP GRAPH <{EXTERNAL}>"),
        &Default::default(),
    )
    .unwrap();
    let (s, b) = put(&f.app, fresh).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let t = build(&f.app, "?config=partners").await;
    assert_eq!(t["detail"]["written"], 2, "{t}");
}

/// The reports of the single form, which name no configuration, are the default
/// identity's.
#[tokio::test(flavor = "multi_thread")]
async fn reports_from_before_named_configurations_keep_their_owner() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    let f = fixture(4);
    f.allow_rows().await;
    enable(&f.app).await;
    build(&f.app, "").await;
    let held = triples(&f, REPORTS);
    assert!(
        !held
            .iter()
            .any(|t| t[1].contains(&gr("reportConfiguration"))),
        "the single form writes what it wrote before"
    );
    let mut v = two(json!({}), json!({}));
    v["configurations"]["external"]["reportsGraph"] = json!(REPORTS);
    let (s, b) = put(&f.app, v.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["code"], "report-graph-conflict", "{b}");
    v["configurations"]["external"]["id"] =
        json!(crate::graphrag::configurations::default_id().to_string());
    let (s, b) = put(&f.app, v).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let list = communities(&f.app, "").await;
    assert_eq!(list["communities"].as_array().unwrap().len(), 2, "{list}");
    assert_eq!(triples(&f, REPORTS), held);
}

/// A change of the language rewrites reports whose facts are the same, and a reviewed
/// one is superseded by one that waits for review.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_rewrites_reports_of_another_language() {
    let f = fixture(4);
    f.allow_rows().await;
    put(&f.app, two(json!({}), json!({}))).await;
    build(&f.app, "").await;
    let list = communities(&f.app, "").await;
    let rep = list["communities"][0]["report"]["iri"].clone();
    let review = json!({ "report": rep, "status": "reviewed" });
    call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/review",
        Some(review),
    )
    .await;

    let mut v = two(json!({}), json!({}));
    v["configurations"]["external"]["language"] = json!("fr");
    let (s, b) = put(&f.app, v).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let refresh = || async {
        let uri = "/api/v1/datasets/org/ai/graphrag/refresh";
        let (s, t) = call(&f.app, "POST", uri, Some(json!({ "confirm": true }))).await;
        assert_eq!(s, StatusCode::ACCEPTED, "{t}");
        finished(&f.app, t["id"].as_str().unwrap()).await
    };
    let t = refresh().await;
    assert_eq!(t["detail"]["written"], 2, "{t}");
    let langs = f.rows(&format!(
        "SELECT ?l WHERE {{ GRAPH <{EXTERNAL}> {{ ?c <{}> ?r . ?r <{}> ?s BIND(LANG(?s) AS ?l) }} }}",
        gr("report"),
        gr("summary"),
    ));
    assert_eq!(langs, [["\"fr\""], ["\"fr\""]]);
    let (_, st) = call(&f.app, "GET", "/api/v1/datasets/org/ai/graphrag", None).await;
    assert_eq!(st["reports"]["unreviewed"], 2, "{st}");
    assert_eq!(st["reports"]["reviewed"], 0, "{st}");
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let id = st["configuration"]["id"].as_str().unwrap().parse().unwrap();
    let state = super::super::build::state_for(&f.st, &ds, id).unwrap();
    assert_eq!(
        json!(state.configuration.unwrap().revision),
        st["configuration"]["revision"]
    );
    // the reports have the setting's language now
    let sent = f.mock.requests().len();
    let t = refresh().await;
    assert_eq!(t["detail"]["kept"], 2, "{t}");
    assert_eq!(f.mock.requests().len(), sent);
}

#[tokio::test(flavor = "multi_thread")]
async fn migration_obeys_a_lock_installed_after_request_admission() {
    migration_across_reload(
        json!({"defaults":{"locked":["graphrag.configurations"]}}),
        "locked-by-config",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn migration_refuses_an_unlocked_declaration_added_after_request_admission() {
    migration_across_reload(
        json!({"datasets":{"org":{"graphrag":{"budget":{"tokensPerDay":7}}}}}),
        "declared-settings",
    )
    .await;
}

async fn migration_across_reload(settings: Value, expected_code: &str) {
    use sparkles_runtime::{
        config::{Candidate, Inline},
        http::probe::{CURRENT, Gate, Probe, Release},
        reload::Sources,
    };
    use std::sync::Arc;

    let f = fixture(4);
    enable(&f.app).await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let runtime = || crate::settings::runtime(&f.st, &ds, &crate::settings::GRAPHRAG).unwrap();
    let initial = runtime();
    // Hold the first blocking read after the middleware pinned its generation.
    let gate = Arc::new(Gate::default());
    let probe = Probe {
        blocking: Some(gate.clone()),
        ..Default::default()
    };
    let app = f.app.clone();
    let request = tokio::spawn(CURRENT.scope(probe, async move {
        call(
            &app,
            "POST",
            "/api/v1/datasets/org/ai/graphrag/migrate",
            None,
        )
        .await
    }));
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    let _release = Release(gate.clone());
    let sources = Arc::new(Sources {
        root: Some(Arc::new(move || {
            Ok(Candidate {
                inline: Inline {
                    settings: Some(settings.clone()),
                    ..Default::default()
                },
                ..Default::default()
            })
        })),
        ..Default::default()
    });
    sources.reload(f.st.clone()).await.unwrap();
    gate.release();
    let (status, body) = request.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(runtime(), initial);
}

/// A build that was admitted first refuses the migration, and one that was asked for
/// first and admitted after it runs under the named configuration.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_and_an_admission_take_turns() {
    use super::super::build::{self as builds, Mode};
    use crate::graphrag::configurations::{document, selected};
    let f = fixture(4);
    f.allow_rows().await;
    enable(&f.app).await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let (s, task) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/build",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{task}");
    let (s, b) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/migrate",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(!document(&f.st, &ds).is_named(), "nothing was migrated");
    let id = task["id"].as_str().unwrap();
    call(
        &f.app,
        "POST",
        &format!("/api/v1/server/tasks/{id}/cancel"),
        None,
    )
    .await;
    finished(&f.app, id).await;

    // the request read the single form, and the migration holds the admission
    let read = selected(&f.st, &ds);
    assert!(!read.identity.is_named());
    let (st, ds2) = (f.st.clone(), ds.clone());
    let task = tokio::task::spawn_blocking(move || {
        let admitted = builds::while_idle(&st, &ds2, || {
            let (st3, ds3) = (st.clone(), ds2.clone());
            let rt = tokio::runtime::Handle::current();
            let t = std::thread::spawn(move || {
                let _rt = rt.enter();
                builds::spawn(&st3, ds3, read, Mode::Build, true, None)
            });
            std::thread::sleep(Duration::from_millis(200));
            assert!(!t.is_finished(), "a build was admitted beside a migration");
            let next = document(&st, &ds2).migrated().unwrap();
            crate::settings::store_runtime(
                &st,
                &ds2,
                &crate::settings::GRAPHRAG,
                &serde_json::to_value(&next).unwrap(),
            )
            .unwrap();
            t
        })
        .unwrap();
        admitted.join().unwrap().unwrap()
    })
    .await
    .unwrap();
    let t = finished(&f.app, &task.id).await;
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["detail"]["written"], 2, "{t}");
    assert_eq!(t["detail"]["configuration"]["name"], "default", "{t}");
}

/// The reports of the built-in graph stay hidden while the settings are invalid, whether
/// a named configuration or the default identity wrote them.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_settings_expose_no_reports() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    for legacy in [false, true] {
        let f = fixture(4);
        f.allow_rows().await;
        let mut v = two(json!({}), json!({}));
        v["configurations"]["external"]["reportsGraph"] = json!(REPORTS);
        if legacy {
            let id = crate::graphrag::configurations::default_id();
            v["configurations"]["external"]["id"] = json!(id.to_string());
        }
        let (s, b) = put(&f.app, v.clone()).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        build(&f.app, "").await;
        let list = communities(&f.app, "").await;
        let rep = list["communities"][0]["report"]["iri"].clone();
        assert!(rep.is_string(), "{list}");
        let held = triples(&f, REPORTS);

        let mut unknown = v.clone();
        unknown["defaultConfiguration"] = json!("nobody");
        let mut aliased = v.clone();
        aliased["configurations"]["internal"]["reportsGraph"] = json!(REPORTS);
        let mut missing = v.clone();
        missing
            .as_object_mut()
            .unwrap()
            .remove("defaultConfiguration");
        let mut unread = v.clone();
        unread["configurations"]["external"]["levels"] = json!("many");
        // no entry at all is not the single form, which would show these reports
        let mut empty = v["configurations"]["external"].clone();
        empty.as_object_mut().unwrap().remove("id");
        empty["enabled"] = json!(true);
        empty["configurations"] = json!({});
        let bare = json!({ "configurations": {} });
        for bad in [&empty, &bare] {
            let (s, b) = put(&f.app, bad.clone()).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        }
        for (what, bad) in [
            ("no entry", &empty),
            ("an empty map", &bare),
            ("unknown default", &unknown),
            ("aliased graphs", &aliased),
            ("no default", &missing),
            ("unreadable entry", &unread),
        ] {
            store(&f, bad);
            for q in ["", "?config=default"] {
                let at = format!("{what}, legacy {legacy}, {q:?}");
                let (_, st) = call(
                    &f.app,
                    "GET",
                    &format!("/api/v1/datasets/org/ai/graphrag{q}"),
                    None,
                )
                .await;
                assert_eq!(st["available"], false, "{at}: {st}");
                assert_eq!(st["enabled"], false, "{at}: {st}");
                assert!(st["reports"].is_null(), "{at}: {st}");
                let why = st["reason"].as_str().unwrap();
                assert!(why.starts_with("invalid-settings"), "{at}: {why}");
                let list = communities(&f.app, q).await;
                assert_eq!(list["available"], false, "{at}: {list}");
                assert_eq!(list["communities"], json!([]), "{at}: {list}");
                let review = json!({ "report": rep, "status": "rejected" });
                let uri = format!("/api/v1/datasets/org/ai/graphrag/review{q}");
                let (s, b) = call(&f.app, "POST", &uri, Some(review)).await;
                assert_eq!(s, StatusCode::NOT_FOUND, "{at}: {b}");
            }
            // a name says nothing before the settings can be read
            for q in ["", "?config=default", "?config=external"] {
                for route in ["build", "refresh"] {
                    let at = format!("{what}, legacy {legacy}, {route}{q}");
                    let uri = format!("/api/v1/datasets/org/ai/graphrag/{route}{q}");
                    let (s, b) = call(&f.app, "POST", &uri, None).await;
                    assert_eq!(s, StatusCode::BAD_REQUEST, "{at}: {b}");
                    assert_eq!(b["code"], "invalid-settings", "{at}: {b}");
                }
            }
            let (s, b) = call(
                &f.app,
                "GET",
                "/api/v1/datasets/org/ai/graphrag?config=external",
                None,
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {b}");
            assert_eq!(b["code"], "invalid-settings", "{what}: {b}");
            assert_eq!(triples(&f, REPORTS), held, "{what}");
        }
        // the valid settings show them again
        store(&f, &v);
        let list = communities(&f.app, "").await;
        assert_eq!(list["communities"].as_array().unwrap().len(), 2, "{list}");
    }
}

/// A direct write that puts two histories into one reports graph leaves it to neither,
/// although the reports of the single form name no configuration (spec C22b §2).
#[tokio::test(flavor = "multi_thread")]
async fn a_graph_with_two_histories_belongs_to_neither() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    let f = fixture(4);
    f.allow_rows().await;
    enable(&f.app).await;
    build(&f.app, "").await;
    let mut v = two(json!({}), json!({}));
    v["configurations"]["old"] = v["configurations"]["external"].clone();
    v["configurations"]["old"]["reportsGraph"] = json!(REPORTS);
    v["configurations"]["old"]["id"] =
        json!(crate::graphrag::configurations::default_id().to_string());
    let (s, b) = put(&f.app, v.clone()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    build(&f.app, "").await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let write = |text: String| {
        sparkles::sparql::update::update(&ds.store, &text, &Default::default()).unwrap();
    };
    let unavailable = |q: &'static str| {
        let app = f.app.clone();
        async move {
            let list = communities(&app, q).await;
            assert_eq!(list["available"], false, "{q}: {list}");
            let (_, st) = call(
                &app,
                "GET",
                &format!("/api/v1/datasets/org/ai/graphrag{q}"),
                None,
            )
            .await;
            let why = st["reason"].as_str().unwrap_or_default();
            assert!(why.starts_with("report-graph-conflict"), "{q}: {st}");
            let uri = format!("/api/v1/datasets/org/ai/graphrag/build{q}");
            let (s, b) = call(&app, "POST", &uri, None).await;
            assert_eq!(s, StatusCode::CONFLICT, "{q}: {b}");
        }
    };
    let rep =
        communities(&f.app, "?config=external").await["communities"][0]["report"]["iri"].clone();
    assert!(rep.is_string());

    write(format!(
        "COPY <{EXTERNAL}> TO <urn:x-sparkles:graphrag:kept>"
    ));
    write(format!("ADD <{REPORTS}> TO <{EXTERNAL}>"));
    unavailable("?config=external").await;
    let review = json!({ "report": rep, "status": "rejected" });
    let uri = "/api/v1/datasets/org/ai/graphrag/review?config=external";
    let (s, _) = call(&f.app, "POST", uri, Some(review)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // a settings write refuses the mixed graph too, also under a new name for it
    let mut edited = v.clone();
    edited["configurations"]["external"]["language"] = json!("fr");
    let (s, b) = put(&f.app, edited).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(b["code"], "report-graph-conflict", "{b}");
    // the default identity's own graph is untouched
    let list = communities(&f.app, "?config=old").await;
    assert_eq!(list["communities"].as_array().unwrap().len(), 2, "{list}");

    // the reports alone, without the graph's own record, are recognized the other way
    write(format!(
        "COPY <urn:x-sparkles:graphrag:kept> TO <{EXTERNAL}> ; \
         DROP GRAPH <urn:x-sparkles:graphrag:kept>"
    ));
    let list = communities(&f.app, "?config=external").await;
    assert_eq!(list["communities"].as_array().unwrap().len(), 2, "{list}");
    write(format!(
        "INSERT {{ GRAPH <{REPORTS}> {{ ?s ?p ?o }} }} \
         WHERE {{ GRAPH <{EXTERNAL}> {{ ?s ?p ?o FILTER(?s != <{EXTERNAL}>) }} }}"
    ));
    unavailable("?config=old").await;
}

/// A settings request that gives the graph of a first build to another configuration waits
/// for the build's commit and is refused for the reports in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_reassignment_waits_for_the_commit_of_a_first_build() {
    use super::super::build::{self as builds, BuildHookPoint, Mode, Run, set_build_hook};
    use crate::settings::{GRAPHRAG, http::Op};
    use std::sync::mpsc;
    let f = fixture(4);
    f.allow_rows().await;
    let both = two(json!({}), json!({}));
    let (s, b) = put(&f.app, both.clone()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let mut next = both;
    next["configurations"]["external"]["id"] = json!("6f1e4e0c-8f0e-4a53-9a57-0a3f0f6f2f11");
    let st = f.st.clone();
    tokio::task::spawn_blocking(move || {
        let ds = st.datasets().get("org").cloned().unwrap();
        let settings = crate::graphrag::configurations::selected(&st, &ds);
        let (tx, rx) = mpsc::channel();
        let rx = std::rc::Rc::new(rx);
        let answer = rx.clone();
        let (st2, ds2) = (st.clone(), ds.clone());
        let mut fired = false;
        let _hook = set_build_hook(move |point, _| {
            if point != BuildHookPoint::BeforeCommit || fired {
                return;
            }
            fired = true;
            let (st3, ds3, next, tx) = (st2.clone(), ds2.clone(), next.clone(), tx.clone());
            std::thread::spawn(move || {
                let r = crate::settings::http::apply(
                    &st3,
                    &ds3,
                    &GRAPHRAG,
                    Op::Put(next),
                    None,
                    None,
                    None,
                    "test",
                );
                tx.send(r.map(|_| ()).map_err(|e| (e.0, e.1))).unwrap();
            });
            let early = rx.recv_timeout(Duration::from_millis(500));
            assert!(
                early.is_err(),
                "the settings changed between the build's last check and its commit: {early:?}"
            );
        });
        let o = builds::run(&Run {
            st: &st,
            ds: ds.clone(),
            settings,
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: "t1".into(),
            cancel: Default::default(),
            limits: Default::default(),
        })
        .unwrap();
        assert_eq!(o.written, 2, "{o:?}");
        let (status, body) = answer
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .expect_err("the graph holds the build's reports");
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "report-graph-conflict", "{body}");
        let now = crate::graphrag::configurations::selected(&st, &ds);
        assert_eq!(now.identity.graph_conflict, None);
        assert!(now.enabled);
    })
    .await
    .unwrap();
}

/// Settings that end the automatic refresh between the loop's decision and the admission
/// of its task admit none.
#[tokio::test(flavor = "multi_thread")]
async fn an_automatic_refresh_is_admitted_under_automatic_settings_only() {
    use crate::graphrag::refresh::{TickHookPoint, Watch, set_tick_hook, tick_once};
    let f = fixture(5);
    f.allow_rows().await;
    let mut auto = two(json!({}), json!({}));
    auto["configurations"]["external"]["refresh"] =
        json!({ "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.1 });
    let (s, b) = put(&f.app, auto.clone()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    build(&f.app, "").await;
    let mut manual = auto.clone();
    manual["configurations"]["external"]["refresh"]["mode"] = json!("manual");
    let mut other = manual.clone();
    other["defaultConfiguration"] = json!("internal");
    let mut disabled = other.clone();
    disabled["configurations"]["external"]["enabled"] = json!(false);
    let mut removed = other.clone();
    removed["configurations"]
        .as_object_mut()
        .unwrap()
        .remove("external");
    let mut t = format!("<{ORG}> {{\n");
    for i in 0..9 {
        t.push_str(&format!("<http://ex/x1> <http://ex/note> \"n {i}\" .\n"));
    }
    t.push_str("}\n");
    let ds = f.st.get("org").unwrap();
    tokio::task::spawn_blocking(move || {
        let mut now = Instant::now();
        // the loop with `to` stored right before it starts the refresh
        let mut started = |to: Option<Value>, data: Option<&str>| {
            store(&f, &auto);
            let count = || {
                f.st.tasks
                    .lock()
                    .iter()
                    .filter(|t| t.kind == "graphrag")
                    .count()
            };
            let before = count();
            let mut w: std::collections::HashMap<String, Watch> = Default::default();
            tick_once(&f.st, &mut w, now);
            if let Some(d) = data {
                ds.store
                    .load(&[sparkles::io::Source::from_bytes(
                        d.as_bytes().to_vec(),
                        sparkles::io::RdfFormat::TriG,
                        None,
                    )])
                    .unwrap();
            }
            let reached = std::rc::Rc::new(std::cell::Cell::new(false));
            let (seen, st, ds2) = (reached.clone(), f.st.clone(), ds.clone());
            let _hook = set_tick_hook(move |point, _| {
                if point == TickHookPoint::BeforeSpawn {
                    seen.set(true);
                    if let Some(v) = &to {
                        let kind = &crate::settings::GRAPHRAG;
                        crate::settings::store_runtime(&st, &ds2, kind, v).unwrap();
                    }
                }
            });
            for _ in 0..4 {
                now += Duration::from_secs(1);
                tick_once(&f.st, &mut w, now);
                if reached.get() {
                    break;
                }
            }
            assert!(reached.get(), "the refresh was not due");
            count() - before
        };
        assert_eq!(started(Some(manual), Some(&t)), 0, "manual");
        assert_eq!(started(Some(other), None), 0, "another default");
        assert_eq!(started(Some(disabled), None), 0, "disabled");
        assert_eq!(started(Some(removed), None), 0, "removed");
        assert_eq!(started(None, None), 1, "unchanged");
    })
    .await
    .unwrap();
}

/// Two built configurations: `external` by default with its own graph, and `old` with the
/// identity and the graph of the single form. Returns the update that mixes the two
/// histories in the graph of `external`, and the settings.
async fn two_histories() -> (super::super::build::tests::Fixture, String, Value) {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    let f = fixture(4);
    f.allow_rows().await;
    enable(&f.app).await;
    build(&f.app, "").await;
    let mut v = two(json!({}), json!({}));
    v["configurations"]["old"] = v["configurations"]["external"].clone();
    v["configurations"]["old"]["reportsGraph"] = json!(REPORTS);
    v["configurations"]["old"]["id"] =
        json!(crate::graphrag::configurations::default_id().to_string());
    let (s, b) = put(&f.app, v.clone()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    build(&f.app, "").await;
    let mix = format!("ADD <{REPORTS}> TO <{EXTERNAL}>");
    (f, mix, v)
}

/// Run `text` as a direct write at `point` of the next request about the dataset.
fn write_at(ds: &std::sync::Arc<crate::state::Dataset>, point: super::ReadPoint, text: &str) {
    let (ds2, text) = (ds.clone(), text.to_string());
    let run = move || {
        sparkles::sparql::update::update(&ds2.store, &text, &Default::default()).unwrap();
    };
    super::READ_HOOKS
        .lock()
        .push((ds.store.dataset_id(), point, Box::new(run)));
}

/// A direct write between the look at the owner of a reports graph and the read of its
/// reports: the answer comes from the state whose owner was looked at (spec C22b §2).
#[tokio::test(flavor = "multi_thread")]
async fn a_request_reads_the_state_whose_owner_it_checked() {
    use super::ReadPoint;
    const KEPT: &str = "urn:x-sparkles:graphrag:kept";
    let (f, mix, _) = two_histories().await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let write = |text: &str| {
        sparkles::sparql::update::update(&ds.store, text, &Default::default()).unwrap();
    };
    write(&format!("COPY <{EXTERNAL}> TO <{KEPT}>"));
    let list = communities(&f.app, "").await;
    let community = list["communities"][0]["iri"].as_str().unwrap().to_string();
    let iri = percent_encoding::utf8_percent_encode(&community, percent_encoding::NON_ALPHANUMERIC);
    let uri = format!("/api/v1/datasets/org/ai/graphrag/community?iri={iri}");
    let (_, one) = call(&f.app, "GET", &uri, None).await;
    let member = one["members"][0]["iri"].clone();
    assert!(member.is_string(), "{one}");
    let nodes = json!({ "nodes": [member], "level": 0 });

    for (method, uri, body) in [
        ("GET", "/api/v1/datasets/org/ai/graphrag", None),
        ("GET", "/api/v1/datasets/org/ai/graphrag/communities", None),
        ("GET", uri.as_str(), None),
        (
            "POST",
            "/api/v1/datasets/org/ai/graphrag/memberships",
            Some(nodes),
        ),
        ("GET", "/api/v1/datasets/org/memory/inbox", None),
    ] {
        // the inbox also counts what is not about reports
        let part = |(s, v): (StatusCode, Value)| match uri.ends_with("inbox") {
            true => (s, v["communities"].clone()),
            false => (s, v),
        };
        let before = part(call(&f.app, method, uri, body.clone()).await);
        assert_eq!(before.0, StatusCode::OK, "{uri}: {}", before.1);
        write_at(&ds, ReadPoint::Checked, &mix);
        let during = part(call(&f.app, method, uri, body.clone()).await);
        assert!(
            super::READ_HOOKS
                .lock()
                .iter()
                .all(|h| h.0 != ds.store.dataset_id())
        );
        assert_eq!(during, before, "{uri}");
        // the graph is mixed now, and the next request sees it
        assert_eq!(communities(&f.app, "").await["available"], false, "{uri}");
        let after = part(call(&f.app, method, uri, body).await);
        assert_ne!(after, before, "{uri}");
        write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));
    }
}

/// A direct write that mixes the graph after a review looked at its owner, also right
/// before the review is written, refuses the review.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_is_written_only_to_the_reports_of_its_configuration() {
    use super::ReadPoint;
    const KEPT: &str = "urn:x-sparkles:graphrag:kept";
    let (f, mix, _) = two_histories().await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let write = |text: &str| {
        sparkles::sparql::update::update(&ds.store, text, &Default::default()).unwrap();
    };
    write(&format!("COPY <{EXTERNAL}> TO <{KEPT}>"));
    let rep = communities(&f.app, "").await["communities"][0]["report"]["iri"].clone();
    assert!(rep.is_string());
    for point in [ReadPoint::Publish, ReadPoint::Checked] {
        let mut expected = triples(&f, EXTERNAL);
        expected.extend(triples(&f, "urn:x-sparkles:graphrag:reports"));
        expected.sort();
        expected.dedup();
        write_at(&ds, point, &mix);
        let review = json!({ "report": rep, "status": "rejected" });
        let (s, b) = call(
            &f.app,
            "POST",
            "/api/v1/datasets/org/ai/graphrag/review",
            Some(review),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{point:?}: {b}");
        assert_eq!(triples(&f, EXTERNAL), expected, "{point:?}");
        write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));
    }
    let review = json!({ "report": rep, "status": "rejected" });
    let (s, b) = call(
        &f.app,
        "POST",
        "/api/v1/datasets/org/ai/graphrag/review",
        Some(review),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// A direct write that drops the reports right before a review of one is written leaves
/// nothing of them: neither a status nor the copy that an edit makes comes back.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_does_not_bring_back_dropped_reports() {
    use super::ReadPoint;
    const KEPT: &str = "urn:x-sparkles:graphrag:kept";
    let (f, _, _) = two_histories().await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let write = |text: &str| {
        sparkles::sparql::update::update(&ds.store, text, &Default::default()).unwrap();
    };
    write(&format!("COPY <{EXTERNAL}> TO <{KEPT}>"));
    let first = communities(&f.app, "").await["communities"][0].clone();
    let rep = first["report"]["iri"].as_str().unwrap().to_string();
    let community = first["iri"].as_str().unwrap().to_string();
    let link = format!(
        "DELETE DATA {{ GRAPH <{EXTERNAL}> {{ <{community}> <{}> <{rep}> }} }}",
        gr("report")
    );
    let status = format!(
        "DELETE WHERE {{ GRAPH <{EXTERNAL}> {{ <{rep}> <{}> ?status }} }}",
        gr("status")
    );
    for review in [
        json!({ "report": rep, "title": "An edited title" }),
        json!({ "report": rep, "status": "rejected" }),
    ] {
        for (removal, empty) in [
            (format!("DROP GRAPH <{EXTERNAL}>"), true),
            (link.clone(), false),
            (status.clone(), false),
        ] {
            let at = format!("{review}, {removal}");
            let commits = ds.store.snapshot().commit;
            write_at(&ds, ReadPoint::Publish, &removal);
            let uri = "/api/v1/datasets/org/ai/graphrag/review";
            let (s, b) = call(&f.app, "POST", uri, Some(review.clone())).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{at}: {b}");
            assert_eq!(triples(&f, EXTERNAL).is_empty(), empty, "{at}");
            // the removal is the only commit
            assert_eq!(ds.store.snapshot().commit, commits + 1, "{at}");
            write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));
        }
        let (s, b) = call(
            &f.app,
            "POST",
            "/api/v1/datasets/org/ai/graphrag/review",
            Some(review),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));
    }
}

/// A direct write right before a build commits refuses the commit: the build neither
/// writes into a graph that holds another configuration's reports nor over reports that
/// are not the ones it read.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_commits_only_to_the_reports_it_checked() {
    use super::super::build::{self as builds, BuildHookPoint, Mode, Run, set_build_hook};
    let (f, mix, _) = two_histories().await;
    tokio::task::spawn_blocking(move || {
        const KEPT: &str = "urn:x-sparkles:graphrag:kept";
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let write = |text: &str| {
            sparkles::sparql::update::update(&ds.store, text, &Default::default()).unwrap();
        };
        write(&format!("COPY <{EXTERNAL}> TO <{KEPT}>"));
        let mut mixed = triples(&f, EXTERNAL);
        mixed.extend(triples(&f, "urn:x-sparkles:graphrag:reports"));
        mixed.sort();
        mixed.dedup();
        let build = |direct: Option<&str>| {
            let settings = crate::graphrag::configurations::selected(&f.st, &ds);
            assert!(settings.enabled);
            let fired = std::rc::Rc::new(std::cell::Cell::new(false));
            let (seen, ds2) = (fired.clone(), ds.clone());
            let direct = direct.map(str::to_string);
            let _hook = set_build_hook(move |point, _| {
                if point == BuildHookPoint::BeforeCommit
                    && !seen.replace(true)
                    && let Some(text) = &direct
                {
                    sparkles::sparql::update::update(&ds2.store, text, &Default::default())
                        .unwrap();
                }
            });
            let r = builds::run(&Run {
                st: &f.st,
                ds: ds.clone(),
                settings,
                mode: Mode::Build,
                confirmed: true,
                task: None,
                task_id: "t1".into(),
                cancel: Default::default(),
                limits: Default::default(),
            });
            assert!(fired.get(), "the build reached no commit");
            r
        };
        let e = build(Some(&mix)).unwrap_err().to_string();
        assert!(e.starts_with("report-graph-conflict"), "{e}");
        assert_eq!(triples(&f, EXTERNAL), mixed);
        write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));

        let kept = triples(&f, EXTERNAL);
        let level = gr("level");
        for change in [
            format!("DROP GRAPH <{EXTERNAL}>"),
            // only the levels, with every report, link and status left as it was
            format!(
                "WITH <{EXTERNAL}> DELETE {{ ?c <{level}> ?l }} INSERT {{ ?c <{level}> 7 }} \
                 WHERE {{ ?c <{level}> ?l }}"
            ),
        ] {
            write(&change);
            let changed = triples(&f, EXTERNAL);
            assert_ne!(changed, kept, "{change}");
            write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));
            let e = build(Some(&change)).unwrap_err().to_string();
            assert!(
                e.starts_with("the reports changed during the run"),
                "{change}: {e}"
            );
            assert_eq!(triples(&f, EXTERNAL), changed, "{change}");
            write(&format!("COPY <{KEPT}> TO <{EXTERNAL}>"));
        }

        // a direct write elsewhere does not stop a build
        let elsewhere = "INSERT DATA { GRAPH <urn:elsewhere> { <urn:a> <urn:b> <urn:c> } }";
        assert_eq!(build(Some(elsewhere)).unwrap().written, 2);
    })
    .await
    .unwrap();
}

/// The Explore overview shows no reports that the settings make unavailable, whether the
/// request names their graph, opens a group of an earlier answer, or was answered from the
/// same commit before. No other graph is read in their place, also not one with a reserved
/// name that a direct write filled.
#[tokio::test(flavor = "multi_thread")]
async fn the_overview_shows_no_unavailable_reports() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    const KEPT: &str = "urn:x-sparkles:graphrag:kept";
    // no configuration may name a graph with this prefix
    const RESERVED: &str = "urn:x-sparkles:graphrag:footprint:none";
    let (f, mix, v) = two_histories().await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let write = |text: &str| {
        sparkles::sparql::update::update(&ds.store, text, &Default::default()).unwrap();
    };
    write(&format!("COPY <{EXTERNAL}> TO <{KEPT}>"));
    write(&format!("COPY <{EXTERNAL}> TO <{RESERVED}>"));
    let groups = |body: Value| {
        let app = f.app.clone();
        async move {
            let (s, b) = call(
                &app,
                "POST",
                "/api/v1/datasets/org/graph/groups",
                Some(body),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{b}");
            b
        }
    };
    let named = |graph: &str| json!({ "by": { "reports": { "graph": graph } } });
    // the requests that read one graph: by its name, and by the ids of its groups
    let requests = |graph: &'static str, answer: &Value| {
        let id = answer["groups"][0]["id"].clone();
        assert!(id.as_str().unwrap().starts_with("r1."), "{answer}");
        [
            named(graph),
            json!({ "within": { "group": id } }),
            json!({ "within": { "group": id }, "by": "members" }),
            json!({ "within": { "group": id }, "by": { "reports": { "graph": graph } } }),
        ]
    };
    let mut of = std::collections::BTreeMap::new();
    for graph in [EXTERNAL, REPORTS, KEPT] {
        let top = groups(named(graph)).await;
        assert_eq!(top["available"], true, "{graph}: {top}");
        of.insert(graph, requests(graph, &top));
    }
    let shown = |graph: &'static str, expected: bool, what: &'static str| {
        let (groups, all) = (&groups, of[graph].clone());
        async move {
            for body in all {
                let at = format!("{what}: {body}");
                let b = groups(body).await;
                assert_eq!(b["available"] != false, expected, "{at}: {b}");
                if !expected {
                    assert_eq!(b["groups"], json!([]), "{at}: {b}");
                    assert!(b.get("members").is_none(), "{at}: {b}");
                    assert!(!b.to_string().contains(graph), "{at}: {b}");
                    assert_eq!(b["unavailable"], "none", "{at}: {b}");
                    assert!(b["within"]["reports"].get("graph").is_none(), "{at}: {b}");
                }
            }
        }
    };
    // answered twice, so that the cache holds every answer of this commit
    for graph in [EXTERNAL, REPORTS, KEPT] {
        shown(graph, true, "valid").await;
        shown(graph, true, "valid, again").await;
    }
    let mut invalid = v.clone();
    invalid["defaultConfiguration"] = json!("nobody");
    store(&f, &invalid);
    for graph in [EXTERNAL, REPORTS, KEPT] {
        shown(graph, false, "invalid settings").await;
    }
    for body in [json!({ "by": { "reports": {} } }), named(RESERVED)] {
        let b = groups(body.clone()).await;
        assert_eq!(b["available"], false, "invalid settings: {body}: {b}");
        assert_eq!(b["groups"], json!([]), "invalid settings: {body}: {b}");
    }
    // each configuration names the other one's graph
    let mut exchanged = v.clone();
    exchanged["configurations"]["external"]["reportsGraph"] = json!(REPORTS);
    exchanged["configurations"]["old"]["reportsGraph"] = json!(EXTERNAL);
    store(&f, &exchanged);
    shown(EXTERNAL, false, "exchanged").await;
    shown(REPORTS, false, "exchanged").await;
    shown(KEPT, true, "exchanged").await;
    store(&f, &v);
    shown(EXTERNAL, true, "valid once more").await;

    write(&mix);
    shown(EXTERNAL, false, "mixed").await;
    shown(REPORTS, true, "another graph is mixed").await;
    // a mixed graph that no configuration names belongs to nobody either
    write(&format!("COPY <{EXTERNAL}> TO <{KEPT}>"));
    shown(KEPT, false, "mixed and not configured").await;

    // so does one whose records name no configuration, although they all agree
    write(&format!("COPY <{RESERVED}> TO <{KEPT}>"));
    shown(KEPT, true, "one owner").await;
    let owner = gr("reportConfiguration");
    let nil = format!("\"{}\"", uuid::Uuid::nil());
    for (record, expected) in [
        ("<urn:somebody>", false),
        ("\"unknown\"", false),
        ("\"\"", false),
        (nil.as_str(), false),
        // a configuration that the settings no longer hold
        ("\"6f1f3c1e-5d0b-4c39-9a55-0d7a6e1c2b3f\"", true),
    ] {
        write(&format!(
            "WITH <{KEPT}> DELETE {{ ?s <{owner}> ?o }} INSERT {{ ?s <{owner}> {record} }} \
             WHERE {{ ?s <{owner}> ?o }}"
        ));
        let b = groups(named(KEPT)).await;
        assert_eq!(b["available"], expected, "{record}: {b}");
        shown(KEPT, expected, "one record").await;
    }
    // without any record the reports are the default identity's
    write(&format!(
        "DELETE WHERE {{ GRAPH <{KEPT}> {{ ?s <{owner}> ?o }} }}"
    ));
    shown(KEPT, true, "no record").await;
}

/// The memory brief, `recall` and `community_reports` look at the owner in the state they
/// read, a snapshot or an evidence view, and not in the head.
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_checks_the_owner_in_its_own_state() {
    use super::super::communities::{brief_reports, seed_communities};
    use crate::mcp::memory::Reader;
    let (f, mix, _) = two_histories().await;
    tokio::task::spawn_blocking(move || {
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let server = crate::mcp::McpServer::new(f.st.clone(), Default::default());
        let write = |text: &str| {
            sparkles::sparql::update::update(&ds.store, text, &Default::default()).unwrap();
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        let prep = sparkles::access::Preparation::new(
            sparkles::task::Control {
                deadline: Some(deadline),
                ..sparkles::task::Control::none()
            },
            64 << 20,
        )
        .unwrap();
        // an evidence view covers the commits after this one
        ds.dataset
            .store()
            .activate_memory_configuration_history(&prep)
            .unwrap();
        let readers = || {
            let view = ds
                .dataset
                .store()
                .evidence_view(&sparkles::history::At::Head, &prep)
                .unwrap();
            let opts = sparkles::sparql::QueryOptions::default();
            (
                Reader::from_snapshot(ds.store.snapshot(), opts.clone(), deadline, false),
                Reader::from_evidence(view, ds.dataset.clone(), opts, deadline, false),
            )
        };
        let seeds = [(0, "http://ex/x1".to_string())];
        let check = |(snap, evidence): &(Reader, Reader), own: bool, what: &str| {
            let brief = brief_reports(&server, &ds, snap, false).unwrap();
            assert_eq!(!brief.is_empty(), own, "{what}");
            for (kind, r) in [("snapshot", snap), ("evidence", evidence)] {
                let c = seed_communities(&server, &ds, r, &seeds, None, None).unwrap();
                let expected = (!own).then_some("off");
                assert_eq!(c.unavailable, expected, "{what}, {kind}");
                assert_eq!(!c.reports.is_empty(), own, "{what}, {kind}");
            }
        };
        write(&format!(
            "COPY <{EXTERNAL}> TO <urn:x-sparkles:graphrag:kept>"
        ));
        let clean = readers();
        check(&clean, true, "clean");
        write(&mix);
        let mixed = readers();
        check(&mixed, false, "mixed");
        check(&clean, true, "clean, read after the mix");
        write(&format!(
            "COPY <urn:x-sparkles:graphrag:kept> TO <{EXTERNAL}>"
        ));
        check(&mixed, false, "mixed, read after the repair");
        check(&readers(), true, "repaired");
    })
    .await
    .unwrap();
}

/// A settings request that ends the automatic refresh waits while a refresh admitted
/// under the automatic settings is being listed.
#[tokio::test(flavor = "multi_thread")]
async fn a_settings_request_waits_for_an_admitted_refresh() {
    use super::super::build::{self as builds, BuildHookPoint, Mode, set_build_hook};
    use crate::settings::{GRAPHRAG, http::Op};
    use std::sync::mpsc;
    let f = fixture(4);
    f.allow_rows().await;
    let mut auto = two(json!({}), json!({}));
    auto["configurations"]["external"]["refresh"] = json!({ "mode": "auto" });
    let (s, b) = put(&f.app, auto.clone()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let mut manual = auto;
    manual["configurations"]["external"]["refresh"]["mode"] = json!("manual");
    let st = f.st.clone();
    let id = tokio::task::spawn_blocking(move || {
        let ds = st.datasets().get("org").cloned().unwrap();
        let settings = crate::graphrag::configurations::selected(&st, &ds);
        let (tx, rx) = mpsc::channel();
        let rx = std::rc::Rc::new(rx);
        let answer = rx.clone();
        let reached = std::rc::Rc::new(std::cell::Cell::new(false));
        let (seen, st2, ds2) = (reached.clone(), st.clone(), ds.clone());
        let hook = set_build_hook(move |point, _| {
            if point != BuildHookPoint::SpawnPublish || seen.replace(true) {
                return;
            }
            let (st3, ds3, manual, tx) = (st2.clone(), ds2.clone(), manual.clone(), tx.clone());
            std::thread::spawn(move || {
                let put = Op::Put(manual);
                let r = crate::settings::http::apply(
                    &st3, &ds3, &GRAPHRAG, put, None, None, None, "test",
                );
                tx.send(r.map(|_| ()).map_err(|e| (e.0, e.1))).unwrap();
            });
            let early = rx.recv_timeout(Duration::from_millis(500));
            assert!(
                early.is_err(),
                "the settings changed between the check and the listed task: {early:?}"
            );
        });
        let why = Some("a test".to_string());
        let task = builds::spawn(&st, ds.clone(), settings, Mode::Refresh, true, why).unwrap();
        assert!(reached.get());
        drop(hook);
        answer
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .expect("the settings are written after the task is listed");
        let now = crate::graphrag::configurations::selected(&st, &ds);
        assert_eq!(
            now.refresh.mode,
            crate::graphrag::settings::RefreshMode::Manual
        );
        task.id
    })
    .await
    .unwrap();
    finished(&f.app, &id).await;
}
