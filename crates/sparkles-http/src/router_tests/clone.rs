//! Cloning a dataset into a new persistent dataset (`POST /api/v1/datasets/{ds}/clone`).

use super::*;
use std::path::Path;

const DATA: &str = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:C rdfs:subClassOf ex:B . ex:x a ex:C . ex:x ex:p _:b .
GRAPH ex:g { _:b ex:q 1 . ex:y ex:q 2 }
";

fn open(dir: &Path, read_only: bool) -> Arc<AppState> {
    open_app_state(dir, StoreOptions::default(), |st| st.read_only = read_only)
}

/// A server with the persistent dataset `prod` (5 quads).
fn prod(dir: &Path) -> Arc<AppState> {
    let st = open(dir, false);
    let ds = st.create("prod", DbType::Persistent).unwrap();
    load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::TriG);
    st
}

async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(60), Duration::from_millis(20)).await
}

async fn post(app: &Router, path: &str) -> (Resp, axum::http::HeaderMap) {
    send_h(app, empty_req("POST", path)).await
}

async fn info(app: &Router, name: &str) -> Resp {
    get_uri(app, &format!("/$/datasets/{name}")).await
}

/// `COUNT(*)` of a pattern; `ds` may carry protocol parameters (`ds?reasoning=false`).
async fn count(app: &Router, ds: &str, q: &str) -> u64 {
    let (ds, params) = ds.split_once('?').unwrap_or((ds, ""));
    let r = send(
        app,
        Request::post(format!("/{ds}/sparql?{params}"))
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .body(Body::from(format!("SELECT (COUNT(*) AS ?n) {{ {q} }}")))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["results"]["bindings"][0]["n"]["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

const ALL: &str = "{ ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } }";

#[tokio::test]
async fn clone_a_dataset() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    let (r, h) = post(&app, "/api/v1/datasets/prod/clone?name=prod-sandbox").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(
        h["location"],
        format!("/api/v1/server/tasks/{}", r.json()["id"].as_str().unwrap())
    );
    let task = r.json();
    assert_eq!(task["kind"], "clone");
    assert_eq!(task["dataset"], "prod");
    assert_eq!(task["target"], "prod-sandbox");
    let t = wait_task(&st, task["id"].as_str().unwrap()).await;
    assert_eq!(t.state, "done", "{t:?}");
    assert_eq!(
        t.message.as_deref(),
        Some("cloned /prod at commit 1 (5 quads) into /prod-sandbox")
    );

    let src = info(&app, "prod").await.json();
    let c = info(&app, "prod-sandbox").await;
    assert_eq!(c.status, StatusCode::OK);
    let c = c.json();
    assert_eq!(c["quads"], 5);
    assert_eq!(c["type"], "persistent");
    assert_eq!(c["head"], 0);
    assert_ne!(c["id"], src["id"]);
    assert_eq!(c["forkedFrom"]["id"], src["id"]);
    assert_eq!(c["forkedFrom"]["seq"], 1);
    assert_eq!(c["origin"]["originFormat"], 1);
    assert_eq!(c["origin"]["source"]["name"], "prod");
    assert_eq!(c["origin"]["source"]["quads"], 5);
    assert_eq!(c["origin"]["inferences"], "copy");
    assert!(src.get("origin").is_none() && src.get("forkedFrom").is_none());

    // blank nodes keep their labels
    let bnode = |app: Router, ds: &'static str| async move {
        let r = send(
            &app,
            Request::post(format!("/{ds}/sparql"))
                .header(header::CONTENT_TYPE, "application/sparql-query")
                .body(Body::from(
                    "SELECT ?b { <http://ex.org/x> <http://ex.org/p> ?b }",
                ))
                .unwrap(),
        )
        .await;
        r.json()["results"]["bindings"][0]["b"]["value"].clone()
    };
    assert_eq!(
        bnode(app.clone(), "prod").await,
        bnode(app.clone(), "prod-sandbox").await
    );

    // independent: writes to the clone leave the source alone
    let r = send(
        &app,
        Request::post("/prod-sandbox/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("INSERT DATA { <urn:a> <urn:b> <urn:c> }"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(count(&app, "prod-sandbox", ALL).await, 6);
    assert_eq!(count(&app, "prod", ALL).await, 5);

    // registered and persisted
    drop(app);
    drop(st);
    let st = open(dir.path(), false);
    let app = router(st);
    assert_eq!(count(&app, "prod-sandbox", ALL).await, 6);
    assert_eq!(
        info(&app, "prod-sandbox").await.json()["origin"]["source"]["name"],
        "prod"
    );
}

#[tokio::test]
async fn clone_names_conflict_and_are_validated() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    st.attach("mem", DbType::Mem, None).unwrap();
    let app = router(st.clone());
    for (path, status) in [
        ("/api/v1/datasets/prod/clone?name=mem", StatusCode::CONFLICT),
        (
            "/api/v1/datasets/prod/clone?name=prod",
            StatusCode::CONFLICT,
        ),
        (
            "/api/v1/datasets/prod/clone?name=.hidden",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/datasets/prod/clone?name=a%2Fb",
            StatusCode::BAD_REQUEST,
        ),
        ("/api/v1/datasets/prod/clone", StatusCode::BAD_REQUEST),
        (
            "/api/v1/datasets/prod/clone?name=x&inferences=keep",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/datasets/prod/clone?name=x&type=disk",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/datasets/prod/clone?name=x&mode=fast",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/datasets/prod/clone?name=x&graph=not%20an%20iri",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/datasets/prod/clone?name=x&graph=urn:x-arq:UnionGraph",
            StatusCode::BAD_REQUEST,
        ),
        ("/api/v1/datasets/nope/clone?name=x", StatusCode::NOT_FOUND),
    ] {
        let (r, _) = post(&app, path).await;
        assert_eq!(r.status, status, "{path}: {}", r.text());
    }

    // a name being created by a running task
    let held = st.reserve("busy", "42").unwrap();
    let (r, _) = post(&app, "/api/v1/datasets/prod/clone?name=busy").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json()["error"],
        "dataset /busy is being created by task 42"
    );
    let r = send(
        &app,
        Request::post("/$/datasets")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"dbName":"busy","dbType":"mem"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(info(&app, "busy").await.status, StatusCode::NOT_FOUND);
    drop(held);
    assert!(st.reserved_by("busy").is_none());

    // a directory that is not a registered dataset is never adopted
    std::fs::create_dir(dir.path().join("databases/ghost")).unwrap();
    let (r, _) = post(&app, "/api/v1/datasets/prod/clone?name=ghost").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // a code and a message for the client, without the server's directory layout
    let body = r.json();
    assert_eq!(body["code"], "dataset-files-exist", "{body}");
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("/ghost cannot be created"), "{message}");
    assert!(!message.contains("databases/"), "{message}");

    // JSON body
    let r = send(
        &app,
        Request::post("/api/v1/datasets/prod/clone")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"from-json","inferences":"drop"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(t.state, "done", "{t:?}");
    assert_eq!(
        info(&app, "from-json").await.json()["origin"]["inferences"],
        "drop"
    );

    // read-only servers refuse
    let ro = open(tempfile::tempdir().unwrap().path(), true);
    ro.attach("m", DbType::Mem, None).unwrap();
    let (r, _) = post(&router(ro), "/api/v1/datasets/m/clone?name=x").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn failed_clones_leave_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    let name = sparkles_runtime::clone::FAIL_BEFORE_RENAME;
    let (r, _) = post(&app, &format!("/api/v1/datasets/prod/clone?name={name}")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(t.state, "failed");
    let left: Vec<String> = std::fs::read_dir(dir.path().join("databases"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["prod"]);
    assert!(st.reserved_by(name).is_none(), "the name is released");
    assert_eq!(info(&app, name).await.status, StatusCode::NOT_FOUND);
    drop(app);
    drop(st);

    // unfinished clones are swept at startup
    let orphan = dir.path().join("databases/.clone-x-9");
    std::fs::create_dir_all(orphan.join("gen-0001")).unwrap();
    let st = open(dir.path(), false);
    assert!(!orphan.exists());
    assert_eq!(st.datasets().len(), 1);
}

#[tokio::test]
async fn cancelled_clones_leave_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    // clone tasks accept cancellation
    let (r, _) = post(&app, "/api/v1/datasets/prod/clone?name=c1").await;
    assert_eq!(r.json()["cancellable"], true);
    let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(t.state, "done");
    assert!(!t.cancellable);

    // a cancelled clone stops before the rename
    let src = st.get("prod").unwrap();
    let databases = dir.path().join("databases");
    let (tmp, dst) = (databases.join(".clone-c2-1"), databases.join("c2"));
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let e = sparkles_runtime::clone::clone_into(
        &src.store,
        "prod",
        None,
        &tmp,
        &dst,
        &Default::default(),
        None,
        Some(cancel),
    )
    .unwrap_err();
    assert!(matches!(
        e.downcast_ref::<sparkles::Error>(),
        Some(sparkles::Error::Cancelled)
    ));
    assert!(!tmp.exists() && !dst.exists());
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn clones_copy_or_drop_the_inferences() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    let r = send(
        &app,
        Request::post("/api/v1/datasets/prod/reasoning")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"profile":"rdfs"}"#))
            .unwrap(),
    )
    .await;
    let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(t.state, "done");
    let inferred = "GRAPH <urn:x-sparkles:inferred> { ?s ?p ?o }";
    let n_inf = count(&app, "prod", inferred).await;
    assert!(n_inf > 0);
    // the stored quads (queries also see the inferences in the default graph)
    let total = count(&app, "prod?reasoning=false", ALL).await;

    for (name, mode) in [("with", "copy"), ("without", "drop")] {
        let (r, _) = post(
            &app,
            &format!("/api/v1/datasets/prod/clone?name={name}&inferences={mode}"),
        )
        .await;
        let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
        assert_eq!(t.state, "done", "{t:?}");
    }
    // copied: fresh at the clone's root commit
    let c = info(&app, "with").await.json();
    assert_eq!(c["reasoning"]["profile"], "rdfs");
    assert_eq!(c["reasoning"]["stale"], false);
    assert_eq!(c["reasoning"]["commit"], 0);
    assert_eq!(count(&app, "with", "?s a <http://ex.org/B>").await, 1);
    // dropped: no status, no inferred graph
    let c = info(&app, "without").await.json();
    assert_eq!(c["reasoning"], J::Null);
    assert_eq!(count(&app, "without", inferred).await, 0);
    assert_eq!(count(&app, "without", ALL).await, total - n_inf);

    // a partial clone carries the inferences only when it names their graph, and then
    // as stale: they were drawn from graphs it may have left out
    for (name, graphs) in [
        ("part", "graph=default"),
        ("part-inf", "graph=default&graph=urn:x-sparkles:inferred"),
    ] {
        let (r, _) = post(
            &app,
            &format!("/api/v1/datasets/prod/clone?name={name}&{graphs}"),
        )
        .await;
        let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
        assert_eq!(t.state, "done", "{t:?}");
    }
    assert_eq!(info(&app, "part").await.json()["reasoning"], J::Null);
    assert_eq!(count(&app, "part", inferred).await, 0);
    let c = info(&app, "part-inf").await.json();
    assert_eq!(c["reasoning"]["stale"], true, "{c}");
    assert_eq!(count(&app, "part-inf", inferred).await, n_inf);

    // stale at the source: stale in the clone, for a reason it can tell
    let r = send(
        &app,
        Request::post("/prod/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("INSERT DATA { <urn:a> <urn:b> <urn:c> }"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let (r, _) = post(&app, "/api/v1/datasets/prod/clone?name=stale").await;
    wait_task(&st, r.json()["id"].as_str().unwrap()).await;
    let s = send(
        &app,
        Request::get("/api/v1/datasets/stale/reasoning")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .json();
    assert_eq!(s["stale"], true);
    assert_eq!(s["commitsSince"], J::Null);
    assert_eq!(s["staleReason"], "inherited from source at clone time");
}

/// The task detail of a finished clone: how it was made.
fn detail(st: &AppState, id: &str) -> J {
    st.tasks
        .lock()
        .iter()
        .find(|t| t.id == id)
        .and_then(|t| t.detail.clone())
        .unwrap()
}

/// A source without changes since its compaction shares its files (by copy or reflink,
/// or hard links with `mode=link`); `mode=rebuild` and a write since force a rebuild.
#[tokio::test]
async fn clones_share_files_when_they_can() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    st.get("prod").unwrap().store.compact().unwrap();
    let app = router(st.clone());
    for (name, query, want) in [
        ("auto", "", None),
        ("link", "&mode=link", Some("link")),
        ("rebuild", "&mode=rebuild", Some("rebuild")),
    ] {
        let (r, _) = post(
            &app,
            &format!("/api/v1/datasets/prod/clone?name={name}{query}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let id = r.json()["id"].as_str().unwrap().to_string();
        let t = wait_task(&st, &id).await;
        assert_eq!(t.state, "done", "{t:?}");
        let d = detail(&st, &id);
        match want {
            Some(m) => assert_eq!(d["method"], m, "{d}"),
            None => assert!(d["method"] == "copy" || d["method"] == "reflink", "{d}"),
        }
        assert_eq!(d["quads"], 5);
        let c = info(&app, name).await.json();
        assert_eq!(c["quads"], 5);
        assert_eq!(c["origin"]["method"], d["method"]);
        assert_eq!(count(&app, name, ALL).await, 5);
    }
    // a write since compaction: rebuilt, and the detail says why
    let r = send(
        &app,
        Request::post("/prod/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("INSERT DATA { <urn:a> <urn:b> <urn:c> }"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let (r, _) = post(&app, "/api/v1/datasets/prod/clone?name=later").await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    assert_eq!(wait_task(&st, &id).await.state, "done");
    let d = detail(&st, &id);
    assert_eq!(d["method"], "rebuild");
    assert_eq!(
        d["rebuildReason"],
        "the source has changes since its last compaction"
    );
    assert_eq!(count(&app, "later", ALL).await, 6);
    // the linked clone is independent of the source and of the others
    let r = send(
        &app,
        Request::post("/link/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("DROP ALL"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = send(
        &app,
        Request::post("/$/compact/link")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    if let Some(id) = r.json()["id"].as_str() {
        wait_task(&st, id).await;
    }
    assert_eq!(count(&app, "link", ALL).await, 0);
    assert_eq!(count(&app, "prod", ALL).await, 6);
    assert_eq!(count(&app, "auto", ALL).await, 5);
}

/// `type=mem` clones into a new in-memory dataset.
#[tokio::test]
async fn clone_into_memory() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    let (r, h) = post(&app, "/api/v1/datasets/prod/clone?name=scratch&type=mem").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(
        h["location"],
        format!("/api/v1/server/tasks/{}", r.json()["id"].as_str().unwrap())
    );
    let id = r.json()["id"].as_str().unwrap().to_string();
    let t = wait_task(&st, &id).await;
    assert_eq!(t.state, "done", "{t:?}");
    assert_eq!(detail(&st, &id)["type"], "mem");
    let src = info(&app, "prod").await.json();
    let c = info(&app, "scratch").await.json();
    assert_eq!(c["type"], "mem");
    assert_eq!(c["quads"], 5);
    assert_eq!(c["head"], 0);
    assert_eq!(c["forkedFrom"]["id"], src["id"]);
    assert_eq!(c["origin"]["source"]["name"], "prod");
    assert!(!dir.path().join("databases/scratch").exists());
    // writes stay in the clone
    let r = send(
        &app,
        Request::post("/scratch/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("INSERT DATA { <urn:a> <urn:b> <urn:c> }"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(count(&app, "scratch", ALL).await, 6);
    assert_eq!(count(&app, "prod", ALL).await, 5);
    // and an in-memory dataset clones into a persistent one, or another in-memory one
    for (name, ty) in [("kept", "persistent"), ("scratch2", "mem")] {
        let (r, _) = post(
            &app,
            &format!("/api/v1/datasets/scratch/clone?name={name}&type={ty}"),
        )
        .await;
        let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
        assert_eq!(t.state, "done", "{t:?}");
        assert_eq!(info(&app, name).await.json()["type"], ty);
        assert_eq!(count(&app, name, ALL).await, 6);
    }
    // registered (as an in-memory dataset) after a restart
    drop(app);
    drop(st);
    let st = open(dir.path(), false);
    assert_eq!(st.get("scratch").unwrap().kind, DbType::Mem);
    assert_eq!(st.get("kept").unwrap().store.snapshot().len(), 6);
}

/// `graph=` (or a JSON `graphs` array) clones some graphs only.
#[tokio::test]
async fn partial_clones() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    let g = "http://ex.org/g";
    let (r, _) = post(
        &app,
        &format!("/api/v1/datasets/prod/clone?name=only-g&graph={g}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    assert_eq!(wait_task(&st, &id).await.state, "done");
    let d = detail(&st, &id);
    assert_eq!(
        (d["method"].as_str(), d["graphs"].as_u64()),
        (Some("rebuild"), Some(1))
    );
    assert_eq!(count(&app, "only-g", ALL).await, 2);
    assert_eq!(count(&app, "only-g", "?s ?p ?o").await, 0);
    let c = info(&app, "only-g").await.json();
    assert_eq!(c["origin"]["graphs"], serde_json::json!([g]));
    // blank nodes keep their labels in a partial clone
    let q = "SELECT ?b { GRAPH ?g { ?b <http://ex.org/q> 1 } }";
    let label = |ds: &'static str| {
        let app = app.clone();
        async move {
            let r = send(
                &app,
                Request::post(format!("/{ds}/sparql"))
                    .header(header::CONTENT_TYPE, "application/sparql-query")
                    .body(Body::from(q))
                    .unwrap(),
            )
            .await;
            r.json()["results"]["bindings"][0]["b"]["value"].clone()
        }
    };
    assert_eq!(label("only-g").await, label("prod").await);
    // the default graph, from a JSON body, into memory
    let r = send(
        &app,
        Request::post("/api/v1/datasets/prod/clone")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"name":"only-default","graphs":["default"],"type":"mem"}"#,
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(t.state, "done", "{t:?}");
    assert_eq!(count(&app, "only-default", ALL).await, 3);
    assert_eq!(
        count(&app, "only-default", "GRAPH ?g { ?s ?p ?o }").await,
        0
    );
    let r = send(
        &app,
        Request::post("/api/v1/datasets/prod/clone")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"bad","graphs":"default"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

/// `--max-clones`: clones beyond the limit wait, and other tasks still take free
/// slots.
#[tokio::test]
async fn clones_wait_for_a_clone_slot() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), false);
    st.task_queue.set_max(4);
    st.task_queue.set_kind_max("clone", 1);
    let gate = Arc::new(std::sync::Barrier::new(2));
    let blocked = |gate: Arc<std::sync::Barrier>| {
        move |_: &sparkles_runtime::state::TaskHandle| {
            gate.wait();
            Ok("done".to_string())
        }
    };
    let a = st.start_task_opts(
        st.next_task_id(),
        "clone",
        "x",
        Some("a"),
        true,
        blocked(gate.clone()),
    );
    let b = st.start_task_opts(st.next_task_id(), "clone", "x", Some("b"), true, |_| {
        Ok("done".to_string())
    });
    assert_eq!(a.state, "running");
    assert_eq!(b.state, "queued");
    assert_eq!(
        b.message.as_deref(),
        Some("waiting for a free clone slot (--max-clones)")
    );
    // another kind runs next to the waiting clone
    let c = st.start_task("compact", "x", |_| Ok("done".to_string()));
    assert_eq!(c.state, "running");
    assert_eq!(wait_task(&st, &c.id).await.state, "done");
    assert_eq!(st.task_queue.counts(), (1, 1));
    gate.wait();
    assert_eq!(wait_task(&st, &a.id).await.state, "done");
    assert_eq!(wait_task(&st, &b.id).await.state, "done");
    assert_eq!(st.task_queue.counts(), (0, 0));
}

#[tokio::test]
async fn archive_round_trip_and_failed_import_release_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let app = router(st.clone());
    let src = st.get("prod").unwrap();
    src.store.compact().unwrap();
    src.store.create_branch("dev", &Default::default()).unwrap();
    load_rdf(
        &src.store,
        "<urn:later> <urn:p> 7 .",
        oxrdfio::RdfFormat::Turtle,
    );
    assert_eq!(count(&app, "prod", ALL).await, 6);
    let export = get_uri(&app, "/api/v1/datasets/prod/archive?branch=dev").await;
    assert_eq!(export.status, StatusCode::OK, "{}", export.text());
    assert_eq!(export.content_type, sparkles::cloning::ARCHIVE_MEDIA_TYPE);
    let mut corrupt = export.body.clone();
    corrupt.pop();
    for (bytes, expected) in [(corrupt, "failed"), (export.body, "done")] {
        let r = send(
            &app,
            Request::post("/api/v1/datasets/prod/clone?name=restored")
                .header(header::CONTENT_TYPE, sparkles::cloning::ARCHIVE_MEDIA_TYPE)
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let task = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
        assert_eq!(task.state, expected, "{task:?}");
        if expected == "failed" {
            assert!(st.get("restored").is_none());
        }
    }
    assert_eq!(count(&app, "restored", ALL).await, 5);
    let info = info(&app, "restored").await.json();
    let branch = src.store.branch_id_of("dev").unwrap();
    assert_ne!(branch, src.store.dataset_id());
    assert_eq!(info["forkedFrom"]["seq"], 1);
    assert_eq!(info["forkedFrom"]["id"], src.store.dataset_id().to_string());
    assert_eq!(info["origin"]["source"]["branchId"], branch.to_string());
}

#[tokio::test]
async fn archive_publication_and_task_cancellation_are_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    let st = prod(dir.path());
    let mut wire = Vec::new();
    st.get("prod")
        .unwrap()
        .store
        .export_archive(&mut wire, &Default::default())
        .unwrap();
    for cancel_first in [true, false] {
        let id = st.next_task_id();
        let reservation = st.reserve("copy", &id).unwrap();
        let server = st.clone();
        let bytes = wire.clone();
        let task_id = id.clone();
        st.start_task_opts(id.clone(), "clone", "prod", Some("copy"), true, move |h| {
            server.catalog.import_archive_reserved(
                bytes.as_slice(),
                reservation,
                &server.store_opts,
                &h.control(),
                || {
                    if cancel_first {
                        assert!(matches!(server.cancel_task(&task_id), Some(Ok(_))));
                    }
                    h.begin_publication()?;
                    assert!(matches!(server.cancel_task(&task_id), Some(Err(_))));
                    Ok(())
                },
            )?;
            Ok("published".into())
        });
        let task = wait_task(&st, &id).await;
        assert_eq!(
            task.state,
            if cancel_first { "cancelled" } else { "done" },
            "{task:?}"
        );
        assert_eq!(st.get("copy").is_none(), cancel_first);
        assert_eq!(dir.path().join("databases/copy").exists(), !cancel_first);
    }
}

/// A `type=mem` clone validates its writes and runs the stored queries of its source, and a
/// change of either dataset's settings stays there.
#[cfg(all(feature = "shacl", feature = "shex"))]
#[tokio::test]
async fn memory_clones_validate_writes_and_run_stored_queries() {
    let guards = [
        json!({ "mode": "reject", "shapes": { "inline":
            "@prefix sh: <http://www.w3.org/ns/shacl#> . \
             <urn:S> a sh:NodeShape ; sh:targetClass <urn:P> ; \
             sh:property [ sh:path <urn:name> ; sh:minCount 1 ] ." } }),
        json!({ "language": "shex", "mode": "reject",
            "schema": { "inline": "<urn:S> { <urn:name> . }", "format": "shexc" },
            "shapeMap": "{FOCUS a <urn:P>}@<urn:S>" }),
    ];
    for guard in guards {
        let dir = tempfile::tempdir().unwrap();
        let st = prod(dir.path());
        let app = router(st.clone());
        let put = async |uri: &str, body: J| {
            let req = Request::put(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let r = send(&app, req).await;
            assert!(r.status.is_success(), "{uri}: {}", r.text());
        };
        let update = async |ds: &str, text: &str| {
            let req = Request::post(format!("/{ds}/update"))
                .header(header::CONTENT_TYPE, "application/sparql-update")
                .body(Body::from(text.to_owned()))
                .unwrap();
            send(&app, req).await.status
        };
        let people = async |ds: &str| {
            let r = get_uri(
                &app,
                &format!("/api/v1/datasets/{ds}/stored-queries/people/run"),
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            r.json()["results"]["bindings"].as_array().unwrap().len()
        };
        put("/api/v1/datasets/prod/settings/validation", guard).await;
        put(
            "/api/v1/datasets/prod/stored-queries/people",
            json!({ "query": "SELECT ?s { ?s a <urn:P> }" }),
        )
        .await;
        let head = st.get("prod").unwrap().store.head_commit().seq;

        let (r, _) = post(&app, "/api/v1/datasets/prod/clone?name=scratch&type=mem").await;
        let t = wait_task(&st, r.json()["id"].as_str().unwrap()).await;
        assert_eq!(t.state, "done", "{t:?}");

        let config = async |ds: &str| {
            get_uri(&app, &format!("/api/v1/datasets/{ds}/settings/validation"))
                .await
                .json()["config"]
                .clone()
        };
        assert!(config("scratch").await.is_object());
        let refused = update("scratch", "INSERT DATA { <urn:bad> a <urn:P> }").await;
        assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(people("scratch").await, 0);
        let good = "INSERT DATA { <urn:a> a <urn:P> ; <urn:name> \"a\" }";
        assert_eq!(update("scratch", good).await, StatusCode::OK);
        assert_eq!((people("scratch").await, people("prod").await), (1, 0));

        // the clone's settings are its own
        let r = send(
            &app,
            empty_req("DELETE", "/api/v1/datasets/scratch/settings/validation"),
        )
        .await;
        assert!(r.status.is_success(), "{}", r.text());
        let r = send(
            &app,
            empty_req("DELETE", "/api/v1/datasets/scratch/stored-queries/people"),
        )
        .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        let bad = "INSERT DATA { <urn:bad> a <urn:P> }";
        assert_eq!(update("scratch", bad).await, StatusCode::OK);
        assert!(config("prod").await.is_object());
        assert_eq!(people("prod").await, 0);
        assert_eq!(st.get("prod").unwrap().store.head_commit().seq, head);
        assert_eq!(update("prod", bad).await, StatusCode::UNPROCESSABLE_ENTITY);
    }
}
