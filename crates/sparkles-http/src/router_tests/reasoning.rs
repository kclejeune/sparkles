//! Freshness of materialized inferences, re-runs, automatic re-materialization and the
//! diagnostics endpoint.

use super::*;
use sparkles_runtime::reasoning::AutoReason;
use std::path::Path;
use std::time::Instant;

const EX: &str = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
";

fn open(dir: &Path, auto: Option<AutoReason>, read_only: bool) -> Arc<AppState> {
    open_app_state(dir, StoreOptions::default(), |st| {
        st.auto_reason = auto;
        st.read_only = read_only;
    })
}

fn load(st: &AppState, ds: &str, ttl: &str) {
    load_rdf(
        &st.get(ds).unwrap().store,
        &format!("{EX}{ttl}"),
        oxrdfio::RdfFormat::Turtle,
    );
}

async fn wait_tasks(st: &AppState) {
    let t0 = Instant::now();
    while st.tasks.lock().iter().any(|t| t.state == "running") {
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "tasks did not finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for t in st.tasks.lock().iter() {
        assert_eq!(t.state, "done", "{t:?}");
    }
}

async fn post_json(app: &Router, path: &str, body: &str) -> Resp {
    post_json_body(app, path, body).await
}

async fn update(app: &Router, ds: &str, text: &str) {
    let r = send(
        app,
        Request::post(format!("/{ds}/update"))
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(format!("PREFIX ex: <http://ex.org/>\n{text}")))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// Instances of `ex:B` and the `Sparkles-Inferences` header.
async fn b_instances(app: &Router, ds: &str) -> (Vec<String>, Option<String>) {
    let (r, h) = send_h(
        app,
        Request::post(format!("/{ds}/sparql"))
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .body(Body::from(
                "SELECT ?s { ?s a <http://ex.org/B> } ORDER BY ?s",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rows = r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["s"]["value"].as_str().unwrap().to_string())
        .collect();
    let hdr = h
        .get("sparkles-inferences")
        .map(|v| v.to_str().unwrap().to_string());
    (rows, hdr)
}

#[tokio::test]
async fn inference_freshness_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());

    // nothing materialized yet
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["reasoning"], J::Null);
    assert_eq!(s["head"], 1);
    // a re-run needs a recorded status
    let r = post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    let c = s["commit"].as_u64().unwrap();
    assert_eq!(
        (s["stale"].clone(), s["commitsSince"].clone()),
        (J::Bool(false), 0.into())
    );
    assert_eq!(s["head"], c);
    assert_eq!(s["profile"], "rdfs");
    assert_eq!(s["auto"]["enabled"], false);
    let (rows, hdr) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/x"]);
    assert_eq!(hdr, None, "fresh inferences send no header");

    update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], true);
    assert_eq!(s["commitsSince"], 1);
    assert_eq!(s["head"], c + 1);
    assert_eq!(s["staleReason"], "1 commit since materialization");
    let (_, hdr) = b_instances(&app, "t").await;
    assert_eq!(hdr.as_deref(), Some("stale; commits-since=1"));
    // without inferences there is no header
    let (_, h) = send_h(
        &app,
        Request::get("/t/sparql?reasoning=false&query=ASK%7B%7D")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(h.get("sparkles-inferences").is_none());
    // the dataset info and the statistics carry the status
    let info = get_json(&app, "/$/datasets/t").await;
    assert_eq!(info["reasoning"]["stale"], true);
    assert_eq!(info["reasoning"]["commitsSince"], 1);
    assert_eq!(info["reasoning"]["commit"], c);
    let stats = get_json(&app, "/$/stats/t").await;
    assert_eq!(stats["reasoning"]["commitsSince"], 1);

    // compaction does not change the head
    let r = send(
        &app,
        Request::post("/$/compact/t").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["commitsSince"],
        1
    );

    // nor does a restart
    drop(app);
    drop(st);
    let st = open(dir.path(), None, false);
    let app = router(st.clone());
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["commitsSince"],
        1
    );

    let r = post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], false);
    assert_eq!(s["commit"], c + 2);
    let commit = get_json(&app, &format!("/api/v1/datasets/t/commits/{}", c + 2)).await;
    assert_eq!(commit["commit"]["kind"], "reason");
    let (rows, hdr) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/x", "http://ex.org/y"]);
    assert_eq!(hdr, None);

    // the status file is complete JSON with the recorded position
    let file: J = serde_json::from_slice(
        &std::fs::read(dir.path().join("databases/t/reasoning.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(file["reasoningFormat"], 3);
    assert_eq!(file["positionSource"], "commit");
    assert_eq!(file["commit"], c + 2);
}

#[tokio::test]
async fn only_default_graph_commits_make_inferences_stale() {
    let dir = tempfile::tempdir().unwrap();
    let auto = || Some(AutoReason::new(Duration::ZERO, None));
    let st = open(dir.path(), auto(), false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let c = get_json(&app, "/api/v1/datasets/t/reasoning").await["commit"]
        .as_u64()
        .unwrap();

    // a named graph, and the inferred graph itself: still fresh
    update(&app, "t", "INSERT DATA { GRAPH ex:g { ex:y a ex:C } }").await;
    update(
        &app,
        "t",
        "INSERT DATA { GRAPH <urn:x-sparkles:inferred> { ex:z a ex:B } }",
    )
    .await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], false, "{s}");
    assert_eq!(s["commitsSince"], 2);
    assert_eq!(s["head"], c + 2);
    assert!(s.get("staleReason").is_none());
    let (_, hdr) = b_instances(&app, "t").await;
    assert_eq!(hdr, None);
    assert_eq!(
        get_json(&app, "/$/datasets/t").await["reasoning"]["stale"],
        false
    );
    // so automatic mode has nothing to do
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    assert_eq!(st.tasks.lock().len(), 1);

    // the same after a restart, when the flags come from the WAL and the catalog
    drop(app);
    drop(st);
    let st = open(dir.path(), auto(), false);
    let app = router(st.clone());
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
        false
    );

    // a change to the default graph makes them stale, counting every commit since
    update(&app, "t", "INSERT DATA { ex:w a ex:C }").await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], true);
    assert_eq!(s["commitsSince"], 3);
    let (_, hdr) = b_instances(&app, "t").await;
    assert_eq!(hdr.as_deref(), Some("stale; commits-since=3"));
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    wait_tasks(&st).await;
    assert_eq!(st.tasks.lock().len(), 1, "an automatic run");
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
        false
    );
}

#[tokio::test]
async fn legacy_or_foreign_status_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    {
        let st = open(dir.path(), None, false);
        let ds = st.create("t", DbType::Persistent).unwrap();
        load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
        ds.dataset
            .update(
                "INSERT DATA { GRAPH <urn:x-sparkles:inferred> {
                    <http://ex.org/x> a <http://ex.org/B> } }",
            )
            .unwrap();
    }
    let root = dir.path().join("databases/t");
    // written by an older version: no position
    std::fs::write(
        root.join("reasoning.json"),
        r#"{"profile":"rdfs","inferred":1,"at":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    let auto = AutoReason::new(Duration::ZERO, None);
    let st = open(dir.path(), Some(auto), false);
    let app = router(st.clone());
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        (s["stale"].clone(), s["commitsSince"].clone()),
        (J::Null, J::Null)
    );
    assert_eq!(s["auto"]["enabled"], true);
    let (rows, hdr) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/x"]);
    assert_eq!(hdr.as_deref(), Some("unknown"));
    // automatic runs never guess
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now());
    assert!(st.tasks.lock().is_empty());

    // a status recorded for another dataset id
    drop(app);
    drop(st);
    std::fs::write(
        root.join("reasoning.json"),
        r#"{"profile":"rdfs","inferred":1,"at":"2026-01-01T00:00:00Z","commit":1,
            "positionSource":"commit","datasetId":"00000000-0000-4000-8000-000000000000"}"#,
    )
    .unwrap();
    let st = open(dir.path(), None, false);
    let s = get_json(&router(st), "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], J::Null);
    assert_eq!(s["staleReason"], "recorded for another dataset");
}

#[tokio::test]
async fn automatic_runs_after_the_debounce() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(
        dir.path(),
        Some(AutoReason::new(
            Duration::from_secs(5),
            Some(Duration::from_secs(20)),
        )),
        false,
    );
    st.attach("t", DbType::Mem, None).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let t0 = Instant::now();
    // fresh: nothing to do
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0);
    assert_eq!(st.tasks.lock().len(), 1);

    update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0);
    assert_eq!(st.tasks.lock().len(), 1, "within the debounce");
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert!(s["auto"]["scheduledAt"].is_string(), "{s}");
    // writes keep coming: the head changed, the debounce restarts
    update(&app, "t", "INSERT DATA { ex:z a ex:C }").await;
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0 + Duration::from_secs(4));
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0 + Duration::from_secs(8));
    assert_eq!(st.tasks.lock().len(), 1, "the head changed 4 s ago");
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0 + Duration::from_secs(10));
    wait_tasks(&st).await;
    let tasks = st.tasks.lock().clone();
    assert_eq!(tasks.len(), 2);
    assert!(
        tasks[1].message.as_deref().unwrap().starts_with("auto: "),
        "{tasks:?}"
    );
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], false);
    // the automatic run updated the closure the dataset keeps in memory
    assert_eq!(tasks[1].detail.as_ref().unwrap()["method"], "incremental");
    assert_eq!(s["run"]["changes"]["source"], "memory", "{s}");
    let (rows, _) = b_instances(&app, "t").await;
    assert_eq!(rows.len(), 3);

    // the maximum delay forces a run while writes never pause
    update(&app, "t", "INSERT DATA { ex:w a ex:C }").await;
    let t1 = t0 + Duration::from_secs(100);
    sparkles_runtime::reasoning::auto_reason_tick(&st, t1);
    for i in 1..=19 {
        update(&app, "t", &format!("INSERT DATA {{ ex:v{i} a ex:C }}")).await;
        sparkles_runtime::reasoning::auto_reason_tick(&st, t1 + Duration::from_secs(i));
    }
    assert_eq!(st.tasks.lock().len(), 2);
    update(&app, "t", "INSERT DATA { ex:u a ex:C }").await;
    sparkles_runtime::reasoning::auto_reason_tick(&st, t1 + Duration::from_secs(20));
    wait_tasks(&st).await;
    assert_eq!(st.tasks.lock().len(), 3);
}

/// The last task's detail and message.
fn last_task(st: &AppState) -> (J, String) {
    let t = st.tasks.lock().last().unwrap().clone();
    (t.detail.unwrap(), t.message.unwrap())
}

#[tokio::test]
async fn incremental_runs() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["run"]["method"], "full", "{s}");
    assert_eq!(s["run"].get("fallback"), None);

    update(
        &app,
        "t",
        "DELETE DATA { ex:x a ex:C } ; INSERT DATA { ex:y a ex:C }",
    )
    .await;
    post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], false);
    assert_eq!(s["run"]["method"], "incremental", "{s}");
    let c = &s["run"]["changes"];
    assert_eq!(
        (&c["explicitAdded"], &c["explicitRemoved"], &c["source"]),
        (
            &serde_json::json!(1),
            &serde_json::json!(1),
            &serde_json::json!("memory")
        ),
        "{s}"
    );
    let (detail, message) = last_task(&st);
    assert_eq!(detail["method"], "incremental");
    assert!(
        message.contains("incremental: 1 explicit triples added, 1 removed"),
        "{message}"
    );
    let (rows, _) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/y"]);

    // asked for in full
    update(&app, "t", "INSERT DATA { ex:z a ex:C }").await;
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"rerun":true,"full":true}"#,
    )
    .await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        (&s["run"]["method"], &s["stale"]),
        (&serde_json::json!("full"), &serde_json::json!(false))
    );

    // after a restart the closure comes from the dataset
    drop(app);
    drop(st);
    let st = open(dir.path(), None, false);
    let app = router(st.clone());
    update(&app, "t", "DELETE DATA { ex:y a ex:C }").await;
    post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["run"]["method"], "incremental", "{s}");
    assert_eq!(s["run"]["changes"]["source"], "store", "{s}");
    let (rows, _) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/z"]);

    // another profile runs in full, and says why
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs-simple"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["run"]["method"], "full");
    assert_eq!(
        s["run"]["fallback"], "the rules changed since the previous run",
        "{s}"
    );
}

/// An ontology in a named graph and an import: what the status records, which commits
/// make the inferences stale, and re-runs over the recorded graphs.
#[tokio::test]
async fn input_graphs_and_imports() {
    let dir = tempfile::tempdir().unwrap();
    let auto = || Some(AutoReason::per_dataset());
    let st = open(dir.path(), auto(), false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "<urn:o> owl:imports ex:extra . ex:x a ex:C .");
    let app = router(st.clone());
    update(
        &app,
        "t",
        "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA { GRAPH ex:onto { ex:C rdfs:subClassOf ex:A } }",
    )
    .await;
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs","ontologyGraphs":["http://ex.org/onto"]}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        s["inputGraphs"],
        serde_json::json!(["default", "http://ex.org/onto"]),
        "{s}"
    );
    // the import that did not resolve is watched
    assert_eq!(
        s["watchedGraphs"],
        serde_json::json!(["default", "http://ex.org/extra", "http://ex.org/onto"]),
        "{s}"
    );
    assert_eq!(s["imports"][0]["iri"], "http://ex.org/extra");
    assert_eq!(s["inputs"]["ontologyGraphs"][0], "http://ex.org/onto");
    assert!(
        s["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("did not resolve")),
        "{s}"
    );

    // a graph the run does not read: still fresh
    update(&app, "t", "INSERT DATA { GRAPH ex:other { ex:y a ex:C } }").await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        (&s["stale"], &s["commitsSince"]),
        (&J::Bool(false), &J::from(1))
    );
    // the ontology graph: stale, and a re-run reads the recorded graphs incrementally
    update(
        &app,
        "t",
        "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA { GRAPH ex:onto { ex:A rdfs:subClassOf ex:B } }",
    )
    .await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], true, "{s}");
    let (_, hdr) = b_instances(&app, "t").await;
    assert_eq!(hdr.as_deref(), Some("stale; commits-since=2"));
    post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], false, "{s}");
    assert_eq!(s["run"]["method"], "incremental", "{s}");
    let (rows, hdr) = b_instances(&app, "t").await;
    assert_eq!((rows, hdr), (vec!["http://ex.org/x".to_string()], None));

    // the missing import appears: stale, and the re-run reads it, in full
    update(&app, "t", "INSERT DATA { GRAPH ex:extra { ex:z a ex:C } }").await;
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
        true
    );
    // after a restart, the staleness of named graphs comes from the commit diff
    drop(app);
    drop(st);
    let st = open(dir.path(), auto(), false);
    let app = router(st.clone());
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
        true
    );
    post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        s["run"]["fallback"], "the input graphs changed since the previous run",
        "{s}"
    );
    assert_eq!(s["imports"][0]["graph"], "http://ex.org/extra", "{s}");
    let (rows, _) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/x", "http://ex.org/z"]);

    // bad input graphs
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs","dataGraphs":["urn:x-sparkles:inferred"]}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"imports":"sometimes"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

