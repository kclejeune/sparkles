//! Authorization and transport lifecycle for session tools.
use super::stored_update::{call_for, grant, run, user, writable};
use super::*;
use crate::auth::{Endpoint, Level, Principal};
use crate::mcp::retained::ResponseSlot;
use std::sync::atomic::{AtomicBool, Ordering};

const QUERY: &str = "SELECT ?s WHERE { ?s <http://ex.org/age> ?age }";

#[tokio::test]
async fn dataset_reads_obey_graph_and_query_endpoint_grants() {
    let s = writable();
    let mut g = grant(Level::Read, None);
    g.graphs = Some(vec!["urn:allowed".into()]);
    let restricted = user("limited", vec![g]);
    assert_eq!(
        run(&s, &restricted, "get_query_reasoning", json!({}))
            .await
            .unwrap_err()
            .status,
        403
    );
    let mut g = grant(Level::Read, None);
    g.endpoints = Some(vec![Endpoint::GspR]);
    let p = user("gsp", vec![g]);
    for (tool, args) in [
        ("get_query_reasoning", json!({})),
        ("list_jobs", json!({})),
        ("get_job", json!({"run":uuid::Uuid::new_v4()})),
    ] {
        assert_eq!(
            run(&s, &p, tool, args).await.unwrap_err().status,
            403,
            "{tool}"
        );
    }
}

/// A caller without the `query` endpoint is refused before `atCommit` or `at` is
/// resolved, so no answer depends on which past states exist (C33, item 1759).
#[tokio::test]
async fn query_grants_are_checked_before_history_is_resolved() {
    let s = fixture_server();
    let mut info = grant(Level::Read, None);
    info.endpoints = Some(vec![Endpoint::Info]);
    let info = user("info-only", vec![info]);
    let reader = user("reader", vec![grant(Level::Read, None)]);
    for (tool, args) in [
        ("find_paths", json!({"source": "ex:alice"})),
        ("search_semantic", json!({"query": "people"})),
        ("recall", json!({"seeds": ["ex:alice"]})),
        ("describe_resource", json!({"iri": "ex:alice"})),
        ("check_query", json!({"query": QUERY})),
        ("why_empty", json!({"query": QUERY})),
        ("explain_query", json!({"query": QUERY})),
        ("sparql_query", json!({"query": QUERY})),
        ("graph_algorithm", json!({"algorithm": "pageRank"})),
        (
            "similar_entities",
            json!({"predicate": "ex:vec", "vector": [1.0]}),
        ),
    ] {
        let mut unknown = args.clone();
        unknown["atCommit"] = json!(50000);
        // the state does not exist, which only a caller with the grant learns
        let e = run(&s, &reader, tool, unknown.clone()).await.unwrap_err();
        assert_eq!(&*e.code, "unknown-commit", "{tool}: {}", e.message);
        let mut named = args.clone();
        named["at"] = json!("snapshot:absent");
        for args in [unknown, named, args] {
            let e = run(&s, &info, tool, args).await.unwrap_err();
            assert_eq!((e.status, &*e.code), (403, "forbidden"), "{tool}");
            assert!(!e.message.contains("head is"), "{tool}: {}", e.message);
        }
    }
    // a recall that names a policy selects an evidence view instead of a snapshot
    let args = json!({"seeds": ["ex:alice"], "reviewPolicy": "p", "atCommit": 50000});
    let e = run(&s, &info, "recall", args).await.unwrap_err();
    assert_eq!((e.status, &*e.code), (403, "forbidden"));
}

#[tokio::test]
async fn reasoning_uses_the_info_endpoint_graph_view() {
    let s = writable();
    let mut info = grant(Level::Read, None);
    info.endpoints = Some(vec![Endpoint::Info]);
    let mut query = grant(Level::Read, None);
    query.endpoints = Some(vec![Endpoint::Query]);
    query.graphs = Some(vec!["urn:allowed".into()]);
    let p = user("whole-info", vec![info, query]);
    assert!(p.restricted("t"));
    assert!(run(&s, &p, "get_query_reasoning", json!({})).await.is_ok());
}

