//! Incremental views and live queries over HTTP (spec F13 §2).

use super::*;
use futures_util::StreamExt;

const TEAM: &str = "PREFIX ex: <http://example.org/> SELECT ?who (COUNT(?x) AS ?n) WHERE { ?who a ?x } GROUP BY ?who";

const COPY: &str =
    "PREFIX ex: <http://example.org/> CONSTRUCT { ?who ex:is ?x } WHERE { ?who a ?x }";
const OUT: &str = "urn:x-sparkles:view:copy";

fn req(method: &str, uri: &str, body: &str) -> Request<Body> {
    json_req(method, uri, body)
}

#[tokio::test]
async fn views_are_defined_read_and_removed() {
    let s = server();
    let body = serde_json::json!({ "query": TEAM }).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/types", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert!(j["plan"].is_object(), "{j}");
    assert!(j["task"].is_string());
    // a read waits for the first evaluation
    let q = "PREFIX view: <urn:x-sparkles:view#> SELECT ?who ?n WHERE { SERVICE view:read { [] view:name \"types\" ; view:bind ?who, ?n } } ORDER BY ?who";
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header("accept", "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rows = r.json()["results"]["bindings"].as_array().unwrap().len();
    assert_eq!(rows, 2, "{}", r.text());
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views", "")).await;
    let j = r.json();
    assert_eq!(j["views"][0]["name"], "types");
    assert_eq!(j["views"][0]["state"], "current", "{j}");
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/types", "")).await;
    assert_eq!(r.json()["columns"], serde_json::json!(["who", "n"]));
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/views/types/rebuild", ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let r = send(&s.app, req("DELETE", "/api/v1/datasets/ds/views/types", "")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/types", "")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "view-not-found");
}

#[tokio::test]
async fn views_refuse_what_they_cannot_keep() {
    let s = server();
    for (body, code) in [
        (
            serde_json::json!({ "query": "SELECT (NOW() AS ?t) WHERE {}" }),
            "not-incremental",
        ),
        (
            serde_json::json!({ "query": TEAM, "mode": "graph" }),
            "invalid-view",
        ),
        (
            serde_json::json!({ "query": COPY, "graph": "urn:out" }),
            "invalid-view",
        ),
        (
            serde_json::json!({ "query": COPY, "mode": "graph", "graph": "http://example.org/g1" }),
            "view-graph",
        ),
        (
            serde_json::json!({ "query": TEAM, "onFailure": "reject" }),
            "invalid-view",
        ),
        (
            serde_json::json!({
                "query": "SELECT ?s WHERE { ?s a ?c } ORDER BY (EXISTS { ?s ?p ?s }) LIMIT 2",
                "maintenance": "commit",
            }),
            "commit-maintenance",
        ),
    ] {
        let r = send(
            &s.app,
            req("PUT", "/api/v1/datasets/ds/views/v", &body.to_string()),
        )
        .await;
        let status = if code == "view-graph" {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        assert_eq!(r.status, status, "{}", r.text());
        assert_eq!(r.json()["code"], code, "{}", r.text());
    }
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/views/v",
            r#"{"query":"SELECT * {}","colour":1}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let q = "PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE { SERVICE view:read { [] view:name \"nope\" ; view:bind ?x } }";
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// The number of triples in graph `graph` of `/ds`.
fn held(s: &Server, graph: &str) -> usize {
    let graph = oxrdf::NamedNode::new_unchecked(graph);
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .find(Some(graph.as_ref().into()), None, None, None)
        .unwrap()
        .len()
}

async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(30), Duration::from_millis(20)).await
}

/// A graph view is defined, followed through its task, kept current by `view` commits
/// and removed with its triples.
#[tokio::test]
async fn graph_views_write_their_graph() {
    let s = server();
    let body = serde_json::json!({ "query": COPY, "mode": "graph" }).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/copy", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert_eq!(j["outputGraph"], OUT, "{j}");
    let task = wait_task(&s.state, j["task"].as_str().unwrap()).await;
    assert_eq!(
        (task.kind.as_str(), task.state.as_str()),
        ("view-build", "done")
    );
    assert_eq!(held(&s, OUT), 2);
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/copy", "")).await;
    let j = r.json();
    let ds = s.state.get("ds").unwrap();
    let head = ds.store.head_commit();
    assert_eq!(head.kind.name(), "view");
    assert_eq!(j["outputCommit"], head.seq, "{j}");
    // the definition of a GET answer can be sent back
    let same = j["definition"].to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/copy", &same)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;

    let update = |u: &str| {
        Request::post("/ds/update")
            .header("content-type", "application/sparql-update")
            .body(Body::from(u.to_string()))
            .unwrap()
    };
    let r = send(&s.app, update(&format!("CLEAR GRAPH <{OUT}>"))).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "view-graph", "{}", r.text());
    let r = send(
        &s.app,
        update("INSERT DATA { <http://example.org/x> a <http://example.org/Person> }"),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/views/copy/rebuild", ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(held(&s, OUT), 3);

    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/view-graphs", "")).await;
    assert_eq!(
        r.json()["graphs"],
        serde_json::json!([{ "graph": OUT, "view": "copy", "undeclassified": true }])
    );
    let release = serde_json::json!({ "graph": OUT }).to_string();
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/view-graphs/declassify",
            &release,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    let r = send(
        &s.app,
        req(
            "DELETE",
            "/api/v1/datasets/ds/views/copy?dropGraph=true",
            "",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(held(&s, OUT), 0);
    for status in [StatusCode::OK, StatusCode::NOT_FOUND] {
        let r = send(
            &s.app,
            req(
                "POST",
                "/api/v1/datasets/ds/view-graphs/declassify",
                &release,
            ),
        )
        .await;
        assert_eq!(r.status, status, "{}", r.text());
    }
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/view-graphs", "")).await;
    assert_eq!(r.json()["graphs"], serde_json::json!([]));
}

/// A replica would not get the mark of an undeclassified graph, so the primary refuses to
/// send the dataset until the graph is declassified.
#[tokio::test]
async fn undeclassified_view_graphs_are_not_replicated() {
    let s = server_with_type(DbType::Persistent);
    let peer = crate::runtime_tests::replication::peer_router(s.state.clone());
    let body = serde_json::json!({ "query": COPY, "mode": "graph" }).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/copy", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    for (method, path) in [
        ("GET", "/api/v1/datasets/ds/replication/commits?after=0"),
        ("POST", "/api/v1/datasets/ds/replication/captures"),
    ] {
        let r = send(&peer, req(method, path, "")).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{path}: {}", r.text());
        assert_eq!(r.json()["code"], "declassify-required", "{}", r.text());
    }
    let r = send(&s.app, req("DELETE", "/api/v1/datasets/ds/views/copy", "")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let release = serde_json::json!({ "graph": OUT }).to_string();
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/view-graphs/declassify",
            &release,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(
        &peer,
        req("POST", "/api/v1/datasets/ds/replication/captures", ""),
    )
    .await;
    assert_ne!(r.status, StatusCode::CONFLICT, "{}", r.text());
}

/// A graph that is marked after a capture was admitted and before it is complete is
/// refused by what the capture itself recorded.
#[tokio::test]
async fn a_capture_checks_the_marks_it_holds() {
    let s = server_with_type(DbType::Persistent);
    let peer = crate::runtime_tests::replication::peer_router(s.state.clone());
    let ds = s.state.get("ds").unwrap();
    let first = std::sync::atomic::AtomicBool::new(true);
    ds.store.set_failpoint(
        "backup-capture-unlocked",
        Some(Arc::new(move |store| {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                sparkles::incr::graphs::update(store, |g| {
                    g.mark("urn:late");
                    Ok(())
                })
                .unwrap();
            }
        })),
    );
    let r = send(
        &peer,
        req("POST", "/api/v1/datasets/ds/replication/captures", ""),
    )
    .await;
    ds.store.set_failpoint("backup-capture-unlocked", None);
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "declassify-required", "{}", r.text());
    assert_eq!(r.json()["graph"], "urn:late", "{}", r.text());
    assert_eq!(
        s.state.replication.prune_and_count_captures("ds"),
        0,
        "the refused capture gives its slot back"
    );
}