/// Imports fetched from files under `--load-dir`, kept in the dataset, and refreshed.
#[tokio::test]
async fn fetched_imports() {
    let dir = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(
        docs.path().join("onto.ttl"),
        "<http://ex.org/C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/B> .",
    )
    .unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.file_loads = sparkles::sparql::FileLoads::under(docs.path()).unwrap();
    let st = Arc::new(st);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "<urn:o> owl:imports ex:onto . ex:x a ex:C .");
    let app = router(st.clone());
    let body = serde_json::json!({
        "profile": "rdfs",
        "imports": "fetch",
        "locationMapping": [{
            "name": "http://ex.org/onto",
            "altName": format!("file://{}/onto.ttl", docs.path().canonicalize().unwrap().display()),
        }],
    });
    let r = post_json(&app, "/api/v1/datasets/t/reasoning", &body.to_string()).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        s["fetchedImports"],
        serde_json::json!(["http://ex.org/onto"]),
        "{s}"
    );
    let (rows, _) = b_instances(&app, "t").await;
    assert_eq!(rows, ["http://ex.org/x"]);
    // the copy is a graph of the dataset
    let r = send(
        &app,
        Request::get("/t/data?graph=http%3A%2F%2Fex.org%2Fonto")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(r.text().contains("subClassOf"), "{}", r.text());

    // a refresh loads the changed document again
    std::fs::write(
        docs.path().join("onto.ttl"),
        "<http://ex.org/C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/D> .",
    )
    .unwrap();
    post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    wait_tasks(&st).await;
    assert_eq!(b_instances(&app, "t").await.0, ["http://ex.org/x"]);
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"rerun":true,"refreshImports":true}"#,
    )
    .await;
    wait_tasks(&st).await;
    assert!(b_instances(&app, "t").await.0.is_empty());
}

#[tokio::test]
async fn no_automatic_runs_on_a_read_only_server() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(
        dir.path(),
        Some(AutoReason::new(Duration::ZERO, None)),
        true,
    );
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let rep = sparkles_reasoner::materialize(
        &ds.store,
        &sparkles_reasoner::Profile::Rdfs,
        &Default::default(),
    )
    .unwrap();
    ds.set_reasoning(Some(sparkles_runtime::reasoning::recorded(
        &sparkles_reasoner::Profile::Rdfs,
        &Default::default(),
        &rep,
        &ds.store,
    )))
    .unwrap();
    load(&st, "t", "ex:y a ex:C .");
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    assert!(st.tasks.lock().is_empty());
    let s = get_json(&router(st.clone()), "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], true);
    assert_eq!(s["auto"]["enabled"], false);
}

#[tokio::test]
async fn diagnostics_over_chosen_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.attach("t", DbType::Mem, None).unwrap();
    load(&st, "t", "ex:Cat owl:disjointWith ex:Dog .");
    let app = router(st.clone());
    update(
        &app,
        "t",
        "INSERT DATA { GRAPH ex:data { ex:tom a ex:Cat, ex:Dog } }",
    )
    .await;
    let r = get_json(&app, "/api/v1/datasets/t/reasoning/diagnostics").await;
    assert_eq!(r["status"], "none-found");
    let q =
        "/api/v1/datasets/t/reasoning/diagnostics?graph=default&graph=http%3A%2F%2Fex.org%2Fdata";
    let r = get_json(&app, q).await;
    assert_eq!(r["status"], "violations-found", "{r}");
    assert_eq!(r["scope"]["graph"], "graphs");
    assert_eq!(
        r["scope"]["graphs"],
        serde_json::json!(["default", "http://ex.org/data"])
    );
    let r = send(
        &app,
        Request::get("/api/v1/datasets/t/reasoning/diagnostics?graph=nope")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn diagnostics_timeout_keeps_the_materialized_report() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.attach("t", DbType::Mem, None).unwrap();
    load(
        &st,
        "t",
        "ex:Kitten rdfs:subClassOf ex:Cat . ex:tom a ex:Kitten .",
    );
    let app = router(st.clone());
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let r = get_json(
        &app,
        "/api/v1/datasets/t/reasoning/diagnostics?checks=disjoint-classes&timeout=0.000000001",
    )
    .await;
    assert_eq!(r["status"], "incomplete");
    assert_eq!(r["checks"][0]["status"], "timeout");
    let inf = &r["scope"]["inferences"];
    assert_eq!(inf["included"], true);
    assert_eq!(inf["profile"], "rdfs");
    assert!(inf["stale"].is_null());
    assert!(inf["commitsSince"].is_null());
}