#[tokio::test]
async fn restricted_view_and_non_admin_writes_are_refused() {
    let s = writable();
    let ds = s.state.get("t").unwrap();
    ds.dataset
        .views()
        .put("people", sparkles::incr::ViewDef::table(QUERY))
        .unwrap();
    ds.dataset
        .views()
        .wait_built("people", Duration::from_secs(5))
        .unwrap();
    let mut g = grant(Level::Admin, None);
    g.graphs = Some(vec!["urn:allowed".into()]);
    let restricted = user("limited", vec![g]);
    assert_eq!(
        run(&s, &restricted, "read_view", json!({"name":"people"}))
            .await
            .unwrap_err()
            .status,
        403
    );
    let writer = user("writer", vec![grant(Level::Write, None)]);
    let preview = run(
        &s,
        &Principal::local(),
        "merge_branch",
        json!({"source":"dev"}),
    )
    .await
    .unwrap();
    for p in [&writer, &restricted] {
        for (tool, args) in [
            ("put_view", json!({"name":"other","view":{"query":QUERY}})),
            ("set_gate", json!({"branch":"main","suites":[]})),
            (
                "merge_branch",
                json!({"source":"dev","dryRun":false,"expect":preview["expect"],
                "gateOverride":{"reason":"reviewed","checks":["urn:check"]}}),
            ),
        ] {
            assert_eq!(
                run(&s, p, tool, args).await.unwrap_err().status,
                403,
                "{tool}"
            );
        }
    }
    assert!(ds.dataset.views().get("other").is_none());
}

async fn watch(s: &McpServer) -> String {
    let result = run(
        s,
        &Principal::local(),
        "watch_query",
        json!({"query":QUERY}),
    )
    .await
    .unwrap();
    result["uri"].as_str().unwrap().to_owned()
}