/// Cancelling the task of a first evaluation suspends the view, which writes nothing
/// until it is rebuilt.
#[tokio::test]
async fn a_cancelled_view_build_is_suspended() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let views = ds.dataset.inner_state().views.clone();
    let pause = views
        .pause_worker(std::time::Instant::now() + Duration::from_secs(10))
        .unwrap();
    let body = serde_json::json!({ "query": COPY, "mode": "graph" }).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/copy", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["state"], "building", "{}", r.text());
    let id = r.json()["task"].as_str().unwrap().to_string();
    let r = send(
        &s.app,
        req("POST", &format!("/api/v1/server/tasks/{id}/cancel"), ""),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let task = wait_task(&s.state, &id).await;
    assert_eq!(task.state, "cancelled", "{:?}", task.message);
    drop(pause);
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/copy", "")).await;
    assert_eq!(r.json()["state"], "suspended", "{}", r.text());
    assert!(
        r.json()["reason"]
            .as_str()
            .unwrap()
            .starts_with("cancelled"),
        "{}",
        r.text()
    );
    assert_eq!(held(&s, OUT), 0);
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/views/copy/rebuild", ""),
    )
    .await;
    let task = wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(held(&s, OUT), 2);
}

/// Take the only task slot until the sender is dropped. The task is returned with it.
fn take_the_slot(s: &Server) -> (std::sync::mpsc::Sender<()>, sparkles_runtime::state::Task) {
    s.state.task_queue.set_max(1);
    let (release, held_back) = std::sync::mpsc::channel::<()>();
    let blocker = s.state.start_task("test-blocker", "", move |_| {
        let _ = held_back.recv_timeout(Duration::from_secs(60));
        Ok("released".into())
    });
    (release, blocker)
}