#[tokio::test]
async fn diagnostics_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.attach("t", DbType::Mem, None).unwrap();
    load(
        &st,
        "t",
        "ex:Cat owl:disjointWith ex:Dog . ex:Kitten rdfs:subClassOf ex:Cat .
         ex:tom a ex:Kitten, ex:Dog .",
    );
    let app = router(st.clone());
    let r = get_json(&app, "/api/v1/datasets/t/reasoning/diagnostics").await;
    assert_eq!(r["diagnosticsFormat"], 1);
    assert_eq!(r["dataset"], "t");
    assert_eq!(r["status"], "violations-found");
    assert_eq!(r["scope"]["inferences"]["included"], false);
    assert_eq!(r["checks"].as_array().unwrap().len(), 19);
    assert_eq!(r["findings"].as_array().unwrap().len(), 1);
    let f = &r["findings"][0];
    assert_eq!(f["check"], "disjoint-classes");
    assert_eq!(f["rule"], "cax-dw");
    assert_eq!(f["focus"]["value"], "http://ex.org/tom");
    assert_eq!(
        f["message"],
        "ex:tom is an instance of the disjoint classes ex:Cat and ex:Dog"
    );
    // Turtle, by Accept or by format
    for (path, accept) in [
        ("/api/v1/datasets/t/reasoning/diagnostics", "text/turtle"),
        (
            "/api/v1/datasets/t/reasoning/diagnostics?format=turtle",
            "*/*",
        ),
    ] {
        let r = send(
            &app,
            Request::get(path)
                .header(header::ACCEPT, accept)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        let ttl = r.text();
        assert!(ttl.contains("spk:DiagnosticsReport"), "{ttl}");
        assert!(ttl.contains("sh:focusNode ex:tom"), "{ttl}");
        assert!(ttl.contains("spk:dataset \"t\""), "{ttl}");
    }
    let r = get_json(
        &app,
        "/api/v1/datasets/t/reasoning/diagnostics?closure=none",
    )
    .await;
    assert_eq!(r["status"], "none-found");
    let r = get_json(
        &app,
        "/api/v1/datasets/t/reasoning/diagnostics?checks=same-different,thing-empty",
    )
    .await;
    assert_eq!(r["checks"].as_array().unwrap().len(), 2);

    // with (stale) inferences: the scope says so
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    update(&app, "t", "INSERT DATA { ex:felix a ex:Cat }").await;
    let r = get_json(&app, "/api/v1/datasets/t/reasoning/diagnostics").await;
    let inf = &r["scope"]["inferences"];
    assert_eq!(inf["included"], true);
    assert_eq!(inf["profile"], "rdfs");
    assert_eq!(inf["stale"], true);
    assert_eq!(inf["commitsSince"], 1);
    let r = get_json(
        &app,
        "/api/v1/datasets/t/reasoning/diagnostics?reasoning=false",
    )
    .await;
    assert_eq!(r["scope"]["inferences"]["included"], false);

    for bad in [
        "checks=bogus",
        "limit=0",
        "limit=10001",
        "limit=x",
        "closure=full",
        "format=xml",
    ] {
        let r = send(
            &app,
            Request::get(format!("/api/v1/datasets/t/reasoning/diagnostics?{bad}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = send(
        &app,
        Request::get("/api/v1/datasets/nope/reasoning/diagnostics")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// Instances of `geo:Geometry` and the features' default geometries, with inferences.
async fn geometries(app: &Router, ds: &str) -> Vec<String> {
    let r = send(
        app,
        Request::post(format!("/{ds}/sparql"))
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .body(Body::from(
                "PREFIX geo: <http://www.opengis.net/ont/geosparql#>
                 SELECT ?s ?k { { ?s a geo:Geometry BIND(\"geometry\" AS ?k) }
                   UNION { ?s geo:hasDefaultGeometry ?g BIND(\"default\" AS ?k) } }
                 ORDER BY ?k ?s",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            format!(
                "{} {}",
                b["k"]["value"].as_str().unwrap(),
                b["s"]["value"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn geosparql_vocabulary_and_default_geometries() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "@prefix geo: <http://www.opengis.net/ont/geosparql#> .
         @prefix sf: <http://www.opengis.net/ont/sf#> .
         ex:gA a sf:Polygon .
         ex:p1 geo:hasGeometry ex:g1 .
         ex:p2 geo:hasGeometry ex:g2a , ex:g2b .",
    );
    let app = router(st.clone());
    // an unknown vocabulary is refused, in JSON and in a form
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"vocabularies":["dublin-core"]}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.text().contains("unknown vocabulary"), "{}", r.text());
    let r = send(
        &app,
        Request::post("/api/v1/datasets/t/reasoning")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("profile=rdfs&vocabulary=nope"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs","vocabularies":["geosparql"],"geoDefaultGeometry":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["vocabularies"], serde_json::json!(["geosparql"]));
    assert_eq!(s["geoDefaultGeometry"], true);
    let inferred = s["inferred"].as_u64().unwrap();
    let want = [
        "default http://ex.org/p1",
        "geometry http://ex.org/g1",
        "geometry http://ex.org/g2a",
        "geometry http://ex.org/g2b",
        "geometry http://ex.org/gA",
    ];
    assert_eq!(geometries(&app, "t").await, want);
    // the vocabulary's axioms are inferences, not data of the default graph
    let r = send(
        &app,
        Request::get(
            "/t/sparql?reasoning=false&query=ASK%7B%3Fs%20%3Chttp%3A%2F%2Fwww.w3.org%2F2000%2F01%2Frdf-schema%23subClassOf%3E%20%3Fo%7D",
        )
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(r.json()["boolean"], false);

    // a re-run repeats the extras
    update(
        &app,
        "t",
        "INSERT DATA { ex:p3 <http://www.opengis.net/ont/geosparql#hasGeometry> ex:g3 }",
    )
    .await;
    let r = post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["vocabularies"], serde_json::json!(["geosparql"]));
    assert_eq!(s["geoDefaultGeometry"], true);
    assert!(s["inferred"].as_u64().unwrap() > inferred);
    let g = geometries(&app, "t").await;
    assert!(g.contains(&"default http://ex.org/p3".to_string()), "{g:?}");

    // without the extras the vocabulary and the default geometries go away
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert!(s.get("vocabularies").is_none() && s.get("geoDefaultGeometry").is_none());
    assert_eq!(geometries(&app, "t").await, Vec::<String>::new());
}

async fn put_auto(app: &Router, ds: &str, body: &str) -> Resp {
    send(
        app,
        Request::put(format!("/api/v1/datasets/{ds}/settings/reason-auto"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn per_dataset_automatic_runs() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), Some(AutoReason::per_dataset()), false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    // the setting lives with a recorded status
    let r = put_auto(&app, "t", r#"{"enabled":true}"#).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        s["auto"],
        serde_json::json!({"enabled": false, "source": "server"})
    );

    // off without a server-wide setting: a stale dataset waits
    update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    assert_eq!(st.tasks.lock().len(), 1);

    for bad in [
        r#"{"enabled":"yes"}"#,
        r#"{"enabled":true,"debounceSeconds":-1}"#,
        r#"{"enabled":true,"maxDelaySeconds":"soon"}"#,
        "nope",
    ] {
        assert_eq!(
            put_auto(&app, "t", bad).await.status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let r = put_auto(&app, "t", r#"{"enabled":true,"debounceSeconds":2}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let auto = &r.json()["auto"];
    assert_eq!(auto["enabled"], true);
    assert_eq!(auto["source"], "dataset");
    assert_eq!(auto["debounceSeconds"], 2.0);
    assert_eq!(auto["maxDelaySeconds"], 24.0);
    let file: J = serde_json::from_slice(
        &std::fs::read(dir.path().join("databases/t/reasoning.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        file["auto"],
        serde_json::json!({"enabled": true, "debounceSeconds": 2.0})
    );

    // the dataset's debounce applies, and the run keeps the setting
    let t0 = Instant::now();
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0);
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0 + Duration::from_secs(1));
    assert_eq!(st.tasks.lock().len(), 1, "within the dataset's debounce");
    sparkles_runtime::reasoning::auto_reason_tick(&st, t0 + Duration::from_secs(3));
    wait_tasks(&st).await;
    assert_eq!(st.tasks.lock().len(), 2);
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(s["stale"], false);
    assert_eq!(s["auto"]["source"], "dataset");

    // the setting survives a restart; switched off, it overrides the server's
    drop(app);
    drop(st);
    let st = open(
        dir.path(),
        Some(AutoReason::new(Duration::ZERO, None)),
        false,
    );
    let app = router(st.clone());
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["auto"]["debounceSeconds"],
        2.0
    );
    let r = put_auto(&app, "t", r#"{"enabled":false}"#).await;
    assert_eq!(
        r.json()["auto"],
        serde_json::json!({"enabled": false, "source": "dataset"})
    );
    update(&app, "t", "INSERT DATA { ex:z a ex:C }").await;
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    assert!(st.tasks.lock().is_empty());
    // removed, the server's setting applies again
    let r = send(
        &app,
        Request::delete("/api/v1/datasets/t/settings/reason-auto")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["auto"]["source"], "server");
    assert_eq!(r.json()["auto"]["enabled"], true);
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    wait_tasks(&st).await;
    assert_eq!(st.tasks.lock().len(), 1);

    // never on a read-only server
    drop(app);
    drop(st);
    let st = open(dir.path(), Some(AutoReason::per_dataset()), true);
    let r = put_auto(&router(st), "t", r#"{"enabled":true}"#).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_waiting_write_supersedes_an_automatic_run() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(
        dir.path(),
        Some(AutoReason::new(Duration::ZERO, None)),
        false,
    );
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    load(&st, "t", "ex:C0 rdfs:subClassOf ex:C1 .");
    let app = router(st.clone());
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    // enough data that a run takes a while: a long subclass chain with many members
    let mut ttl = String::new();
    for i in 1..100 {
        ttl.push_str(&format!("ex:C{i} rdfs:subClassOf ex:C{} .\n", i + 1));
    }
    for i in 0..1000 {
        ttl.push_str(&format!("ex:i{i} a ex:C0 .\n"));
    }
    load(&st, "t", &ttl);
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now());
    let id = st.tasks.lock()[1].id.clone();
    let task = |st: &AppState| {
        st.tasks
            .lock()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap()
    };
    // once the run holds the writer lock, a write comes in
    let t0 = Instant::now();
    while !task(&st)
        .message
        .is_some_and(|m| m != "auto: loading triples")
    {
        assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", task(&st));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let store_ds = ds.clone();
    let writer = std::thread::spawn(move || {
        let t = Instant::now();
        let r = sparkles::sparql::update::update(
            &store_ds.store,
            "INSERT DATA { <http://ex.org/w> a <http://ex.org/C0> }",
            &Default::default(),
        )
        .unwrap();
        (r.commit.unwrap().committed, t.elapsed())
    });
    let (committed, waited) = tokio::task::spawn_blocking(move || writer.join().unwrap())
        .await
        .unwrap();
    assert!(committed);
    while task(&st).active() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let t = task(&st);
    assert_eq!(t.state, "cancelled", "{t:?} (the write waited {waited:?})");
    // still stale: the next pass starts a new run
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
        true
    );
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now());
    assert_eq!(st.tasks.lock().len(), 3);
    let id = st.tasks.lock()[2].id.clone();
    let _ = st.cancel_task(&id);
}

/// A dry run of a write to the default graph leaves the inferences fresh, and gives
/// automatic mode nothing to do (C15 §4.2).
#[tokio::test]
async fn dry_runs_leave_inferences_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(
        dir.path(),
        Some(AutoReason::new(Duration::ZERO, None)),
        false,
    );
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    wait_tasks(&st).await;
    let before = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(before["stale"], false);
    let r = send(
        &app,
        Request::post("/t/update?dryRun=true")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(
                "INSERT DATA { <http://ex.org/w> a <http://ex.org/C> }",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["wouldCommit"], true);
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(
        (&s["stale"], &s["commitsSince"]),
        (&J::Bool(false), &J::from(0))
    );
    assert_eq!(s["head"], before["head"]);
    sparkles_runtime::reasoning::auto_reason_tick(&st, Instant::now() + Duration::from_secs(60));
    assert_eq!(st.tasks.lock().len(), 1);
}

/// `dryRun=true` on a run answers with the change of the inferred graph, before and after
/// a materialization, and leaves the data, the record and the tasks alone.
#[tokio::test]
async fn a_reasoning_run_can_be_previewed() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    let head = || st.get("t").unwrap().store.head_commit().seq;
    let preview = "/api/v1/datasets/t/reasoning?dryRun=true&changes=10";

    let before = head();
    let r = post_json(&app, preview, r#"{"profile":"rdfs"}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let first = r.json();
    assert_eq!(first["dryRun"], true);
    assert_eq!(first["outcome"], "commit");
    assert_eq!(first["head"], before);
    assert_eq!(first["commit"]["kind"], "reason");
    assert!(first["changes"]["total"].as_u64().unwrap() > 0);
    assert_eq!(head(), before);
    assert_eq!(st.tasks.lock().len(), 0);
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["reasoning"],
        J::Null,
        "a preview records nothing"
    );

    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    assert_eq!(head(), before + 1);
    let made = st.get("t").unwrap().store.head_commit();
    assert_eq!(first["commit"]["inserted"], made.inserted);

    // an incremental preview after a write, then one that finds nothing to change
    update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
    let status = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    let r = post_json(&app, preview, r#"{"rerun":true}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["outcome"], "commit");
    assert_eq!(get_json(&app, "/api/v1/datasets/t/reasoning").await, status);
    post_json(&app, "/api/v1/datasets/t/reasoning", r#"{"rerun":true}"#).await;
    wait_tasks(&st).await;
    assert_eq!(b_instances(&app, "t").await.0.len(), 2);
    let r = post_json(&app, preview, r#"{"rerun":true}"#).await;
    assert_eq!(r.json()["outcome"], "no-change", "{}", r.text());

    // nothing here may start a run
    let (at, tasks) = (head(), st.tasks.lock().len());
    for (path, body, status) in [
        ("/api/v1/datasets/t/reasoning", r#"{"dryRun":true}"#, 400),
        ("/api/v1/datasets/t/reasoning?dryRun=yes", "{}", 400),
        (
            "/api/v1/datasets/t/reasoning?dryRun=true&entailments=true",
            "{}",
            400,
        ),
        (
            "/api/v1/datasets/t/reasoning?dryRun=true",
            r#"{"storage":"layer"}"#,
            400,
        ),
        (
            "/api/v1/datasets/t/reasoning?dryRun=true",
            r#"{"imports":"fetch"}"#,
            400,
        ),
        (
            "/api/v1/datasets/t/reasoning?dryRun=true",
            r#"{"refreshImports":true}"#,
            400,
        ),
        (
            "/api/v1/datasets/t/reasoning?dryRun=true",
            r#"{"profile":"rdfs","full":true,"maxInferred":1}"#,
            422,
        ),
    ] {
        let r = post_json(&app, path, body).await;
        assert_eq!(r.status.as_u16(), status, "{path} {body}: {}", r.text());
    }
    assert_eq!((head(), st.tasks.lock().len()), (at, tasks));
}

/// A preview that times out, or whose client disconnects, gives up its place while another
/// write still holds the writer lock: before a first run and for an incremental one.
#[tokio::test]
async fn a_reasoning_preview_stops_waiting_for_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    let ds = st.get("t").unwrap();
    let store = &ds.store;
    async fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    for incremental in [false, true] {
        if incremental {
            post_json(
                &app,
                "/api/v1/datasets/t/reasoning",
                r#"{"profile":"rdfs"}"#,
            )
            .await;
            wait_tasks(&st).await;
            update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
        }
        let writer = store.write();
        let r = post_json(
            &app,
            "/api/v1/datasets/t/reasoning?dryRun=true&timeout=0.2",
            r#"{"profile":"rdfs"}"#,
        )
        .await;
        assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
        until("the timed-out preview still waits", || {
            store.writers_waiting() == 0
        })
        .await;

        let gone = {
            let app = app.clone();
            tokio::spawn(async move {
                post_json(
                    &app,
                    "/api/v1/datasets/t/reasoning?dryRun=true",
                    r#"{"profile":"rdfs"}"#,
                )
                .await
            })
        };
        until("the preview never waited", || store.writers_waiting() == 1).await;
        gone.abort();
        until("the abandoned preview still waits", || {
            store.writers_waiting() == 0
        })
        .await;
        drop(writer);

        let r = post_json(
            &app,
            "/api/v1/datasets/t/reasoning?dryRun=true",
            r#"{"profile":"rdfs"}"#,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
}

/// A preview derives within the request's `maxMemory` and the server's limit of one query,
/// whichever is lower.
#[tokio::test]
async fn a_reasoning_preview_keeps_to_its_memory_ceiling() {
    for (server, asked, status) in [
        (None, "", 200),
        (None, "&maxMemory=1", 422),
        (Some(1), "", 422),
        (Some(1), "&maxMemory=1000000000", 422),
        (Some(1 << 30), "&maxMemory=1", 422),
        (None, "&maxMemory=0", 400),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let st = open_app_state(dir.path(), StoreOptions::default(), |st| {
            st.limits.query_memory_bytes = server;
        });
        st.create("t", DbType::Mem).unwrap();
        load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
        let app = router(st.clone());
        let r = post_json(
            &app,
            &format!("/api/v1/datasets/t/reasoning?dryRun=true{asked}"),
            "{}",
        )
        .await;
        assert_eq!(
            r.status.as_u16(),
            status,
            "{server:?} {asked}: {}",
            r.text()
        );
        if status == 422 {
            assert_eq!(r.json()["code"], "reasoning-budget");
        }
    }
}

/// A read-only server previews a run only with `--allow-dry-runs`, and never makes one.
#[tokio::test]
async fn read_only_servers_preview_runs_only_when_allowed() {
    for allowed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        {
            let st = open(dir.path(), None, false);
            st.create("t", DbType::Persistent).unwrap();
            load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
        }
        let st = open_app_state(dir.path(), StoreOptions::default(), |st| {
            st.read_only = true;
            st.allow_dry_runs = allowed;
        });
        let app = router(st.clone());
        let r = post_json(&app, "/api/v1/datasets/t/reasoning?dryRun=true", "{}").await;
        assert_eq!(r.status == StatusCode::OK, allowed, "{}", r.text());
        let r = post_json(&app, "/api/v1/datasets/t/reasoning", "{}").await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    }
}

/// The service description names the entailment regime of the materialized
/// inferences, and leaves the default graph's count out, since the inferences are part
/// of it.
#[tokio::test]
async fn the_service_description_names_the_materialized_regime() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    let describe = || async {
        let r = send(
            &app,
            Request::get("/t/sparql")
                .header(header::ACCEPT, "application/n-triples")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r.text()
    };
    let regime = "<http://www.w3.org/ns/sparql-service-description#defaultEntailmentRegime>";
    let nt = describe().await;
    assert!(
        nt.contains(&format!(
            "{regime} <http://www.w3.org/ns/entailment/Simple>"
        )),
        "{nt}"
    );
    assert!(nt.contains("void#triples"), "{nt}");
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let nt = describe().await;
    assert!(
        nt.contains(&format!("{regime} <http://www.w3.org/ns/entailment/RDFS>")),
        "{nt}"
    );
    assert!(
        nt.contains("materialized into <urn:x-sparkles:inferred>"),
        "{nt}"
    );
    // the inferred graph is a named graph with a count; the default graph has none
    assert!(
        nt.contains(
            "<http://www.w3.org/ns/sparql-service-description#name> <urn:x-sparkles:inferred>"
        ),
        "{nt}"
    );
    assert_eq!(nt.matches("void#triples").count(), 1, "{nt}");
}

/// F09 A9: a merge leaves the inferred graph out by default, and the target reports its
/// inferences as stale; a new branch reads as fresh.
#[tokio::test]
async fn a9_merges_leave_inferences_out_and_mark_them_stale() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("m", DbType::Persistent).unwrap();
    load(&st, "m", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    let r = post_json(
        &app,
        "/api/v1/datasets/m/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let r = post_json(&app, "/api/v1/datasets/m/branches", r#"{"name":"dev"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let s = get_json(&app, "/api/v1/datasets/m/reasoning?branch=dev").await;
    assert_eq!(s["stale"], false, "{s}");
    update(&app, "m@dev", "INSERT DATA { ex:y a ex:C }").await;
    let r = post_json(
        &app,
        "/api/v1/datasets/m/reasoning?branch=dev",
        r#"{"rerun":true}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_tasks(&st).await;
    let (rows, _) = b_instances(&app, "m@dev").await;
    assert_eq!(rows, ["http://ex.org/x", "http://ex.org/y"]);
    let r = post_json(&app, "/api/v1/datasets/m/merge", r#"{"source":"dev"}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let m = r.json();
    assert!(m["inferences"]["excluded"].as_u64().unwrap() > 0, "{m}");
    assert_eq!(m["inferences"]["stale"], true);
    let s = get_json(&app, "/api/v1/datasets/m/reasoning").await;
    assert_eq!(s["stale"], true, "{s}");
    // the asserted triple came, the inferred one did not
    let (rows, _) = b_instances(&app, "m").await;
    assert_eq!(rows, ["http://ex.org/x"]);
}

fn explain_body(s: &str, p: &str, o: &str, extra: &str) -> String {
    format!(
        r#"{{"triple":{{"s":{{"type":"uri","value":"{s}"}},"p":{{"type":"uri","value":"{p}"}},"o":{{"type":"uri","value":"{o}"}}}}{extra}}}"#
    )
}

const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

#[tokio::test]
async fn explain_route_tracks_replaced_demand_premises() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:C rdfs:subClassOf ex:B . ex:D rdfs:subClassOf ex:B . ex:x a ex:C .",
    );
    let app = router(st);
    let why = explain_body(
        "http://ex.org/x",
        TYPE,
        "http://ex.org/B",
        r#","source":"demand","profile":"rdfs-simple""#,
    );
    let path = "/api/v1/datasets/t/reasoning/explain";
    let first = post_json(&app, path, &why).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert!(first.text().contains("http://ex.org/C"));
    update(
        &app,
        "t",
        "DELETE DATA { ex:x a ex:C }; INSERT DATA { ex:x a ex:D }",
    )
    .await;
    let next = post_json(&app, path, &why).await;
    assert_eq!(next.status, StatusCode::OK, "{}", next.text());
    assert_eq!(next.json()["source"], "demand");
    assert!(next.text().contains("http://ex.org/D"));
    assert!(!next.text().contains("http://ex.org/C"));
    update(&app, "t", "DELETE DATA { ex:x a ex:D }").await;
    let gone = post_json(&app, path, &why).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.text());
    assert_eq!(gone.json()["code"], "no-visible-derivation");
}

#[tokio::test]
async fn explain_route_answers_why() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:Manager rdfs:subClassOf ex:Employee . ex:manages rdfs:domain ex:Manager .
         ex:alice ex:manages ex:team7 .",
    );
    let app = router(st.clone());
    let why = explain_body("http://ex.org/alice", TYPE, "http://ex.org/Employee", "");
    // nothing materialized: not entailed
    let r = post_json(&app, "/api/v1/datasets/t/reasoning/explain", &why).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert_eq!(r.json()["code"], "no-visible-derivation");

    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    let r = post_json(&app, "/api/v1/datasets/t/reasoning/explain", &why).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["mode"], "why");
    assert_eq!(j["entailed"], true);
    assert_eq!(j["source"], "materialized");
    assert_eq!(j["commit"], s["commit"]);
    assert_eq!(j["stale"], false);
    let t = &j["trees"][0];
    assert_eq!(t["id"], 1);
    assert_eq!(t["kind"], "derived");
    assert_eq!(t["rule"]["name"], "rdfs9");
    assert_eq!(t["rule"]["profile"], "rdfs");
    assert_eq!(t["depth"], 2);
    let premises = t["premises"].as_array().unwrap();
    assert_eq!(premises.len(), 2);
    let m = premises
        .iter()
        .find(|p| p["triple"]["o"]["value"] == "http://ex.org/Manager")
        .unwrap();
    assert_eq!(m["rule"]["name"], "rdfs2");
    for leaf in m["premises"].as_array().unwrap() {
        assert_eq!(leaf["kind"], "asserted");
        assert_eq!(leaf["graph"], "default");
    }

    // a cut at depth 1 leaves a ref
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning/explain",
        &explain_body(
            "http://ex.org/alice",
            TYPE,
            "http://ex.org/Employee",
            r#","maxDepth":1"#,
        ),
    )
    .await;
    let j = r.json();
    let m = j["trees"][0]["premises"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["triple"]["o"]["value"] == "http://ex.org/Manager")
        .unwrap()
        .clone();
    assert_eq!(m["kind"], "ref");
    assert!(m.get("premises").is_none());

    // Why-not checks entailment over the same visible inputs.
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning/explain",
        &explain_body(
            "http://ex.org/alice",
            TYPE,
            "http://ex.org/Employee",
            r#","mode":"whyNot""#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["mode"], "whyNot");
    assert_eq!(r.json()["entailed"], true);
    // malformed requests
    for bad in [
        r#"{"triple":{"s":{"type":"uri","value":"http://ex.org/a"}}}"#.to_string(),
        explain_body(
            "http://ex.org/alice",
            TYPE,
            "http://ex.org/Employee",
            r#","maxTrees":11"#,
        ),
        explain_body(
            "http://ex.org/alice",
            TYPE,
            "http://ex.org/Employee",
            r#","nope":1"#,
        ),
        // a timeout too large for a duration is refused, not a panic
        explain_body(
            "http://ex.org/alice",
            TYPE,
            "http://ex.org/Employee",
            r#","timeout":1e300"#,
        ),
        "not json".to_string(),
    ] {
        let r = post_json(&app, "/api/v1/datasets/t/reasoning/explain", &bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
    // a search past its deadline
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning/explain",
        &explain_body(
            "http://ex.org/alice",
            TYPE,
            "http://ex.org/Employee",
            r#","timeout":0.000000001"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    assert_eq!(r.json()["code"], "reasoning-budget");

    // stale inferences are still explained at their run, and say so
    update(&app, "t", "DELETE DATA { ex:alice ex:manages ex:team7 }").await;
    let historical = explain_body(
        "http://ex.org/alice",
        TYPE,
        "http://ex.org/Employee",
        r#","source":"materialized""#,
    );
    let r = post_json(&app, "/api/v1/datasets/t/reasoning/explain", &historical).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["stale"], true);
    assert_eq!(j["commit"], s["commit"]);
}

/// An explanation's answer is held to the result-byte limit, and its search to the query
/// memory budget.
#[tokio::test]
async fn explain_route_keeps_the_query_limits() {
    for (bytes, memory, status) in [
        (Some(200u64), None, StatusCode::OK),
        (None, Some(256u64), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        st.limits.max_result_bytes = bytes;
        st.limits.query_memory_bytes = memory;
        let st = Arc::new(st);
        st.create("t", DbType::Persistent).unwrap();
        load(
            &st,
            "t",
            "ex:Manager rdfs:subClassOf ex:Employee . ex:manages rdfs:domain ex:Manager .
             ex:alice ex:manages ex:team7 .",
        );
        let app = router(st.clone());
        let r = post_json(
            &app,
            "/api/v1/datasets/t/reasoning",
            r#"{"profile":"rdfs"}"#,
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED);
        wait_tasks(&st).await;
        let why = explain_body("http://ex.org/alice", TYPE, "http://ex.org/Employee", "");
        let r = post_json(&app, "/api/v1/datasets/t/reasoning/explain", &why).await;
        if bytes.is_some() {
            // the tree is larger than 200 bytes
            assert_ne!(r.status, status, "{}", r.text());
            assert!(r.text().contains("result-bytes"), "{}", r.text());
        } else {
            assert_eq!(r.status, status, "{}", r.text());
            assert_eq!(r.json()["code"], "reasoning-budget", "{}", r.text());
        }
    }
}

/// Query-time reasoning over HTTP (spec F17 §2): `reasoning=demand` answers with the
/// derived facts and the `Sparkles-Reasoning` header, a derivation past `maxDerived`
/// fails with 422 `reasoning-budget`, and `auto` is refused until Phase 2.
#[tokio::test]
async fn demand_reasoning_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:C rdfs:subClassOf ex:B . ex:x a ex:C . ex:y a ex:C . ex:z a ex:B .",
    );
    let app = router(st.clone());
    let q = "SELECT ?s { ?s a <http://ex.org/B> } ORDER BY ?s";
    let get = |params: &str| {
        let app = app.clone();
        let uri = format!(
            "/t/sparql?{params}&query={}",
            form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        );
        async move {
            send_h(
                &app,
                Request::get(uri)
                    .header(header::ACCEPT, "application/sparql-results+json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
        }
    };
    // no profile and nothing materialized: the request names none
    let (r, _) = get("reasoning=demand").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let (r, h) = get("reasoning=demand&reasoningProfile=rdfs-simple").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rows: Vec<String> = r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["s"]["value"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        rows,
        ["http://ex.org/x", "http://ex.org/y", "http://ex.org/z"]
    );
    let hdr = h["sparkles-reasoning"].to_str().unwrap();
    assert!(hdr.starts_with("demand; derived=2; tables=1"), "{hdr}");
    assert!(!h.contains_key("sparkles-inferences"));
    // the same query reads its table from the cache, so the budget applies to a fresh one
    let (r, h) = get("reasoning=demand&reasoningProfile=rdfs-simple").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let hdr = h["sparkles-reasoning"].to_str().unwrap();
    assert!(hdr.ends_with("tables=1; cached=1"), "{hdr}");
    let (r, _) =
        get("reasoning=demand&reasoningProfile=rdfs-simple&maxDerived=1&nocache=true").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    assert!(r.text().contains("reasoning-budget"), "{}", r.text());
    // auto without a materialization derives everything, with the profile named
    let (r, h) = get("reasoning=auto&reasoningProfile=rdfs-simple").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let hdr = h["sparkles-reasoning"].to_str().unwrap();
    assert!(hdr.starts_with("auto; derived="), "{hdr}");
    let (r, _) = get("reasoning=auto").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let (r, _) = get("reasoning=demand&reasoningProfile=nope").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

/// `reasoning=auto` over HTTP (spec F17 §4, A4 and A5) and the dataset's query-time
/// setting (§2.2): a fresh materialization answers without a `Sparkles-Reasoning`
/// header, a stale one is derived around unless the setting allows reading it, in which
/// case `Sparkles-Inferences` says so, and the setting's default applies to a query that
/// names no mode.
#[tokio::test]
async fn auto_reasoning_and_the_query_setting_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:C rdfs:subClassOf ex:B . ex:x a ex:C . ex:z a ex:B .",
    );
    let app = router(st.clone());
    let r = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    wait_tasks(&st).await;
    let q = "SELECT ?s { ?s a <http://ex.org/B> } ORDER BY ?s";
    let get = |params: &str| {
        let app = app.clone();
        let uri = format!(
            "/t/sparql?{params}query={}",
            form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        );
        async move {
            let (r, h) = send_h(
                &app,
                Request::get(uri)
                    .header(header::ACCEPT, "application/sparql-results+json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            let rows: Vec<String> = r.json()["results"]["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["s"]["value"].as_str().unwrap().to_string())
                .collect();
            let reasoning = h
                .get("sparkles-reasoning")
                .map(|v| v.to_str().unwrap().to_string());
            let inferences = h
                .get("sparkles-inferences")
                .map(|v| v.to_str().unwrap().to_string());
            (rows, reasoning, inferences)
        }
    };
    let (x, z) = ("http://ex.org/x".to_string(), "http://ex.org/z".to_string());
    let y = "http://ex.org/y".to_string();
    // A5: fresh, read
    let (rows, reasoning, inferences) = get("reasoning=auto&").await;
    assert_eq!(rows, [x.clone(), z.clone()]);
    assert_eq!((reasoning, inferences), (None, None));
    // A4: stale, derived
    update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
    let (rows, reasoning, inferences) = get("reasoning=auto&").await;
    assert_eq!(rows, [x.clone(), y.clone(), z.clone()]);
    assert!(
        reasoning
            .as_deref()
            .is_some_and(|h| h.starts_with("auto; derived=")),
        "{reasoning:?}"
    );
    assert_eq!(inferences, None);
    // the default mode still reads the stale materialization and says so
    let (rows, reasoning, inferences) = get("").await;
    assert_eq!(rows, [x.clone(), z.clone()]);
    assert_eq!(reasoning, None);
    assert!(
        inferences
            .as_deref()
            .is_some_and(|h| h.starts_with("stale")),
        "{inferences:?}"
    );
    // the setting makes auto the default
    let put = |body: &str| {
        let app = app.clone();
        let body = body.to_string();
        async move {
            send(
                &app,
                Request::put("/api/v1/datasets/t/settings/reason-query")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
        }
    };
    let r = put(r#"{"default":"sometimes"}"#).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(r.json()["code"], "reasoning-setting", "{}", r.text());
    let r = put(r#"{"default":"auto"}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["default"], "auto", "{}", r.text());
    let (rows, reasoning, inferences) = get("").await;
    assert_eq!(rows, [x.clone(), y.clone(), z.clone()]);
    assert!(reasoning.is_some());
    assert_eq!(inferences, None);
    // stale allowed: read, with the freshness header (spec F17 §4.2)
    let r = put(r#"{"default":"auto","stale":"allow"}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (rows, reasoning, inferences) = get("").await;
    assert_eq!(rows, [x.clone(), z.clone()]);
    assert_eq!(reasoning, None);
    assert!(
        inferences
            .as_deref()
            .is_some_and(|h| h.starts_with("stale")),
        "{inferences:?}"
    );
    // a query names its own mode regardless
    let (rows, _, _) = get("reasoning=false&").await;
    assert_eq!(rows, std::slice::from_ref(&z));
    let got = get_json(&app, "/api/v1/datasets/t/settings/reason-query").await;
    assert_eq!(got["default"], "auto", "{got}");
    assert_eq!(got["stale"], "allow", "{got}");
    assert!(
        got["tables"].is_object(),
        "the test caller has every permission: {got}"
    );
    // removed: materialized reasoning is the default again
    let r = send(
        &app,
        Request::delete("/api/v1/datasets/t/settings/reason-query")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (rows, reasoning, _) = get("").await;
    assert_eq!(rows, [x, z]);
    assert_eq!(reasoning, None);
    assert!(get_json(&app, "/api/v1/datasets/t/settings/reason-query").await["default"].is_null());
}

#[tokio::test]
async fn entailment_diff_route_is_read_only_and_serializes_complete_formats() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:Manager rdfs:subClassOf ex:Employee .");
    let from = st.get("t").unwrap().store.snapshot().commit;
    load(&st, "t", "ex:alice a ex:Manager .");
    let head = st.get("t").unwrap().store.snapshot().commit;
    let app = router(st.clone());
    let path = format!("/api/v1/datasets/t/reasoning/diff?from={from}&to=head&profile=rdfs-simple");
    let value = get_json(&app, &path).await;
    assert_eq!(value["added"], 1);
    assert_eq!(value["removed"], 0);
    for media in ["application/trig", "application/rdf-patch"] {
        let response = send(
            &app,
            Request::get(&path)
                .header(header::ACCEPT, media)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        assert!(response.text().contains("http://ex.org/Employee"));
    }
    assert_eq!(st.get("t").unwrap().store.snapshot().commit, head);
}

#[tokio::test]
async fn justification_route_returns_minimal_class_support_and_capped_search() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:CatDog rdfs:subClassOf ex:Cat, ex:Dog . ex:Cat owl:disjointWith ex:Dog .",
    );
    let head = st.get("t").unwrap().store.snapshot().commit;
    let app = router(st.clone());
    let response = post_json(
        &app,
        "/api/v1/datasets/t/reasoning/justify",
        r#"{"class":"http://ex.org/CatDog","profile":"owl-rl"}"#,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let value = response.json();
    assert_eq!(value["results"][0]["holds"], true);
    assert_eq!(
        value["results"][0]["justifications"][0]["facts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let response = post_json(
        &app,
        "/api/v1/datasets/t/reasoning/justify",
        r#"{"class":"http://ex.org/CatDog","profile":"owl-rl","maxChecks":1}"#,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.json()["complete"], false);
    assert_eq!(st.get("t").unwrap().store.snapshot().commit, head);
}

#[tokio::test]
async fn diagnostics_justify_adds_one_minimal_support_per_finding() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:Cat owl:disjointWith ex:Dog . ex:tom a ex:Cat, ex:Dog .",
    );
    let app = router(st.clone());
    let report = get_json(
        &app,
        "/api/v1/datasets/t/reasoning/diagnostics?justify=true&checks=disjoint-classes",
    )
    .await;
    assert_eq!(
        report["findings"][0]["justification"]["facts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(report["justificationsComplete"], true);
    let response = send(
        &app,
        Request::get("/api/v1/datasets/t/reasoning/diagnostics?justify=true&checks=disjoint-classes&format=turtle")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert!(
        response
            .text()
            .contains("urn:x-sparkles:JustificationReport")
    );
}

#[tokio::test]
async fn write_preview_entailments_use_the_complete_candidate_when_changes_are_unlisted() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:Manager rdfs:subClassOf ex:Employee .");
    let head = st.get("t").unwrap().store.snapshot().commit;
    let app = router(st.clone());
    let response = send(
        &app,
        Request::post("/t/update?dryRun=true&entailments=true&changes=0&profile=rdfs-simple")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(
                "INSERT DATA {<http://ex.org/alice> a <http://ex.org/Manager>}",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let value = response.json();
    assert_eq!(value["committed"], false);
    assert!(value.get("changes").is_none());
    assert_eq!(value["entailments"]["added"], 1, "{value}");
    assert_eq!(value["entailments"]["removed"], 0);
    assert_eq!(st.get("t").unwrap().store.snapshot().commit, head);
    let response = send(
        &app,
        Request::post("/t/update?entailments=true&profile=rdfs-simple")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("INSERT DATA {<urn:wrong> <urn:p> <urn:o>}"))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert_eq!(st.get("t").unwrap().store.snapshot().commit, head);
}

#[tokio::test]
async fn support_patch_preview_keeps_inherited_blank_identity_and_only_applies_to_new_branch() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:Manager rdfs:subClassOf ex:Employee . _:person a ex:Manager .",
    );
    let ds = st.get("t").unwrap();
    let snapshot = ds.store.snapshot();
    let source_head = snapshot.commit;
    let mut fact = None;
    snapshot
        .for_each_quad(|ids| {
            let quad = snapshot.quad_to_terms(ids).unwrap();
            if matches!(&quad.subject, oxrdf::NamedOrBlankNode::BlankNode(_)) {
                fact = Some(quad);
            }
            Ok(())
        })
        .unwrap();
    let app = router(st.clone());
    let created = post_json(
        &app,
        "/api/v1/datasets/t/branches",
        &serde_json::json!({"name":"support-removal","from":"main","at":format!("commit:{source_head}")})
            .to_string(),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let branch = created.json();
    let mut writer = sparkles::patch::PatchWriter::new(Vec::new(), false);
    let id = branch["id"].as_str().unwrap().parse().unwrap();
    writer
        .header(
            "prev",
            &sparkles::patch::commit_iri(id, branch["head"].as_u64().unwrap()),
        )
        .unwrap();
    writer.begin().unwrap();
    writer
        .change(sparkles::store::DiffOp::Remove, &fact.unwrap())
        .unwrap();
    writer.commit().unwrap();
    let patch = writer.into_inner();
    let response = send(
        &app,
        Request::post(
            "/t@support-removal/patch?dryRun=true&entailments=true&changes=1&profile=rdfs-simple",
        )
        .header(header::CONTENT_TYPE, sparkles::patch::MEDIA_TYPE)
        .body(Body::from(patch.clone()))
        .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let preview = response.json();
    assert_eq!(preview["changes"]["total"], 1, "{preview}");
    assert_eq!(preview["entailments"]["removed"], 1, "{preview}");
    assert_eq!(ds.store.snapshot().commit, source_head);
    let response = send(
        &app,
        Request::post("/t@support-removal/patch?receipt=true")
            .header(header::CONTENT_TYPE, sparkles::patch::MEDIA_TYPE)
            .body(Body::from(patch))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(ds.store.snapshot().commit, source_head);
    assert_eq!(ds.store.snapshot().len(), 2);
    let branch = st.branch_dataset(&ds, "support-removal").unwrap();
    assert_eq!(branch.store.snapshot().len(), 1);
}

#[tokio::test]
async fn merge_entailments_compare_the_merged_candidate_and_preserve_divergent_target_facts() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:Manager rdfs:subClassOf ex:Employee .");
    let ds = st.get("t").unwrap();
    ds.dataset
        .create_branch("feature", &Default::default())
        .unwrap();
    ds.dataset
        .branch("feature")
        .unwrap()
        .update("INSERT DATA {<http://ex.org/alice> a <http://ex.org/Manager>}")
        .unwrap();
    load(&st, "t", "ex:bob a ex:Manager .");
    let main_head = ds.store.snapshot().commit;
    let branch = ds.dataset.branch("feature").unwrap();
    let feature_head = branch.store().snapshot().commit;
    let app = router(st.clone());
    let report = post_json(&app,"/api/v1/datasets/t/merge",r#"{"source": "feature", "target": "main", "entailments": true, "profile": "rdfs-simple", "dryRun": true}"#).await.json();
    assert_eq!(report["entailments"]["added"], 1, "{report}");
    assert_eq!(report["entailments"]["removed"], 0, "{report}");
    let response = post_json(&app,"/api/v1/datasets/t/merge",r#"{"source":"feature","target":"main","dryRun":true,"entailments":true,"profile":"rdfs-simple","changes":0}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(
        response.json()["entailments"]["added"],
        1,
        "{}",
        response.text()
    );
    assert_eq!(response.json()["entailments"]["removed"], 0);
    assert_eq!(ds.store.snapshot().commit, main_head);
    assert_eq!(branch.store().snapshot().commit, feature_head);
}

#[tokio::test]
async fn unchanged_merge_has_zero_entailments_without_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:Manager rdfs:subClassOf ex:Employee . ex:alice a ex:Manager .",
    );
    let ds = st.get("t").unwrap();
    ds.dataset
        .create_branch("feature", &Default::default())
        .unwrap();
    let head = ds.store.snapshot().commit;
    let app = router(st.clone());
    let report = post_json(
        &app,
        "/api/v1/datasets/t/merge",
        r#"{"source": "feature", "entailments": true, "profile": "rdfs-simple", "dryRun": true}"#,
    )
    .await
    .json();
    assert_eq!(report["upToDate"], true, "{report}");
    assert_eq!(report["entailments"]["added"], 0, "{report}");
    assert_eq!(report["entailments"]["removed"], 0);
    assert_eq!(ds.store.snapshot().commit, head);
}

#[tokio::test]
async fn merge_conflicts_leave_entailments_unknown_until_a_complete_candidate_is_selected() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:p rdfs:range ex:C . ex:item ex:p ex:a .");
    let ds = st.get("t").unwrap();
    ds.dataset
        .create_branch("feature", &Default::default())
        .unwrap();
    let app = router(st.clone());
    update(
        &app,
        "t@feature",
        "DELETE {ex:item ex:p ?old} INSERT {ex:item ex:p ex:b} WHERE {ex:item ex:p ?old}",
    )
    .await;
    update(
        &app,
        "t",
        "DELETE {ex:item ex:p ?old} INSERT {ex:item ex:p ex:c} WHERE {ex:item ex:p ?old}",
    )
    .await;
    let head = ds.store.snapshot().commit;
    let unresolved = post_json(
        &app,
        "/api/v1/datasets/t/merge",
        r#"{"source": "feature", "entailments": true, "profile": "rdfs-simple", "dryRun": true}"#,
    )
    .await
    .json();
    assert!(unresolved["entailments"].is_null(), "{unresolved}");
    assert!(
        unresolved["entailmentsUnavailable"]
            .as_str()
            .unwrap()
            .contains("conflict")
    );
    let ours = post_json(&app,"/api/v1/datasets/t/merge",r#"{"source": "feature", "entailments": true, "profile": "rdfs-simple", "onConflict": "ours", "dryRun": true}"#).await.json();
    assert_eq!(ours["entailments"]["added"], 0, "{ours}");
    assert_eq!(ours["entailments"]["removed"], 0);
    let theirs = post_json(&app,"/api/v1/datasets/t/merge",r#"{"source": "feature", "entailments": true, "profile": "rdfs-simple", "onConflict": "theirs", "dryRun": true}"#).await.json();
    assert_eq!(theirs["entailments"]["added"], 1, "{theirs}");
    assert_eq!(theirs["entailments"]["removed"], 1);
    assert_eq!(ds.store.snapshot().commit, head);
}

#[tokio::test]
async fn replay_preview_entailments_cover_every_source_commit() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:Manager rdfs:subClassOf ex:Employee .");
    let ds = st.get("t").unwrap();
    ds.dataset
        .create_branch("feature", &Default::default())
        .unwrap();
    let app = router(st.clone());
    update(&app, "t@feature", "INSERT DATA {ex:alice a ex:Manager}").await;
    update(&app, "t@feature", "INSERT DATA {ex:bob a ex:Manager}").await;
    let head = ds.store.snapshot().commit;
    let response=post_json(&app,"/api/v1/datasets/t/merge",r#"{"source":"feature","ff":"replay","dryRun":true,"entailments":true,"profile":"rdfs-simple"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let report = response.json();
    assert_eq!(report["entailments"]["added"], 2, "{report}");
    assert_eq!(report["entailments"]["removed"], 0);
    assert_eq!(ds.store.snapshot().commit, head);
}

#[tokio::test]
async fn review_adapters_diagnostics_honor_the_shared_support_check_budget() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:Cat owl:disjointWith ex:Dog . ex:tom a ex:Cat, ex:Dog .",
    );
    let app = router(st);
    let report = get_json(
        &app,
        "/api/v1/datasets/t/reasoning/diagnostics?justify=true&checks=disjoint-classes&maxChecks=1",
    )
    .await;
    assert_eq!(report["justificationsComplete"], false, "{report}");
    assert!(
        report["justificationChecks"].as_u64().unwrap() <= 1,
        "{report}"
    );
}

#[tokio::test]
async fn review_adapters_diagnostics_reject_invalid_support_check_budgets() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    let app = router(st);
    for limit in ["0", "100001", "bad", "-1"] {
        let response = send(
            &app,
            Request::get(format!(
                "/api/v1/datasets/t/reasoning/diagnostics?justify=true&maxChecks={limit}"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await;
        assert_eq!(
            response.status,
            StatusCode::BAD_REQUEST,
            "{limit}: {}",
            response.text()
        );
    }
}

#[tokio::test]
async fn review_adapters_justified_diagnostics_enforce_json_and_turtle_byte_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = open(dir.path(), None, false);
    Arc::get_mut(&mut st).unwrap().limits.max_result_bytes = Some(1);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "ex:Cat owl:disjointWith ex:Dog . ex:tom a ex:Cat, ex:Dog .",
    );
    let app = router(st);
    for format in ["json", "turtle"] {
        let response = send(
            &app,
            Request::get(format!(
                "/api/v1/datasets/t/reasoning/diagnostics?justify=true&checks=disjoint-classes&format={format}"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await;
        assert_eq!(
            response.status,
            StatusCode::INSUFFICIENT_STORAGE,
            "{format}: {}",
            response.text()
        );
        assert_eq!(response.json()["budget"], "result-bytes");
    }
}

#[tokio::test]
async fn review_adapters_streamed_patch_starts_the_analysis_clock_after_its_body() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = open(dir.path(), None, false);
    Arc::get_mut(&mut st).unwrap().limits.max_timeout = Some(Duration::from_millis(500));
    Arc::get_mut(&mut st).unwrap().default_timeout = Duration::from_millis(500);
    st.create("t", DbType::Persistent).unwrap();
    let app = router(st.clone());
    let body = Body::from_stream(futures_util::stream::once(async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(
            b"TX .\nA <urn:s> <urn:p> <urn:o> .\nTC .\n",
        ))
    }));
    let response = send(
        &app,
        Request::post("/t/patch?dryRun=true&entailments=true&profile=rules&rules=")
            .header(header::CONTENT_TYPE, "application/rdf-patch")
            .body(body)
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.json()["wouldCommit"], true);
    assert_eq!(response.json()["entailments"]["added"], 0);
    assert_eq!(st.get("t").unwrap().store.snapshot().commit, 0);
}

/// A Fuseki configuration in the hybrid rule mode sets `auto` with the reasoner's rules,
/// so a query derives on demand while no materialization is there: before the first one
/// ends, or after it is gone (spec G08 §5.5).
#[tokio::test(flavor = "multi_thread")]
async fn a_hybrid_configuration_derives_before_a_materialization() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("h", DbType::Persistent).unwrap();
    load(&st, "h", "ex:a ex:p ex:b .");
    let rules = dir.path().join("sym.rules");
    std::fs::write(
        &rules,
        "[sym: (?a <http://ex.org/p> ?b) -> (?b <http://ex.org/p> ?a)]",
    )
    .unwrap();
    let add = sparkles_runtime::fuseki_config::ServeAdditions {
        reason: vec![(
            "h".into(),
            sparkles_runtime::fuseki_config::convert::Reasoning {
                query_default: Some("auto"),
                ..Default::default()
            },
            Some(rules),
        )],
        ..Default::default()
    };
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        sparkles_runtime::fuseki_config::start(
            &st2,
            &add,
            &sparkles_runtime::startup::StopFlag::unset(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    // the setting holds the rules before the materialization ends
    let setting = st.get("h").unwrap().dataset.query_reasoning().unwrap();
    assert_eq!(setting.default.as_deref(), Some("auto"));
    assert_eq!(setting.profile.as_deref(), Some("rules"));
    assert!(setting.rules.as_deref().unwrap().contains("sym"));
    wait_tasks(&st).await;
    // with the materialization gone, the default mode derives on demand
    let app = router(st.clone());
    let r = send(
        &app,
        Request::delete("/api/v1/datasets/h/reasoning")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let q = "ASK { <http://ex.org/b> <http://ex.org/p> <http://ex.org/a> }";
    let (r, h) = send_h(
        &app,
        Request::get(format!(
            "/h/sparql?query={}",
            form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        ))
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["boolean"], true, "{}", r.text());
    let hdr = h["sparkles-reasoning"].to_str().unwrap();
    assert!(hdr.starts_with("auto; derived="), "{hdr}");
}

/// OWL 2 QL rewriting over HTTP (spec F17 §7, A8): the setting takes the `owl-ql` profile,
/// its `GET` lists the axioms outside the profile, a query is rewritten against the
/// ontology, and a materialization refuses the profile.
#[tokio::test]
async fn owl_ql_rewriting_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("q", DbType::Persistent).unwrap();
    load(
        &st,
        "q",
        "ex:Professor a owl:Class . ex:teaches a owl:ObjectProperty . \
         ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
         owl:someValuesFrom owl:Thing ] . \
         ex:knows a owl:ObjectProperty , owl:TransitiveProperty . \
         ex:ann a ex:Professor .",
    );
    let app = router(st.clone());
    let r = send(
        &app,
        Request::put("/api/v1/datasets/q/settings/reason-query")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"default":"demand","profile":"owl-ql"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let check = &r.json()["owlQl"];
    assert_eq!(check["outsideCount"], 1, "{check}");
    assert!(check["axioms"].as_u64().unwrap() >= 1, "{check}");
    // the commit whose ontology was checked, and the triples of undeclared terms it read
    assert!(check["checkedAt"].as_u64().is_some(), "{check}");
    assert_eq!(check["untyped"], 0, "{check}");
    let ask = |q: &str| {
        let app = app.clone();
        let uri = format!(
            "/q/sparql?query={}",
            form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        );
        async move {
            let (r, h) = send_h(
                &app,
                Request::get(uri)
                    .header(header::ACCEPT, "application/sparql-results+json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            (r.json(), h)
        }
    };
    let (body, h) = ask("ASK { <http://ex.org/ann> <http://ex.org/teaches> ?c }").await;
    assert_eq!(body["boolean"], true, "{body}");
    assert!(
        h.get("sparkles-reasoning").is_some_and(|v| v
            .to_str()
            .unwrap()
            .starts_with("demand; derived=0; tables=0")),
        "{h:?}"
    );
    let (body, _) = ask("SELECT ?c { <http://ex.org/ann> <http://ex.org/teaches> ?c }").await;
    assert_eq!(
        body["results"]["bindings"].as_array().unwrap().len(),
        0,
        "{body}"
    );
    let r = post_json(
        &app,
        "/api/v1/datasets/q/reasoning",
        r#"{"profile":"owl-ql"}"#,
    )
    .await;
    assert!(r.status.is_client_error(), "{} {}", r.status, r.text());
}

#[tokio::test]
async fn named_reversal_schedules_one_rerun_and_auto_uses_the_requested_commit() {
    use sparkles_runtime::reasoning::auto_reason_tick;
    let dir = tempfile::tempdir().unwrap();
    let st = open(
        dir.path(),
        Some(AutoReason::new(Duration::from_secs(5), None)),
        false,
    );
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:x a ex:C .");
    let app = router(st.clone());
    update(&app, "t", "INSERT DATA { GRAPH ex:onto { ex:C <http://www.w3.org/2000/01/rdf-schema#subClassOf> ex:B } }").await;
    let response = post_json(
        &app,
        "/api/v1/datasets/t/reasoning",
        r#"{"profile":"rdfs","ontologyGraphs":["http://ex.org/onto"]}"#,
    )
    .await;
    assert_eq!(response.status, StatusCode::ACCEPTED);
    wait_tasks(&st).await;
    let n = st.get("t").unwrap().store.head_commit().seq;
    // The scheduler is the first observer after both commits.
    update(&app, "t", "INSERT DATA { GRAPH ex:onto { ex:y a ex:C } }").await;
    update(&app, "t", "DELETE DATA { GRAPH ex:onto { ex:y a ex:C } }").await;
    let now = Instant::now();
    auto_reason_tick(&st, now);
    let status = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert!(status["auto"]["scheduledAt"].is_string(), "{status}");
    assert_eq!(status["stale"], true);
    assert_eq!(status["commitsSince"], 2);
    assert_eq!(
        get_json(&app, "/$/datasets/t").await["reasoning"]["stale"],
        true
    );
    assert_eq!(
        b_instances(&app, "t").await.1.as_deref(),
        Some("stale; commits-since=2")
    );

    let query = |at: u64| {
        let app = app.clone();
        async move {
            let (response, headers) = send_h(
                &app,
                Request::post(format!("/t/sparql?reasoning=auto&at=commit:{at}"))
                    .header(header::CONTENT_TYPE, "application/sparql-query")
                    .body(Body::from(
                        "SELECT ?s { ?s a <http://ex.org/B> } ORDER BY ?s",
                    ))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status, StatusCode::OK, "{}", response.text());
            let count = response.json()["results"]["bindings"]
                .as_array()
                .unwrap()
                .len();
            (count, headers)
        }
    };
    // The restored contents at the head still require derivation. Reading
    // backwards through the edit must not change that decision.
    let (count, h) = query(n + 2).await;
    assert_eq!(count, 1);
    assert!(h.contains_key("sparkles-reasoning"));
    assert!(!h.contains_key("sparkles-inferences"));
    let (count, h) = query(n + 1).await;
    assert_eq!(count, 2);
    assert!(h.contains_key("sparkles-reasoning"));
    assert!(!h.contains_key("sparkles-inferences"));
    let (count, h) = query(n).await;
    assert_eq!(count, 1);
    assert!(!h.contains_key("sparkles-reasoning"));
    assert!(!h.contains_key("sparkles-inferences"));
    let (count, h) = query(n + 2).await;
    assert_eq!(count, 1);
    assert!(h.contains_key("sparkles-reasoning"));
    assert!(!h.contains_key("sparkles-inferences"));
    let response = send(
        &app,
        Request::put("/api/v1/datasets/t/settings/reason-query")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"default":"auto","stale":"allow"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let (count, h) = query(n + 1).await;
    assert_eq!(count, 1);
    assert_eq!(h["sparkles-inferences"], "stale");
    assert_eq!(
        b_instances(&app, "t").await.1.as_deref(),
        Some("stale; commits-since=2")
    );
    assert_eq!(st.tasks.lock().len(), 1);
    auto_reason_tick(&st, now + Duration::from_secs(6));
    wait_tasks(&st).await;
    assert_eq!(st.tasks.lock().len(), 2);
    assert!(last_task(&st).1.starts_with("auto: "));
    let status = get_json(&app, "/api/v1/datasets/t/reasoning").await;
    assert_eq!(status["stale"], false);
    assert_eq!(status["commitsSince"], 0);
    assert_eq!(status["commit"], n + 2);
}

// Each opened dataset has its own key. Remove the one-shot change before
// running it on the requested side of the Auto decision.
enum ReadChange {
    Adopt(std::path::PathBuf),
    Promote,
    Follow(uuid::Uuid),
    Reload,
    /// Replace the materialization with one of an empty dataset.
    RunEmpty,
    /// Keep a publisher of the record waiting until the test sends to the channel. The
    /// second channel says whether it did so in time.
    Publish(std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<bool>),
}

static READ_CHANGES: parking_lot::Mutex<std::collections::BTreeMap<(u64, bool), ReadChange>> =
    parking_lot::Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn change_on_read(ds: &sparkles_runtime::state::Dataset, decided: bool) {
    let change = READ_CHANGES.lock().remove(&(ds.open_id, decided));
    match change {
        Some(ReadChange::Adopt(stage)) => {
            ds.dataset.adopt_generation(&stage).unwrap();
        }
        Some(ReadChange::Promote) => {
            ds.dataset.promote().unwrap();
        }
        Some(ReadChange::Follow(id)) => {
            let fork = sparkles::replication::LineageEntry {
                id: ds.store.dataset_id(),
                end: ds.store.snapshot().commit,
                promoted_ms: 1,
            };
            ds.store.adopt_lineage(id, &[fork]).unwrap();
        }
        Some(ReadChange::Reload) => ds.dataset.reload_followed_settings().unwrap(),
        Some(ReadChange::RunEmpty) => {
            ds.dataset.update("CLEAR ALL").unwrap();
            // full RDFS infers its axioms even from no data
            let request = sparkles::reasoning::ReasonRequest {
                profile: sparkles_reasoner::Profile::RdfsSimple,
                ..Default::default()
            };
            let record = ds.dataset.reasoning().run(&request).unwrap().record;
            assert_eq!(record.inferred, 0);
        }
        Some(ReadChange::Publish(release, released)) => {
            let record = ds.dataset.reasoning_record();
            let (held, holds) = std::sync::mpsc::channel();
            let dataset = ds.dataset.clone();
            std::thread::spawn(move || {
                let guard = dataset.state().read_reasoning();
                held.send(()).unwrap();
                // the limit ends a read that waits for the publisher
                let in_time = release.recv_timeout(Duration::from_secs(10)).is_ok();
                drop(guard);
                let _ = released.send(in_time);
            });
            holds.recv().unwrap();
            let dataset = ds.dataset.clone();
            std::thread::spawn(move || dataset.state().set_reasoning(record).unwrap());
            let began = Instant::now();
            while ds.try_with_reasoning(|_| ()).is_some() {
                assert!(began.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
        }
        None => {}
    }
}

async fn live_auto_across_adoption(execution: &str, decided: bool) {
    use sparkles::reasoning::reasoner::{GraphRef, Inputs};
    use sparkles::reasoning::{QuerySetting, ReasonRequest};
    use sparkles::replication::{PrimaryRef, Role};

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    let upstream = dir.path().join("upstream");
    let stage = dir.path().join("stage");
    let n = {
        let ds = sparkles::Dataset::open(&local).unwrap();
        ds.update("INSERT DATA { <http://ex.org/x> a <http://ex.org/C> .
            GRAPH <urn:onto> { <http://ex.org/C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/B> } }").unwrap();
        let record = ds
            .reasoning()
            .run(&ReasonRequest {
                inputs: Inputs {
                    ontology_graphs: vec![GraphRef::Named("urn:onto".into())],
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap()
            .record;
        ds.set_query_reasoning(Some(QuerySetting {
            stale: Some("allow".into()),
            ..Default::default()
        }))
        .unwrap();
        record.commit.unwrap()
    };
    copy_dir(&local, &upstream);
    let primary = sparkles::Dataset::open(&upstream).unwrap();
    let state = open(&dir.path().join("server"), None, false);
    let ds = state.attach("t", DbType::Persistent, Some(&local)).unwrap();
    let add = "INSERT DATA { GRAPH <urn:onto> { <http://ex.org/y> a <http://ex.org/C> } }";
    let other = "INSERT DATA { GRAPH <urn:other> { <http://ex.org/y> a <http://ex.org/C> } }";
    primary.update(if decided { add } else { other }).unwrap();
    ds.dataset
        .update(if decided { other } else { add })
        .unwrap();
    ds.store.flush_change_log().unwrap();
    ds.dataset
        .set_role(Role::Replica {
            primary: PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "t".into(),
            },
        })
        .unwrap();
    let capture = primary.store().replication_capture("i17-live").unwrap();
    for file in &capture.files {
        let dest = stage.join(&file.path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let mut bytes = vec![0; file.len as usize];
        let mut offset = 0;
        while offset < bytes.len() {
            let len = file.read_at(offset as u64, &mut bytes[offset..]).unwrap();
            assert_ne!(len, 0);
            offset += len;
        }
        std::fs::write(dest, bytes).unwrap();
    }
    drop(capture);
    let app = router(state);
    let read = || async {
        let (response, headers) = send_h(
            &app,
            Request::post(format!(
                "/t/sparql?reasoning=auto&execution={execution}&nocache=true"
            ))
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::from(
                "SELECT ?s { ?s a <http://ex.org/B> } ORDER BY ?s",
            ))
            .unwrap(),
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        assert_eq!(commit_header(&headers), n + 1);
        assert!(!headers.contains_key("sparkles-at"));
        assert!(!headers.contains_key("sparkles-reasoning"));
        let answer = response.json();
        let rows = answer["results"]["bindings"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["s"]["value"], "http://ex.org/x");
        headers
            .get("sparkles-inferences")
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let before = ds.store.snapshot();
    let stale = Some("stale; commits-since=1");
    assert_eq!(read().await.as_deref(), if decided { None } else { stale });
    READ_CHANGES
        .lock()
        .insert((ds.open_id, decided), ReadChange::Adopt(stage));
    let retained = read().await;
    let replacement = ds.store.snapshot();
    assert_eq!(before.commit, replacement.commit);
    assert_ne!(before.generation.uid, replacement.generation.uid);
    assert_eq!(
        ds.dataset.reasoning().freshness_at(n + 1).unwrap().stale,
        Some(decided)
    );
    assert_eq!(read().await.as_deref(), if decided { stale } else { None });
    assert_eq!(retained.as_deref(), if decided { None } else { stale });
}

#[tokio::test]
async fn auto_warns_for_a_superseded_live_pin() {
    live_auto_across_adoption("auto", false).await;
}

#[tokio::test]
async fn streaming_auto_warns_for_a_superseded_live_pin() {
    live_auto_across_adoption("streaming", false).await;
}

#[tokio::test]
async fn fresh_auto_does_not_inherit_a_later_replacements_warning() {
    live_auto_across_adoption("auto", true).await;
}

#[tokio::test]
async fn fresh_streaming_auto_does_not_inherit_a_later_replacements_warning() {
    live_auto_across_adoption("streaming", true).await;
}

// The materialization contains x. Derivation would also return y.
fn warning_fixture() -> (
    tempfile::TempDir,
    Arc<sparkles_runtime::state::Dataset>,
    Router,
) {
    let dir = tempfile::tempdir().unwrap();
    let state = open(dir.path(), None, false);
    let ds = state.create("t", DbType::Persistent).unwrap();
    load(&state, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    ds.dataset
        .reasoning()
        .run(&sparkles::reasoning::ReasonRequest::default())
        .unwrap();
    ds.dataset
        .set_query_reasoning(Some(sparkles::reasoning::QuerySetting {
            stale: Some("allow".into()),
            ..Default::default()
        }))
        .unwrap();
    ds.dataset
        .update("INSERT DATA { <http://ex.org/y> a <http://ex.org/C> }")
        .unwrap();
    (dir, ds, router(state))
}

async fn auto_warning(app: &Router, execution: &str) -> Option<String> {
    let (response, headers) = send_h(
        app,
        Request::post(format!(
            "/t/sparql?execution={execution}&reasoning=auto&nocache=true"
        ))
        .header(header::CONTENT_TYPE, "application/sparql-query")
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::from(
            "SELECT ?s { ?s a <http://ex.org/B> } ORDER BY ?s",
        ))
        .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert!(!headers.contains_key("sparkles-at"));
    assert!(!headers.contains_key("sparkles-reasoning"));
    let body = response.json();
    let rows = body["results"]["bindings"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["s"]["value"], "http://ex.org/x");
    headers
        .get("sparkles-inferences")
        .map(|h| h.to_str().unwrap().to_owned())
}

async fn check_unknown_auto(execution: &str, foreign: bool) {
    let (_dir, ds, app) = warning_fixture();
    let mut record = ds.dataset.reasoning_record().unwrap();
    if foreign {
        record.dataset_id = Some("00000000-0000-4000-8000-000000000000".into());
    } else {
        record.commit = None;
        record.position_source = None;
        record.dataset_id = None;
    }
    ds.set_reasoning(Some(record)).unwrap();
    assert_eq!(
        ds.dataset
            .reasoning()
            .freshness_at(ds.store.snapshot().commit)
            .unwrap()
            .stale,
        None
    );
    assert_eq!(b_instances(&app, "t").await.1.as_deref(), Some("unknown"));
    assert_eq!(
        auto_warning(&app, execution).await.as_deref(),
        Some("unknown")
    );
}

#[tokio::test]
async fn auto_reports_unknown_for_a_legacy_record() {
    check_unknown_auto("auto", false).await;
}

#[tokio::test]
async fn streaming_auto_reports_unknown_for_a_legacy_record() {
    check_unknown_auto("streaming", false).await;
}

#[tokio::test]
async fn auto_reports_unknown_for_a_foreign_record() {
    check_unknown_auto("auto", true).await;
}

#[tokio::test]
async fn streaming_auto_reports_unknown_for_a_foreign_record() {
    check_unknown_auto("streaming", true).await;
}

async fn check_live_reload(execution: &str) {
    let (_dir, ds, app) = warning_fixture();
    // A rerun can record this head without changing the materialized facts.
    ds.dataset
        .update("DELETE DATA { <http://ex.org/y> a <http://ex.org/C> }")
        .unwrap();
    let head = ds.store.snapshot().commit;
    let mut record = ds.dataset.reasoning_record().unwrap();
    assert_eq!(record.commit, Some(head - 2));
    assert_eq!(
        auto_warning(&app, execution).await.as_deref(),
        Some("stale; commits-since=2")
    );
    record.commit = Some(head);
    sparkles::reasoning::write_record(ds.store.root().unwrap(), Some(&record)).unwrap();
    READ_CHANGES
        .lock()
        .insert((ds.open_id, true), ReadChange::Reload);
    let warning = auto_warning(&app, execution).await;
    assert_eq!(ds.dataset.reasoning_record().unwrap().commit, Some(head));
    assert_eq!(auto_warning(&app, execution).await, None);
    assert_eq!(warning.as_deref(), Some("stale"));
}

#[tokio::test]
async fn auto_omits_the_followed_replacements_count() {
    check_live_reload("auto").await;
}

#[tokio::test]
async fn streaming_auto_omits_the_followed_replacements_count() {
    check_live_reload("streaming").await;
}

/// The answer of `read` while a publisher waits for the record from the executor's
/// decision on. It fails when the read waits too.
async fn beside_a_publisher<T>(
    ds: &sparkles_runtime::state::Dataset,
    read: impl Future<Output = T>,
) -> T {
    let (release, wait) = std::sync::mpsc::channel();
    let (done, released) = std::sync::mpsc::channel();
    READ_CHANGES
        .lock()
        .insert((ds.open_id, true), ReadChange::Publish(wait, done));
    let answer = read.await;
    let _ = release.send(());
    assert!(released.recv().unwrap(), "the read waited");
    answer
}

/// The evidence and freshness in the receipt of an `auto` query, and its
/// `Sparkles-Inferences` header, which a read without a receipt has too.
async fn auto_evidence(
    app: &Router,
    execution: &str,
    receipt: bool,
    query: &'static str,
) -> (Option<(String, String)>, Option<String>) {
    let uri =
        format!("/t/sparql?receipt={receipt}&nocache=true&execution={execution}&reasoning=auto");
    let request = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/sparql-query")
        .header(header::ACCEPT, "application/sparql-results+json")
        .body(Body::from(query))
        .unwrap();
    let (response, headers) = send_h(app, request).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let text = |name: &str| headers.get(name).map(|v| v.to_str().unwrap().to_owned());
    let evidence = text("sparkles-read-receipt").map(|json| {
        let receipt: serde_json::Value = serde_json::from_str(&json).unwrap();
        let member = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
        (
            member(&receipt["evidenceSource"]),
            member(&receipt["effectiveReasoning"]["freshness"]),
        )
    });
    assert_eq!(evidence.is_some(), receipt);
    (evidence, text("sparkles-inferences"))
}

/// The executor derives and decides nothing on the inferred graph that the query names, so
/// its freshness comes from the record, or is unknown while a publisher holds that.
#[tokio::test]
async fn a_deriving_auto_read_of_the_inferred_graph_does_not_wait() {
    const QUERY: &str = "ASK { ?s a <http://ex.org/B>
        GRAPH <urn:x-sparkles:inferred> { ?s a <http://ex.org/B> } }";
    for execution in ["auto", "streaming"] {
        for receipt in [true, false] {
            let (_dir, ds, app) = warning_fixture();
            ds.dataset.set_query_reasoning(None).unwrap();
            let expect =
                |freshness: &str| receipt.then(|| ("mixed".to_owned(), freshness.to_owned()));
            let (evidence, header) = auto_evidence(&app, execution, receipt, QUERY).await;
            assert_eq!(evidence, expect("stale"));
            assert_eq!(header.as_deref(), Some("stale; commits-since=1"));
            let read = auto_evidence(&app, execution, receipt, QUERY);
            let (evidence, header) = beside_a_publisher(&ds, read).await;
            assert_eq!(evidence, expect("unknown"));
            assert_eq!(header.as_deref(), Some("unknown"));
        }
    }
}

/// The executor found a stale run that inferred nothing. No quad shows it, and the read
/// says so without the record.
#[tokio::test]
async fn a_publisher_does_not_hide_a_stale_empty_run() {
    const QUERY: &str = "ASK { ?s a <http://ex.org/C> }";
    for execution in ["auto", "streaming"] {
        for receipt in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let state = open(dir.path(), None, false);
            let ds = state.create("t", DbType::Persistent).unwrap();
            load(&state, "t", "ex:x a ex:C .");
            let request = sparkles::reasoning::ReasonRequest {
                profile: sparkles_reasoner::Profile::RdfsSimple,
                ..Default::default()
            };
            let record = ds.dataset.reasoning().run(&request).unwrap().record;
            assert_eq!(record.inferred, 0);
            ds.dataset
                .set_query_reasoning(Some(sparkles::reasoning::QuerySetting {
                    stale: Some("allow".into()),
                    ..Default::default()
                }))
                .unwrap();
            load(&state, "t", "ex:y a ex:C .");
            let app = router(state);
            let expected = receipt.then(|| ("materialized".to_owned(), "stale".to_owned()));
            let (evidence, header) = auto_evidence(&app, execution, receipt, QUERY).await;
            assert_eq!(evidence, expected);
            assert_eq!(header.as_deref(), Some("stale; commits-since=1"));
            let read = auto_evidence(&app, execution, receipt, QUERY);
            let (evidence, header) = beside_a_publisher(&ds, read).await;
            assert_eq!(evidence, expected);
            assert_eq!(header.as_deref(), Some("stale"));
        }
    }
}

/// The record of a run that inferred nothing is evidence for a past state only when the
/// record tells that the run ended by then. The live state is later than any run.
#[tokio::test]
async fn an_unplaced_empty_run_is_no_evidence_for_a_past_auto_read() {
    const QUERY: &str = "ASK { ?s a <http://ex.org/C> }";
    for execution in ["auto", "streaming"] {
        for receipt in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let state = open(dir.path(), None, false);
            let ds = state.create("t", DbType::Persistent).unwrap();
            load(&state, "t", "ex:x a ex:C .");
            let request = sparkles::reasoning::ReasonRequest {
                profile: sparkles_reasoner::Profile::RdfsSimple,
                ..Default::default()
            };
            let placed = ds.dataset.reasoning().run(&request).unwrap().record;
            assert_eq!(placed.inferred, 0);
            ds.dataset
                .set_query_reasoning(Some(sparkles::reasoning::QuerySetting {
                    stale: Some("allow".into()),
                    ..Default::default()
                }))
                .unwrap();
            load(&state, "t", "ex:y a ex:C .");
            let past = ds.store.snapshot().commit;
            load(&state, "t", "ex:z a ex:C .");
            let app = router(state);
            let past = format!("{execution}&at=commit:{past}");
            let expect = |evidence: &str, freshness: &str| {
                receipt.then(|| (evidence.to_owned(), freshness.to_owned()))
            };

            let (evidence, header) = auto_evidence(&app, &past, receipt, QUERY).await;
            assert_eq!(evidence, expect("materialized", "stale"));
            assert_eq!(header.as_deref(), Some("stale"));

            let mut legacy = placed.clone();
            legacy.commit = None;
            legacy.position_source = None;
            legacy.dataset_id = None;
            let mut foreign = placed;
            foreign.dataset_id = Some("00000000-0000-4000-8000-000000000000".into());
            for unplaced in [legacy, foreign] {
                ds.set_reasoning(Some(unplaced)).unwrap();
                let (evidence, header) = auto_evidence(&app, &past, receipt, QUERY).await;
                assert_eq!(evidence, expect("asserted", "notApplicable"));
                assert_eq!(header, None);
                let (evidence, header) = auto_evidence(&app, execution, receipt, QUERY).await;
                assert_eq!(evidence, expect("materialized", "unknown"));
                assert_eq!(header.as_deref(), Some("unknown"));
            }
        }
    }
}

/// An `auto` read states what its executor decided. It looks nothing up that a publisher
/// of the record could hold.
#[tokio::test]
async fn auto_headers_do_not_wait_for_a_publisher() {
    for execution in ["auto", "streaming"] {
        for fresh in [true, false] {
            let (_dir, ds, app) = warning_fixture();
            if fresh {
                ds.dataset
                    .update("DELETE DATA { <http://ex.org/y> a <http://ex.org/C> }")
                    .unwrap();
                let request = sparkles::reasoning::ReasonRequest::default();
                ds.dataset.reasoning().run(&request).unwrap();
            }
            let before = (!fresh).then_some("stale; commits-since=1");
            assert_eq!(auto_warning(&app, execution).await.as_deref(), before);
            let retained = beside_a_publisher(&ds, auto_warning(&app, execution)).await;
            assert_eq!(retained.as_deref(), (!fresh).then_some("stale"));
        }
    }
}

/// A run that infers nothing and ends after the read's snapshot was pinned is not the run
/// whose inferences were cleared before it.
#[tokio::test]
async fn a_later_empty_run_is_no_evidence_for_an_earlier_live_read() {
    for execution in ["auto", "streaming"] {
        for reasoning in ["materialized", "auto"] {
            let (_dir, ds, app) = warning_fixture();
            ds.dataset
                .update("CLEAR GRAPH <urn:x-sparkles:inferred>")
                .unwrap();
            let pinned = ds.store.snapshot().commit;
            READ_CHANGES
                .lock()
                .insert((ds.open_id, true), ReadChange::RunEmpty);
            let uri = format!(
                "/t/sparql?receipt=true&nocache=true&execution={execution}&reasoning={reasoning}"
            );
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/sparql-query")
                .header(header::ACCEPT, "application/sparql-results+json")
                .body(Body::from("ASK { ?s a <http://ex.org/C> }"))
                .unwrap();
            let (response, headers) = send_h(&app, request).await;
            assert_eq!(response.status, StatusCode::OK, "{}", response.text());
            let record = ds.dataset.reasoning_record().unwrap();
            assert_eq!(record.inferred, 0);
            assert!(record.commit.unwrap() > pinned);
            let receipt = headers["sparkles-read-receipt"].to_str().unwrap();
            let receipt: serde_json::Value = serde_json::from_str(receipt).unwrap();
            assert_eq!(receipt["commit"], pinned);
            assert_eq!(receipt["evidenceSource"], "asserted", "{receipt}");
            assert!(!headers.contains_key("sparkles-inferences"));
        }
    }
}

fn make_replica(ds: &sparkles_runtime::state::Dataset) {
    ds.dataset
        .set_role(sparkles::replication::Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "t".into(),
            },
        })
        .unwrap();
}

async fn check_promotion(execution: &str, decided: bool) {
    let (_dir, ds, app) = warning_fixture();
    make_replica(&ds);
    let id = ds.store.dataset_id();
    let revision = ds.dataset.query_config_revision();
    let record = serde_json::to_value(ds.dataset.reasoning_record().unwrap()).unwrap();
    let seq = ds.store.snapshot().commit;
    assert_eq!(
        auto_warning(&app, execution).await.as_deref(),
        Some("stale; commits-since=1")
    );
    READ_CHANGES
        .lock()
        .insert((ds.open_id, decided), ReadChange::Promote);
    let retained = auto_warning(&app, execution).await;
    assert_ne!(ds.store.dataset_id(), id);
    assert_eq!(ds.store.snapshot().commit, seq);
    assert_eq!(ds.dataset.query_config_revision(), revision);
    assert_eq!(
        serde_json::to_value(ds.dataset.reasoning_record().unwrap()).unwrap(),
        record
    );
    assert_eq!(
        auto_warning(&app, execution).await.as_deref(),
        Some("unknown")
    );
    // The UUID may change either side of the executor's freshness decision.
    assert_eq!(
        retained.as_deref(),
        Some(if decided { "stale" } else { "unknown" })
    );
}

#[tokio::test]
async fn auto_promotion_after_auto_preserves_stale() {
    check_promotion("auto", true).await;
}

#[tokio::test]
async fn streaming_promotion_after_auto_preserves_stale() {
    check_promotion("streaming", true).await;
}

#[tokio::test]
async fn auto_promotion_before_auto_reports_unknown() {
    check_promotion("auto", false).await;
}

#[tokio::test]
async fn streaming_promotion_before_auto_reports_unknown() {
    check_promotion("streaming", false).await;
}

// A record for the incoming primary used to be foreign. It cannot supply
// a count for a read that saw unknown freshness before the switch.
async fn check_follow_after_unknown(execution: &str) {
    let (_dir, ds, app) = warning_fixture();
    let incoming = uuid::Uuid::new_v4();
    let mut record = ds.dataset.reasoning_record().unwrap();
    record.dataset_id = Some(incoming.to_string());
    ds.set_reasoning(Some(record)).unwrap();
    make_replica(&ds);
    let revision = ds.dataset.query_config_revision();
    assert_eq!(
        auto_warning(&app, execution).await.as_deref(),
        Some("unknown")
    );
    READ_CHANGES
        .lock()
        .insert((ds.open_id, true), ReadChange::Follow(incoming));
    let retained = auto_warning(&app, execution).await;
    assert_eq!(ds.store.dataset_id(), incoming);
    assert_eq!(ds.dataset.query_config_revision(), revision);
    assert_eq!(
        auto_warning(&app, execution).await.as_deref(),
        Some("stale; commits-since=1")
    );
    assert_eq!(retained.as_deref(), Some("unknown"));
}

#[tokio::test]
async fn auto_lineage_adoption_keeps_the_original_unknown_warning() {
    check_follow_after_unknown("auto").await;
}

#[tokio::test]
async fn streaming_lineage_adoption_keeps_the_original_unknown_warning() {
    check_follow_after_unknown("streaming").await;
}

async fn check_warning_reload(execution: &str, original_unknown: bool) {
    let (_dir, ds, app) = warning_fixture();
    let valid = ds.dataset.reasoning_record().unwrap();
    let mut legacy = valid.clone();
    legacy.commit = None;
    legacy.position_source = None;
    legacy.dataset_id = None;
    let replacement = if original_unknown {
        ds.set_reasoning(Some(legacy)).unwrap();
        valid
    } else {
        legacy
    };
    let counted = "stale; commits-since=1";
    let before = if original_unknown { "unknown" } else { counted };
    let after = if original_unknown { counted } else { "unknown" };
    assert_eq!(auto_warning(&app, execution).await.as_deref(), Some(before));
    let revision = ds.dataset.query_config_revision();
    sparkles::reasoning::write_record(ds.store.root().unwrap(), Some(&replacement)).unwrap();
    READ_CHANGES
        .lock()
        .insert((ds.open_id, true), ReadChange::Reload);
    let retained = auto_warning(&app, execution).await;
    assert_ne!(ds.dataset.query_config_revision(), revision);
    assert_eq!(auto_warning(&app, execution).await.as_deref(), Some(after));
    assert_eq!(
        retained.as_deref(),
        Some(if original_unknown { "unknown" } else { "stale" })
    );
}

#[tokio::test]
async fn auto_reload_keeps_the_original_unknown_warning() {
    check_warning_reload("auto", true).await;
}

#[tokio::test]
async fn streaming_reload_keeps_the_original_unknown_warning() {
    check_warning_reload("streaming", true).await;
}

#[tokio::test]
async fn auto_reload_to_legacy_keeps_the_original_stale_warning() {
    check_warning_reload("auto", false).await;
}

#[tokio::test]
async fn streaming_reload_to_legacy_keeps_the_original_stale_warning() {
    check_warning_reload("streaming", false).await;
}

#[tokio::test]
async fn derived_layer_is_discarded_on_write_and_rerun_keeps_storage() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st.clone());
    for (body, expected) in [
        (
            r#"{"profile":"rdfs","storage":"layer"}"#,
            vec!["http://ex.org/x"],
        ),
        (
            r#"{"rerun":true}"#,
            vec!["http://ex.org/x", "http://ex.org/y"],
        ),
    ] {
        let r = post_json(&app, "/api/v1/datasets/t/reasoning", body).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        wait_tasks(&st).await;
        let status = get_json(&app, "/api/v1/datasets/t/reasoning").await;
        assert_eq!(status["storage"], "layer", "{status}");
        assert_eq!(status["stale"], false);
        assert_eq!(b_instances(&app, "t").await.0, expected);
        if expected.len() == 1 {
            update(&app, "t", "INSERT DATA { ex:y a ex:C }").await;
            assert_eq!(
                get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
                true
            );
            assert!(b_instances(&app, "t").await.0.is_empty());
        }
    }
}

#[tokio::test]
async fn demand_construct_and_lens_membership_use_the_same_profile() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(&st, "t", "ex:C rdfs:subClassOf ex:B . ex:x a ex:C .");
    let app = router(st);
    let demand = "reasoning=demand&reasoningProfile=rdfs-simple";
    let run = |params: &str, accept: &str, query: &'static str| {
        let app = app.clone();
        let request = Request::post(format!("/t/sparql?{params}"))
            .header(header::ACCEPT, accept)
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .body(Body::from(query))
            .unwrap();
        async move { send(&app, request).await }
    };
    let graph = run(
        demand,
        "application/n-triples",
        "CONSTRUCT { ?s a <http://ex.org/B> } WHERE { ?s a <http://ex.org/B> }",
    )
    .await;
    assert_eq!(graph.status, StatusCode::OK, "{}", graph.text());
    assert!(
        graph.text().contains("<http://ex.org/x>"),
        "{}",
        graph.text()
    );
    let membership = "SELECT * WHERE { VALUES (?s ?p ?o) { (<http://ex.org/x> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/B>) } ?s ?p ?o }";
    for (params, expected) in [("reasoning=false", 0), (demand, 1), ("reasoning=false", 0)] {
        let r = run(params, "application/sparql-results+json", membership).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(
            r.json()["results"]["bindings"].as_array().unwrap().len(),
            expected,
            "{}",
            r.text()
        );
        let facets = post_json(
            &app,
            &format!("/api/v1/datasets/t/graph/facets?{params}"),
            r#"{"within":{"class":"http://ex.org/B"},"facets":[{"property":"http://ex.org/p"}]}"#,
        )
        .await;
        assert_eq!(facets.status, StatusCode::OK, "{}", facets.text());
        assert_eq!(facets.json()["size"], expected, "{}", facets.text());
    }
}

#[tokio::test]
async fn ontology_policy_resolves_imports_and_keeps_skips_on_rerun() {
    let dir = tempfile::tempdir().unwrap();
    let st = open(dir.path(), None, false);
    st.create("t", DbType::Persistent).unwrap();
    load(
        &st,
        "t",
        "<urn:o> owl:imports ex:skip, ex:onto . ex:x a ex:C .",
    );
    let app = router(st.clone());
    update(&app,"t","INSERT DATA { GRAPH ex:mapped { ex:C <http://www.w3.org/2000/01/rdf-schema#subClassOf> ex:B } }").await;
    let body = serde_json::json!({
        "profile":"rdfs", "skipImports":["http://ex.org/skip"], "maxImports":1,
        "ontPolicy":"@prefix dm: <http://jena.hpl.hp.com/schemas/2003/03/ont-manager#> .
        [] dm:publicURI <http://ex.org/onto> ; dm:altURL <http://ex.org/mapped> .
        [] dm:processImports true ; dm:cacheModels false ."
    });
    for payload in [
        body.clone(),
        serde_json::json!({"rerun":true, "ontPolicy":body["ontPolicy"]}),
        serde_json::json!({"rerun":true, "ontPolicy":null}),
    ] {
        let r = post_json(&app, "/api/v1/datasets/t/reasoning", &payload.to_string()).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        wait_tasks(&st).await;
        let s = get_json(&app, "/api/v1/datasets/t/reasoning").await;
        assert_eq!(s["inputs"]["maxImports"], 1, "{s}");
        assert_eq!(s["inputs"]["skipImports"][0], "http://ex.org/skip");
        assert_eq!(
            s["watchedGraphs"],
            serde_json::json!(["default", "http://ex.org/mapped"]),
            "{s}"
        );
        assert_eq!(
            s["warnings"].to_string().matches("cacheModels").count(),
            1,
            "{s}"
        );
        assert_eq!(b_instances(&app, "t").await.0, ["http://ex.org/x"]);
    }
    update(&app, "t", "INSERT DATA { GRAPH ex:skip { ex:y a ex:C } }").await;
    assert_eq!(
        get_json(&app, "/api/v1/datasets/t/reasoning").await["stale"],
        false
    );
    for bad in [
        r#"{"maxImports":1001}"#,
        r#"{"maxImports":-1}"#,
        r#"{"skipImports":["relative"]}"#,
        r#"{"ontPolicy":42}"#,
        r#"{"ontPolicy":"/etc/file.rdf"}"#,
    ] {
        let r = post_json(&app, "/api/v1/datasets/t/reasoning", bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad} {}", r.text());
    }
}

/// Both header and body waits must release a stalled LOAD when the
/// reason task is cancelled. A remote socket still waiting for EOF would leave
/// the writer occupied until the outbound deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_import_releases_stalled_connection() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::time::timeout;

    let dir = tempfile::tempdir().unwrap();
    let st = open_app_state(dir.path(), StoreOptions::default(), |st| {
        st.outbound.allow_private = true;
        st.outbound.timeout = Duration::from_secs(60);
    });
    st.create("t", DbType::Persistent).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/onto.ttl", listener.local_addr().unwrap());
    load(&st, "t", &format!("<urn:o> owl:imports <{url}> ."));
    let app = router(st.clone());
    let wait = Duration::from_secs(5);
    for partial in [false, true] {
        let r = post_json(
            &app,
            "/api/v1/datasets/t/reasoning",
            r#"{"profile":"rdfs","imports":"fetch"}"#,
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let id = r.json()["id"].as_str().unwrap().to_owned();
        let (conn, _) = timeout(wait, listener.accept()).await.unwrap().unwrap();
        let mut peer = BufReader::new(conn);
        timeout(wait, async {
            let mut line = String::new();
            loop {
                line.clear();
                assert!(peer.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
        })
        .await
        .unwrap();
        if partial {
            peer.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/turtle\r\nContent-Length: 1024\r\n\r\n<urn:").await.unwrap();
        }
        let r = send(
            &app,
            empty_req("POST", &format!("/api/v1/server/tasks/{id}/cancel")),
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        match timeout(wait, peer.read(&mut [0]))
            .await
            .expect("stalled import remained connected")
        {
            Ok(n) => assert_eq!(n, 0),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset),
        }
        let task = wait_task_done(&st, &id, wait, Duration::from_millis(20)).await;
        assert_eq!(task.state, "cancelled", "{task:?}");
        assert_eq!(st.get("t").unwrap().store.snapshot().commit, 1);
    }
}