async fn read(s: &McpServer, uri: &str) -> Value {
    let (_, text) = s
        .read_resource(uri, call_for(Principal::local()))
        .await
        .ok()
        .expect("read live page");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn oversized_live_event_closes_the_resource() {
    for (max_rows, max_bytes) in [(1, 4096), (20, 64)] {
        let s = server_with(
            &[("t", &[FIXTURE])],
            McpConfig {
                max_rows,
                max_bytes,
                ..Default::default()
            },
        );
        let uri = watch(&s).await;
        assert!(
            s.read_resource(&uri, call_for(Principal::local()))
                .await
                .is_err()
        );
        assert!(s.live.lock().is_empty());
    }
}

#[tokio::test]
async fn cancelled_watch_releases_the_subscriber_permit() {
    let s = fixture_server();
    let key = Principal::local().rate_key();
    let mut request = s.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let delivery = request.track_delivery(cancel.clone());
    let uri = watch(&request).await;
    assert!(s.state.admission.subscribe(key.clone(), 1).is_err());
    cancel.store(true, Ordering::Release);
    drop(request);
    drop(delivery);
    assert!(!s.live.lock().contains_key(&uri));
    assert!(s.state.admission.subscribe(key, 1).is_ok());
}

#[tokio::test]
async fn unread_snapshot_does_not_hide_later_notifications() {
    let s = server_with(
        &[("t", &[FIXTURE])],
        McpConfig {
            watch_interval: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let uri = watch(&s).await;
    let mut watcher = s.watcher(
        Principal::local(),
        &notify::Watch {
            uris: vec![uri.clone()],
            ..Default::default()
        },
    );
    for n in 1..=2 {
        load(
            &s.state.get("t").unwrap(),
            &format!("<urn:s{n}> <http://ex.org/age> {n} ."),
        );
        let change = tokio::time::timeout(Duration::from_secs(5), watcher.next())
            .await
            .unwrap();
        assert!(matches!(change, notify::Change::Updated(u) if u == uri));
    }
    let body = read(&s, &uri).await;
    assert_eq!(body["events"][0]["event"], "snapshot");
    assert_eq!(body["events"][1]["event"], "diff");
    assert_eq!(body["events"][2]["event"], "diff");
}

#[tokio::test]
async fn cancelled_live_frame_preserves_the_page() {
    let s = fixture_server();
    let uri = watch(&s).await;
    let mut request = s.clone();
    let delivery = request.track_delivery(Arc::new(AtomicBool::new(false)));
    let original = read(&request, &uri).await;
    assert_eq!(original["events"][0]["event"], "snapshot");
    assert!(
        s.read_resource(&uri, call_for(Principal::local()))
            .await
            .is_err()
    );
    drop(request);
    let slot = ResponseSlot::open();
    delivery.arm(&slot);
    // The frame was encoded, but the transport cancelled before the write.
    delivery.encoded();
    drop(delivery);
    slot.close();
    let body = read(&s, &uri).await;
    assert_eq!(body["events"][0]["event"], "snapshot");
    assert_eq!(read(&s, &uri).await["events"], json!([]));
}

#[tokio::test]
async fn stdio_live_read_expires_while_the_watch_is_locked() {
    let server = server_with(
        &[("t", &[FIXTURE])],
        McpConfig {
            max_timeout: Duration::from_millis(250),
            ..Default::default()
        },
    );
    let uri = watch(&server).await;
    let mut client = Client::start(server.clone());
    let entry = server.live.lock()[&uri].clone();
    let (locked, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let holder = tokio::task::spawn_blocking(move || {
        let _guard = entry.lock();
        locked.send(()).unwrap();
        // Bound a regression that stalls the only runtime thread.
        wait.recv_timeout(Duration::from_secs(5))
    });
    ready.await.unwrap();
    let reply = client
        .request(42, "resources/read", json!({"_meta":m(), "uri":uri}))
        .await;
    let _ = release.send(());
    holder
        .await
        .unwrap()
        .expect("deadline must win before unlock");
    assert_eq!(reply["error"]["data"]["code"], "timeout", "{reply}");
    assert_eq!(read(&server, &uri).await["events"][0]["event"], "snapshot");
}

#[tokio::test]
async fn refused_live_frame_releases_the_page_before_the_transport_hook() {
    use crate::mcp::retained::{
        Framing, RetainedResourceParams, RetainedResourceResult, StagedResponse,
    };
    use rmcp::model::{CacheScope, RequestId};
    use sparkles::sparql::output::NativeBudget;

    let s = fixture_server();
    let uri = watch(&s).await;
    let mut request = s.clone();
    let delivery = request.track_delivery(Arc::new(AtomicBool::new(false)));
    let snapshot = read(&request, &uri).await;
    drop(request);
    let slot = ResponseSlot::open();
    delivery.arm(&slot);
    let preparation =
        sparkles::access::Preparation::new(sparkles::task::Control::none(), 128 << 10).unwrap();
    let budget = NativeBudget::from_preparation(&preparation).unwrap();
    let mut result = RetainedResourceResult::new(RetainedResourceParams {
        uri: uri.clone(),
        mime_type: "application/json",
        text: budget.text(&snapshot.to_string()).unwrap(),
        modern: true,
        ttl_ms: 0,
        cache_scope: CacheScope::Private,
        budget,
        preparation,
    })
    .unwrap();
    result.delivery = Some(delivery);
    let frame = StagedResponse::Resource {
        id: RequestId::String("x".repeat(256 << 10).into()),
        result,
    }
    .into_frame_or_error(Framing::NdJson, 30.0);
    let error: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(error["error"]["data"]["code"], "budget-memory");

    // The transport still owns the old hook when the client retries.
    let mut retry = s.clone();
    let pending = retry.track_delivery(Arc::new(AtomicBool::new(false)));
    assert_eq!(read(&retry, &uri).await, snapshot);
    let settled = s.pending_live_read(&uri).unwrap();
    slot.close();
    assert!(settled.has_changed().is_ok());
    assert!(
        s.read_resource(&uri, call_for(Principal::local()))
            .await
            .is_err()
    );
    pending.encoded();
    drop(pending);
    drop(retry);
    assert!(settled.has_changed().is_err());
    assert_eq!(read(&s, &uri).await["events"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_stdio_response_does_not_consume_the_live_snapshot() {
    let server = server_with(
        &[("t", &[FIXTURE])],
        McpConfig {
            query_memory_bytes: Some(128 << 10),
            ..Default::default()
        },
    );
    let mut c = Client::start(server.clone());
    let large_id = "x".repeat(256 << 10);
    // Failure to encode the URI must retire the newly created subscription.
    c.send(json!({
        "jsonrpc":"2.0", "id":large_id, "method":"tools/call",
        "params":{"_meta":m(),"name":"watch_query","arguments":{"query":QUERY}}
    }))
    .await;
    let refused = c.recv().await;
    assert_eq!(refused["error"]["data"]["code"], "budget-memory");
    assert!(server.live.lock().is_empty());
    let watch = c.structured("watch_query", json!({"query":QUERY})).await;
    let params = json!({"_meta":m(), "uri":watch["uri"]});
    // The response cannot echo this ID within the request's memory grant.
    c.send(json!({
        "jsonrpc":"2.0", "id":large_id, "method":"resources/read", "params":params
    }))
    .await;
    let refused = c.recv().await;
    assert_eq!(refused["error"]["data"]["code"], "budget-memory");
    let retry = c.request(42, "resources/read", params.clone()).await;
    let body: Value =
        serde_json::from_str(retry["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["events"][0]["event"], "snapshot");
    let empty = c.request(43, "resources/read", params).await;
    assert_eq!(empty["result"]["contents"][0]["text"], r#"{"events":[]}"#);
}
