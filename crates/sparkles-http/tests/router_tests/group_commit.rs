//! Group commit reaches real persistent HTTP updates; every request retains its receipt
//! and the final durable dataset survives reopening.
use super::*;

/// Wait for actual enqueue events without occupying a Tokio worker.
async fn append_events(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<()>,
    count: usize,
) -> Result<(), String> {
    for n in 0..count {
        match tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
            Ok(Some(())) => {}
            other => return Err(format!("append event {}/{count}: {other:?}", n + 1)),
        }
    }
    Ok(())
}

#[test]
fn persistent_protocol_writes_bypass_a_saturated_query_pool() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let server = rt.block_on(async { server_with_type(DbType::Persistent) });
    rt.block_on(async {
        let (release, reader) = std::sync::mpsc::channel();
        let (started, ready) = tokio::sync::oneshot::channel();
        let busy = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            reader.recv_timeout(Duration::from_secs(15)).unwrap();
        });
        ready.await.unwrap();
        let responses = tokio::time::timeout(Duration::from_secs(10), async {
            let (update, _) = sparql_update(
                &server.app,
                "INSERT DATA { <urn:s> <urn:p> <urn:o> . }",
                None,
            )
            .await;
            let graph = send(
                &server.app,
                req(
                    "POST",
                    "/ds/data?default",
                    Some("text/turtle"),
                    "<urn:g> <urn:p> <urn:o> .",
                ),
            )
            .await;
            (update, graph)
        })
        .await;
        release.send(()).unwrap();
        busy.await.unwrap();
        let (update, graph) = responses.expect("writes queued behind the reader");
        assert!(update.status.is_success(), "{}", update.text());
        assert!(graph.status.is_success(), "{}", graph.text());
    });
    server.state.shutdown_writers(Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persistent_updates_keep_independent_durable_receipts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("dataset");
    let opts = StoreOptions {
        group_commit: true,
        ..Default::default()
    };
    let state = Arc::new(
        AppState::new(&temp.path().join("server"), opts, Duration::from_secs(30)).unwrap(),
    );
    let dataset = state.attach("ds", DbType::Persistent, Some(&root)).unwrap();
    assert!(dataset.store.options().group_commit);
    let app = router(state.clone());
    let mut writers = tokio::task::JoinSet::new();
    for n in 0..32 {
        let app = app.clone();
        writers.spawn(async move {
            let (r, headers) = sparql_update(
                &app,
                &format!("INSERT DATA {{ <urn:s{n}> <urn:p> <urn:o> }}"),
                None,
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            assert_eq!(r.json()["inserted"], 1);
            assert_eq!(r.json()["deleted"], 0);
            commit_header(&headers)
        });
    }
    let mut receipts = Vec::new();
    while let Some(receipt) = writers.join_next().await {
        receipts.push(receipt.unwrap());
    }
    receipts.sort_unstable();
    assert_eq!(receipts, (1..=32).collect::<Vec<_>>());
    assert_eq!(dataset.store.snapshot().len(), 32);
    assert_eq!(dataset.store.snapshot().commit, 32);
    let snapshot = dataset.store.snapshot();
    let predicate = snapshot.lookup_iri("urn:p").unwrap();
    let object = snapshot.lookup_iri("urn:o").unwrap();
    for n in 0..32 {
        let subject = snapshot.lookup_iri(&format!("urn:s{n}")).unwrap();
        assert!(
            snapshot
                .contains(&[subject, predicate, object, sparkles::id::Id::DEFAULT_GRAPH])
                .unwrap()
        );
    }
    drop(snapshot);
    let (r, h) = sparql_update(&app, "INSERT DATA { <urn:s0> <urn:p> <urn:o> }", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], 0);
    assert_eq!(commit_header(&h), 32, "a no-op is not credited as a commit");
    drop(dataset);
    drop(app);
    drop(state);
    let reopened = sparkles::store::Store::open(&root, Default::default()).unwrap();
    assert_eq!(reopened.snapshot().len(), 32);
    assert_eq!(reopened.snapshot().commit, 32);
}

