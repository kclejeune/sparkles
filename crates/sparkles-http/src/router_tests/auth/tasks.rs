//! Who may see and cancel tasks: dataset tasks by the dataset's levels, server-scoped
//! tasks (no dataset) by `server-admin` only.

use super::*;
use crate::router_tests::tasks::{spin, wait_done};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn ids(r: &R) -> Vec<String> {
    r.json()
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn cancel_needs_admin_on_the_task_dataset() {
    let s = auth_server();
    let id = spin(&s.state, "wiki", true, Arc::default());
    let uri = format!("/api/v1/server/tasks/{id}");
    // bob writes wiki: he sees the task but may not cancel it
    assert_eq!(
        get_as(&s.app, &uri, Some(&b("bob"))).await.status,
        StatusCode::OK
    );
    let r = cancel_task_as(&s.app, &uri, &b("bob")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.err()["error"], "admin access to /wiki required");
    // anonymous cannot see it at all
    let r = call(&s.app, "POST", &format!("{uri}/cancel"), &[], "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // carol administers wiki
    let r = cancel_task_as(&s.app, &uri, &b("carol")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(wait_done(&s.state, &id).await.state, "cancelled");
}

/// A projection task (U11 §3.3) may be cancelled by anyone who could start it: `read` on
/// the whole dataset, not `admin`.
#[tokio::test]
async fn a_projection_task_is_cancelled_by_its_readers() {
    let s = auth_server();
    let id = s.state.next_task_id();
    s.state.start_task_opts(
        id.clone(),
        sparkles_runtime::projection::TASK,
        "wiki",
        None,
        true,
        move |h| {
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(30) {
                if h.is_cancelled() {
                    return Err(sparkles::Error::Cancelled.into());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok("stopped".into())
        },
    );
    let uri = format!("/api/v1/server/tasks/{id}");
    let r = cancel_task_as(&s.app, &uri, &b("bob")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(wait_done(&s.state, &id).await.state, "cancelled");
}

/// The route table's needs for the backup routes (their handlers add their own checks).
#[cfg(feature = "backup")]
#[tokio::test]
async fn backup_routes_are_authorized() {
    let s = auth_server();
    let status = |m: &'static str, uri: &'static str, user: &'static str| {
        let app = s.app.clone();
        async move {
            call(&app, m, uri, &[("authorization", &b(user))], "")
                .await
                .status
        }
    };
    let passed = StatusCode::NOT_IMPLEMENTED;
    // the repository listing is open (and filtered by its handler)
    assert_eq!(
        status("GET", "/api/v1/server/backups/repositories", "bob").await,
        passed
    );
    for (m, uri) in [
        ("POST", "/api/v1/server/backups/repositories"),
        ("GET", "/api/v1/server/backups/repositories/local"),
        ("GET", "/api/v1/server/backups/repositories/local/backups"),
        ("POST", "/api/v1/server/backups/policies/preview"),
        ("GET", "/api/v1/server/backups/policies"),
    ] {
        assert_eq!(
            status(m, uri, "carol").await,
            StatusCode::FORBIDDEN,
            "{m} {uri}"
        );
        assert_eq!(status(m, uri, "alice").await, passed, "{m} {uri}");
    }
    // per-dataset routes: read to list and show, admin for the rest
    assert_eq!(
        status("GET", "/api/v1/datasets/wiki/backups", "bob").await,
        passed
    );
    assert_eq!(
        status("POST", "/api/v1/datasets/wiki/backups", "bob").await,
        StatusCode::FORBIDDEN
    );
    // The Fuseki dump and the repository API have separate handlers.
    let json = call(
        &s.app,
        "POST",
        "/api/v1/datasets/wiki/backups",
        &[
            ("authorization", &b("carol")),
            ("content-type", "application/json"),
        ],
        "{}",
    )
    .await;
    assert_eq!(json.status, passed);
    assert_eq!(
        status("POST", "/$/backups/wiki", "carol").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        status(
            "POST",
            "/api/v1/datasets/wiki/backups/local/b1/restore",
            "bob"
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status("DELETE", "/api/v1/datasets/wiki/backups/local/b1", "carol").await,
        passed
    );
    // a dataset carol cannot see stays hidden
    assert_eq!(
        status("GET", "/api/v1/datasets/secret/backups/local/b1", "carol").await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn server_scoped_tasks_are_for_server_admins() {
    let s = auth_server();
    let stop = Arc::new(AtomicBool::new(false));
    let id = spin(&s.state, "", true, stop.clone());
    let uri = format!("/api/v1/server/tasks/{id}");
    for user in ["bob", "carol"] {
        let r = get_as(&s.app, "/$/tasks", Some(&b(user))).await;
        assert!(!ids(&r).contains(&id), "{user} sees {id}");
        assert_eq!(
            get_as(&s.app, &uri, Some(&b(user))).await.status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            cancel_task_as(&s.app, &uri, &b(user)).await.status,
            StatusCode::NOT_FOUND
        );
    }
    let r = get_as(&s.app, "/$/tasks", Some(&b("alice"))).await;
    assert!(ids(&r).contains(&id));
    let r = cancel_task_as(&s.app, &uri, &b("alice")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(wait_done(&s.state, &id).await.state, "cancelled");
}

#[tokio::test(flavor = "multi_thread")]
async fn running_queries_follow_the_owner_and_the_stream_lifetime() {
    let s = auth_server();
    // A real scan larger than the stream queue keeps both response bodies live.
    let payload = "x".repeat(4096);
    let data: String = (0..800)
        .map(|n| format!(r#"<urn:s{n}> <urn:p> "{payload}-{n}" ."#))
        .collect();
    s.state
        .get("wiki")
        .unwrap()
        .store
        .load(&[sparkles::io::Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let query = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let start = |user: &str| {
        let req = Request::post("/wiki/sparql?execution=streaming")
            .extension(ConnectInfo(default_peer()))
            .header("authorization", b(user))
            .header("x-request-id", "running-a")
            .header("content-type", "application/sparql-query")
            .body(Body::from(query))
            .unwrap();
        s.app.clone().oneshot(req)
    };
    let r = start("bob").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let uri = "/api/v1/server/queries/running-a";
    let list = get_as(
        &s.app,
        "/api/v1/server/queries?dataset=wiki",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(ids(&list), ["running-a"]);
    assert_eq!(list.json()[0]["principal"], "user:bob");
    let entry = &list.json()[0];
    assert!(entry["rowsEmitted"].is_u64(), "{entry}");
    assert!(entry["memoryBytes"].is_u64(), "{entry}");
    assert!(
        ["planning", "executing", "streaming"].contains(&entry["phase"].as_str().unwrap()),
        "{entry}"
    );
    // neither the query text nor a term of it is kept
    assert!(!list.text().contains("urn:p"), "{}", list.text());
    assert!(
        ids(&get_as(
            &s.app,
            "/api/v1/server/queries?dataset=public",
            Some(&b("bob"))
        )
        .await)
        .is_empty()
    );
    for user in [None, Some(b("carol"))] {
        assert!(ids(&get_as(&s.app, "/api/v1/server/queries", user.as_deref()).await).is_empty());
        assert_eq!(
            get_as(&s.app, uri, user.as_deref()).await.status,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        delete_as(&s.app, uri, &b("carol")).await.status,
        StatusCode::NOT_FOUND
    );
    let duplicate = start("bob").await.unwrap();
    assert_eq!(duplicate.status(), StatusCode::OK);
    let assigned = duplicate.headers()["sparkles-query-id"].to_str().unwrap();
    assert_ne!(assigned, "running-a");
    assert_eq!(duplicate.headers()["x-request-id"], "running-a");
    let selected = format!("/api/v1/server/queries/{assigned}");
    assert_eq!(
        delete_as(&s.app, &selected, &b("bob")).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        get_as(&s.app, uri, Some(&b("bob"))).await.json()["state"],
        "running"
    );
    drop(duplicate);
    let other = start("carol").await.unwrap();
    assert_eq!(other.status(), StatusCode::OK);
    assert_eq!(
        delete_as(&s.app, uri, &b("alice")).await.status,
        StatusCode::CONFLICT
    );
    let stopped = delete_as(&s.app, uri, &b("bob")).await;
    assert_eq!(stopped.status, StatusCode::ACCEPTED);
    assert_eq!(stopped.json()["state"], "cancelling");
    assert_eq!(
        get_as(&s.app, uri, Some(&b("carol"))).await.json()["state"],
        "running"
    );
    assert_eq!(
        delete_as(
            &s.app,
            "/api/v1/server/queries/running-a?principal=user:carol",
            &b("alice")
        )
        .await
        .status,
        StatusCode::ACCEPTED
    );
    // A cancellation after headers aborts the stream, never a complete result.
    let body = tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(r.into_body(), usize::MAX),
    )
    .await
    .expect("cancelled stream stayed open");
    assert!(body.is_err());
    drop(other);
    assert!(ids(&get_as(&s.app, "/api/v1/server/queries", Some(&b("alice"))).await).is_empty());
}

#[tokio::test]
async fn running_query_ids_isolate_access_scopes_and_anonymous_requests() {
    use sparkles_runtime::auth::{Access, Grants, Kind, Level, Principal, PrincipalInfo, Scheme};
    let s = auth_server();
    let ds = s.state.get("wiki").unwrap();
    let grants = || {
        Access::of(Grants {
            datasets: vec![("*".into(), Level::Read)],
            ..Default::default()
        })
    };
    let user = |scope: &str| {
        Principal::new(Kind::Oidc, "reader", Scheme::Bearer, grants()).with_info(PrincipalInfo {
            oauth_scopes: Some(vec![scope.into()]),
            ..Default::default()
        })
    };
    let register = |p: &Principal| {
        let (flag, guard) = sparkles_runtime::http::cancel_on_drop();
        let entry = s.state.running.register(
            p,
            &ds,
            "same".into(),
            guard,
            &mut sparkles::sparql::QueryOptions::default(),
        );
        (entry, flag)
    };
    let first = user("sparkles:read");
    let second = user("sparkles:write");
    let (a, cancelled) = register(&first);
    let (b_entry, other) = register(&second);
    assert_eq!(a.id(), "same");
    assert_eq!(b_entry.id(), "same");
    let visible = s.state.running.visible(&first);
    assert_eq!(visible.len(), 1);
    assert!(Arc::ptr_eq(&visible[0].cancel, &cancelled));
    let admin = b("alice");
    assert_eq!(
        delete_as(
            &s.app,
            "/api/v1/server/queries/same?principal=oidc:reader",
            &admin
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    let uri = format!(
        "/api/v1/server/queries/same?registration={}",
        visible[0].registration
    );
    assert_eq!(
        delete_as(&s.app, &uri, &admin).await.status,
        StatusCode::ACCEPTED
    );
    assert!(cancelled.load(std::sync::atomic::Ordering::Relaxed));
    assert!(!other.load(std::sync::atomic::Ordering::Relaxed));
    let anonymous = Principal::new(Kind::Anonymous, "", Scheme::None, grants());
    let (anon_a, _) = register(&anonymous);
    let (anon_b, _) = register(&anonymous);
    assert_ne!(anon_a.id(), "same");
    assert_ne!(anon_a.id(), anon_b.id());
    assert!(s.state.running.visible(&anonymous).is_empty());
    let (local_a, _) = register(&Principal::local());
    let (local_b, _) = register(&Principal::local());
    assert_eq!(local_a.id(), "same");
    assert_ne!(local_b.id(), local_a.id());
}

/// The list, one query and a cancellation all carry the live progress, with the limits of
/// the request and without the ones it does not have.
#[tokio::test]
async fn running_queries_report_their_progress_and_limits() {
    let s = auth_server();
    let ds = s.state.get("wiki").unwrap();
    let register = |id: &str, opts: &mut sparkles::sparql::QueryOptions| {
        let (_, guard) = sparkles_runtime::http::cancel_on_drop();
        s.state.running.register(
            &sparkles_runtime::auth::Principal::local(),
            &ds,
            id.into(),
            guard,
            opts,
        )
    };
    let mut limited = sparkles::sparql::QueryOptions {
        timeout: Some(Duration::from_millis(2500)),
        max_memory_bytes: Some(64 << 20),
        ..Default::default()
    };
    let _limited = register("limited", &mut limited);
    let _unlimited = register("unlimited", &mut Default::default());
    assert!(limited.telemetry.is_some());
    let admin = b("alice");
    let fresh = |j: &serde_json::Value| {
        assert_eq!(j["phase"], "planning", "{j}");
        assert_eq!(j["rowsEmitted"], 0, "{j}");
        assert_eq!(j["memoryBytes"], 0, "{j}");
    };
    let one = get_as(&s.app, "/api/v1/server/queries/limited", Some(&admin))
        .await
        .json();
    fresh(&one);
    assert_eq!(one["timeoutMs"], 2500);
    assert_eq!(one["memoryLimitBytes"], 64 << 20);
    let other = get_as(&s.app, "/api/v1/server/queries/unlimited", Some(&admin))
        .await
        .json();
    fresh(&other);
    assert!(other.get("timeoutMs").is_none(), "{other}");
    assert!(other.get("memoryLimitBytes").is_none(), "{other}");

    // the counters are those of the executor that runs under the registered options
    let query = "SELECT ?n { VALUES ?n { 1 2 3 } }";
    let result = sparkles::sparql::query_execution(
        ds.store.snapshot(),
        query,
        &limited,
        &Default::default(),
        sparkles::sparql::ExecutionMode::Streaming,
    )
    .unwrap();
    let sparkles::sparql::QueryExecution::Select(mut cursor) = result else {
        panic!("a SELECT cursor");
    };
    while cursor.next_batch().unwrap().is_some() {}
    let stopped = delete_as(&s.app, "/api/v1/server/queries/limited", &admin).await;
    assert_eq!(stopped.status, StatusCode::ACCEPTED);
    let j = stopped.json();
    assert_eq!(j["state"], "cancelling");
    assert_eq!(j["phase"], "streaming");
    assert_eq!(j["rowsEmitted"], 3);
    assert!(j["memoryBytes"].as_u64().unwrap() > 0, "{j}");
    assert!(!stopped.text().contains("VALUES"), "{}", stopped.text());
}

/// The job records of a clone hold what every submitter sent, so administering the
/// clone's name does not replace administering its source.
#[tokio::test]
async fn copying_job_records_needs_admin_on_the_source() {
    let s = build_extra(format!(
        r#"
[[users]]
name = "mover"
password = "{}"
datasets = {{ wiki = "read", "wiki-*" = "admin" }}
"#,
        user_pw("mover")
    ));
    let uri = "/api/v1/datasets/wiki/clone";
    let body = r#"{"name": "wiki-copy", "type": "mem", "jobs": "copy"}"#;
    // the caller reads the source and administers the target
    let r = get_as(&s.app, &format!("/wiki{ASK}"), Some(&b("mover"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post_json_user(&s.app, "mover", uri, body).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(s.state.get("wiki-copy").is_none());
    // carol administers both
    let r = post_json_user(&s.app, "carol", uri, body).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    assert_eq!(wait_done(&s.state, &id).await.state, "done");
}