/// Cancelling the queued task of an evaluation that has finished leaves a rebuild with
/// the same definition alone.
#[tokio::test]
async fn cancelling_an_old_view_build_keeps_the_rebuild() {
    let s = server();
    let (release, _) = take_the_slot(&s);
    let ds = s.state.get("ds").unwrap();
    let views = ds.dataset.inner_state().views.clone();
    let body = serde_json::json!({ "query": COPY, "mode": "graph" }).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/copy", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let first = r.json()["task"].as_str().unwrap().to_string();
    // the evaluation runs without its task
    let waiting = views.clone();
    tokio::task::spawn_blocking(move || waiting.wait_built("copy", Duration::from_secs(30)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held(&s, OUT), 2);
    let pause = views
        .pause_worker(std::time::Instant::now() + Duration::from_secs(10))
        .unwrap();
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/views/copy/rebuild", ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let second = r.json()["task"].as_str().unwrap().to_string();
    let r = send(
        &s.app,
        req("POST", &format!("/api/v1/server/tasks/{first}/cancel"), ""),
    )
    .await;
    assert_eq!(r.json()["state"], "cancelled", "{}", r.text());
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/copy", "")).await;
    assert_eq!(r.json()["state"], "building", "{}", r.text());
    drop(pause);
    drop(release);
    let task = wait_task(&s.state, &second).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(held(&s, OUT), 2);
}

/// A task that starts after its evaluation reports how that one ended, and not the
/// rebuild that was cancelled since.
#[tokio::test]
async fn a_queued_view_build_reports_its_own_result() {
    for definition in [
        serde_json::json!({ "query": COPY, "mode": "graph" }),
        serde_json::json!({ "query": TEAM }),
    ] {
        let s = server();
        let (release, _) = take_the_slot(&s);
        let ds = s.state.get("ds").unwrap();
        let views = ds.dataset.inner_state().views.clone();
        let r = send(
            &s.app,
            req(
                "PUT",
                "/api/v1/datasets/ds/views/v",
                &definition.to_string(),
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let first = r.json()["task"].as_str().unwrap().to_string();
        let waiting = views.clone();
        tokio::task::spawn_blocking(move || waiting.wait_built("v", Duration::from_secs(30)))
            .await
            .unwrap()
            .unwrap();
        let pause = views
            .pause_worker(std::time::Instant::now() + Duration::from_secs(10))
            .unwrap();
        let r = send(
            &s.app,
            req("POST", "/api/v1/datasets/ds/views/v/rebuild", ""),
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let second = r.json()["task"].as_str().unwrap().to_string();
        let r = send(
            &s.app,
            req("POST", &format!("/api/v1/server/tasks/{second}/cancel"), ""),
        )
        .await;
        assert_eq!(r.json()["state"], "cancelled", "{}", r.text());
        drop(pause);
        let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/v", "")).await;
        assert_eq!(r.json()["state"], "suspended", "{}", r.text());
        drop(release);
        let task = wait_task(&s.state, &first).await;
        assert_eq!(task.state, "done", "{definition}: {:?}", task.message);
        let message = task.message.unwrap();
        assert!(message.starts_with("view v built at commit"), "{message}");
    }
}

/// A task that the full queue does not admit ends as cancelled and stops the evaluation.
#[tokio::test]
async fn a_view_build_that_is_not_admitted_is_suspended() {
    let s = server();
    let (release, blocker) = take_the_slot(&s);
    let queued: Vec<String> = (0..sparkles_runtime::state::MAX_QUEUED_TASKS)
        .map(|_| {
            let id = s.state.next_task_id();
            s.state
                .start_task_opts(id.clone(), "queued-test", "", None, true, |_| {
                    Ok("unused".into())
                });
            id
        })
        .collect();
    let ds = s.state.get("ds").unwrap();
    let head = ds.store.head_commit().seq;
    let views = ds.dataset.inner_state().views.clone();
    let pause = views
        .pause_worker(std::time::Instant::now() + Duration::from_secs(10))
        .unwrap();
    let body = serde_json::json!({ "query": COPY, "mode": "graph" }).to_string();
    for (method, path) in [
        ("PUT", "/api/v1/datasets/ds/views/copy"),
        ("POST", "/api/v1/datasets/ds/views/copy/rebuild"),
    ] {
        let r = send(&s.app, req(method, path, &body)).await;
        assert!(r.status.is_success(), "{method}: {}", r.text());
        if method == "PUT" {
            assert_eq!(r.json()["state"], "suspended", "{}", r.text());
        }
        let task = wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
        assert_eq!(task.state, "cancelled", "{method}: {:?}", task.message);
        let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/copy", "")).await;
        assert_eq!(r.json()["state"], "suspended", "{method}: {}", r.text());
    }
    drop(pause);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(held(&s, OUT), 0);
    assert_eq!(ds.store.head_commit().seq, head);
    for id in queued {
        assert!(s.state.cancel_task(&id).unwrap().is_ok());
    }
    drop(release);
    wait_task(&s.state, &blocker.id).await;
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/views/copy/rebuild", ""),
    )
    .await;
    let task = wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(held(&s, OUT), 2);
}

/// Cancelling the task while every task slot is taken stops the evaluation too, which
/// runs without the task.
#[tokio::test]
async fn a_view_build_cancelled_in_the_queue_is_suspended() {
    let s = server();
    let (release, blocker) = take_the_slot(&s);
    let ds = s.state.get("ds").unwrap();
    let views = ds.dataset.inner_state().views.clone();
    let pause = views
        .pause_worker(std::time::Instant::now() + Duration::from_secs(10))
        .unwrap();
    let body = serde_json::json!({ "query": COPY, "mode": "graph" }).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/copy", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let id = r.json()["task"].as_str().unwrap().to_string();
    let head = ds.store.head_commit().seq;
    assert_eq!(s.state.task_queue.counts(), (1, 1));
    let r = send(
        &s.app,
        req("POST", &format!("/api/v1/server/tasks/{id}/cancel"), ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(r.json()["state"], "cancelled", "{}", r.text());
    // the view is suspended when the task has ended, before any round could run
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/copy", "")).await;
    assert_eq!(r.json()["state"], "suspended", "{}", r.text());
    drop(pause);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(held(&s, OUT), 0);
    assert_eq!(ds.store.head_commit().seq, head);
    drop(release);
    wait_task(&s.state, &blocker.id).await;
    let r = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/views/copy/rebuild", ""),
    )
    .await;
    let task = wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(held(&s, OUT), 2);
}

/// The next event's type, data and optional checkpoint.
async fn next(
    body: &mut axum::body::BodyDataStream,
    buf: &mut String,
) -> (String, String, Option<String>) {
    loop {
        if let Some(end) = buf.find("\n\n") {
            let ev: String = buf.drain(..end + 2).collect();
            let field = |k: &str| {
                ev.lines()
                    .filter_map(|l| l.strip_prefix(k))
                    .map(|v| v.strip_prefix(' ').unwrap_or(v))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !field("event:").is_empty() {
                let id = ev.lines().find_map(|l| l.strip_prefix("id:"));
                return (
                    field("event:"),
                    field("data:"),
                    id.map(|v| v.trim().to_string()),
                );
            }
            continue;
        }
        let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream is open")
            .unwrap();
        buf.push_str(&String::from_utf8_lossy(&chunk));
    }
}

#[tokio::test]
async fn live_queries_stream_snapshots_and_diffs() {
    let s = server();
    let q = "PREFIX ex: <http://example.org/> SELECT ?p WHERE { ?p a ex:Person }";
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/datasets/ds/live?query={}", enc(q)))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (ev, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(ev, "snapshot");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(j["vars"], serde_json::json!(["p"]));
    assert_eq!(j["rows"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(j["more"], false);
    let start = j["commit"].as_u64().unwrap();
    assert_eq!(id, Some(start.to_string()));
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .update("PREFIX ex: <http://example.org/> INSERT DATA { ex:erin a ex:Person }")
        .unwrap();
    let (ev, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(ev, "diff");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(id, Some(j["commit"].to_string()));
    assert_eq!(j["from"], start);
    assert_eq!(
        j["added"][0]["values"][0]["value"],
        "http://example.org/erin"
    );
    assert_eq!(j["removed"].as_array().unwrap().len(), 0);
    drop(body);
    // The completed id takes precedence over the URL cursor at the new head.
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/v1/datasets/ds/live?query={}&after={}",
                enc(q),
                j["commit"]
            ))
            .header("last-event-id", start.to_string())
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    let mut body = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (ev, data, _) = next(&mut body, &mut buf).await;
    assert!(ev == "diff" || ev == "reset", "{ev} {data}");
    // a query outside the fragment is refused before the stream starts
    let r = send(
        &s.app,
        Request::get(format!(
            "/api/v1/datasets/ds/live?query={}",
            enc("SELECT (RAND() AS ?r) {}")
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn live_cancelled_coalesced_diff_keeps_the_snapshot_checkpoint() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let q = "SELECT ?p WHERE { ?p <urn:coalesce> ?o }";
    let witness = ds.dataset.live(q, &Default::default()).unwrap();
    witness.try_next().unwrap();
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/v1/datasets/ds/live?query={}&coalesceMs=10",
                enc(q)
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    let mut body = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (kind, data, id) = next(&mut body, &mut buf).await;
    let empty: J = serde_json::from_str(&data).unwrap();
    assert_eq!(kind, "snapshot");
    assert_eq!(empty["more"], false);
    assert_eq!(empty["rows"], serde_json::json!([]));
    assert_eq!(id, Some(empty["commit"].to_string()));

    // Queue two distinct passes before polling the HTTP body. Together they
    // cancel out, so the client still holds the initial empty snapshot.
    for op in ["INSERT", "DELETE"] {
        ds.dataset
            .update(&format!("{op} DATA {{ <urn:a> <urn:coalesce> 1 }}"))
            .unwrap();
        let pass = tokio::time::timeout(Duration::from_secs(10), witness.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pass.commit(), Some(ds.store.head_commit().seq));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), body.next())
            .await
            .is_err()
    );
    ds.dataset
        .update("INSERT DATA { <urn:b> <urn:coalesce> 2, 3 }")
        .unwrap();
    let (kind, data, id) = next(&mut body, &mut buf).await;
    let diff: J = serde_json::from_str(&data).unwrap();
    assert_eq!(kind, "diff");
    assert_eq!(diff["from"], empty["commit"]);
    assert_eq!(diff["added"][0]["count"], 2);
    assert_eq!(id, Some(ds.store.head_commit().seq.to_string()));
}

/// A client's complete answer is a bag. The pending bag belongs to one
/// connection only, even if the next connection starts at the same commit.
type Bag = std::collections::BTreeMap<String, u64>;

fn apply_rows(bag: &mut Bag, rows: &J, remove: bool) {
    for row in rows.as_array().unwrap() {
        let key = row["values"][0]["value"].as_str().unwrap();
        let count = row.get("count").map_or(1, |n| n.as_u64().unwrap());
        assert!(count > 0);
        if remove {
            let n = bag.get_mut(key).unwrap();
            *n = n.checked_sub(count).unwrap();
            if *n == 0 {
                bag.remove(key);
            }
        } else {
            *bag.entry(key.to_owned()).or_default() += count;
        }
    }
}

async fn exact_bag(s: &Server, q: &str) -> Bag {
    let mut result = Bag::new();
    for key in people(s, q).await {
        *result.entry(key).or_default() += 1;
    }
    result
}

#[tokio::test]
async fn live_reconnect_only_checkpoints_complete_replacements() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let select = "SELECT ?p WHERE { ?p <urn:page> ?o }";
    // An ordered window resets on a resume that names only its commit, even with replay
    // history, since the client's rows may be in another order.
    let ordered = format!("{select} ORDER BY ?p LIMIT 30000");
    ds.dataset
        .update("INSERT DATA { <urn:old> <urn:page> 1, 2 }")
        .unwrap();
    let start = ds.store.head_commit().seq;
    let original = exact_bag(&s, &ordered).await;
    assert_eq!(original["urn:old"], 2);
    let rows: String = (0..20_025)
        .map(|i| format!("<urn:r{i}> <urn:page> \"v\" .\n"))
        .collect();
    load_rdf(&ds.store, &rows, oxrdfio::RdfFormat::NTriples);
    ds.dataset
        .update(
            "DELETE DATA { <urn:old> <urn:page> 1, 2 } ; INSERT DATA { <urn:r0> <urn:page> 1, 2 }",
        )
        .unwrap();

    for (kind, q, cursor, mut complete) in [
        ("snapshot", select, String::new(), Bag::new()),
        (
            "reset",
            ordered.as_str(),
            format!("&after=commit:{start}"),
            original,
        ),
    ] {
        let uri = format!("/api/v1/datasets/ds/live?query={}{cursor}", enc(q));
        let mut last_id: Option<u64> = None;
        // Keep a second subscriber to observe when the circuit catches up,
        // without assuming that a write and its incremental pass are synchronous.
        let witness = ds.dataset.live(q, &Default::default()).unwrap();
        witness.try_next().unwrap();
        let cuts = [1, 2, 1, 2, 3, 1, 2, 3];
        for (attempt, pages) in cuts.into_iter().enumerate() {
            let previous = complete.clone();
            let mut request = Request::get(&uri);
            if let Some(id) = last_id {
                request = request.header("last-event-id", id.to_string());
            }
            let res = s
                .app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let mut body = res.into_body().into_data_stream();
            let mut buf = String::new();
            let mut pending = Bag::new();
            let head = ds.store.head_commit().seq;
            if kind == "snapshot"
                && let Some(id) = last_id
            {
                // Disconnecting immediately after the terminal page must
                // resume with a diff against that exact bag.
                let (event, data, checkpoint) = next(&mut body, &mut buf).await;
                let j: J = serde_json::from_str(&data).unwrap();
                assert_eq!(event, "diff");
                assert_eq!(j["from"], id);
                assert_eq!(j["commit"], head);
                assert_eq!(checkpoint, Some(head.to_string()));
                apply_rows(&mut complete, &j["removed"], true);
                apply_rows(&mut complete, &j["added"], false);
                assert_eq!(complete, exact_bag(&s, q).await);
                break;
            }
            for page in 1..=pages {
                let (event, data, id) = next(&mut body, &mut buf).await;
                assert_eq!(event, kind);
                let j: J = serde_json::from_str(&data).unwrap();
                assert_eq!(j["commit"], head);
                assert_eq!(j["more"], page < 3);
                apply_rows(&mut pending, &j["rows"], false);
                if let Some(id) = id {
                    assert_eq!(page, 3);
                    let (commit, order) = id.split_once('.').unwrap_or((&id, ""));
                    assert_eq!(commit, head.to_string());
                    assert_eq!(order.is_empty(), kind == "snapshot");
                    complete = std::mem::take(&mut pending);
                    last_id = Some(head);
                } else {
                    assert!(page < 3);
                    assert_eq!(complete, previous);
                }
            }
            drop(body);
            if pages == 3 {
                assert_eq!(complete, exact_bag(&s, q).await);
                assert!(complete["urn:r0"] >= 3);
            }
            if attempt + 1 == cuts.len() {
                break;
            }
            // Change multiplicities without changing the size of the bag.
            ds.dataset.update(&format!(
                "DELETE DATA {{ <urn:r{}> <urn:page> \"v\" }} ; INSERT DATA {{ <urn:r0> <urn:page> <urn:{kind}{attempt}> }}",
                1 + attempt + if kind == "reset" { 10 } else { 0 }
            )).unwrap();
            let head = ds.store.head_commit().seq;
            tokio::time::timeout(Duration::from_secs(10), async {
                while witness.recv().await.unwrap().commit().unwrap() < head {}
            })
            .await
            .unwrap();
        }
    }
}

/// The SPARQL JSON bindings of `q` at the query endpoint, as sorted values of `?p`.
async fn people(s: &Server, q: &str) -> Vec<String> {
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header("accept", "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let mut v: Vec<String> = r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["p"]["value"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

/// A view and a live query compile RDFS on read. Turning it off switches
/// them back without ending the stream.
#[tokio::test]
async fn views_and_live_queries_run_with_rdfs_on_read() {
    let s = server();
    let r = send(
        &s.app,
        req(
            "PUT",
            "/api/v1/datasets/ds/settings/rdfs",
            r#"{"graph":"default"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let q = "PREFIX ex: <http://example.org/> SELECT ?p WHERE { ?p a ex:Person }";
    let body = serde_json::json!({ "query": q }).to_string();
    let r = send(
        &s.app,
        req("PUT", "/api/v1/datasets/ds/views/people", &body),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let read = "PREFIX view: <urn:x-sparkles:view#> SELECT ?p WHERE { SERVICE view:read { [] view:name \"people\" ; view:bind ?p } }";
    assert_eq!(people(&s, read).await, people(&s, q).await);
    assert_eq!(people(&s, q).await.len(), 2);
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/people", "")).await;
    let j = r.json();
    assert_eq!(j["evaluation"], "incremental", "{j}");
    assert!(!j["plan"].to_string().contains("Student"), "{j}");
    assert!(j.get("evaluationReason").is_none());
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views", "")).await;
    assert_eq!(r.json()["views"][0]["evaluation"], "incremental");

    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/datasets/ds/live?query={}", enc(q)))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut stream = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (ev, data, _) = next(&mut stream, &mut buf).await;
    assert_eq!(ev, "snapshot");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(j["rows"].as_array().unwrap().len(), 2, "{j}");
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .update("PREFIX ex: <http://example.org/> INSERT DATA { ex:erin a ex:Student }")
        .unwrap();
    let (ev, data, _) = next(&mut stream, &mut buf).await;
    assert_eq!(ev, "diff", "{data}");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(
        j["added"][0]["values"][0]["value"],
        "http://example.org/erin"
    );
    assert_eq!(people(&s, read).await, people(&s, q).await);

    // RDFS on read off: the students leave the stream and the view
    let r = send(
        &s.app,
        req("DELETE", "/api/v1/datasets/ds/settings/rdfs", ""),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let (ev, data, _) = next(&mut stream, &mut buf).await;
    assert_eq!(ev, "diff", "{data}");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(j["removed"].as_array().unwrap().len(), 2, "{j}");
    assert_eq!(people(&s, read).await, ["http://example.org/bob"]);
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/people", "")).await;
    let j = r.json();
    assert_eq!(j["evaluation"], "incremental", "{j}");
    assert!(!j["plan"].to_string().contains("Student"), "{j}");
    assert!(j.get("evaluationReason").is_none(), "{j}");
}

/// A read-only server refuses to rebuild a view, which would resume a restored or
/// cloned view and rewrite its definition (review of item 220).
#[tokio::test]
async fn a_read_only_server_refuses_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    drop(st.create("ds", DbType::Mem).unwrap());
    st.read_only = true;
    let app = router(Arc::new(st));
    let r = send(&app, req("POST", "/api/v1/datasets/ds/views/v/rebuild", "")).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
}

/// An internal circuit that server code attached (spec F13 §3.6) is not a view: the
/// routes neither list, read, rebuild nor remove it, `SERVICE view:read` and a view
/// of the same name do not reach it, and the metrics name no view for it.
#[tokio::test]
async fn internal_circuits_stay_out_of_the_routes() {
    use sparkles::incr::{InternalAccess, InternalSpec};
    let s = server();
    let ds = s.state.datasets()["ds"].clone();
    let c = ds
        .dataset
        .attach_internal(
            InternalSpec::accumulator("internal", "SELECT ?s ?p ?o WHERE { ?s ?p ?o }", ["s"]),
            InternalAccess::everything(),
        )
        .unwrap();
    let start = c.commit();
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views", "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["views"], serde_json::json!([]), "{}", r.text());
    for (method, uri) in [
        ("GET", "/api/v1/datasets/ds/views/internal"),
        ("DELETE", "/api/v1/datasets/ds/views/internal"),
        ("POST", "/api/v1/datasets/ds/views/internal/rebuild"),
    ] {
        let r = send(&s.app, req(method, uri, "")).await;
        assert_eq!(
            r.status,
            StatusCode::NOT_FOUND,
            "{method} {uri}: {}",
            r.text()
        );
        assert_eq!(r.json()["code"], "view-not-found");
    }
    let q = "PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE { SERVICE view:read { [] view:name \"internal\" ; view:bind ?s, ?p, ?o } }";
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header("accept", "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    // a view of the same name and question is another object, and removing it leaves
    // the internal circuit counting
    let body = serde_json::json!({ "query": "SELECT ?s ?p ?o WHERE { ?s ?p ?o }" }).to_string();
    let r = send(
        &s.app,
        req("PUT", "/api/v1/datasets/ds/views/internal", &body),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = send(
        &s.app,
        req("DELETE", "/api/v1/datasets/ds/views/internal", ""),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(
        &s.app,
        Request::post("/ds/update")
            .header("content-type", "application/sparql-update")
            .body(Body::from("INSERT DATA { <http://ex/n> <http://ex/p> 1 }"))
            .unwrap(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    assert!(c.wait(ds.store.head_commit().seq, Duration::from_secs(10)));
    let counts = c.counts(start).unwrap();
    assert!(counts.complete(), "{counts:?}");
    assert_eq!(counts.keys.len(), 1, "{counts:?}");
    let r = send(&s.app, req("GET", "/$/metrics", "")).await;
    assert!(!r.text().contains("view=\"internal\""), "{}", r.text());
}

/// No route or MCP tool of the server constructs an internal circuit's access: only
/// server code that attaches an internal circuit names it.
#[test]
fn no_route_constructs_internal_access() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let runtime_src = crates_dir.join("sparkles-runtime/src");
    let mcp_src = crates_dir.join("sparkles-mcp/src");
    let mut files = Vec::new();
    for dir in [
        runtime_src.join("http"),
        runtime_src.join("auth"),
        mcp_src.join("mcp"),
    ] {
        walk(&dir, &mut files);
    }
    files.push(runtime_src.join("http.rs"));
    for f in files {
        if f.components().any(|c| c.as_os_str() == "router_tests") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(
            !text.contains("InternalAccess") && !text.contains("attach_internal"),
            "{} names an internal circuit's access",
            f.display()
        );
    }
}

#[tokio::test]
async fn live_wide_ordered_pages_pin_one_commit_and_reset_oversized_changes() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let literal = "w".repeat(600_000);
    let insert = |i| format!(r#"<urn:s{i}> <urn:wide> "{literal}{i}" ."#);
    ds.dataset
        .update(&format!("INSERT DATA {{ {} {} }}", insert(1), insert(2)))
        .unwrap();
    let q = "SELECT ?s ?v WHERE { ?s <urn:wide> ?v } ORDER BY ?s LIMIT 4";
    let open = |after: &str| {
        s.app.clone().oneshot(
            Request::get(format!(
                "/api/v1/datasets/ds/live?query={}{}",
                enc(q),
                after
            ))
            .body(Body::empty())
            .unwrap(),
        )
    };
    let mut body = open("").await.unwrap().into_body().into_data_stream();
    let mut buf = String::new();
    let (event, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(event, "snapshot");
    let first: J = serde_json::from_str(&data).unwrap();
    assert_eq!(first["rows"][0]["position"], 0);
    assert_eq!(first["more"], true);
    assert!(id.is_none());
    ds.dataset
        .update(&format!("INSERT DATA {{ {} {} }}", insert(3), insert(4)))
        .unwrap();
    let (event, data, id) = next(&mut body, &mut buf).await;
    let second: J = serde_json::from_str(&data).unwrap();
    assert_eq!(event, "snapshot");
    assert_eq!(second["commit"], first["commit"]);
    assert_eq!(second["rows"][0]["position"], 1);
    assert_eq!(second["more"], false);
    let id = id.unwrap();
    assert_eq!(id.split('.').next().unwrap(), first["commit"].to_string());
    for position in 0..4 {
        let (event, data, id) = next(&mut body, &mut buf).await;
        let reset: J = serde_json::from_str(&data).unwrap();
        assert_eq!(event, "reset");
        assert_eq!(reset["rows"][0]["position"], position);
        assert_eq!(
            reset["rows"][0]["values"][0]["value"],
            format!("urn:s{}", position + 1)
        );
        assert_eq!(reset["more"], position != 3);
        assert_eq!(id.is_some(), position == 3);
    }
    drop(body);
    let mut stale = open("&after=999999999")
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    let frame = stale.next().await.unwrap().unwrap();
    assert!(frame.starts_with(b"event: reset"));
    let held = || {
        sparkles_runtime::server_memory::report(&s.state)["http"]["responseBytes"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(held(), frame.len() as u64);
    drop(stale);
    assert_eq!(held(), frame.len() as u64);
    drop(frame);
    assert_eq!(held(), 0);
}

#[tokio::test]
async fn live_response_pressure_waits_then_resumes_the_same_snapshot() {
    let s = server();
    let open = || {
        s.app.clone().oneshot(
            Request::get(format!(
                "/api/v1/datasets/ds/live?query={}&after=999999999",
                enc(TEAM)
            ))
            .body(Body::empty())
            .unwrap(),
        )
    };
    let response = open().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let capacity =
        sparkles_runtime::server_memory::report(&s.state)["http"]["capacityBytesPerClass"]
            .as_u64()
            .unwrap() as usize;
    let held = s
        .state
        .admission
        .response_meter()
        .reserve(capacity)
        .unwrap();
    let mut body = response.into_body().into_data_stream();
    let mut buf = String::new();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), body.next())
            .await
            .is_err()
    );
    drop(held);
    let (kind, data, id) = next(&mut body, &mut buf).await;
    let event = serde_json::from_str::<J>(&data).unwrap();
    assert_eq!(kind, "reset");
    assert_eq!(event["more"], false);
    assert_eq!(event["rows"].as_array().unwrap().len(), 2);
    assert_eq!(id.unwrap(), event["commit"].to_string());
}

#[tokio::test]
async fn live_websocket_multiplexes_and_releases_shared_capacity() {
    use futures_util::SinkExt;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.views_options.max_live = 2;
    drop(st.create("ds", DbType::Mem).unwrap());
    let app = router(Arc::new(st));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let (mut socket, _) = connect_async(format!("ws://{addr}/api/v1/datasets/ds/live/ws"))
        .await
        .unwrap();
    let ask = "ASK { ?s ?p ?o }";
    let cmd = |id: &str| Message::text(serde_json::json!({"id":id,"query":ask}).to_string());
    for id in ["a", "b", "c"] {
        socket.send(cmd(id)).await.unwrap();
        let msg = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let frame: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        assert_eq!(frame["id"], id);
        if id == "c" {
            assert_eq!(frame["event"], "error", "{frame}");
        } else {
            assert_eq!(frame["event"], "snapshot", "{frame}");
            assert_eq!(frame["data"]["value"], false);
        }
    }
    let resp = app
        .oneshot(
            Request::get(format!("/api/v1/datasets/ds/live?query={}", enc(ask)))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    socket
        .send(Message::text(r#"{"id":"a","unsubscribe":true}"#))
        .await
        .unwrap();
    socket.send(cmd("c")).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(frame["event"], "snapshot", "{frame}");
    assert_eq!(frame["id"], "c");
    socket.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn live_one_off_provenance_includes_support() {
    let s = server();
    let resp = send(
        &s.app,
        Request::post("/ds/sparql?provenance=why")
            .header("accept", "application/sparql-results+json")
            .header("content-type", "application/sparql-query")
            .body(Body::from("SELECT ?s WHERE { ?s a ?type }"))
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let result = resp.json();
    let binding = &result["results"]["bindings"][0];
    assert_eq!(
        binding["provenance"]["witnesses"][0][0]["subject"], binding["s"],
        "{result}"
    );
    assert_eq!(binding["provenance"]["count"], 1, "{result}");
}

#[test]
fn live_one_off_provenance_reports_its_progress() {
    use sparkles::sparql::{QueryOptions, QueryPhase, QueryTelemetry};
    use sparkles_runtime::http::params::Params;
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let insert: String = (0..600)
        .map(|n| format!("<urn:s{n}> <urn:progress> {n} . "))
        .collect();
    ds.dataset
        .update(&format!("INSERT DATA {{ {insert} }}"))
        .unwrap();
    let telemetry = Arc::new(QueryTelemetry::new());
    let options = QueryOptions {
        telemetry: Some(telemetry.clone()),
        ..Default::default()
    };
    let params = Params(vec![("provenance".into(), "why".into())]);
    let run = |limit| {
        crate::live::provenance::query(
            &s.state,
            &ds,
            "SELECT ?s WHERE { ?s <urn:progress> ?n }",
            &options,
            &params,
            limit,
        )
    };
    assert!(run(None).is_ok());
    assert_eq!(telemetry.phase(), QueryPhase::Streaming);
    assert_eq!(telemetry.rows_emitted(), 600);
    assert!(telemetry.memory_bytes() > 0);
    // A refused response keeps the counters of its last report.
    assert!(run(Some(100_000)).is_err());
    assert_eq!(telemetry.phase(), QueryPhase::Streaming);
    assert!(telemetry.rows_emitted() < 600);
}

#[tokio::test]
async fn historical_view_reads_identify_snapshot_evaluation() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    // The store must retain both snapshots even when the view's smaller
    // diff window can no longer rewind to the first one.
    ds.store
        .set_retention(sparkles::history::Retention {
            keep_commits: Some(3),
            ..Default::default()
        })
        .unwrap();
    let body = serde_json::json!({"query":TEAM,"keepCommits":1}).to_string();
    let r = send(&s.app, req("PUT", "/api/v1/datasets/ds/views/types", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let read = r#"PREFIX view: <urn:x-sparkles:view#> SELECT ?p WHERE { SERVICE view:read { [] view:name "types" ; view:bind ?who } BIND (?who AS ?p) }"#;
    assert_eq!(people(&s, read).await.len(), 2);
    let first = ds.store.snapshot().commit;
    for i in 0..2 {
        ds.dataset
            .update(&format!("INSERT DATA {{ <urn:new{i}> a <urn:C> }}"))
            .unwrap();
        assert_eq!(people(&s, read).await.len(), 3 + i);
    }
    for (at, evaluated) in [(first, true), (first + 1, false)] {
        for mode in ["auto", "streaming"] {
            let response = s
                .app
                .clone()
                .oneshot(
                    Request::get(format!(
                        "/ds/sparql?query={}&at=commit:{at}&execution={mode}",
                        enc(read)
                    ))
                    .header("accept", "application/sparql-results+json")
                    .body(Body::empty())
                    .unwrap(),
                )
                .await
                .unwrap();
            let (parts, body) = response.into_parts();
            let data = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            assert_eq!(
                parts.status,
                StatusCode::OK,
                "{}",
                String::from_utf8_lossy(&data)
            );
            assert_eq!(
                parts
                    .headers
                    .get("sparkles-view")
                    .map(|h| h.to_str().unwrap()),
                evaluated.then_some("evaluated"),
                "{mode} at {at}"
            );
            let result: J = serde_json::from_slice(&data).unwrap();
            assert_eq!(
                result["results"]["bindings"].as_array().unwrap().len(),
                (2 + at - first) as usize
            );
        }
    }
}

#[tokio::test]
async fn live_branch_rename_invalidates_websocket_and_sse_even_after_rename_back() {
    use futures_util::SinkExt;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let dir = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let main = st.create("ds", DbType::Mem).unwrap();
    main.dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    let app = router(st.clone());
    let response = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/v1/datasets/ds/live?branch=dev&query={}",
                enc("ASK { ?s ?p ?o }")
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let mut buf = String::new();
    assert_eq!(next(&mut body, &mut buf).await.0, "snapshot");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app).into_future());
    let (mut socket, _) =
        connect_async(format!("ws://{addr}/api/v1/datasets/ds/live/ws?branch=dev"))
            .await
            .unwrap();
    for (old, new) in [("dev", "private"), ("private", "dev")] {
        main.dataset.rename_branch(old, new).unwrap();
        st.renamed_branch(&main, old, new);
    }
    let _ = socket
        .send(Message::text(r#"{"id":"new","query":"ASK { ?s ?p ?o }"}"#))
        .await;
    let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap();
    assert!(
        matches!(frame, None | Some(Err(_)) | Some(Ok(Message::Close(_)))),
        "{frame:?}"
    );
    let (event, data, _) = next(&mut body, &mut buf).await;
    assert_eq!(event, "error");
    assert!(data.contains("access-changed"), "{data}");
    assert!(body.next().await.is_none());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn provenance_json_charges_large_support_before_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
    st.limits.query_memory_bytes = Some(2 << 20);
    let ds = st.create("ds", DbType::Mem).unwrap();
    ds.dataset
        .update(&format!(
            r#"INSERT DATA {{ <urn:s> <urn:p> "{}" }}"#,
            "x".repeat(256 << 10)
        ))
        .unwrap();
    let app = router(Arc::new(st));
    let resp = send(
        &app,
        Request::post("/ds/sparql?provenance=why")
            .header("accept", "application/sparql-results+json")
            .header("content-type", "application/sparql-query")
            .body(Body::from("SELECT ?s WHERE { ?s <urn:p> ?hidden }"))
            .unwrap(),
    )
    .await;
    assert_eq!(
        resp.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        resp.status
    );
}

/// A view and a vector index that fail on unreadable data show a stable code and a fixed
/// message in every status route, and only the log names the cause.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn failed_views_and_vector_indexes_show_no_causes() {
    use std::os::unix::fs::FileExt;

    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        // the index builder, whose files the damage below hits
        bulk_threshold: 0,
        build: sparkles::builder::BuildOptions::default()
            .with_index_format(sparkles::builder::IndexFormat::Flat),
        ..Default::default()
    };
    let open =
        || Arc::new(AppState::new(dir.path(), opts.clone(), Duration::from_secs(30)).unwrap());
    let st = open();
    let ds = st.create("ds", DbType::Persistent).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            br#"<urn:a> <urn:v> "[1,2]"^^<urn:x-sparkles:vector> ; <urn:p> <urn:b> ."#.to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let root = dir.path().join("databases/ds");
    drop((ds, st));
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    for index in ["spo", "sop", "pso", "pos", "osp", "ops"] {
        let path = root.join(current.trim()).join(format!("{index}.dat"));
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.write_all_at(&[255; 4], 0).unwrap();
    }

    let st = open();
    let app = router(st.clone());
    let private = |doc: &J| {
        let text = doc.to_string();
        for cause in [
            root.to_str().unwrap(),
            "gen-0001/",
            ".dat",
            "corrupt",
            "os error",
        ] {
            assert!(!text.contains(cause), "{cause}: {text}");
        }
    };

    let body = serde_json::json!({ "query": "SELECT ?s ?o { ?s <urn:p> ?o }" }).to_string();
    let r = send(&app, req("PUT", "/api/v1/datasets/ds/views/broken", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let task = wait_task(&st, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "failed", "{task:?}");
    let one = get_json(&app, "/api/v1/datasets/ds/views/broken").await;
    let all = get_json(&app, "/api/v1/datasets/ds/views").await;
    for view in [&one, &all["views"][0]] {
        assert_eq!(view["state"], "failed", "{view}");
        assert_eq!(view["code"], "view-failed", "{view}");
        assert_eq!(
            view["error"],
            "the view could not be evaluated; the server's log holds the details"
        );
        private(view);
    }
    // the answer can be sent back with its definition
    let mut again = one.clone();
    for (k, v) in one["definition"].as_object().unwrap() {
        again[k] = v.clone();
    }
    let r = send(
        &app,
        req(
            "PUT",
            "/api/v1/datasets/ds/views/broken",
            &again.to_string(),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    wait_task(&st, r.json()["task"].as_str().unwrap()).await;

    let body = serde_json::json!({ "predicate": "urn:v", "dimension": 2 }).to_string();
    let r = send(
        &app,
        req("PUT", "/api/v1/datasets/ds/indexes/vector/broken", &body),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let task = wait_task(&st, r.json()["task"]["id"].as_str().unwrap()).await;
    assert_eq!(task.state, "failed", "{task:?}");
    let one = get_json(&app, "/api/v1/datasets/ds/indexes/vector/broken").await;
    let all = get_json(&app, "/api/v1/datasets/ds/indexes/vector").await;
    for index in [&one, &all["indexes"][0]] {
        assert_eq!(index["state"], "failed", "{index}");
        assert_eq!(index["code"], "index-failed", "{index}");
        assert_eq!(
            index["message"],
            "the index could not be built; the server's log holds the details"
        );
        private(index);
    }
    // an administrator reads the same reason in the diagnostics of degraded indexes
    assert_eq!(all["degradedIndexes"][0]["reason"], one["message"], "{all}");
    let listed = get_json(&app, "/$/datasets/ds").await;
    assert_eq!(listed["degradedIndexes"], all["degradedIndexes"]);
    private(&listed["degradedIndexes"]);
}

/// An ordered stream merges its positioned diffs under `coalesceMs`, its event ids name
/// the order beside the commit, and a client that sends one back resumes with a
/// positioned diff.
#[tokio::test]
async fn live_ordered_queries_coalesce_and_resume_with_positions() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    ds.dataset
        .update("INSERT DATA { <urn:s1> <urn:rank> 10 . <urn:s2> <urn:rank> 20 . <urn:s3> <urn:rank> 30 }")
        .unwrap();
    let q = "SELECT ?s WHERE { ?s <urn:rank> ?r } ORDER BY ?r LIMIT 3";
    let open = |last: Option<String>| {
        let mut r = Request::get(format!(
            "/api/v1/datasets/ds/live?query={}&coalesceMs=700",
            enc(q)
        ));
        if let Some(id) = last {
            r = r.header("last-event-id", id);
        }
        s.app.clone().oneshot(r.body(Body::empty()).unwrap())
    };
    let mut body = open(None).await.unwrap().into_body().into_data_stream();
    let mut buf = String::new();
    let (event, _, id) = next(&mut body, &mut buf).await;
    assert_eq!(event, "snapshot");
    let first = id.expect("an id");
    assert!(first.contains('.'), "{first}");
    for u in [
        "INSERT DATA { <urn:s4> <urn:rank> 5 }",
        "INSERT DATA { <urn:s5> <urn:rank> 15 }",
        "DELETE DATA { <urn:s4> <urn:rank> 5 }",
    ] {
        ds.dataset.update(u).unwrap();
    }
    let head = ds.store.head_commit().seq;
    let mut rows = vec!["urn:s1", "urn:s2", "urn:s3"]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let apply = |rows: &mut Vec<String>, diff: &J| {
        for r in diff["removed"].as_array().unwrap().iter().rev() {
            let gone = rows.remove(r["position"].as_u64().unwrap() as usize);
            assert_eq!(gone, r["values"][0]["value"].as_str().unwrap());
        }
        for r in diff["added"].as_array().unwrap() {
            rows.insert(
                r["position"].as_u64().unwrap() as usize,
                r["values"][0]["value"].as_str().unwrap().to_string(),
            );
        }
    };
    let mut last = first.clone();
    let mut events = 0;
    while last.split('.').next().unwrap() != head.to_string() {
        let (event, data, id) = next(&mut body, &mut buf).await;
        assert_eq!(event, "diff");
        apply(&mut rows, &serde_json::from_str(&data).unwrap());
        last = id.expect("an id");
        events += 1;
    }
    assert_eq!(rows, ["urn:s1", "urn:s5", "urn:s2"]);
    assert!(
        events < 3,
        "{events} events for three commits in one interval"
    );
    assert_eq!(last.split('.').nth(1), first.split('.').nth(1));
    // the first id again: one diff over the three commits
    let mut again = open(Some(first))
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    let mut buf = String::new();
    let (event, data, id) = next(&mut again, &mut buf).await;
    assert_eq!(event, "diff");
    let mut rows: Vec<String> = ["urn:s1", "urn:s2", "urn:s3"].map(str::to_string).into();
    apply(&mut rows, &serde_json::from_str(&data).unwrap());
    assert_eq!(rows, ["urn:s1", "urn:s5", "urn:s2"]);
    assert_eq!(id, Some(last));
}

/// A view maintained at commit is at the write's own commit when the write answers, and
/// one that rejects what it cannot follow answers the write with `409`.
#[tokio::test]
async fn commit_views_follow_the_write_or_refuse_it() {
    let s = server();
    let body = serde_json::json!({
        "query": "SELECT ?o WHERE { ?s <urn:note> ?o }",
        "maintenance": "commit",
        "onFailure": "reject",
        "memoryBytes": 65536,
    });
    let r = send(
        &s.app,
        req("PUT", "/api/v1/datasets/ds/views/notes", &body.to_string()),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["definition"]["maintenance"], "commit");
    assert_eq!(r.json()["definition"]["onFailure"], "reject");
    let ds = s.state.get("ds").unwrap();
    ds.dataset
        .views()
        .wait_built("notes", Duration::from_secs(10))
        .unwrap();
    let write = |notes: String| {
        send(
            &s.app,
            Request::post("/ds/update")
                .header("content-type", "application/sparql-update")
                .body(Body::from(format!(
                    "INSERT DATA {{ <urn:s> <urn:note> {notes} }}"
                )))
                .unwrap(),
        )
    };
    let r = write("\"short\"".into()).await;
    assert!(r.status.is_success(), "{}", r.text());
    let head = ds.store.head_commit().seq;
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/notes", "")).await;
    assert_eq!(r.json()["state"], "current", "{}", r.text());
    assert_eq!(r.json()["commit"], head);
    assert_eq!(r.json()["rows"], 1);
    // the rows of this write do not fit the view's budget
    let many: Vec<String> = (0..4000).map(|i| i.to_string()).collect();
    let r = write(many.join(", ")).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "view-maintenance");
    assert_eq!(
        ds.store.head_commit().seq,
        head,
        "the write was rolled back"
    );
    let r = write("\"another\"".into()).await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = send(&s.app, req("GET", "/api/v1/datasets/ds/views/notes", "")).await;
    assert_eq!(r.json()["rows"], 2, "{}", r.text());
}