/// Spec X09 A4: a synchronization that fails during a fence of several commits fails every
/// one of their requests with 503, publishes none of them, and leaves the writer refusing
/// later writes. The failure is counted. The commit before the fence is acknowledged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_fence_fails_every_request_of_its_group_with_503() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("dataset");
    let opts = StoreOptions {
        group_commit: true,
        ..Default::default()
    };
    let state = Arc::new(
        AppState::new(&temp.path().join("server"), opts, Duration::from_secs(30)).unwrap(),
    );
    let dataset = state.attach("ds", DbType::Persistent, Some(&root)).unwrap();
    let app = router(state.clone());
    // the first commit's fence waits, so that the others queue behind it
    let (hit_tx, hit) = std::sync::mpsc::channel();
    let (go_tx, go) = std::sync::mpsc::channel::<()>();
    let go = std::sync::Mutex::new(go);
    let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pause_timeout = timed_out.clone();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let armed = dataset.clone();
    dataset.store.set_failpoint(
        "group-sealed",
        Some(Arc::new(move |_| {
            match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => {
                    let _ = hit_tx.send(());
                    if go
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .is_err()
                    {
                        pause_timeout.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                // the fence that holds the other nine commits fails its synchronization
                1 => armed.store.fail_next_group_sync(),
                _ => {}
            }
        })),
    );
    let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut writers = tokio::task::JoinSet::new();
    let spawn = |writers: &mut tokio::task::JoinSet<StatusCode>, n: usize| {
        let app = app.clone();
        let completed = completed.clone();
        writers.spawn(async move {
            let (r, _) = sparql_update(
                &app,
                &format!("INSERT DATA {{ <urn:s{n}> <urn:p> <urn:o> }}"),
                None,
            )
            .await;
            completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            r.status
        });
    };
    spawn(&mut writers, 0);
    let observed = async {
        tokio::task::spawn_blocking(move || hit.recv_timeout(Duration::from_secs(10)))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("first seal: {e}"))?;
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        dataset.store.set_failpoint(
            "group-appended",
            Some(Arc::new(move |_| {
                let _ = tx.send(());
            })),
        );
        for n in 1..10 {
            spawn(&mut writers, n);
        }
        append_events(&mut events, 9).await?;
        Ok::<_, String>((
            dataset.store.snapshot().commit,
            completed.load(std::sync::atomic::Ordering::SeqCst),
        ))
    }
    .await;
    let _ = go_tx.send(());
    let mut statuses = Vec::new();
    while let Some(status) = writers.join_next().await {
        statuses.push(status);
    }
    dataset.store.set_failpoint("group-sealed", None);
    dataset.store.set_failpoint("group-appended", None);
    assert!(
        !timed_out.load(std::sync::atomic::Ordering::SeqCst),
        "held fence exceeded its deadline"
    );
    assert_eq!(
        observed.unwrap(),
        (0, 0),
        "no queued request completed or published"
    );
    let statuses: Vec<_> = statuses.into_iter().map(Result::unwrap).collect();
    let ok = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    let unavailable = statuses
        .iter()
        .filter(|s| **s == StatusCode::SERVICE_UNAVAILABLE)
        .count();
    assert_eq!((ok, unavailable), (1, 9), "{statuses:?}");
    assert_eq!(
        dataset.store.snapshot().commit,
        1,
        "only the first commit was published"
    );
    assert_eq!(dataset.store.commit_metrics().failures, 1);
    let (r, _) = sparql_update(&app, "INSERT DATA { <urn:later> <urn:p> <urn:o> }", None).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    drop(dataset);
    drop(app);
    drop(state);
    // The head is at or after the commit acknowledged before the fence. Complete
    // unacknowledged records may recover, but never as a gap.
    let reopened = sparkles::store::Store::open(&root, Default::default()).unwrap();
    let snap = reopened.snapshot();
    assert!(snap.commit >= 1, "the acknowledged commit was lost");
    let id = |iri: &str| {
        snap.lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new(iri).unwrap()))
            .unwrap_or_else(|| panic!("{iri} is not in the reopened store"))
    };
    let acknowledged = [
        id("urn:s0"),
        id("urn:p"),
        id("urn:o"),
        sparkles::id::Id::DEFAULT_GRAPH,
    ];
    assert!(
        snap.contains(&acknowledged).unwrap(),
        "the acknowledged insert is missing after reopening"
    );
    assert_eq!(snap.len(), snap.commit);
}

