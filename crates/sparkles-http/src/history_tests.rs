//! `?at=` reads, the Memento headers, write rejection, and the snapshot and history
//! endpoints, on a persistent dataset.

use super::*;
use axum::body::Body;
use axum::extract::Request;
use sparkles::store::StoreOptions;
use tower::ServiceExt;

struct Server {
    _dir: tempfile::TempDir,
    app: Router,
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, n: &str) -> Option<String> {
        self.headers.get(n).map(|v| v.to_str().unwrap().to_string())
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn post(app: &Router, uri: &str, ct: &str, body: &str) -> Resp {
    send(
        app,
        Request::post(uri)
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

const Q: &str = "SELECT ?s WHERE { ?s ?p ?o } ORDER BY ?s";

async fn subjects(app: &Router, at: &str) -> Resp {
    get(app, &format!("/h/sparql?query={}&at={}", enc(Q), enc(at))).await
}

fn rows(r: &Resp) -> Vec<String> {
    r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["s"]["value"].as_str().unwrap().to_string())
        .collect()
}

/// A persistent dataset `h` with commits 1 (+a), 2 (+b), 3 (−a).
async fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("h", DbType::Persistent, None).unwrap();
    let app = router(state);
    for u in [
        "INSERT DATA { <urn:a> <urn:p> 1 }",
        "INSERT DATA { <urn:b> <urn:p> 2 }",
        "DELETE DATA { <urn:a> <urn:p> 1 }",
    ] {
        let r = post(&app, "/h/update", "application/sparql-update", u).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    Server { _dir: dir, app }
}

#[tokio::test]
async fn reads_at_past_commits() {
    let s = server().await;
    let r = subjects(&s.app, "commit:1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(rows(&r), ["urn:a"]);
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
    assert_eq!(r.header("sparkles-at").as_deref(), Some("commit:1"));
    assert_eq!(r.header("sparkles-head").as_deref(), Some("3"));
    assert!(r.header("memento-datetime").unwrap().ends_with(" GMT"));
    let link = r.header("link").unwrap();
    assert!(link.starts_with("</h/sparql?query=") && link.ends_with(">; rel=\"original\""));
    assert!(!link.contains("at="), "{link}");
    assert_eq!(rows(&subjects(&s.app, "2").await), ["urn:a", "urn:b"]);
    // the head: no Memento headers
    let r = subjects(&s.app, "head").await;
    assert_eq!(rows(&r), ["urn:b"]);
    assert!(r.header("memento-datetime").is_none());
    assert_eq!(r.header("sparkles-at").as_deref(), Some("head"));
    // Graph Store GET and explain
    let r = get(&s.app, "/h/data?default&at=1").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("urn:a") && !r.text().contains("urn:b"));
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/sparql/plan?query={}&at=1", enc(Q)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
}

#[tokio::test]
async fn selector_and_write_errors() {
    let s = server().await;
    let r = subjects(&s.app, "abc").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-at");
    assert_eq!(subjects(&s.app, "99").await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        subjects(&s.app, "snapshot:nope").await.status,
        StatusCode::NOT_FOUND
    );
    // repeated with different values
    let r = post(
        &s.app,
        "/h/sparql?at=1",
        "application/x-www-form-urlencoded",
        &format!("query={}&at=2", enc(Q)),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // writes never take `at`, not even head
    let r = post(
        &s.app,
        "/h/update?at=1",
        "application/sparql-update",
        "INSERT DATA { <urn:z> <urn:p> 9 }",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "at-on-write");
    let r = send(
        &s.app,
        Request::put("/h/data?default&at=head")
            .header(header::CONTENT_TYPE, "text/turtle")
            .body(Body::from("<urn:z> <urn:p> 9 ."))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // nothing was committed
    assert_eq!(rows(&subjects(&s.app, "head").await), ["urn:b"]);
}

#[tokio::test]
async fn snapshots_history_and_gone_commits() {
    let s = server().await;
    let r = post(
        &s.app,
        "/api/v1/datasets/h/snapshots",
        "application/json",
        r#"{"name":"v1","at":"commit:1","note":"first"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        r.header("location").as_deref(),
        Some("/api/v1/datasets/h/snapshots/v1")
    );
    assert_eq!(r.json()["seq"], 1);
    // idempotent, then a conflict
    let again = post(
        &s.app,
        "/api/v1/datasets/h/snapshots",
        "application/json",
        r#"{"name":"v1","at":"1"}"#,
    )
    .await;
    assert_eq!(again.status, StatusCode::OK);
    let conflict = post(
        &s.app,
        "/api/v1/datasets/h/snapshots",
        "application/json",
        r#"{"name":"v1","at":"2"}"#,
    )
    .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    // compaction keeps the pinned generation; unpinned commits of it stay readable too
    let r = send(
        &s.app,
        Request::post("/$/compact/h").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(r.status.is_success());
    // the compaction is a background task, slow on a loaded machine
    let mut done = false;
    for _ in 0..6000 {
        let h = get(&s.app, "/api/v1/datasets/h/settings/retention")
            .await
            .json();
        if h["generations"].as_array().unwrap().len() == 2 {
            done = true;
            assert_eq!(
                h["generations"][0]["heldBy"],
                serde_json::json!(["snapshot:v1"])
            );
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(done, "compaction did not finish");
    assert_eq!(rows(&subjects(&s.app, "snapshot:v1").await), ["urn:a"]);
    let list = get(&s.app, "/api/v1/datasets/h/snapshots").await.json();
    assert_eq!(list["snapshots"][0]["name"], "v1");
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/snapshots/v1").await.json()["note"],
        "first"
    );
    let commits = get(&s.app, "/api/v1/datasets/h/commits").await.json();
    assert_eq!(commits["oldestReconstructable"], 0);
    // deleting the pin: no state holds commit 1, and the change log rebuilds it
    let r = send(
        &s.app,
        Request::delete("/api/v1/datasets/h/snapshots/v1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let h = get(&s.app, "/api/v1/datasets/h/settings/retention")
        .await
        .json();
    assert_eq!(h["oldestReconstructable"], 3);
    assert_eq!(
        h["reconstructableFromLog"],
        serde_json::json!([{"from": 0, "to": 2}])
    );
    assert_eq!(rows(&subjects(&s.app, "1").await), ["urn:a"]);
    // without the log it is gone for good
    let r = send(
        &s.app,
        Request::put("/api/v1/datasets/h/settings/retention")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"changeLog":{"enabled":false}}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["reconstructableFromLog"], serde_json::json!([]));
    let r = subjects(&s.app, "1").await;
    assert_eq!(r.status, StatusCode::GONE);
    let j = r.json();
    assert_eq!(
        (j["code"].as_str(), j["commit"].as_u64()),
        (Some("history-gone"), Some(1))
    );
    assert_eq!(j["oldestReconstructable"], 3);
    assert_eq!(j["metadata"]["seq"], 1);
    let commits = get(&s.app, "/api/v1/datasets/h/commits").await.json();
    let c1 = commits["commits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["seq"] == 1)
        .unwrap()
        .clone();
    assert_eq!(c1["reconstructable"], false);
    // retention over HTTP
    let r = send(
        &s.app,
        Request::put("/api/v1/datasets/h/settings/retention")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"keepCommits":5,"keepAge":"7d"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["retention"]["keepCommits"], 5);
}

#[tokio::test]
async fn pruned_equal_branch_time_omits_unknown_commit_in_every_read_route() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let attached = state.attach("h", DbType::Persistent, None).unwrap();
    let ds = &attached.dataset;
    let t0 = ds.store().head_commit().timestamp_ms + 100_000;
    ds.store().set_clock(Arc::new(move || t0));
    ds.update("INSERT DATA { <urn:base> <urn:p> 1 }").unwrap();
    ds.create_branch("child", &Default::default()).unwrap();
    let child = ds.branch("child").unwrap();
    child.store().set_clock(Arc::new(move || t0));
    child
        .update("INSERT DATA { <urn:equal> <urn:p> 2 }")
        .unwrap();
    let pruned = child.store().head_commit();
    child.store().set_clock(Arc::new(move || t0 + 1_000));
    child
        .update("INSERT DATA { <urn:later> <urn:p> 3 }")
        .unwrap();
    child.store().compact().unwrap();
    child
        .store()
        .set_catalog_horizon(sparkles::history::CatalogHorizon {
            keep_commits: Some(1),
            keep_age_ms: None,
        })
        .unwrap();
    assert!(child.history().status().first_commit > pruned.seq);
    let at = sparkles::history::At::Time(pruned.timestamp_ms).to_string();
    let app = router(state);
    for path in [
        format!("/h/sparql?branch=child&query={}&at={}", enc(Q), enc(&at)),
        format!("/h/data?branch=child&default&at={}", enc(&at)),
        format!(
            "/api/v1/datasets/h/sparql/plan?branch=child&query={}&at={}",
            enc(Q),
            enc(&at)
        ),
    ] {
        let r = get(&app, &path).await;
        assert_eq!(r.status, StatusCode::GONE, "{}", r.text());
        let body = r.json();
        assert_eq!(body["code"], "history-gone");
        assert_eq!(body["at"], at);
        assert!(
            body.get("commit").is_none(),
            "unknown commit must be omitted: {body}"
        );
        assert_eq!(body["head"], child.store().head_commit().seq);
        assert!(body["metadata"].is_null());
    }
}

#[tokio::test]
async fn retention_refuses_overflow_and_prunes_only_unpinned_history() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    state.attach("h", DbType::Persistent, None).unwrap();
    let ds = state.get("h").unwrap();
    let app = router(state);
    let put = |body: &'static str| {
        send(
            &app,
            Request::put("/api/v1/datasets/h/settings/retention")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
    };
    assert_eq!(put(r#"{"keepCommits":10}"#).await.status, StatusCode::OK);
    for invalid in [
        "[]",
        r#"{"keepAge":9223372036854776}"#,
        r#"{"keepAge":18446744073709551}"#,
        r#"{"keepAge":"9223372036854775808ms"}"#,
        r#"{"catalog":{"keepAge":"9223372036854776s"}}"#,
        r#"{"schedules":[{"prefix":"daily-","every":9223372036854776,"keepLast":1}]}"#,
        r#"{"keepAge":18446744073709551615}"#,
        r#"{"catalog":{"keepAge":18446744073709551615}}"#,
        r#"{"maxBytes":"18446744073709551615TiB"}"#,
    ] {
        assert_eq!(put(invalid).await.status, StatusCode::BAD_REQUEST);
    }
    for expires in ["18446744073709551615", "9223372036854775"] {
        let body = format!(r#"{{"name":"bad","expires":{expires}}}"#);
        assert_eq!(
            post(
                &app,
                "/api/v1/datasets/h/snapshots",
                "application/json",
                &body
            )
            .await
            .status,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        get(&app, "/api/v1/datasets/h/settings/retention")
            .await
            .json()["retention"]["keepCommits"],
        10
    );
    for n in 1..=3 {
        let update = format!("INSERT DATA {{ <urn:s{n}> <urn:p> {n} }}");
        assert_eq!(
            post(&app, "/h/update", "application/sparql-update", &update)
                .await
                .status,
            StatusCode::OK
        );
        ds.store.compact().unwrap();
    }
    let before = get(&app, "/api/v1/datasets/h/settings/retention")
        .await
        .json();
    let bytes = before["bytes"].as_u64().unwrap();
    assert!(bytes > 0);
    assert_eq!(before["generations"].as_array().unwrap().len(), 4);
    let pin = post(
        &app,
        "/api/v1/datasets/h/snapshots",
        "application/json",
        r#"{"name":"pinned","at":"commit:1"}"#,
    )
    .await;
    assert!(pin.status.is_success(), "{}", pin.text());
    let limited = put(r#"{"keepCommits":10,"maxBytes":0}"#).await.json();
    let held = limited["bytes"].as_u64().unwrap();
    assert!(held > 0 && held < bytes, "{limited}");
    assert_eq!(limited["generations"].as_array().unwrap().len(), 2);
    assert_eq!(
        subjects(&app, "snapshot:pinned").await.status,
        StatusCode::OK
    );
    assert_eq!(
        send(
            &app,
            Request::delete("/api/v1/datasets/h/snapshots/pinned")
                .body(Body::empty())
                .unwrap()
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    let after = get(&app, "/api/v1/datasets/h/settings/retention")
        .await
        .json();
    assert_eq!(after["bytes"], 0);
    assert_eq!(after["generations"].as_array().unwrap().len(), 1);
}
