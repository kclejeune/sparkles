//! Bind-before-open startup (spec C01 §4.1, Phase 2): the listener answers while the
//! datasets open, a dataset that does not open leaves the server degraded, and a
//! shutdown during the opening leaves every dataset registered.

use super::*;
use sparkles_runtime::startup::{self, gate::Gate};
use std::path::Path;

/// A data directory with the persistent datasets `names`, each holding one triple, and
/// `bad`, whose `dataset.json` is not JSON when `with_bad` is set.
fn data_dir(names: &[&str], with_bad: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    for n in names.iter().copied().chain(with_bad.then_some("bad")) {
        let ds = st.create(n, DbType::Persistent).unwrap();
        ds.store
            .load(&[Source::from_bytes(
                format!("<urn:{n}> <urn:p> \"1\" .").into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
    }
    drop(st);
    if with_bad {
        std::fs::write(dir.path().join("databases/bad/dataset.json"), b"not json").unwrap();
    }
    dir
}

fn deferred(dir: &Path, ignore_failed: bool) -> (Arc<AppState>, Vec<String>) {
    let (mut st, pending) =
        AppState::deferred(dir, StoreOptions::default(), Duration::from_secs(30), None).unwrap();
    st.ready_ignore_failed = ignore_failed;
    (Arc::new(st), pending)
}

fn options(gate: Option<&Arc<Gate>>, threads: usize) -> startup::Options {
    startup::Options {
        threads,
        require_all: false,
        before_open: gate.map(|g| g.hook()),
    }
}

fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = std::time::Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(30), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A real listener on port 0 serving `app` until the returned sender fires.
async fn listen(app: Router) -> (String, tokio::sync::oneshot::Sender<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let service = app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>();
    tokio::spawn(async move {
        axum::serve(l, service)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });
    (base, tx)
}

async fn fetch(c: &reqwest::Client, url: String) -> (StatusCode, reqwest::header::HeaderMap, J) {
    let r = c.get(url).send().await.unwrap();
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap();
    let headers = r.headers().clone();
    let body = serde_json::from_slice(&r.bytes().await.unwrap()).unwrap_or(J::Null);
    (status, headers, body)
}

fn state_of(ready: &J, name: &str) -> String {
    ready["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == name)
        .unwrap_or_else(|| panic!("{name} not in {ready}"))["state"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_readiness_does_not_open_a_dataset_but_a_branch_query_does() {
    let dir = data_dir(&["ds", "other"], false);
    {
        let cat = sparkles::Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.get("ds").unwrap();
        ds.create_branch("dev", &Default::default()).unwrap();
        ds.branch("dev")
            .unwrap()
            .update("INSERT DATA { <urn:dev> <urn:p> 2 }")
            .unwrap();
    }
    let (mut st, pending) = AppState::deferred(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
        None,
    )
    .unwrap();
    st.residency.lazy = true;
    let st = Arc::new(st);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 2),
        |_, _| Ok(()),
        |e| panic!("{e}"),
    );
    eventually("lazy registration", || opening.is_finished());
    opening.stop_and_join();
    let app = router(st.clone());
    let ready = get_json(&app, "/api/v1/server/ready").await;
    assert_eq!(state_of(&ready, "ds"), "idle");
    assert_eq!(
        get_uri(&app, "/api/v1/datasets/ds/ready").await.status,
        StatusCode::OK
    );
    assert!(st.get("ds").is_none());
    let query = enc("ASK { <urn:dev> <urn:p> 2 }");
    let result = get_json(&app, &format!("/ds@dev/sparql?query={query}")).await;
    assert_eq!(result["boolean"], true, "{result}");
    assert!(st.get("ds").unwrap().branches.lock().contains_key("dev"));
    assert!(st.get("other").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_listener_answers_while_a_slow_dataset_opens_and_a_bad_one_degrades_the_server() {
    let dir = data_dir(&["fast", "slow"], true);
    let (st, pending) = deferred(dir.path(), false);
    assert_eq!(pending, ["bad", "fast", "slow"]);
    let (base, stop) = listen(router(st.clone())).await;
    let c = reqwest::Client::new();
    let ask = |ds: &str| format!("{base}/{ds}/sparql?query=ASK%7B%7D");

    // bound before anything opens: every dataset is opening, and none is a 404
    let (s, _, r) = fetch(&c, format!("{base}/api/v1/server/ready")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{r}");
    assert_eq!(r["status"], "starting", "{r}");
    for n in ["bad", "fast", "slow"] {
        assert_eq!(state_of(&r, n), "opening", "{r}");
    }
    let (s, h, r) = fetch(&c, ask("fast")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{r}");
    assert_eq!(r["code"], "dataset-opening", "{r}");
    assert_eq!(h.get("retry-after").unwrap(), "5");
    let (s, _, _) = fetch(&c, ask("nosuch")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(fetch(&c, format!("{base}/$/ping")).await.0, StatusCode::OK);

    let gate = Gate::holding(&["slow"]);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 2),
        |_, _| Ok(()),
        |e| panic!("fatal: {e}"),
    );
    gate.wait_entered("slow");
    eventually("fast opens", || st.get("fast").is_some());
    eventually("bad fails", || st.catalog.refusal("bad").is_some());

    // the open dataset serves while another one still opens
    let (s, _, r) = fetch(&c, ask("fast")).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["boolean"], true);
    let (s, h, r) = fetch(&c, ask("slow")).await;
    assert_eq!(
        (s, r["code"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("dataset-opening"))
    );
    assert_eq!(h.get("retry-after").unwrap(), "5");
    let (s, h, r) = fetch(&c, ask("bad")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{r}");
    assert_eq!(r["code"], "dataset-failed", "{r}");
    assert_eq!(r["kind"], "corrupt", "{r}");
    assert!(h.get("retry-after").is_none());
    let (s, _, r) = fetch(&c, format!("{base}/api/v1/server/ready")).await;
    assert_eq!(
        (s, r["status"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("starting"))
    );
    assert_eq!(state_of(&r, "fast"), "open");
    assert_eq!(state_of(&r, "slow"), "opening");
    assert_eq!(state_of(&r, "bad"), "failed");
    let (s, _, r) = fetch(&c, format!("{base}/api/v1/datasets/slow/ready")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r["datasets"][0]["state"], "opening", "{r}");

    // admin operations that would race the opening are refused
    let r = c
        .delete(format!("{base}/$/datasets/slow"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 503);
    let r = c
        .patch(format!("{base}/api/v1/datasets/slow"))
        .header("content-type", "application/json")
        .body(r#"{"name":"other"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 503);
    let r = c
        .post(format!("{base}/$/datasets?dbName=slow&dbType=tdb2"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 409, "{}", r.text().await.unwrap());
    let r = c
        .delete(format!("{base}/$/datasets/bad"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 503);

    gate.release("slow");
    eventually("ready phase", || {
        st.phase() == sparkles_runtime::obs::Phase::Ready
    });
    let (s, _, r) = fetch(&c, ask("slow")).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    // once startup is over, a failed dataset may be deleted, but not one whose root
    // cannot be verified against its registration
    let r = c
        .delete(format!("{base}/$/datasets/bad"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 409);
    let text = r.text().await.unwrap();
    assert!(
        text.contains("cannot be deleted while it is closed"),
        "{text}"
    );
    // the conflict names neither the root's path nor the parser's error
    assert!(
        !text.contains("databases/bad") && !text.contains("expected"),
        "{text}"
    );
    assert!(st.catalog.refusal("bad").is_some());
    // a dataset that failed leaves the server degraded and not ready
    let (s, _, r) = fetch(&c, format!("{base}/api/v1/server/ready")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{r}");
    assert_eq!(r["status"], "degraded", "{r}");
    let bad = r["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "bad")
        .unwrap();
    assert_eq!(bad["errorKind"], "corrupt", "{r}");
    // without auth the caller administers the server and reads the whole reason
    assert!(
        bad["error"].as_str().unwrap().contains("is not served"),
        "{r}"
    );
    let m = c
        .get(format!("{base}/$/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for line in [
        "sparkles_ready 0",
        "sparkles_datasets{state=\"open\"} 2",
        "sparkles_datasets{state=\"opening\"} 0",
        "sparkles_datasets{state=\"failed\"} 1",
    ] {
        assert!(m.lines().any(|l| l == line), "{line} not in metrics");
    }
    let (_, _, j) = fetch(&c, format!("{base}/$/metrics?format=json")).await;
    assert_eq!(j["status"], "degraded");
    assert_eq!(j["datasetStates"]["failed"], 1);
    let (_, _, srv) = fetch(&c, format!("{base}/$/server")).await;
    assert_eq!(srv["refusedDatasets"][0]["name"], "bad", "{srv}");
    assert_eq!(srv["refusedDatasets"][0]["kind"], "corrupt", "{srv}");
    opening.stop_and_join();
    let _ = stop.send(());
}

#[tokio::test(flavor = "multi_thread")]
async fn ready_ignore_failed_reports_ready_while_degraded() {
    let dir = data_dir(&["fast"], true);
    let (st, pending) = deferred(dir.path(), true);
    let app = router(st.clone());
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 2),
        |_, _| Ok(()),
        |e| panic!("fatal: {e}"),
    );
    eventually("ready phase", || {
        st.phase() == sparkles_runtime::obs::Phase::Ready
    });
    opening.stop_and_join();
    let r = send(
        &app,
        Request::get("/api/v1/server/ready")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["status"], "degraded");
    let r = send(
        &app,
        Request::get("/$/metrics").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(r.text().lines().any(|l| l == "sparkles_ready 1"));
}

#[test]
fn require_all_datasets_stops_startup_at_a_failure() {
    let dir = data_dir(&["fast"], true);
    let (st, pending) = deferred(dir.path(), false);
    let (tx, rx) = std::sync::mpsc::channel();
    let opening = startup::spawn(
        st.clone(),
        pending,
        startup::Options {
            require_all: true,
            ..options(None, 2)
        },
        |_, _| panic!("the later steps ran"),
        move |e| tx.send(format!("{e:#}")).unwrap(),
    );
    let e = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(
        e.contains("--require-all-datasets") && e.contains("/bad"),
        "{e}"
    );
    opening.stop_and_join();
    assert_eq!(st.phase(), sparkles_runtime::obs::Phase::Starting);
}

#[test]
fn a_failed_later_step_is_fatal_and_the_server_never_becomes_ready() {
    let dir = data_dir(&["a"], false);
    let (st, pending) = deferred(dir.path(), false);
    let (tx, rx) = std::sync::mpsc::channel();
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 1),
        |_, _| anyhow::bail!("--text: no dataset nope"),
        move |e| tx.send(format!("{e:#}")).unwrap(),
    );
    assert!(
        rx.recv_timeout(Duration::from_secs(30))
            .unwrap()
            .contains("--text")
    );
    opening.stop_and_join();
    assert_eq!(st.phase(), sparkles_runtime::obs::Phase::Starting);
}

/// The production ordering of a shutdown: the server begins it (`begin_shutdown`, as
/// the shutdown future does) while a long request holds the drain open. Startup opens
/// no more datasets from that moment, not only once the drain has finished, and the
/// datasets left unopened stay registered.
#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_stops_the_opening_before_requests_drain() {
    let dir = data_dir(&["a", "b", "c"], false);
    let (st, pending) = deferred(dir.path(), false);
    let gate = Gate::holding(&["a", "b", "c"]);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 1),
        |_, _| panic!("the later steps ran after a shutdown"),
        |e| panic!("fatal: {e}"),
    );
    let stop = opening.stop_flag();
    let gate_a = gate.clone();
    tokio::task::spawn_blocking(move || gate_a.wait_entered("a"))
        .await
        .unwrap();

    // a request that holds the drain open until the test lets it finish
    let entered = Arc::new(tokio::sync::Notify::new());
    let finish = Arc::new(tokio::sync::Notify::new());
    let (e2, f2) = (entered.clone(), finish.clone());
    let app = Router::new()
        .route(
            "/test/hold",
            axum::routing::get(move || {
                let (e, f) = (e2.clone(), f2.clone());
                async move {
                    e.notify_one();
                    f.notified().await;
                    "done"
                }
            }),
        )
        .merge(router(st.clone()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let st2 = st.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            l,
            app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
        )
        .with_graceful_shutdown(async move {
            let _ = rx.await;
            startup::begin_shutdown(&st2, &stop);
        })
        .await
        .unwrap();
    });
    let held = tokio::spawn(async move {
        reqwest::get(format!("{base}/test/hold"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    entered.notified().await;
    tx.send(()).unwrap();
    let st3 = st.clone();
    tokio::task::spawn_blocking(move || {
        eventually("draining", || {
            st3.phase() == sparkles_runtime::obs::Phase::Draining
        })
    })
    .await
    .unwrap();
    assert!(
        !server.is_finished(),
        "the request no longer holds the drain"
    );

    // /a finishes opening, and no other dataset starts while the drain goes on
    gate.release("a");
    let opening = tokio::task::spawn_blocking(move || {
        eventually("startup gives up", || opening.is_finished());
        opening
    })
    .await
    .unwrap();
    assert!(!gate.entered("b") && !gate.entered("c"));
    assert!(st.get("a").is_some());
    assert_eq!(st.catalog.opening(), ["b", "c"]);
    assert!(!server.is_finished());

    finish.notify_one();
    assert_eq!(held.await.unwrap(), "done");
    server.await.unwrap();
    opening.stop_and_join();
    assert_eq!(st.phase(), sparkles_runtime::obs::Phase::Draining);
    drop(st);
    // the next start opens all of them
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    for n in ["a", "b", "c"] {
        assert_eq!(st.get(n).unwrap().store.snapshot().len(), 1, "{n}");
    }
}

/// A dataset that startup configures (here with `--validate`) answers as opening until
/// the configuration is installed, so no write reaches it unvalidated while another
/// dataset still opens.
#[cfg(feature = "shacl")]
#[tokio::test(flavor = "multi_thread")]
async fn startup_configuration_is_installed_before_a_dataset_serves() {
    let dir = data_dir(&["cfg", "slow"], false);
    let conf = dir.path().join("reject.json");
    std::fs::write(
        dir.path().join("shapes.ttl"),
        "<urn:S> a <http://www.w3.org/ns/shacl#NodeShape> ; \
         <http://www.w3.org/ns/shacl#targetClass> <http://ex.org/P> ; \
         <http://www.w3.org/ns/shacl#property> [ \
         <http://www.w3.org/ns/shacl#path> <http://ex.org/name> ; \
         <http://www.w3.org/ns/shacl#minCount> 1 ] .",
    )
    .unwrap();
    std::fs::write(
        &conf,
        r#"{"mode": "reject", "shapes": {"source": "shapes.ttl"}}"#,
    )
    .unwrap();
    let (st, pending) = deferred(dir.path(), false);
    startup::hold(&st, &[], &["cfg".to_string()]).unwrap();
    let app = router(st.clone());
    let gate = Gate::holding(&["slow"]);
    let spec = format!("cfg={}", conf.display());
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 2),
        move |st, _| sparkles_runtime::write_validation::validate_at_startup(st, &spec).map(drop),
        |e| panic!("fatal: {e}"),
    );
    let (st2, gate2) = (st.clone(), gate.clone());
    tokio::task::spawn_blocking(move || {
        gate2.wait_entered("slow");
        eventually("cfg opens", || st2.catalog.get("cfg").is_some());
    })
    .await
    .unwrap();
    let invalid = "INSERT DATA { <urn:x> a <http://ex.org/P> }";
    let update = |body: &str| {
        Request::post("/cfg/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    // open in the catalog, but not served before its validation is installed
    let r = send(&app, update(invalid)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "dataset-opening");
    let r = send(
        &app,
        Request::get("/api/v1/datasets/cfg/ready")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.json()["datasets"][0]["state"], "opening", "{}", r.text());
    assert_eq!(st.catalog.get("cfg").unwrap().store().snapshot().len(), 1);

    gate.release("slow");
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        eventually("ready", || {
            st2.phase() == sparkles_runtime::obs::Phase::Ready
        })
    })
    .await
    .unwrap();
    let r = send(&app, update(invalid)).await;
    assert!(r.status.is_client_error(), "{} {}", r.status, r.text());
    let r = send(
        &app,
        update("INSERT DATA { <urn:y> a <http://ex.org/P> ; <http://ex.org/name> \"y\" }"),
    )
    .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.text());
    opening.stop_and_join();
}

/// The names that startup attaches (`--mem`, `--loc`, `--fuseki-config`) are taken
/// before requests arrive: an administrator cannot create or rename a dataset into
/// one, and startup still attaches it.
#[tokio::test(flavor = "multi_thread")]
async fn names_that_startup_attaches_are_reserved() {
    let dir = data_dir(&["a", "slow"], false);
    let (st, pending) = deferred(dir.path(), false);
    startup::hold(&st, &[("scratch".to_string(), DbType::Mem)], &[]).unwrap();
    // a registered name cannot be attached as well
    assert!(startup::hold(&st, &[("a".to_string(), DbType::Mem)], &[]).is_err());
    let app = router(st.clone());
    let gate = Gate::holding(&["slow"]);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 2),
        |st, _| st.attach_expected("scratch", DbType::Mem, None).map(drop),
        |e| panic!("fatal: {e}"),
    );
    let (st2, gate2) = (st.clone(), gate.clone());
    tokio::task::spawn_blocking(move || {
        gate2.wait_entered("slow");
        eventually("a opens", || st2.get("a").is_some());
    })
    .await
    .unwrap();
    let r = send(
        &app,
        Request::post("/$/datasets?dbName=scratch&dbType=mem")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    let r = send(
        &app,
        Request::patch("/api/v1/datasets/a")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name": "scratch"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    let r = send(
        &app,
        Request::get("/scratch/sparql?query=ASK%7B%7D")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "dataset-opening");

    gate.release("slow");
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        eventually("ready", || {
            st2.phase() == sparkles_runtime::obs::Phase::Ready
        })
    })
    .await
    .unwrap();
    let r = send(
        &app,
        Request::get("/scratch/sparql?query=ASK%7B%7D")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(st.get("a").is_some());
    opening.stop_and_join();
}

/// A lookup that misses a dataset just before startup publishes it still finds it:
/// the request gets the dataset, never a missing one.
#[test]
fn a_lookup_that_straddles_publication_finds_the_dataset() {
    let dir = data_dir(&["straddle"], false);
    let (st, pending) = deferred(dir.path(), false);
    let gate = Gate::holding(&["straddle"]);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 1),
        |_, _| Ok(()),
        |e| panic!("fatal: {e}"),
    );
    gate.wait_entered("straddle");
    let once = std::sync::atomic::AtomicBool::new(false);
    let (st2, gate2) = (st.clone(), gate.clone());
    startup::LOOKUP_HOOKS.lock().insert(
        "straddle".into(),
        Arc::new(move || {
            if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            // the first lookup missed: the dataset is published, and leaves the
            // opening state, before the lookup goes on
            gate2.release("straddle");
            eventually("published", || {
                st2.catalog.get("straddle").is_some() && !st2.catalog.is_opening("straddle")
            });
        }),
    );
    let found = st.lookup("straddle");
    startup::LOOKUP_HOOKS.lock().remove("straddle");
    assert!(
        matches!(found, sparkles_runtime::state::Lookup::Open(_)),
        "the straddling lookup missed the dataset"
    );
    opening.stop_and_join();
}

/// A shutdown that starts during a later startup step, here the first data load of
/// `--fuseki-config`, starts no further step: the second load never runs, the error
/// it leaves is not fatal, and the held dataset is never released to requests.
#[test]
fn a_shutdown_during_a_later_step_starts_no_further_step() {
    let dir = data_dir(&[], false);
    let (first, second) = (dir.path().join("first.nt"), dir.path().join("second.nt"));
    std::fs::write(&first, "<urn:first> <urn:p> \"1\" .\n").unwrap();
    std::fs::write(&second, "<urn:second> <urn:p> \"2\" .\n").unwrap();
    let (st, pending) = deferred(dir.path(), false);
    startup::hold(&st, &[("stepstop".to_string(), DbType::Mem)], &[]).unwrap();
    let add = sparkles_runtime::fuseki_config::ServeAdditions {
        data: vec![
            ("stepstop".into(), first, None),
            ("stepstop".into(), second, None),
        ],
        ..Default::default()
    };
    // the first load ends with a shutdown, as one that a signal starts meanwhile
    let stop = Arc::new(parking_lot::Mutex::new(None::<startup::StopFlag>));
    let (st2, stop2) = (st.clone(), stop.clone());
    startup::STEP_HOOKS.lock().insert(
        "stepstop".into(),
        Arc::new(move || {
            let flag = stop2.lock().clone().expect("the stop flag");
            startup::begin_shutdown(&st2, &flag);
        }),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 1),
        move |st, stop| {
            ready_rx.recv().unwrap();
            st.attach_expected("stepstop", DbType::Mem, None)?;
            sparkles_runtime::fuseki_config::start(st, &add, stop)
        },
        move |e| tx.send(format!("{e:#}")).unwrap(),
    );
    *stop.lock() = Some(opening.stop_flag());
    ready_tx.send(()).unwrap();
    eventually("startup gives up", || opening.is_finished());
    opening.stop_and_join();
    startup::STEP_HOOKS.lock().remove("stepstop");
    assert!(rx.try_recv().is_err(), "a shutdown made the stop fatal");
    // the first load finished, and the second never started
    let held = st.catalog.get("stepstop").unwrap();
    assert_eq!(held.store().snapshot().len(), 1);
    assert!(st.get("stepstop").is_none(), "startup released the dataset");
    assert_eq!(st.phase(), sparkles_runtime::obs::Phase::Draining);
}

/// Each declared dataset counts once in `sparkles_datasets`, by the state a request
/// sees: one that startup holds back counts as opening, also once the catalog has it.
#[tokio::test(flavor = "multi_thread")]
async fn dataset_states_count_each_dataset_once() {
    let dir = data_dir(&["cfg", "slow"], false);
    let (st, pending) = deferred(dir.path(), false);
    startup::hold(&st, &[], &["cfg".to_string()]).unwrap();
    let app = router(st.clone());
    let states = |app: Router| async move {
        let r = send(
            &app,
            Request::get("/$/metrics").body(Body::empty()).unwrap(),
        )
        .await;
        let text = r.text();
        let n = |state: &str| -> u64 {
            let key = format!("sparkles_datasets{{state=\"{state}\"}} ");
            text.lines()
                .find_map(|l| l.strip_prefix(&key))
                .unwrap_or_else(|| panic!("no {key} in metrics"))
                .parse()
                .unwrap()
        };
        let prom = (n("open"), n("opening"), n("failed"));
        let r = send(
            &app,
            Request::get("/$/metrics?format=json")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let j = r.json()["datasetStates"].clone();
        let json = (
            j["open"].as_u64().unwrap(),
            j["opening"].as_u64().unwrap(),
            j["failed"].as_u64().unwrap(),
        );
        assert_eq!(prom, json, "the Prometheus and JSON counts differ");
        prom
    };
    // before either dataset is published
    assert_eq!(states(app.clone()).await, (0, 2, 0));

    let gate = Gate::holding(&["slow"]);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 2),
        |_, _| Ok(()),
        |e| panic!("fatal: {e}"),
    );
    let (st2, gate2) = (st.clone(), gate.clone());
    tokio::task::spawn_blocking(move || {
        gate2.wait_entered("slow");
        eventually("cfg is published", || st2.catalog.get("cfg").is_some());
    })
    .await
    .unwrap();
    // /cfg is in the catalog but held back, and /slow still opens
    assert_eq!(states(app.clone()).await, (0, 2, 0));

    gate.release("slow");
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        eventually("ready", || {
            st2.phase() == sparkles_runtime::obs::Phase::Ready
        })
    })
    .await
    .unwrap();
    assert_eq!(states(app.clone()).await, (2, 0, 0));
    opening.stop_and_join();
}

/// Helper: govern `fast`'s `main` branch in `governance.json`, then clear `protected` and
/// `change_requests` in its branch table to simulate an offline keep-identity restore.
fn governed_offline_restored_dir(names: &[&str]) -> tempfile::TempDir {
    let dir = data_dir(names, false);
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let ds = st.get("fast").unwrap();
    let did = ds.store.dataset_id();
    ds.store
        .create_branch("dev", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let stamp = sparkles_runtime::governance::Stamp::now("user:alice");
    st.governance
        .update(|b| -> Result<(), sparkles_runtime::governance::Refusal> {
            b.vocabularies
                .push(sparkles_runtime::governance::Vocabulary {
                    id: "onto".into(),
                    title: "Onto".into(),
                    dataset: "fast".into(),
                    dataset_id: did,
                    branch: "main".into(),
                    branch_id: did,
                    graphs: Vec::new(),
                    editors: vec!["user:ed".into()],
                    reviewers: Vec::new(),
                    approvers: vec!["user:app1".into()],
                    required_approvals: 1,
                    revision: 1,
                    created: stamp.clone(),
                    modified: stamp,
                });
            Ok(())
        })
        .unwrap();
    // Simulate offline keep-identity restore whose branch table lost protection flags.
    ds.store
        .set_change_requests("main", false, None, &Default::default())
        .unwrap();
    ds.store.set_branch_protected("main", false).unwrap();
    assert!(!ds.store.branch_info("main").unwrap().protected);
    assert!(!ds.store.change_requests("main").unwrap());
    drop(ds);
    drop(st);
    dir
}

/// A governed offline-restored dataset must enforce branch protection before it can serve
/// writes, even while a slower dataset is still opening (Astra r2 P1 #1).
#[tokio::test(flavor = "multi_thread")]
async fn governed_fast_dataset_refuses_writes_while_slow_dataset_opens() {
    let dir = governed_offline_restored_dir(&["fast", "slow"]);
    let (st, pending) = deferred(dir.path(), false);
    let (base, stop) = listen(router(st.clone())).await;
    let c = reqwest::Client::new();

    let gate = Gate::holding(&["slow"]);
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(Some(&gate), 2),
        |st, _| sparkles_runtime::governance::enforce_all(st),
        |e| panic!("fatal: {e}"),
    );
    gate.wait_entered("slow");
    eventually("fast opens", || st.get("fast").is_some());

    // While `slow` is still opening, `fast` is already serving reads — and MUST already
    // refuse ordinary writes on its governed `main` branch.
    let (s, _, r) = fetch(&c, format!("{base}/fast/sparql?query=ASK%7B%7D")).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let resp = c
        .post(format!("{base}/fast/update"))
        .header("content-type", "application/sparql-update")
        .body("INSERT DATA { <urn:intervening> <urn:p> \"bad\" . }")
        .send()
        .await
        .unwrap();
    let write_status = resp.status().as_u16();
    let write_body = resp.text().await.unwrap();
    assert!(
        write_status == 403 || write_status == 409,
        "expected refusal of write on governed dataset while slow opens, got {write_status}: {write_body}"
    );
    let (_, _, ask) = fetch(
        &c,
        format!("{base}/fast/sparql?query=ASK%7B%3Curn%3Aintervening%3E%20%3Curn%3Ap%3E%20%3Fo%7D"),
    )
    .await;
    assert_eq!(ask["boolean"], false, "intervening write landed: {ask}");

    gate.release("slow");
    eventually("ready phase", || {
        st.phase() == sparkles_runtime::obs::Phase::Ready
    });
    opening.stop_and_join();
    let _ = stop.send(());
}

/// If governance enforcement fails during startup (such as a corrupt governance file or a
/// persistence error saving branch protections), the affected dataset must stay
/// unavailable for writes through readiness and subsequent retries (Astra r2 P1 #2).
#[tokio::test(flavor = "multi_thread")]
async fn startup_enforcement_failure_keeps_dataset_unavailable_for_writes() {
    let dir = governed_offline_restored_dir(&["fast"]);
    // Corrupt governance.json so reading governance during startup enforcement fails.
    std::fs::write(dir.path().join("governance.json"), b"not json").unwrap();

    let (st, pending) = deferred(dir.path(), false);
    let (base, stop) = listen(router(st.clone())).await;
    let c = reqwest::Client::new();
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 2),
        |st, stop| sparkles_runtime::governance::after_open(st, stop),
        |e| panic!("fatal: {e}"),
    );
    eventually("ready phase", || {
        st.phase() == sparkles_runtime::obs::Phase::Ready
    });

    // Readiness is degraded and reports `fast` as failed.
    let (s, _, ready) = fetch(&c, format!("{base}/api/v1/server/ready")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{ready}");
    assert_eq!(ready["status"], "degraded", "{ready}");
    assert_eq!(state_of(&ready, "fast"), "failed", "{ready}");

    // Both an initial write and a later retry are refused as unavailable (503).
    for attempt in 1..=2 {
        let resp = c
            .post(format!("{base}/fast/update"))
            .header("content-type", "application/sparql-update")
            .body("INSERT DATA { <urn:bypass> <urn:p> \"1\" . }")
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body: J = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap_or(J::Null);
        assert_eq!(status, 503, "attempt {attempt}: {body}");
        assert_eq!(body["code"], "dataset-failed", "attempt {attempt}: {body}");
    }
    opening.stop_and_join();
    let _ = stop.send(());
}

/// If saving the required branch-table change fails with an I/O persistence error during
/// startup enforcement, the dataset stays unavailable for writes through readiness and a
/// later retry (Astra r2 P1 #2).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn startup_persistence_error_during_enforcement_keeps_dataset_unavailable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = governed_offline_restored_dir(&["fast"]);
    let db_dir = dir.path().join("databases/fast");
    let orig_mode = std::fs::metadata(&db_dir).unwrap().permissions().mode();
    // Make the dataset directory read-only so `branches.json` cannot be saved when
    // enforcement tries to reapply `protected` / `changeRequests`.
    std::fs::set_permissions(&db_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    struct RestorePerms {
        path: std::path::PathBuf,
        mode: u32,
    }
    impl Drop for RestorePerms {
        fn drop(&mut self) {
            let _ =
                std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
        }
    }
    let _restore = RestorePerms {
        path: db_dir.clone(),
        mode: orig_mode,
    };

    let (st, pending) = deferred(dir.path(), false);
    let (base, stop) = listen(router(st.clone())).await;
    let c = reqwest::Client::new();
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 2),
        |st, stop| sparkles_runtime::governance::after_open(st, stop),
        |e| panic!("fatal: {e}"),
    );
    eventually("ready phase", || {
        st.phase() == sparkles_runtime::obs::Phase::Ready
    });

    let (s, _, ready) = fetch(&c, format!("{base}/api/v1/server/ready")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{ready}");
    assert_eq!(ready["status"], "degraded", "{ready}");
    assert_eq!(state_of(&ready, "fast"), "failed", "{ready}");

    for attempt in 1..=2 {
        let resp = c
            .post(format!("{base}/fast/update"))
            .header("content-type", "application/sparql-update")
            .body("INSERT DATA { <urn:bypass> <urn:p> \"1\" . }")
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body: J = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap_or(J::Null);
        assert_eq!(status, 503, "attempt {attempt}: {body}");
        assert_eq!(body["code"], "dataset-failed", "attempt {attempt}: {body}");
    }
    opening.stop_and_join();
    let _ = stop.send(());
}

/// With `--require-all-datasets`, malformed `governance.json` refuses the governed dataset
/// and triggers a fatal startup failure through the production callback (Astra r3 P2 #7).
#[tokio::test(flavor = "multi_thread")]
async fn startup_enforcement_failure_is_fatal_with_require_all_datasets() {
    let dir = governed_offline_restored_dir(&["fast"]);
    std::fs::write(dir.path().join("governance.json"), b"not json").unwrap();

    let (st, pending) = deferred(dir.path(), false);
    let mut opts = options(None, 2);
    opts.require_all = true;
    let fatal_err: Arc<parking_lot::Mutex<Option<String>>> = Default::default();
    let fatal_slot = Arc::clone(&fatal_err);
    let opening = startup::spawn(
        st.clone(),
        pending,
        opts,
        |st, stop| sparkles_runtime::governance::after_open(st, stop),
        move |e| {
            *fatal_slot.lock() = Some(e.to_string());
        },
    );
    eventually("fatal error recorded", || fatal_err.lock().is_some());
    let msg = fatal_err.lock().clone().unwrap();
    assert!(msg.contains("--require-all-datasets"), "{msg}");
    assert!(msg.contains("/fast"), "{msg}");
    assert!(
        st.get("fast").is_none(),
        "failed dataset must not be published"
    );
    assert!(st.catalog.refusal("fast").is_some());
    opening.stop_and_join();
}

#[tokio::test]
async fn slow_handler_keeps_its_models_without_blocking_reload_or_probes() {
    use axum::{extract::State, routing::get};
    use sparkles_runtime::{reload::Sources, settings};
    use tokio::sync::Notify;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("models.json");
    std::fs::write(&file, r#"{"providers":{"p":{"kind":"openai","endpoint":"http://127.0.0.1:9/v1"}},"roles":{"draft":[{"provider":"p","model":"before"}]}}"#).unwrap();
    let mut st = AppState::new(root.path(), Default::default(), Duration::from_secs(5)).unwrap();
    let mut src = Sources::default();
    src.models.model_config = Some(file.clone());
    settings::server::start(&mut st, None, &src.models).unwrap();
    assert!(st.mark_ready());
    let st = Arc::new(st);
    let before = st.models().unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let slow = {
        let entered = entered.clone();
        let release = release.clone();
        let before = before.clone();
        get(move |State(st): State<Arc<AppState>>| async move {
            entered.notify_one();
            release.notified().await;
            assert!(Arc::ptr_eq(&before, &st.models().unwrap()));
        })
    };
    let app = crate::router_with_extra(
        st.clone(),
        crate::ExtraRoutes::new(Router::new().route("/slow", slow)),
    );
    let waiting = tokio::spawn(app.clone().oneshot(req("GET", "/slow", None, "")));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    std::fs::write(
        &file,
        std::fs::read_to_string(&file)
            .unwrap()
            .replace("before", "after"),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        let reload = tokio::spawn(Arc::new(src).reload(st.clone()));
        tokio::task::yield_now().await;
        for path in ["/$/ping", "/api/v1/server/ready"] {
            let result = app
                .clone()
                .oneshot(req("GET", path, None, ""))
                .await
                .unwrap();
            assert_eq!(result.status(), StatusCode::OK);
        }
        assert_eq!(reload.await.unwrap().unwrap(), 1);
        assert!(!Arc::ptr_eq(&before, &st.models().unwrap()));
    })
    .await
    .expect("reload and probes must finish while the handler is parked");
    release.notify_one();
    assert_eq!(waiting.await.unwrap().unwrap().status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn readiness_tracks_a_live_wal_scan_until_publication() {
    use sparkles::id::Id;
    let dir = data_dir(&["ds"], false);
    {
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        let ds = st.get("ds").unwrap();
        let snap = ds.store.snapshot();
        let s = snap.lookup_iri("urn:ds").unwrap();
        let p = snap.lookup_iri("urn:p").unwrap();
        let mut w = ds.store.write();
        for i in 0..65_540 {
            w.insert([s, p, Id::from_i64(i).unwrap(), Id::DEFAULT_GRAPH])
                .unwrap();
        }
        w.commit().unwrap();
    }
    let (st, pending) = deferred(dir.path(), false);
    let app = router(st.clone());
    let gate = Gate::holding(&["ds"]);
    let hook = gate.hook();
    st.catalog
        .replay_progress("ds")
        .unwrap()
        .on_progress(move || hook("ds"));
    let opening = startup::spawn(
        st.clone(),
        pending,
        options(None, 1),
        |_, _| Ok(()),
        |e| panic!("{e}"),
    );
    gate.wait_entered("ds");
    let all = get_uri(&app, "/api/v1/server/ready").await;
    let one = get_uri(&app, "/api/v1/datasets/ds/ready").await;
    let query = get_uri(&app, "/ds/sparql?query=ASK%7B%7D").await;
    gate.release("ds");
    assert_eq!(query.json()["code"], "dataset-opening");
    for response in [all, one] {
        assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
        let doc = response.json();
        assert_eq!(doc["status"], "starting");
        let ds = &doc["datasets"][0];
        assert_eq!(ds["state"], "opening");
        let replay = &ds["replay"];
        let bytes = replay["bytesScanned"].as_u64().unwrap();
        assert!(
            bytes > 0 && bytes < replay["totalBytes"].as_u64().unwrap(),
            "{doc}"
        );
    }
    eventually("replay finishes", || opening.is_finished());
    opening.stop_and_join();
    let doc = get_json(&app, "/api/v1/datasets/ds/ready").await;
    assert_eq!(doc["datasets"][0]["state"], "open");
    assert!(doc["datasets"][0].get("replay").is_none());
    assert!(st.catalog.replay_progress("ds").is_none());
    assert!(
        ask_bool(
            &app,
            &format!("/ds/sparql?query={}", enc("ASK { <urn:ds> <urn:p> 65539 }")),
            None
        )
        .await
    );
}

#[cfg(all(feature = "geo", feature = "text"))]
#[tokio::test(flavor = "multi_thread")]
async fn degraded_indexes_leave_rdf_available_under_require_all() {
    for (index, file, config, query, operation) in [
        (
            "text",
            "text.json",
            r#"{"format":999}"#,
            r#"SELECT ?s WHERE { ?s <http://jena.apache.org/text#query> "hello" }"#,
            "/api/v1/datasets/ds/search/text?q=hello",
        ),
        (
            "vector",
            "vector.json",
            "broken",
            r#"SELECT ?s WHERE { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:p> "hello" 1) }"#,
            "/api/v1/datasets/ds/indexes/vector/items/recall",
        ),
        (
            "geo",
            "geo.json",
            r#"{"formatVersion":999}"#,
            "SELECT ?s WHERE { ?s <http://jena.apache.org/spatial#withinBox> (0 0 5 5) }",
            "/api/v1/datasets/ds/search/geo?bbox=0,0,5,5",
        ),
    ] {
        let dir = data_dir(&["ds"], false);
        let path = dir.path().join("databases/ds").join(file);
        std::fs::write(&path, config).unwrap();
        let (st, pending) = deferred(dir.path(), false);
        let app = router(st.clone());
        let mut opts = options(None, 1);
        opts.require_all = true;
        let opening = startup::spawn(st.clone(), pending, opts, |_, _| Ok(()), |e| panic!("{e}"));
        eventually("degraded startup", || opening.is_finished());
        opening.stop_and_join();
        assert!(st.catalog.refusals().is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), config);
        let ready = get_json(&app, "/api/v1/server/ready").await;
        assert_eq!(ready["status"], "degraded", "{ready}");
        assert_eq!(ready["ready"], true);
        let item = &ready["datasets"][0];
        assert_eq!(item["state"], "degraded");
        assert_eq!(item["ready"], true);
        let details = &item["degradedIndexes"];
        assert_eq!(details.as_array().unwrap().len(), 1);
        assert_eq!(details[0]["index"], index);
        assert!(
            details[0]["reason"]
                .as_str()
                .unwrap()
                .contains(if index == "geo" { "999" } else { file }),
            "{ready}"
        );
        for path in [
            "/api/v1/datasets/ds/ready",
            "/$/server",
            "/$/datasets",
            "/$/datasets/ds",
            "/$/stats/ds",
            &format!("/api/v1/datasets/ds/indexes/{index}"),
        ] {
            let doc = get_json(&app, path).await;
            let ds = if doc["datasets"].is_array() {
                &doc["datasets"][0]
            } else {
                &doc
            };
            assert_eq!(ds["state"], "degraded", "{path} {doc}");
            assert_eq!(&ds["degradedIndexes"], details, "{path} {doc}");
        }
        let metrics = get_json(&app, "/$/metrics?format=json").await;
        assert_eq!(metrics["datasetStates"]["degraded"], 1);
        assert_eq!(metrics["datasetStates"]["open"], 0);
        assert_eq!(metrics["ready"], true);
        assert_eq!(metrics["status"], "degraded");
        let (update, _) = sparql_update(&app, "INSERT DATA { <urn:new> <urn:p> 2 }", None).await;
        assert!(update.status.is_success(), "{}", update.text());
        assert!(
            ask_bool(
                &app,
                &format!(
                    "/ds/sparql?query={}",
                    enc("ASK { <urn:ds> <urn:p> ?o . <urn:new> <urn:p> 2 }")
                ),
                None
            )
            .await
        );
        let search = |q: &str| empty_req("GET", &format!("/ds/sparql?query={}", enc(q)));
        let mut requests = vec![
            search(query),
            empty_req(if index == "vector" { "POST" } else { "GET" }, operation),
        ];
        if index == "vector" {
            requests.push(search(r#"SELECT ?s { VALUES ?q { "hello" } (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:p> ?q 1 "metric:dot") }"#));
        } else if index == "geo" {
            requests.push(search(
                "SELECT ?s { ?s <http://www.opengis.net/ont/geosparql#sfWithin> ?o }",
            ));
            requests.push(search(
                r#"PREFIX geo: <http://www.opengis.net/ont/geosparql#>
                SELECT (<http://www.opengis.net/def/function/geosparql/metricDistance>(
                    "POINT(1 1)"^^geo:wktLiteral, "POINT(2 2)"^^geo:wktLiteral) AS ?d) WHERE {}"#,
            ));
        }
        for request in requests {
            let r = send(&app, request).await;
            assert_eq!(
                r.status,
                StatusCode::SERVICE_UNAVAILABLE,
                "{index} {}",
                r.text()
            );
            let error = r.json();
            assert_eq!(error["code"], "index-degraded", "{error}");
            assert_eq!(error["index"], index);
            assert_eq!(error["state"], "degraded");
            assert!(!r.text().contains(file));
        }
    }
}