/// Spec X09 A6 and section 6: 32 concurrent writes of each HTTP kind join the group, each
/// keeps its own receipt, and every commit message is recorded. The first fence waits, so
/// that the others queue behind it and share the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_http_write_kind_groups_and_keeps_its_receipt_and_message() {
    for kind in [
        "update",
        "graph-post",
        "graph-put",
        "graph-delete",
        "upload",
        "patch",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("dataset");
        let opts = StoreOptions {
            group_commit: true,
            ..Default::default()
        };
        let state = Arc::new(
            AppState::new(&temp.path().join("server"), opts, Duration::from_secs(30)).unwrap(),
        );
        let dataset = state.attach("ds", DbType::Persistent, Some(&root)).unwrap();
        let app = router(state.clone());
        // an empty dataset takes a Graph Store write through the bulk loader, so it starts
        // with data, and a delete needs a graph per request
        let seeds = if kind == "graph-delete" { 32 } else { 1 };
        for n in 0..seeds {
            let (r, _) = sparql_update(
                &app,
                &format!("INSERT DATA {{ GRAPH <urn:g{n}> {{ <urn:seed> <urn:p> {n} }} }}"),
                None,
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        }
        let before = dataset.store.snapshot().commit;
        let fences_before =
            dataset.store.commit_metrics().sync[sparkles::store::SyncPath::Group as usize].count();
        let (hit_tx, hit) = std::sync::mpsc::channel();
        let (go_tx, go) = std::sync::mpsc::channel::<()>();
        let go = std::sync::Mutex::new(go);
        let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pause_timeout = timed_out.clone();
        let first = std::sync::atomic::AtomicBool::new(true);
        dataset.store.set_failpoint(
            "group-sealed",
            Some(Arc::new(move |_| {
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    let _ = hit_tx.send(());
                    if go
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .is_err()
                    {
                        pause_timeout.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            })),
        );
        let request = |n: usize| -> Request<Body> {
            let message = format!("write {n}");
            let b = Request::builder().header("sparkles-commit-message", message);
            match kind {
                "update" => b
                    .method("POST")
                    .uri("/ds/update")
                    .header(header::CONTENT_TYPE, "application/sparql-update")
                    .body(Body::from(format!(
                        "INSERT DATA {{ <urn:s{n}> <urn:p> <urn:o> }}"
                    ))),
                "graph-post" => b
                    .method("POST")
                    .uri(format!("/ds/data?graph=urn:g{n}"))
                    .header(header::CONTENT_TYPE, "text/turtle")
                    .body(Body::from("<urn:s> <urn:p> 1 .")),
                "graph-put" => b
                    .method("PUT")
                    .uri(format!("/ds/data?graph=urn:g{n}"))
                    .header(header::CONTENT_TYPE, "text/turtle")
                    .body(Body::from("<urn:s> <urn:p> 1 .")),
                "graph-delete" => b
                    .method("DELETE")
                    .uri(format!("/ds/data?graph=urn:g{n}"))
                    .body(Body::empty()),
                "upload" => b
                    .method("POST")
                    .uri("/ds/upload")
                    .header(header::CONTENT_TYPE, "text/turtle")
                    .body(Body::from(format!("<urn:s{n}> <urn:p> 1 ."))),
                _ => b
                    .method("POST")
                    .uri("/ds/patch")
                    .header(header::CONTENT_TYPE, "application/rdf-patch")
                    .body(Body::from(format!("A <urn:s{n}> <urn:p> 1 ."))),
            }
            .unwrap()
        };
        let mut writers = tokio::task::JoinSet::new();
        let spawn = |writers: &mut tokio::task::JoinSet<(usize, u64)>, n: usize| {
            let app = app.clone();
            let req = request(n);
            writers.spawn(async move {
                let (r, h) = send_h(&app, req).await;
                assert!(r.status.is_success(), "{n}: {} {}", r.status, r.text());
                (n, commit_header(&h))
            });
        };
        spawn(&mut writers, 0);
        let observed = async {
            tokio::task::spawn_blocking(move || hit.recv_timeout(Duration::from_secs(10)))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("{kind} first seal: {e}"))?;
            let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            dataset.store.set_failpoint(
                "group-appended",
                Some(Arc::new(move |_| {
                    let _ = tx.send(());
                })),
            );
            for n in 1..32 {
                spawn(&mut writers, n);
            }
            append_events(&mut events, 31).await?;
            Ok::<_, String>(dataset.store.snapshot().commit)
        }
        .await;
        let _ = go_tx.send(());
        let mut receipts = Vec::new();
        while let Some(r) = writers.join_next().await {
            receipts.push(r);
        }
        dataset.store.set_failpoint("group-sealed", None);
        dataset.store.set_failpoint("group-appended", None);
        assert!(
            !timed_out.load(std::sync::atomic::Ordering::SeqCst),
            "{kind}: held fence exceeded its deadline"
        );
        assert_eq!(observed.unwrap(), before, "{kind}: published while held");
        let receipts: Vec<_> = receipts.into_iter().map(Result::unwrap).collect();
        let mut seqs: Vec<u64> = receipts.iter().map(|r| r.1).collect();
        seqs.sort_unstable();
        assert_eq!(
            seqs,
            (before + 1..=before + 32).collect::<Vec<_>>(),
            "{kind}"
        );
        let m = dataset.store.commit_metrics();
        assert_eq!(
            m.fallbacks.iter().sum::<u64>(),
            0,
            "{kind}: {:?}",
            m.fallbacks
        );
        let fences = m.sync[sparkles::store::SyncPath::Group as usize].count() - fences_before;
        assert_eq!(fences, 2, "{kind}: fences for 32 writes");
        for (n, seq) in receipts {
            let a = dataset.store.annotation(seq).unwrap();
            assert_eq!(a.message.as_deref(), Some(format!("write {n}").as_str()));
        }
        drop(dataset);
        drop(app);
        drop(state);
        let reopened = sparkles::store::Store::open(&root, Default::default()).unwrap();
        assert_eq!(reopened.snapshot().commit, before + 32, "{kind}");
        for seq in before + 1..=before + 32 {
            assert!(reopened.annotation(seq).is_some(), "{kind}: commit {seq}");
        }
    }
}

async fn http_patch_abort_case(fail: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("dataset");
    let opts = StoreOptions {
        group_commit: true,
        ..Default::default()
    };
    let state = Arc::new(
        AppState::new(&temp.path().join("server"), opts, Duration::from_secs(30)).unwrap(),
    );
    let dataset = state.attach("ds", DbType::Persistent, Some(&root)).unwrap();
    let app = router(state.clone());
    let (prior, _) = send_h(
        &app,
        Request::post("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .header("sparkles-commit-message", "published")
            .body(Body::from(
                "INSERT DATA { <urn:published> <urn:p> <urn:o> }",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(prior.status, StatusCode::OK, "{}", prior.text());
    let prior = dataset.store.commit(1).unwrap();
    let (hit_tx, hit) = tokio::sync::mpsc::unbounded_channel();
    let mut hit = hit;
    let (go_tx, go) = std::sync::mpsc::channel();
    let go = std::sync::Mutex::new(go);
    let first = std::sync::atomic::AtomicBool::new(true);
    let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let deadline = expired.clone();
    dataset.store.set_failpoint(
        "group-sealed",
        Some(Arc::new(move |_| {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let _ = hit_tx.send(());
                if go
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .is_err()
                {
                    deadline.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        })),
    );
    let held = tokio::spawn({
        let app = app.clone();
        async move {
            sparql_update(
                &app,
                "INSERT DATA { <urn:unpublished> <urn:p> <urn:o> }",
                None,
            )
            .await
        }
    });
    let mut abort = None;
    let observed = async {
        let event = tokio::time::timeout(Duration::from_secs(5), hit.recv())
            .await
            .map_err(|e| format!("predecessor seal: {e}"))?;
        if event.is_none() {
            return Err("seal channel closed".to_string());
        }
        let task = tokio::spawn({
            let app = app.clone();
            async move {
                send_h(
                    &app,
                    Request::post("/ds/patch")
                        .header(header::CONTENT_TYPE, "application/rdf-patch")
                        .header(header::ACCEPT, "application/x-sparkles+json")
                        .body(Body::from(
                            "TX .\nA <urn:discarded> <urn:p> <urn:o> .\nTA .\n",
                        ))
                        .unwrap(),
                )
                .await
            }
        });
        abort = Some(task);
        let result = tokio::time::timeout(Duration::from_secs(5), abort.as_mut().unwrap()).await;
        let result = match result {
            Ok(completed) => {
                abort = None;
                completed.map_err(|e| e.to_string())?
            }
            Err(e) => return Err(format!("plain abort did not finish: {e}")),
        };
        Ok::<_, String>((result, dataset.store.snapshot().commit))
    }
    .await;
    if fail {
        dataset.store.fail_next_group_sync();
    }
    let _ = go_tx.send(());
    dataset.store.set_failpoint("group-sealed", None);
    let held = held.await;
    if let Some(abort) = abort {
        let _ = abort.await;
    }
    assert!(
        !expired.load(std::sync::atomic::Ordering::SeqCst),
        "predecessor fence expired"
    );
    let ((response, headers), published) = observed.unwrap();
    let held = held.unwrap().0;
    assert_eq!(
        held.status,
        if fail {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::OK
        },
        "{}",
        held.text()
    );
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(published, prior.seq);
    assert_eq!(
        commit_header(&headers),
        prior.seq,
        "HTTP abort header reports only published identity"
    );
    let body = response.json();
    assert_eq!(body["commit"]["seq"], prior.seq);
    assert_eq!(body["commit"]["message"], "published");
    assert_eq!(body["committed"], false);
    assert_eq!(body["aborted"], true);
    assert_eq!(body["prevChecked"], false);
    assert_eq!(body["inserted"], 0);
    assert_eq!(body["deleted"], 0);
    assert_eq!(dataset.store.snapshot().len(), if fail { 1 } else { 2 });
    drop(dataset);
    drop(app);
    drop(state);
    let reopened = sparkles::store::Store::open(&root, Default::default()).unwrap();
    assert_eq!(reopened.commit(prior.seq), Some(prior));
    assert_eq!(
        reopened.annotation(prior.seq).unwrap().message.as_deref(),
        Some("published")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_plain_patch_abort_reports_published_success() {
    http_patch_abort_case(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_plain_patch_abort_reports_published_failure() {
    http_patch_abort_case(true).await;
}

/// A10: `/$/stats/{ds}` and the JSON metrics snapshot report `groupCommit` per dataset.
/// Persistent datasets group commits by default, the option off (`--no-group-commit`)
/// turns it off, and an in-memory dataset never groups. Two datasets with different
/// settings share one server, so each answer must come from its own dataset's entry.
#[tokio::test]
async fn metrics_report_group_commit_on_by_default_and_off_when_asked() {
    for (opts, other_opts) in [
        (
            StoreOptions::default(),
            StoreOptions {
                group_commit: false,
                ..Default::default()
            },
        ),
        (
            StoreOptions {
                group_commit: false,
                ..Default::default()
            },
            StoreOptions::default(),
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                &temp.path().join("server"),
                opts.clone(),
                Duration::from_secs(30),
            )
            .unwrap(),
        );
        let ds = state
            .attach("ds", DbType::Persistent, Some(&temp.path().join("ds")))
            .unwrap();
        // another dataset of the same server with the opposite setting, attached with
        // its own defaults (`AppState::attach` uses the server's)
        state.catalog.set_defaults(sparkles::DatasetOptions {
            store: other_opts.clone(),
            ..Default::default()
        });
        state
            .catalog
            .attach(
                "other",
                sparkles::catalog::Attach::Directory(temp.path().join("other")),
            )
            .unwrap();
        let other = state.get("other").unwrap();
        let mem = state.attach("mem", DbType::Mem, None).unwrap();
        let expected = [
            ("ds", opts.group_commit),
            ("other", other_opts.group_commit),
            ("mem", false),
        ];
        assert_eq!(ds.store.groups_commits(), opts.group_commit);
        assert_eq!(other.store.groups_commits(), other_opts.group_commit);
        assert!(!mem.store.groups_commits());
        let app = router(state.clone());
        let metrics = send(
            &app,
            Request::get("/$/metrics?format=json")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let metrics = metrics.json();
        for (name, on) in expected {
            let stats = send(
                &app,
                Request::get(format!("/$/stats/{name}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(
                stats.json()["groupCommit"],
                serde_json::json!(on),
                "/$/stats/{name}"
            );
            let entry = metrics["datasets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["name"] == name)
                .unwrap_or_else(|| panic!("no metrics entry for {name}: {metrics}"));
            assert_eq!(
                entry["groupCommit"],
                serde_json::json!(on),
                "metrics of {name}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_feed_refuses_overlap_while_readers_see_only_durable_observations() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("dataset");
    let state = Arc::new(
        AppState::new(
            &temp.path().join("server"),
            StoreOptions {
                group_commit: true,
                ..Default::default()
            },
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let ds = state.attach("ds", DbType::Persistent, Some(&root)).unwrap();
    let app = router(state.clone());
    let request = |source: &str, n: u64| {
        Request::post("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .header("Sparkles-Write-Source", source)
            .body(Body::from(format!(
                "INSERT DATA {{ <urn:reading:{n}> <urn:time> {n} }}"
            )))
            .unwrap()
    };
    let bad = send(&app, request("two sources", 0)).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let (go, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(Some(wait));
    ds.store.set_failpoint(
        "group-sealed",
        Some(Arc::new(move |_| {
            if let Some(rx) = wait.lock().unwrap().take() {
                entered_tx.send(()).unwrap();
                rx.recv_timeout(Duration::from_secs(15)).unwrap();
            }
        })),
    );
    let writer = app.clone();
    let first = tokio::spawn(async move { send_h(&writer, request("sensor-a", 1)).await });
    tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    let (r, h) = send_h(&app, request("sensor-a", 2)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json()["code"], "write-backpressure");
    assert_eq!(h[header::RETRY_AFTER], "1");
    let q = "SELECT * WHERE { ?s <urn:time> ?t }";
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), select_rows(&app, q))
            .await
            .unwrap(),
        0
    );
    go.send(()).unwrap();
    let (r, h) = first.await.unwrap();
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(commit_header(&h), 1);
    let (r, h) = send_h(&app, request("sensor-a", 2)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(commit_header(&h), 2);
    assert_eq!(select_rows(&app, q).await, 2);
    drop((ds, app, state));
    let db = sparkles::store::Store::open(&root, Default::default()).unwrap();
    assert_eq!(db.snapshot().commit, 2);
    assert_eq!(db.snapshot().len(), 2);
}

/// Pace four independent instruments from a fixed clock. A slow writer accumulates
/// lag instead of lowering the offered rate. Report latency separately from correctness.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "paced persistent write and read workload"]
async fn timed_observations_with_concurrent_readers() {
    use tokio::time::{Instant, sleep_until};
    const SECONDS: u64 = 10;
    for rate in [80u64, 400] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("dataset");
        let state = Arc::new(
            AppState::new(
                &temp.path().join("server"),
                StoreOptions::default(),
                Duration::from_secs(30),
            )
            .unwrap(),
        );
        let ds = state.attach("ds", DbType::Persistent, Some(&root)).unwrap();
        assert!(ds.store.groups_commits());
        let app = router(state.clone());
        let mut writers = tokio::task::JoinSet::new();
        let mut readers = tokio::task::JoinSet::new();
        let start = Instant::now();
        let count = rate * SECONDS;
        for source in 0..4 {
            let app = app.clone();
            writers.spawn(async move {
                let mut receipts = Vec::new();
                for n in (source..count).step_by(4) {
                    let due = start + Duration::from_secs_f64(n as f64 / rate as f64);
                    sleep_until(due).await;
                    let req = Request::post("/ds/update")
                        .header(header::CONTENT_TYPE, "application/sparql-update")
                        .header("Sparkles-Write-Source", format!("sensor-{source}"))
                        .body(Body::from(format!(
                            "INSERT DATA {{ <urn:reading:{n}> <urn:time> {} }}",
                            n * 1_000_000 / rate
                        )))
                        .unwrap();
                    let (r, h) = send_h(&app, req).await;
                    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
                    receipts.push((commit_header(&h), due.elapsed()));
                }
                assert!(receipts.windows(2).all(|w| w[0].0 < w[1].0));
                receipts
            });
        }
        for _ in 0..2 {
            let app = app.clone();
            readers.spawn(async move {
                let mut samples = Vec::new();
                for n in 0..SECONDS * 50 {
                    sleep_until(start + Duration::from_millis(20 * n)).await;
                    let now = Instant::now();
                    let rows =
                        select_rows(&app, "SELECT * WHERE { ?s <urn:time> ?t } LIMIT 1").await;
                    samples.push(now.elapsed());
                    assert!(rows <= 1);
                }
                samples
            });
        }
        let mut receipts = Vec::new();
        while let Some(task) = writers.join_next().await {
            receipts.extend(task.unwrap());
        }
        let elapsed = start.elapsed();
        receipts.sort_unstable();
        assert!(receipts.iter().map(|r| r.0).eq(1..=count));
        let mut reads = Vec::new();
        while let Some(task) = readers.join_next().await {
            reads.extend(task.unwrap());
        }
        reads.sort_unstable();
        receipts.sort_unstable_by_key(|r| r.1);
        eprintln!(
            "rate={rate}/s accepted={count} elapsed={elapsed:?} write_due_to_ack_p99={:?} reads={} reader_p99={:?} reader_max={:?}",
            receipts[(receipts.len() * 99).div_ceil(100) - 1].1,
            reads.len(),
            reads[(reads.len() * 99).div_ceil(100) - 1],
            reads.last().unwrap()
        );
        drop((ds, app, state));
        let db = sparkles::store::Store::open(&root, Default::default()).unwrap();
        assert_eq!(db.snapshot().commit, count);
        assert_eq!(db.snapshot().len(), count);
    }
}
