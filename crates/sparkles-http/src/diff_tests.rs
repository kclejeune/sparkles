//! `GET /api/v1/datasets/{ds}/diff`, `Accept-Datetime` negotiation on the Graph Store, and the Phase 2
//! history settings: `maxBytes`, schedules, pin expiry, history metrics and in-memory
//! history.

use super::*;
use axum::body::Body;
use axum::extract::Request;
use sparkles::store::StoreOptions;
use tower::ServiceExt;

struct Server {
    _dir: tempfile::TempDir,
    app: Router,
    state: Arc<AppState>,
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
    fn headers_all(&self, n: &str) -> Vec<String> {
        self.headers
            .get_all(n)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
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

async fn get_with(app: &Router, uri: &str, h: &str, v: &str) -> Resp {
    send(
        app,
        Request::get(uri).header(h, v).body(Body::empty()).unwrap(),
    )
    .await
}

async fn update(app: &Router, ds: &str, u: &str) {
    let r = send(
        app,
        Request::post(format!("/{ds}/update"))
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(u.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

async fn put_json(app: &Router, uri: &str, body: &str) -> Resp {
    send(
        app,
        Request::put(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

/// Commit `s` of the test datasets happens at `T0 + 10 s · s`.
const T0: i64 = 1_893_456_000_000; // 2030-01-01T00:00:00Z

/// A persistent dataset `h`: 1 (+a), 2 (+b in g1), 3 (−a), 4 (+c).
async fn server(limits: impl FnOnce(&mut sparkles_runtime::state::Limits)) -> Server {
    server_with_pool(None, limits).await
}

/// The same dataset on a server whose query memory pool has `pool` bytes, if any.
async fn server_with_pool(
    pool: Option<u64>,
    limits: impl FnOnce(&mut sparkles_runtime::state::Limits),
) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut st = match pool {
        None => AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)),
        Some(p) => AppState::with_memory(
            dir.path(),
            StoreOptions::default(),
            Duration::from_secs(30),
            Some(p),
        ),
    }
    .unwrap();
    limits(&mut st.limits);
    let state = Arc::new(st);
    state.attach("h", DbType::Persistent, None).unwrap();
    let store = state.datasets()["h"].clone();
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let c = clock.clone();
    store.store.set_clock(Arc::new(move || {
        c.load(std::sync::atomic::Ordering::SeqCst)
    }));
    let app = router(state.clone());
    for (i, u) in [
        "INSERT DATA { <urn:a> <urn:p> 1 }",
        "INSERT DATA { GRAPH <urn:g1> { <urn:b> <urn:p> 2 } }",
        "DELETE DATA { <urn:a> <urn:p> 1 }",
        "INSERT DATA { <urn:c> <urn:p> \"three\" }",
    ]
    .iter()
    .enumerate()
    {
        clock.store(
            T0 + 10_000 * (i as i64 + 1),
            std::sync::atomic::Ordering::SeqCst,
        );
        update(&app, "h", u).await;
    }
    Server {
        _dir: dir,
        app,
        state,
    }
}

#[tokio::test]
async fn diffs_as_json_and_lines() {
    let s = server(|_| {}).await;
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=commit:1&to=commit:4").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        (j["added"].as_u64(), j["removed"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(j["from"]["commit"]["seq"], 1);
    assert_eq!(j["to"]["selector"], "commit:4");
    assert_eq!(j["method"], "log");
    assert!(j.get("quads").is_none());
    assert_eq!(r.header("sparkles-diff-added").as_deref(), Some("2"));
    // with the quads: removals first
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=1&to=4&quads=true")
        .await
        .json();
    let q = j["quads"].as_array().unwrap();
    assert_eq!(q.len(), 3);
    assert_eq!(q[0]["op"], "-");
    assert_eq!(q[0]["subject"], "<urn:a>");
    assert_eq!(q[0]["graph"], J::Null);
    // additions by graph, the default graph first
    assert_eq!(q[1]["op"], "+");
    assert_eq!(q[1]["graph"], J::Null);
    assert_eq!(q[2]["graph"], "<urn:g1>");
    // lines
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=1&to=4",
        "accept",
        "text/x-sparkles-diff",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("text/x-sparkles-diff")
    );
    let lines: Vec<String> = r.text().lines().map(str::to_string).collect();
    assert_eq!(
        lines,
        [
            "- <urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .",
            "+ <urn:c> <urn:p> \"three\" .",
            "+ <urn:b> <urn:p> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g1> .",
        ]
    );
    // reversed, and the default `from`: the commit before `to`
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=4&to=1")
        .await
        .json();
    assert_eq!(
        (j["added"].as_u64(), j["removed"].as_u64()),
        (Some(1), Some(2))
    );
    let j = get(&s.app, "/api/v1/datasets/h/diff?to=commit:3")
        .await
        .json();
    assert_eq!(j["from"]["commit"]["seq"], 2);
    assert_eq!(j["removed"], 1);
    let j = get(&s.app, "/api/v1/datasets/h/diff").await.json();
    assert_eq!(
        (j["from"]["commit"]["seq"].as_u64(), j["added"].as_u64()),
        (Some(3), Some(1))
    );
    // a graph
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=0&graph=urn:g1")
        .await
        .json();
    assert_eq!(
        (j["added"].as_u64(), j["removed"].as_u64()),
        (Some(1), Some(0))
    );
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=0&default")
        .await
        .json();
    assert_eq!(
        (j["added"].as_u64(), j["removed"].as_u64()),
        (Some(1), Some(0))
    );
    // `limit` caps the quads listed, not the counts
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=0&format=diff&limit=1").await;
    assert_eq!(r.text().lines().count(), 1);
    // a time and a snapshot as ends
    let t = sparkles::commit::rfc3339_ms(T0 + 25_000);
    let j = get(
        &s.app,
        &format!("/api/v1/datasets/h/diff?from=time:{t}&to=head"),
    )
    .await
    .json();
    assert_eq!(j["from"]["commit"]["seq"], 2);
}

#[tokio::test]
async fn diffs_as_rdf_patch() {
    let s = server(|_| {}).await;
    let id = s.state.datasets()["h"].store.dataset_id();
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=1&to=4",
        "accept",
        "application/rdf-patch",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("application/rdf-patch")
    );
    assert_eq!(
        r.text(),
        format!(
            "H id <urn:uuid:{id}#commit:4> .\nH prev <urn:uuid:{id}#commit:1> .\nTX .\n\
             D <urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n\
             A <urn:c> <urn:p> \"three\" .\n\
             A <urn:b> <urn:p> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g1> .\n\
             TC .\n"
        )
    );
    // text/rdf-patch names the same format
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=1&to=4",
        "accept",
        "text/rdf-patch",
    )
    .await;
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("text/rdf-patch")
    );
    assert!(r.text().starts_with("H id "));
    // binary: Thrift compact rows, the first a header
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:1&to=commit:4&format=patch-binary",
    )
    .await;
    assert_eq!(
        r.header("content-type").as_deref(),
        Some("application/rdf-patch+thrift")
    );
    assert_eq!(&r.body[..5], &[0x1C, 0x18, 2, b'i', b'd']);
    let tag = r.header("etag").unwrap();
    assert!(tag.contains(":patch-binary"), "{tag}");
    // a patch lists every change
    assert_eq!(
        get(
            &s.app,
            "/api/v1/datasets/h/diff?from=1&format=patch&limit=1"
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
}

/// A read of the feed ends at the request's `timeout`, for the dataset and for one graph.
#[tokio::test]
async fn the_change_feed_keeps_its_timeout() {
    let s = server(|_| {}).await;
    for uri in [
        "/api/v1/datasets/h/change-feed?after=0",
        "/api/v1/datasets/h/change-feed?after=0&graph=default",
    ] {
        assert_eq!(get(&s.app, uri).await.status, StatusCode::OK);
        let r = get(&s.app, &format!("{uri}&timeout=0.000000001")).await;
        assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{uri}");
    }
}

/// A start that is not a commit number is resolved against the head, which waits for a
/// writer. The wait ends at the request's timeout, and at the server's for an event stream.
#[tokio::test]
async fn the_change_feed_resolves_its_start_under_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(
            dir.path(),
            StoreOptions::default(),
            Duration::from_millis(300),
        )
        .unwrap(),
    );
    state.attach("h", DbType::Persistent, None).unwrap();
    let app = router(state.clone());
    let ds = state.datasets()["h"].clone();
    update(&app, "h", "INSERT DATA { <urn:a> <urn:p> 1 }").await;
    ds.store
        .create_snapshot("pin", &sparkles::history::At::Head, None)
        .unwrap();
    let starts = [
        "/api/v1/datasets/h/change-feed",
        "/api/v1/datasets/h/change-feed?after=head",
        "/api/v1/datasets/h/change-feed?after=time:2099-01-01T00:00:00Z",
        "/api/v1/datasets/h/change-feed?after=snapshot:pin",
    ];
    let ask = async |uri: &str, accept: &str| {
        let req = Request::get(uri)
            .header(header::ACCEPT, accept)
            .body(Body::empty())
            .unwrap();
        // the body of an event stream stays open, so only the status is read
        tokio::time::timeout(Duration::from_secs(20), app.clone().oneshot(req))
            .await
            .unwrap_or_else(|_| panic!("{uri} as {accept} waits for the writer"))
            .unwrap()
            .status()
    };
    let writer = ds.store.write();
    for uri in starts {
        for accept in ["application/json", "text/event-stream"] {
            assert_eq!(
                ask(uri, accept).await,
                StatusCode::REQUEST_TIMEOUT,
                "{uri} as {accept}"
            );
        }
    }
    drop(writer);
    for uri in starts {
        assert_eq!(ask(uri, "text/event-stream").await, StatusCode::OK, "{uri}");
    }
}

/// A history query asks for the head, which waits for a writer, with and without
/// `periods`. The wait ends at the request's timeout.
#[tokio::test]
async fn a_history_query_waits_for_a_writer_under_the_timeout() {
    let s = server(|_| {}).await;
    let ds = s.state.datasets()["h"].clone();
    ds.store
        .create_snapshot("pin", &sparkles::history::At::Head, None)
        .unwrap();
    let ask = async |uri: &str| {
        tokio::time::timeout(Duration::from_secs(20), get(&s.app, uri))
            .await
            .unwrap_or_else(|_| panic!("{uri} waits for the writer"))
            .status
    };
    let uris = [
        "/api/v1/datasets/h/changes?timeout=0.3",
        "/api/v1/datasets/h/changes?timeout=0.3&from=1&to=2",
        "/api/v1/datasets/h/changes?timeout=0.3&from=time:2000-01-01T00:00:00Z",
        "/api/v1/datasets/h/changes?timeout=0.3&to=snapshot:pin&order=desc",
        "/api/v1/datasets/h/changes?timeout=0.3&periods=true",
    ];
    let writer = ds.store.write();
    for uri in uris {
        assert_eq!(ask(uri).await, StatusCode::REQUEST_TIMEOUT, "{uri}");
    }
    drop(writer);
    for uri in uris {
        let uri = uri.replace("timeout=0.3", "timeout=20");
        assert_eq!(ask(&uri).await, StatusCode::OK, "{uri}");
    }
}

/// The `data:` of each `commit` event a stream sends until `n` arrived, and their ids.
async fn read_events(body: &mut axum::body::BodyDataStream, n: usize) -> Vec<(String, String)> {
    use futures_util::StreamExt;
    let mut buf = String::new();
    let mut out = Vec::new();
    while out.len() < n {
        let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream is open")
            .unwrap();
        buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(end) = buf.find("\n\n") {
            let ev: String = buf.drain(..end + 2).collect();
            // a field's value, without the one space after the colon
            let field = |k: &str| {
                ev.lines()
                    .filter_map(|l| l.strip_prefix(k))
                    .map(|v| v.strip_prefix(' ').unwrap_or(v))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if field("event:") == "commit" {
                out.push((field("id:"), field("data:")));
            }
        }
    }
    out
}

#[tokio::test]
async fn the_change_feed() {
    let s = server(|_| {}).await;
    let id = s.state.datasets()["h"].store.dataset_id();
    // every commit after 0, oldest first
    let r = get(&s.app, "/api/v1/datasets/h/change-feed?after=0").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.header("sparkles-changes-next").as_deref(), Some("4"));
    assert_eq!(r.header("sparkles-head").as_deref(), Some("4"));
    let j = r.json();
    assert_eq!(
        (j["after"].as_u64(), j["next"].as_u64()),
        (Some(0), Some(4))
    );
    let c = j["commits"].as_array().unwrap();
    assert_eq!(c.len(), 4);
    assert_eq!(c[0]["commit"]["seq"], 1);
    assert_eq!(c[0]["complete"], true);
    assert_eq!(c[0]["changes"][0]["op"], "+");
    assert_eq!(c[0]["changes"][0]["subject"], "<urn:a>");
    assert_eq!(c[2]["changes"][0]["op"], "-");
    assert_eq!(c[1]["changes"][0]["graph"], "<urn:g1>");
    // pages
    let r = get(
        &s.app,
        "/api/v1/datasets/h/change-feed?after=commit:1&limit=2",
    )
    .await;
    assert_eq!(r.header("sparkles-changes-next").as_deref(), Some("3"));
    assert_eq!(r.json()["commits"].as_array().unwrap().len(), 2);
    // nothing after the head (the default)
    let j = get(&s.app, "/api/v1/datasets/h/change-feed").await.json();
    assert_eq!(j["commits"], json!([]));
    assert_eq!(j["next"], 4);
    // RDF Patch: one patch per commit, chained by prev
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/change-feed?after=2",
        "accept",
        "application/rdf-patch",
    )
    .await;
    assert_eq!(
        r.text(),
        format!(
            "H id <urn:uuid:{id}#commit:3> .\nH prev <urn:uuid:{id}#commit:2> .\nTX .\n\
             D <urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\nTC .\n\
             H id <urn:uuid:{id}#commit:4> .\nH prev <urn:uuid:{id}#commit:3> .\nTX .\n\
             A <urn:c> <urn:p> \"three\" .\nTC .\n"
        )
    );
    // errors
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/change-feed?after=99")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    for q in [
        "limit=0",
        "limit=1001",
        "wait=soon",
        "format=diff",
        "after=x",
    ] {
        assert_eq!(
            get(&s.app, &format!("/api/v1/datasets/h/change-feed?{q}"))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{q}"
        );
    }
    // long polling: nothing new within the wait
    let t = std::time::Instant::now();
    let j = get(&s.app, "/api/v1/datasets/h/change-feed?after=4&wait=0.3")
        .await
        .json();
    assert_eq!(j["commits"], json!([]));
    assert!(t.elapsed() >= Duration::from_millis(250));
    // and a commit that arrives during it
    let app = s.app.clone();
    // (the wait is long so that a loaded machine cannot end it before the commit does)
    let poll =
        tokio::spawn(
            async move { get(&app, "/api/v1/datasets/h/change-feed?after=4&wait=120").await },
        );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    update(&s.app, "h", "INSERT DATA { <urn:d> <urn:p> 4 }").await;
    let r = poll.await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(60));
    assert_eq!(r.json()["commits"][0]["commit"]["seq"], 5);
    assert_eq!(r.header("sparkles-changes-next").as_deref(), Some("5"));
    // server-sent events: the commits after 3, then new ones as they come
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/datasets/h/change-feed?after=3")
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut body = res.into_body().into_data_stream();
    let ev = read_events(&mut body, 2).await;
    assert_eq!(ev[0].0, "4");
    assert_eq!(ev[1].0, "5");
    let first: J = serde_json::from_str(&ev[0].1).unwrap();
    assert_eq!(first["changes"][0]["object"], "\"three\"");
    update(&s.app, "h", "INSERT DATA { <urn:e> <urn:p> 5 }").await;
    let ev = read_events(&mut body, 1).await;
    assert_eq!(ev[0].0, "6");
    drop(body);
    // a reconnect resumes after Last-Event-ID, here with patches as data
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/datasets/h/change-feed?format=patch")
                .header("accept", "text/event-stream")
                .header("last-event-id", "5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut body = res.into_body().into_data_stream();
    let ev = read_events(&mut body, 1).await;
    assert_eq!(ev[0].0, "6");
    assert!(
        ev[0]
            .1
            .starts_with(&format!("H id <urn:uuid:{id}#commit:6> .\nH prev")),
        "{}",
        ev[0].1
    );
    assert!(ev[0].1.ends_with("TC ."));
}

#[tokio::test]
async fn the_change_feed_keeps_its_budget() {
    let s = server(|l| l.max_rows = 1).await;
    update(
        &s.app,
        "h",
        "INSERT DATA { <urn:x> <urn:p> 1 . <urn:y> <urn:p> 2 }",
    )
    .await;
    // commits 1–4 change one quad each; 5 changes two, more than a page may list
    let j = get(&s.app, "/api/v1/datasets/h/change-feed?after=0")
        .await
        .json();
    assert_eq!(j["commits"].as_array().unwrap().len(), 1);
    let j = get(&s.app, "/api/v1/datasets/h/change-feed?after=4")
        .await
        .json();
    let c = &j["commits"][0];
    assert_eq!(
        (c["complete"].as_bool(), c["added"].as_u64()),
        (Some(false), Some(2))
    );
    assert!(c.get("changes").is_none());
    // a patch cannot leave changes out
    let r = get(
        &s.app,
        "/api/v1/datasets/h/change-feed?after=4&format=patch",
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(r.json()["code"], "changes-too-large");
    assert_eq!(r.json()["commit"], 5);
    // after a compaction the change log serves the commits, within the same budget
    compact_until_gone(&s).await;
    let r = get(&s.app, "/api/v1/datasets/h/change-feed?after=1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["commits"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(j["commits"][0]["commit"]["seq"], 2);
    // history that neither source holds is 410
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"enabled": false}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/h/change-feed?after=1").await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.text());
    assert_eq!(r.json()["code"], "history-gone");
}

/// Compact `h` and wait until no retained state holds commit 1.
async fn compact_until_gone(s: &Server) {
    let r = send(
        &s.app,
        Request::post("/$/compact/h").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(r.status.is_success());
    // the compaction is a background task, slow on a loaded machine
    for _ in 0..6000 {
        if get(&s.app, "/api/v1/datasets/h/settings/retention")
            .await
            .json()["oldestReconstructable"]
            .as_u64()
            > Some(1)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("commit 1 was kept by the compaction");
}

#[tokio::test]
async fn the_change_feed_reads_the_change_log_across_a_compaction() {
    let s = server(|_| {}).await;
    let feed = |uri: &'static str, accept: &'static str| {
        let app = s.app.clone();
        async move {
            let r = get_with(&app, uri, "accept", accept).await;
            assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
            (r.text(), r.header("sparkles-changes-next"))
        }
    };
    let asks = [
        ("/api/v1/datasets/h/change-feed?after=0", "application/json"),
        (
            "/api/v1/datasets/h/change-feed?after=commit:1&limit=2",
            "application/json",
        ),
        (
            "/api/v1/datasets/h/change-feed?after=0",
            "application/rdf-patch",
        ),
    ];
    let mut before = Vec::new();
    for (uri, accept) in asks {
        before.push(feed(uri, accept).await);
    }
    compact_until_gone(&s).await;
    // the same pages, now read from the change log
    for ((uri, accept), b) in asks.into_iter().zip(&before) {
        assert_eq!(&feed(uri, accept).await, b, "{uri}");
    }
    // an event stream resumes from a commit whose generation is gone
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/datasets/h/change-feed")
                .header("accept", "text/event-stream")
                .header("last-event-id", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body().into_data_stream();
    let ev = read_events(&mut body, 3).await;
    let ids: Vec<&str> = ev.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(ids, ["2", "3", "4"]);
    let third: J = serde_json::from_str(&ev[1].1).unwrap();
    assert_eq!(third["changes"][0]["op"], "-");
    assert_eq!(third["changes"][0]["subject"], "<urn:a>");
    // new commits follow on the same stream
    update(&s.app, "h", "INSERT DATA { <urn:d> <urn:p> 4 }").await;
    let ev = read_events(&mut body, 1).await;
    assert_eq!(ev[0].0, "5");
}

/// The raw bytes of an event stream up to and including its `n`th `commit` event,
/// keep-alive comments left out.
async fn raw_events(body: &mut axum::body::BodyDataStream, buf: &mut Vec<u8>, n: usize) -> Vec<u8> {
    use futures_util::StreamExt;
    let mut out = Vec::new();
    let mut seen = 0;
    while seen < n {
        if let Some(end) = buf.windows(2).position(|w| w == b"\n\n") {
            let ev: Vec<u8> = buf.drain(..end + 2).collect();
            if ev.starts_with(b":") {
                continue;
            }
            if ev.starts_with(b"event: commit\n") {
                seen += 1;
            }
            out.extend_from_slice(&ev);
            continue;
        }
        let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream is open")
            .unwrap();
        buf.extend_from_slice(&chunk);
    }
    out
}

async fn open_feed(app: &Router, uri: &str) -> axum::body::BodyDataStream {
    let res = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert_eq!(res.headers()["cache-control"], "no-cache");
    res.into_body().into_data_stream()
}

#[tokio::test]
async fn equivalent_event_streams_share_their_pages() {
    use crate::changes::share_tests::reads;
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    const N: usize = 6;
    let before = reads(&ds, 2);
    // streams on the same page and format read it once, and send the same bytes
    let mut streams = Vec::new();
    for i in 0..2 * N {
        let uri = if i % 2 == 0 {
            "/api/v1/datasets/h/change-feed?after=2"
        } else {
            "/api/v1/datasets/h/change-feed?after=2&format=patch"
        };
        streams.push(open_feed(&s.app, uri).await);
    }
    let mut tasks = Vec::new();
    for mut body in streams {
        tasks.push(tokio::spawn(async move {
            let mut buf = Vec::new();
            let first = raw_events(&mut body, &mut buf, 2).await;
            (body, buf, first)
        }));
    }
    let mut out = Vec::new();
    for t in tasks {
        out.push(t.await.unwrap());
    }
    // one read for the json streams and one for the patch streams
    assert_eq!(reads(&ds, 2) - before, 2);
    let (json, patch): (Vec<_>, Vec<_>) = out.iter().enumerate().partition(|(i, _)| i % 2 == 0);
    for (_, (_, _, b)) in &json[1..] {
        assert_eq!(b, &json[0].1.2);
    }
    for (_, (_, _, b)) in &patch[1..] {
        assert_eq!(b, &patch[0].1.2);
    }
    let text = String::from_utf8(json[0].1.2.clone()).unwrap();
    assert!(text.starts_with("event: commit\nid: 3\ndata: {"), "{text}");
    assert!(text.contains("\n\nevent: commit\nid: 4\ndata: {"), "{text}");
    let text = String::from_utf8(patch[0].1.2.clone()).unwrap();
    assert!(
        text.starts_with("event: commit\nid: 3\ndata: H id <urn:uuid:"),
        "{text}"
    );
    assert!(text.contains("\ndata: TC .\n\n"), "{text}");
    // new commits reach every stream, again as the same bytes per format
    let before = reads(&ds, 4);
    update(&s.app, "h", "INSERT DATA { <urn:d> <urn:p> 4 }").await;
    let mut tasks = Vec::new();
    for (mut body, mut buf, _) in out {
        tasks.push(tokio::spawn(async move {
            raw_events(&mut body, &mut buf, 1).await
        }));
    }
    let mut next = Vec::new();
    for t in tasks {
        next.push(t.await.unwrap());
    }
    for (i, b) in next.iter().enumerate() {
        assert_eq!(b, &next[i % 2], "stream {i}");
        assert!(b.starts_with(b"event: commit\nid: 5\n"));
    }
    assert_ne!(next[0], next[1]);
    // fewer reads than streams, however the wake-ups interleave
    let live = reads(&ds, 4) - before;
    assert!((2..2 * N).contains(&live), "{live}");
}

/// Dataset `h` with two more commits: 5 (+d in g1) and 6 (+e).
async fn graph_feed_server() -> Server {
    let s = server(|_| {}).await;
    update(
        &s.app,
        "h",
        "INSERT DATA { GRAPH <urn:g1> { <urn:d> <urn:p> 5 } }",
    )
    .await;
    update(&s.app, "h", "INSERT DATA { <urn:e> <urn:p> 6 }").await;
    s
}

fn seqs(j: &J) -> Vec<u64> {
    j["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["commit"]["seq"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn the_change_feed_of_one_graph() {
    let s = graph_feed_server().await;
    let g1 = "graph=urn%3Ag1";
    // from the write-ahead log, and then from the change log
    for compacted in [false, true] {
        if compacted {
            compact_until_gone(&s).await;
        }
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/h/change-feed?after=0&{g1}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.header("sparkles-changes-next").as_deref(), Some("6"));
        let j = r.json();
        assert_eq!(seqs(&j), [2, 5], "{j}");
        assert_eq!(j["graph"], "<urn:g1>");
        assert_eq!((&j["after"], &j["next"]), (&json!(0), &json!(6)));
        assert_eq!(j["commits"][1]["changes"][0]["graph"], "<urn:g1>");
        assert_eq!(j["commits"][1]["added"], 1);
        // a page's cursor counts every commit of the dataset
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/h/change-feed?after=0&limit=1&{g1}"),
        )
        .await;
        assert_eq!(seqs(&r.json()), [2]);
        let next: u64 = r.header("sparkles-changes-next").unwrap().parse().unwrap();
        assert!((2..5).contains(&next), "{next}");
        let j = get(
            &s.app,
            &format!("/api/v1/datasets/h/change-feed?after={next}&{g1}"),
        )
        .await
        .json();
        assert_eq!(seqs(&j), [5]);
        // the default graph, spelled either way
        for q in ["graph=default", "default"] {
            let j = get(
                &s.app,
                &format!("/api/v1/datasets/h/change-feed?after=0&{q}"),
            )
            .await
            .json();
            assert_eq!(seqs(&j), [1, 3, 4, 6], "{j}");
            assert_eq!(j["graph"], J::Null);
        }
        // a graph with no changes moves the cursor to the head
        let j = get(
            &s.app,
            "/api/v1/datasets/h/change-feed?after=1&graph=urn%3Anone",
        )
        .await
        .json();
        assert_eq!((seqs(&j), &j["next"]), (vec![], &json!(6)));
        // patches list the graph's changes only
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/h/change-feed?after=2&format=patch&{g1}"),
        )
        .await;
        assert!(
            r.text().contains("<urn:d>") && !r.text().contains("<urn:e>"),
            "{}",
            r.text()
        );
        assert_eq!(r.text().matches("TC .").count(), 1);
    }
    // the feed of every graph names none
    let j = get(&s.app, "/api/v1/datasets/h/change-feed?after=0")
        .await
        .json();
    assert_eq!(seqs(&j), [1, 2, 3, 4, 5, 6]);
    assert!(j.get("graph").is_none());
    let r = get(
        &s.app,
        "/api/v1/datasets/h/change-feed?after=0&graph=not%20an%20iri",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn a_long_poll_of_one_graph_waits_for_a_commit_that_touches_it() {
    let s = graph_feed_server().await;
    // nothing touches the graph while it waits: an empty page whose cursor moved
    let r = get(
        &s.app,
        "/api/v1/datasets/h/change-feed?after=5&wait=0.2&graph=urn%3Ag1",
    )
    .await;
    let j = r.json();
    assert_eq!(
        (seqs(&j), &j["after"], &j["next"]),
        (vec![], &json!(5), &json!(6))
    );
    let app = s.app.clone();
    let wait = tokio::spawn(async move {
        get(
            &app,
            "/api/v1/datasets/h/change-feed?after=5&wait=30&graph=urn%3Ag1",
        )
        .await
    });
    // a commit to another graph does not answer it
    update(&s.app, "h", "INSERT DATA { <urn:f> <urn:p> 7 }").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!wait.is_finished());
    update(
        &s.app,
        "h",
        "INSERT DATA { GRAPH <urn:g1> { <urn:g> <urn:p> 8 } }",
    )
    .await;
    let j = wait.await.unwrap().json();
    assert_eq!(seqs(&j), [8], "{j}");
    assert_eq!((&j["after"], &j["next"]), (&json!(5), &json!(8)));
}

#[tokio::test]
async fn an_event_stream_of_one_graph_moves_its_cursor() {
    let s = graph_feed_server().await;
    let mut body = open_feed(
        &s.app,
        "/api/v1/datasets/h/change-feed?after=2&graph=urn%3Ag1",
    )
    .await;
    let mut buf = Vec::new();
    let ev = String::from_utf8(raw_events(&mut body, &mut buf, 1).await).unwrap();
    assert!(ev.starts_with("event: commit\nid: 5\ndata: {"), "{ev}");
    // commits 6 and 7 are passed with an id and no event, and 8 is listed
    update(&s.app, "h", "INSERT DATA { <urn:f> <urn:p> 7 }").await;
    update(
        &s.app,
        "h",
        "INSERT DATA { GRAPH <urn:g1> { <urn:g> <urn:p> 8 } }",
    )
    .await;
    let ev = String::from_utf8(raw_events(&mut body, &mut buf, 1).await).unwrap();
    assert!(ev.contains("event: commit\nid: 8\ndata: {"), "{ev}");
    assert!(ev.starts_with("id: 6\n\n"), "{ev}");
    // equivalent streams of one graph share their pages, and other graphs do not
    use crate::changes::share_tests::reads;
    let ds = s.state.get("h").unwrap();
    let before = reads(&ds, 0);
    for uri in [
        "/api/v1/datasets/h/change-feed?after=0&graph=urn%3Ag1",
        "/api/v1/datasets/h/change-feed?after=0&graph=urn%3Ag1",
        "/api/v1/datasets/h/change-feed?after=0&default",
        "/api/v1/datasets/h/change-feed?after=0",
    ] {
        let mut body = open_feed(&s.app, uri).await;
        raw_events(&mut body, &mut Vec::new(), 1).await;
    }
    assert_eq!(reads(&ds, 0) - before, 3);
}

#[tokio::test]
async fn history_lists_the_periods_of_quads() {
    let s = server(|_| {}).await;
    let r = get(
        &s.app,
        "/api/v1/datasets/h/changes?periods=true&subject=urn%3Aa",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["periods"].as_array().unwrap().len(), 1, "{j}");
    let p = &j["periods"][0];
    assert_eq!(p["subject"], "<urn:a>");
    assert_eq!((&p["from"], &p["to"]), (&json!(1), &json!(2)), "{j}");
    assert_eq!(
        (&p["fromUnknown"], &p["toUnknown"]),
        (&json!(false), &json!(false))
    );
    assert!(p.get("op").is_none());
    assert_eq!(j["changes"], json!([]));
    // a quad that still holds has no end
    let j = get(&s.app, "/api/v1/datasets/h/changes?periods&graph=urn%3Ag1")
        .await
        .json();
    let p = &j["periods"][0];
    assert_eq!((&p["from"], &p["to"]), (&json!(2), &J::Null), "{j}");
    assert_eq!(p["toUnknown"], false);
    let j = get(&s.app, "/api/v1/datasets/h/changes?periods=true&limit=1")
        .await
        .json();
    assert_eq!(j["truncated"], true);
    // the changes are listed without it
    let j = get(&s.app, "/api/v1/datasets/h/changes?periods=false")
        .await
        .json();
    assert_eq!(j["changes"].as_array().unwrap().len(), 4);
    for q in ["periods&op=add", "periods&order=desc", "periods=maybe"] {
        let r = get(&s.app, &format!("/api/v1/datasets/h/changes?{q}")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.text());
    }
}

#[tokio::test]
async fn accept_datetime_reaches_commits_rebuilt_from_the_change_log() {
    let s = server(|_| {}).await;
    compact_until_gone(&s).await;
    let date = std::time::UNIX_EPOCH + Duration::from_millis((T0 + 15_000) as u64);
    let r = get_with(
        &s.app,
        "/h/data?default",
        "accept-datetime",
        &httpdate::fmt_http_date(date),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
    assert!(r.text().contains("urn:a") && !r.text().contains("urn:c"));
}

#[tokio::test]
async fn shared_pages_follow_the_ask() {
    use crate::changes::share_tests::{page, shared};
    use sparkles::access::{GraphAccess, GraphRule, Graphs};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    let shared = shared(64, 1 << 20, 1 << 20, Duration::from_secs(3600));
    let ok = |o: crate::changes::Outcome| o.unwrap_or_else(|e| panic!("{e:?}"));
    // asked together, or after while the head stays, a page is the same allocation
    let (a, b) = tokio::join!(
        page(shared, &ds, 0, 100, false, None),
        page(shared, &ds, 0, 100, false, None)
    );
    let (a, b) = (ok(a), ok(b));
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(a.frames().map(|(s, _)| s).collect::<Vec<_>>(), [1, 2, 3, 4]);
    let c = ok(page(shared, &ds, 0, 100, false, None).await);
    assert!(Arc::ptr_eq(&a, &c));
    // another limit, format or graph view is another page
    let limited = ok(page(shared, &ds, 0, 2, false, None).await);
    assert!(!Arc::ptr_eq(&a, &limited));
    assert_eq!(limited.frames().count(), 2);
    let patch = ok(page(shared, &ds, 0, 100, true, None).await);
    assert!(!Arc::ptr_eq(&a, &patch));
    let view = |graphs: &[&str]| {
        Some(Arc::new(GraphAccess {
            read: Graphs::Only(GraphRule::new(graphs, &[])),
            write: Graphs::Only(GraphRule::new(graphs, &[])),
            ..GraphAccess::all()
        }))
    };
    let g1 = ok(page(shared, &ds, 0, 100, false, view(&["urn:g1"])).await);
    let g2 = ok(page(shared, &ds, 0, 100, false, view(&["urn:g2"])).await);
    assert!(!Arc::ptr_eq(&a, &g1) && !Arc::ptr_eq(&g1, &g2));
    let text = |p: &crate::changes::Prepared| {
        p.frames()
            .map(|(_, b)| String::from_utf8(b.to_vec()).unwrap())
            .collect::<String>()
    };
    assert!(text(&g1).contains("urn:b") && !text(&g1).contains("urn:c"));
    assert!(!text(&g2).contains("urn:b") && !text(&g2).contains("urn:c"));
    assert!(text(&a).contains("urn:b") && text(&a).contains("urn:c"));
    // an equal view, built apart, shares
    let g1b = ok(page(shared, &ds, 0, 100, false, view(&["urn:g1"])).await);
    assert!(Arc::ptr_eq(&g1, &g1b));
    // a new commit moves the head: later asks read again
    update(&s.app, "h", "INSERT DATA { <urn:d> <urn:p> 4 }").await;
    let d = ok(page(shared, &ds, 0, 100, false, None).await);
    assert!(!Arc::ptr_eq(&a, &d));
    assert_eq!(d.frames().count(), 5);
    // an empty page is never kept
    let head = ds.store.snapshot().commit;
    let e = ok(page(shared, &ds, head, 100, false, None).await);
    assert_eq!(e.frames().count(), 0);
    let e2 = ok(page(shared, &ds, head, 100, false, None).await);
    assert!(!Arc::ptr_eq(&e, &e2));
    // nor an error, such as a commit past the head
    let err = page(shared, &ds, head + 10, 100, false, None).await;
    let err = String::from_utf8(err.err().unwrap().to_vec()).unwrap();
    assert!(err.starts_with("event: error\ndata: {"), "{err}");
    eventually("every read settles", || shared.lock().slots(&ds).0 == 0).await;
}

/// Wait until `done` holds, for at most 10 s.
async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} within 10 s");
}

/// The reads and kept pages of `ds` in `sh`, and the bytes kept in all.
fn state(
    sh: &parking_lot::Mutex<crate::changes::Shared>,
    ds: &Arc<Dataset>,
) -> ((usize, usize), usize) {
    let s = sh.lock();
    (s.slots(ds), s.bytes())
}

#[tokio::test]
async fn shared_pages_stay_bounded() {
    use crate::changes::share_tests::{keep, shared};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    let hour = Duration::from_secs(3600);
    // bytes: the oldest kept page goes first, and a page too large is not kept
    let sh = shared(8, 100, 60, hour);
    keep(sh, &ds, 0, 40);
    keep(sh, &ds, 1, 40);
    assert_eq!(state(sh, &ds), ((0, 2), 80));
    keep(sh, &ds, 2, 40);
    assert_eq!(state(sh, &ds), ((0, 2), 80));
    keep(sh, &ds, 3, 70);
    assert_eq!(state(sh, &ds), ((0, 2), 80));
    // slots: a page asked when every slot is taken is not kept
    let sh = shared(2, 1 << 20, 1 << 20, hour);
    for after in 0..4 {
        keep(sh, &ds, after, 10);
    }
    assert_eq!(state(sh, &ds), ((0, 2), 20));
}

#[tokio::test]
async fn shared_pages_go_without_further_asks() {
    use crate::changes::share_tests::{keep, shared};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    // time: a kept page goes once its time is up, though no one asks again
    let sh = shared(8, 1 << 20, 1 << 20, Duration::from_millis(300));
    keep(sh, &ds, 0, 10);
    keep(sh, &ds, 1, 10);
    assert_eq!(state(sh, &ds), ((0, 2), 20));
    eventually("the kept pages go", || {
        let s = sh.lock();
        s.slots(&ds) == (0, 0) && s.bytes() == 0
    })
    .await;
    // and pages kept later are swept again
    keep(sh, &ds, 2, 10);
    assert_eq!(sh.lock().slots(&ds), (0, 1));
    eventually("a page kept later goes", || sh.lock().bytes() == 0).await;
    // a dropped dataset's pages go with their time, also when it was the last asked
    let sh = shared(8, 1 << 20, 1 << 20, Duration::from_millis(300));
    let dir = tempfile::tempdir().unwrap();
    let other = {
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        st.attach("o", DbType::Mem, None).unwrap();
        st.get("o").unwrap()
    };
    keep(sh, &other, 0, 10);
    assert_eq!(state(sh, &other), ((0, 1), 10));
    drop(other);
    eventually("a dropped dataset's page goes", || sh.lock().bytes() == 0).await;
}

#[tokio::test]
async fn a_read_outlives_the_subscriber_that_started_it() {
    use crate::changes::share_tests::{hold, page, shared, starts};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    let sh = shared(8, 1 << 20, 1 << 20, Duration::from_secs(3600));
    let gate = hold(&ds);
    let before = starts(&ds, 0);
    // the first subscriber starts the read, which the gate holds
    let mut first = Box::pin(page(sh, &ds, 0, 100, false, None));
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut first)
            .await
            .is_err()
    );
    eventually("the read starts", || starts(&ds, 0) == before + 1).await;
    // a second one waits on the same read
    let mut second = Box::pin(page(sh, &ds, 0, 100, false, None));
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut second)
            .await
            .is_err()
    );
    // the first leaves: its read stays in flight for the second
    drop(first);
    assert_eq!(sh.lock().slots(&ds), (1, 0));
    gate.release();
    let p = second.await.unwrap();
    assert_eq!(p.frames().count(), 4);
    assert_eq!(starts(&ds, 0), before + 1);
    // the read is kept for later asks, which start none
    eventually("the page is kept", || sh.lock().slots(&ds) == (0, 1)).await;
    let again = page(sh, &ds, 0, 100, false, None).await.unwrap();
    assert!(Arc::ptr_eq(&p, &again));
    assert_eq!(starts(&ds, 0), before + 1);
    // a read every subscriber left still ends once, and is kept
    let gate = hold(&ds);
    let started = starts(&ds, 1) + 1;
    let mut lone = Box::pin(page(sh, &ds, 1, 100, false, None));
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut lone)
            .await
            .is_err()
    );
    eventually("the read starts", || starts(&ds, 1) == started).await;
    drop(lone);
    gate.release();
    eventually("the abandoned read is kept", || {
        sh.lock().slots(&ds) == (0, 2)
    })
    .await;
    let p = page(sh, &ds, 1, 100, false, None).await.unwrap();
    assert_eq!(p.frames().count(), 3);
    assert_eq!(starts(&ds, 1), started);
}

/// A view that the disclosure guard decides, whose decider proves no graph.
fn decided_view() -> Arc<sparkles::access::GraphAccess> {
    use sparkles::access::{Decider, GraphAccess, Graphs, GuardDecision};
    struct NoneProven;
    impl GuardDecision for NoneProven {
        fn exempt(&self, _: &Arc<sparkles::store::Snapshot>) -> Vec<String> {
            Vec::new()
        }
    }
    Arc::new(GraphAccess {
        read: Graphs::All.guarded_by("urn:g*", Decider(Arc::new(NoneProven))),
        ..GraphAccess::all()
    })
}

#[tokio::test]
async fn request_private_views_take_no_shared_slot() {
    use crate::changes::share_tests::{page, shared};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    let sh = shared(256, 1 << 20, 1 << 20, Duration::from_secs(3600));
    // more restricted reads than slots, some of them at once
    let mut asks = Vec::new();
    for _ in 0..300 {
        asks.push(page(sh, &ds, 0, 100, false, Some(decided_view())));
    }
    for p in futures_util::future::join_all(asks).await {
        let p = p.unwrap();
        assert_eq!(p.frames().count(), 4);
        let text: String = p
            .frames()
            .map(|(_, b)| String::from_utf8(b.to_vec()).unwrap())
            .collect();
        assert!(!text.contains("urn:b"), "{text}");
    }
    assert_eq!(sh.lock().slots(&ds), (0, 0));
    // unrestricted subscribers still share
    let (a, b) = tokio::join!(
        page(sh, &ds, 0, 100, false, None),
        page(sh, &ds, 0, 100, false, None)
    );
    assert!(Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
    assert_eq!(sh.lock().slots(&ds), (0, 1));
}

#[tokio::test]
async fn pages_that_end_the_stream_are_not_kept() {
    use crate::changes::share_tests::{hold, page_within, shared, starts};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    update(&s.app, "h", "INSERT DATA { <urn:e> <urn:p> 1, 2, 3, 4, 5 }").await;
    let sh = shared(8, 1 << 20, 1 << 20, Duration::from_secs(3600));
    let ask = || page_within(sh, &ds, 4, 100, true, None, 2);
    // subscribers waiting on the read share its error event
    let gate = hold(&ds);
    let before = starts(&ds, 4);
    let (mut a, mut b) = (Box::pin(ask()), Box::pin(ask()));
    for f in [&mut a, &mut b] {
        assert!(tokio::time::timeout(Duration::ZERO, f).await.is_err());
    }
    gate.release();
    let (a, b) = (a.await.unwrap(), b.await.unwrap());
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(starts(&ds, 4), before + 1);
    let frames: Vec<_> = a.frames().collect();
    assert_eq!(frames.len(), 1);
    let ev = String::from_utf8(frames[0].1.to_vec()).unwrap();
    assert!(ev.starts_with("event: error\ndata: {"), "{ev}");
    assert!(ev.contains("changes-too-large"), "{ev}");
    // but the page is not kept: a later subscriber reads again
    eventually("the read settles", || sh.lock().slots(&ds) == (0, 0)).await;
    let c = ask().await.unwrap();
    assert!(!Arc::ptr_eq(&a, &c));
    assert_eq!(starts(&ds, 4), before + 2);
    assert_eq!(sh.lock().slots(&ds), (0, 0));
}

#[tokio::test]
async fn kept_pages_are_charged_what_they_hold() {
    use crate::changes::share_tests::{charge, page, shared};
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    // a patch of many short lines, whose `data:` prefixes add more than a third
    let objects: Vec<String> = (0..3000).map(|i| i.to_string()).collect();
    update(
        &s.app,
        "h",
        &format!("INSERT DATA {{ <urn:m> <urn:p> {} }}", objects.join(", ")),
    )
    .await;
    let probe = shared(8, 1 << 20, 1 << 20, Duration::from_secs(3600));
    let p = page(probe, &ds, 4, 100, true, None).await.unwrap();
    let frames: Vec<_> = p.frames().collect();
    assert_eq!(frames.len(), 1);
    let text = String::from_utf8(frames[0].1.to_vec()).unwrap();
    assert!(text.lines().count() > 3000, "{}", text.len());
    let held = frames[0].1.len();
    assert_eq!(p.bytes(), charge(1, held));
    eventually("the page is kept", || probe.lock().bytes() == p.bytes()).await;
    // the page and byte bounds count the same bytes
    let tight = shared(8, 1 << 20, p.bytes() - 1, Duration::from_secs(3600));
    let _ = page(tight, &ds, 4, 100, true, None).await.unwrap();
    eventually("the read settles", || tight.lock().slots(&ds) == (0, 0)).await;
    assert_eq!(tight.lock().bytes(), 0);
    let fits = shared(8, p.bytes(), p.bytes(), Duration::from_secs(3600));
    let _ = page(fits, &ds, 4, 100, true, None).await.unwrap();
    eventually("the page is kept", || fits.lock().slots(&ds) == (0, 1)).await;
    assert_eq!(fits.lock().bytes(), p.bytes());
}

/// The first event a stream sends, keep-alive comments left out.
async fn first_event(body: &mut axum::body::BodyDataStream) -> String {
    use futures_util::StreamExt;
    let mut buf = Vec::new();
    loop {
        if let Some(end) = buf.windows(2).position(|w| w == b"\n\n") {
            let ev: Vec<u8> = buf.drain(..end + 2).collect();
            if ev.starts_with(b"event: ") {
                return String::from_utf8(ev).unwrap();
            }
            continue;
        }
        let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream is open")
            .unwrap();
        buf.extend_from_slice(&chunk);
    }
}

#[tokio::test]
async fn a_shared_page_is_not_sent_once_its_history_is_gone() {
    use crate::changes::share_tests::starts;
    let s = server(|_| {}).await;
    let ds = s.state.get("h").unwrap();
    compact_until_gone(&s).await;
    let resume = || {
        let app = s.app.clone();
        async move {
            let res = app
                .oneshot(
                    Request::get("/api/v1/datasets/h/change-feed")
                        .header("accept", "text/event-stream")
                        .header("last-event-id", "1")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            res.into_body().into_data_stream()
        }
    };
    // a stream reads the commits from the change log, and the page is kept
    let mut body = resume().await;
    let ev = read_events(&mut body, 3).await;
    let ids: Vec<&str> = ev.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(ids, ["2", "3", "4"]);
    let started = starts(&ds, 1);
    // the change log goes, and no commit is made
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"enabled": false}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a stream that asks now reads again, and finds the history gone
    let mut body = resume().await;
    let ev = first_event(&mut body).await;
    assert!(ev.starts_with("event: error\ndata: {"), "{ev}");
    assert!(ev.contains("\"history-gone\""), "{ev}");
    assert_eq!(starts(&ds, 1), started + 1);
}

#[cfg(feature = "text")]
#[tokio::test]
async fn indexed_snapshot_text_stays_searchable_after_live_disable() {
    let s = server(|_| {}).await;
    let dataset = s.state.get("h").unwrap();
    update(&s.app, "h", r#"INSERT DATA { <urn:old> <urn:p> "fox" }"#).await;
    dataset.store.enable_text(Default::default()).unwrap();
    let response = send(
        &s.app,
        Request::post("/api/v1/datasets/h/snapshots")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"fox","text":true}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    assert!(response.json()["textBytes"].as_u64().unwrap() > 0);

    update(&s.app, "h", r#"DELETE DATA { <urn:old> <urn:p> "fox" }"#).await;
    dataset.store.compact().unwrap();
    dataset.store.disable_text().unwrap();
    let uri = "/h/sparql?at=snapshot:fox&query=SELECT%20%3Fs%20%7B%3Fs%20%3Chttp%3A%2F%2Fjena.apache.org%2Ftext%23query%3E%20%22fox%22%7D";
    let response = get(&s.app, uri).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let result = response.json();
    assert_eq!(result["results"]["bindings"].as_array().unwrap().len(), 1);
    assert_eq!(result["results"]["bindings"][0]["s"]["value"], "urn:old");
}

#[tokio::test]
async fn warm_snapshots_are_materialized() {
    let s = server(|_| {}).await;
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/snapshots")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"name": "w", "at": "commit:2", "warm": true}"#,
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["warm"], true);
    let h = get(&s.app, "/api/v1/datasets/h/settings/retention")
        .await
        .json();
    assert_eq!(h["cache"]["entries"], 1);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/snapshots/w").await.json()["warm"],
        true
    );
    // a form works too, and a pin is not warm unless asked
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/snapshots")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("name=c&at=commit:1"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.json()["warm"], false);
}

#[tokio::test]
async fn the_catalog_horizon_prunes_commits() {
    let s = server(|_| {}).await;
    let r = send(
        &s.app,
        Request::post("/$/compact/h").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(r.status.is_success());
    // the compaction is a background task, slow on a loaded machine
    let mut compacted = false;
    for _ in 0..6000 {
        if get(&s.app, "/api/v1/datasets/h/settings/retention")
            .await
            .json()["oldestReconstructable"]
            == 4
        {
            compacted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(compacted, "the compaction did not finish");
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"catalog": {"keepCommits": 2}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["catalog"]["keepCommits"], 2);
    assert_eq!(j["catalog"]["firstRetained"], 3);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/commits/1").await.status,
        StatusCode::GONE
    );
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/commits").await.json()["firstRetained"],
        3
    );
    // a PUT without `catalog` keeps the horizon; null turns it off
    let j = put_json(&s.app, "/api/v1/datasets/h/settings/retention", "{}")
        .await
        .json();
    assert_eq!(j["catalog"]["keepCommits"], 2);
    let j = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"catalog": null}"#,
    )
    .await
    .json();
    assert_eq!(j["catalog"]["keepCommits"], J::Null);
    for bad in [r#"{"catalog": 3}"#, r#"{"catalog": {"keepAge": "soon"}}"#] {
        assert_eq!(
            put_json(&s.app, "/api/v1/datasets/h/settings/retention", bad)
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn diff_errors_tags_and_budgets() {
    let s = server(|l| l.max_rows = 1).await;
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=abc").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-at");
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/diff?from=99").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/diff?from=0&format=xml")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(
            &s.app,
            "/api/v1/datasets/h/diff?from=0&graph=not%20an%20iri"
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    // over the rows budget
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=0&to=4").await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "rows");
    // a diff between two commits never changes: tagged, and revalidated with 304
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=commit:3&to=commit:4").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let tag = r.header("etag").unwrap();
    assert!(tag.starts_with("W/\""), "{tag}");
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:3&to=commit:4",
        "if-none-match",
        &tag,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    // the quads listed shape the body, so they shape the tag
    let other = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:3&to=commit:4&quads=true",
    )
    .await;
    assert_ne!(other.header("etag").unwrap(), tag);
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:3&to=commit:4&quads=true",
        "if-none-match",
        &tag,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    // the head moves: no tag
    assert!(
        get(&s.app, "/api/v1/datasets/h/diff?from=3")
            .await
            .header("etag")
            .is_none()
    );
    // a diff of a gone commit is 410
    let r = send(
        &s.app,
        Request::post("/$/compact/h").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(r.status.is_success());
    // the compaction is a background task, slow on a loaded machine
    let mut gone = false;
    for _ in 0..6000 {
        if get(&s.app, "/api/v1/datasets/h/settings/retention")
            .await
            .json()["oldestReconstructable"]
            .as_u64()
            > Some(1)
        {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(gone, "commit 1 was kept by the compaction");
    // the change log still has the changes of commit 3, whose parent state is gone
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=commit:2&to=commit:3").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["method"], "log");
    // without it, a diff of a gone commit is 410
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"enabled": false}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/h/diff?from=commit:2&to=commit:3").await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.text());
}

#[tokio::test]
async fn accept_datetime_negotiates_a_memento() {
    let s = server(|_| {}).await;
    let http_date =
        |ms: i64| httpdate::fmt_http_date(std::time::UNIX_EPOCH + Duration::from_millis(ms as u64));
    // between commits 1 (T0+10 s) and 2 (T0+20 s): commit 1
    let r = get_with(
        &s.app,
        "/h/data?default",
        "accept-datetime",
        &http_date(T0 + 15_000),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("urn:a") && !r.text().contains("urn:c"));
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
    assert_eq!(r.header("memento-datetime"), Some(http_date(T0 + 10_000)));
    assert_eq!(
        r.header("content-location").as_deref(),
        Some("/h/data?default&at=commit:1")
    );
    assert_eq!(
        r.header("link").as_deref(),
        Some("</h/data?default>; rel=\"original timegate\"")
    );
    assert!(r.headers_all("vary").iter().any(|v| v == "accept-datetime"));
    // the second of a commit is enough
    let r = get_with(
        &s.app,
        "/h/data",
        "accept-datetime",
        &http_date(T0 + 20_000),
    )
    .await;
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("2"));
    // before history: the oldest readable state (RFC 7089 clamps)
    let r = get_with(
        &s.app,
        "/h/data",
        "accept-datetime",
        "Mon, 01 Jan 2001 00:00:00 GMT",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("0"));
    // after the head: the head
    let r = get_with(
        &s.app,
        "/h/data",
        "accept-datetime",
        &http_date(T0 + 99_000_000),
    )
    .await;
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("4"));
    // malformed
    let r = get_with(&s.app, "/h/data", "accept-datetime", "yesterday").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "invalid-accept-datetime");
    // `at` wins over the header; a plain read varies by it
    let r = get_with(&s.app, "/h/data?at=2", "accept-datetime", &http_date(T0)).await;
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("2"));
    let r = get(&s.app, "/h/data").await;
    assert!(r.headers_all("vary").iter().any(|v| v == "accept-datetime"));
    assert!(r.header("memento-datetime").is_none());
}

#[tokio::test]
async fn retention_bytes_schedules_expiry_and_metrics() {
    let s = server(|_| {}).await;
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"keepCommits":10,"maxBytes":"1GiB","schedules":[{"prefix":"daily-","every":"1d","keepLast":7}]}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["retention"]["maxBytes"], 1u64 << 30);
    assert_eq!(j["schedules"][0]["prefix"], "daily-");
    assert_eq!(j["schedules"][0]["every"], "86400s");
    assert_eq!(j["schedules"][0]["keepLast"], 7);
    for bad in [
        r#"{"maxBytes":"lots"}"#,
        r#"{"schedules":[{"prefix":"a/b","every":"1d","keepLast":1}]}"#,
        r#"{"schedules":[{"prefix":"x","every":"1s","keepLast":1}]}"#,
        r#"{"schedules":"daily"}"#,
    ] {
        let r = put_json(&s.app, "/api/v1/datasets/h/settings/retention", bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
    // a pin that expires
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/snapshots")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"name":"tmp","expires":"2030-01-01T00:01:00Z"}"#,
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["expires"], "2030-01-01T00:01:00.000Z");
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/snapshots?name=x&expires=soon")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // the tick: the schedule pins the head, the expired pin goes (the clock is at
    // T0 + 40 s, before the expiry at T0 + 60 s)
    let ds = s.state.datasets()["h"].clone();
    let store = &ds.store;
    let t = store.history_tick().unwrap();
    assert_eq!(t.created.len(), 1);
    assert!(t.expired.is_empty());
    store.set_clock(Arc::new(|| T0 + 60_000));
    let t = store.history_tick().unwrap();
    assert_eq!(t.expired, ["tmp"]);
    // metrics
    let m = get(&s.app, "/$/metrics").await.text();
    for name in [
        "sparkles_history_bytes{dataset=\"h\"}",
        "sparkles_history_snapshots{dataset=\"h\"} 1",
        "sparkles_history_cache_misses_total{dataset=\"h\"}",
        "sparkles_history_materialize_seconds_count{dataset=\"h\"}",
    ] {
        assert!(m.contains(name), "{name} missing");
    }
}

#[tokio::test]
async fn in_memory_datasets_keep_history() {
    let s = server(|_| {}).await;
    s.state.attach("m", DbType::Mem, None).unwrap();
    // without a window, a past commit is rebuilt from the change log
    update(&s.app, "m", "INSERT DATA { <urn:x> <urn:p> 1 }").await;
    update(&s.app, "m", "INSERT DATA { <urn:y> <urn:p> 2 }").await;
    let r = get(&s.app, "/m/data?at=1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("urn:x") && !r.text().contains("urn:y"));
    // and without the log it is gone
    let off = r#"{"changeLog":{"enabled":false}}"#;
    let r = put_json(&s.app, "/api/v1/datasets/m/settings/retention", off).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(&s.app, "/m/data?at=1").await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.text());
    let r = put_json(
        &s.app,
        "/api/v1/datasets/m/settings/retention",
        r#"{"keepCommits":5}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    update(&s.app, "m", "DELETE DATA { <urn:x> <urn:p> 1 }").await;
    update(&s.app, "m", "INSERT DATA { <urn:z> <urn:p> 3 }").await;
    let r = get(&s.app, "/m/data?at=3").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("urn:y") && !r.text().contains("urn:z"));
    let j = get(&s.app, "/api/v1/datasets/m/diff?from=2&to=4")
        .await
        .json();
    assert_eq!(
        (j["added"].as_u64(), j["removed"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(j["method"], "compare");
    // pins over HTTP
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/m/snapshots?name=keep&at=commit:3")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let h = get(&s.app, "/api/v1/datasets/m/settings/retention")
        .await
        .json();
    assert_eq!(
        h["reconstructable"],
        serde_json::json!([{ "from": 2, "to": 4 }])
    );
}

async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    let t0 = std::time::Instant::now();
    loop {
        let t = st
            .tasks
            .lock()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        if t.state != "running" {
            return t;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "task {id} did not finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn stats_and_schema_at_a_commit() {
    let s = server(|_| {}).await;
    let r = get(&s.app, "/$/stats/h?at=1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        (j["quads"].as_u64(), j["commit"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(j["at"], "commit:1");
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
    assert!(r.header("memento-datetime").is_some());
    let j = get(&s.app, "/$/stats/h").await.json();
    assert_eq!(
        (j["quads"].as_u64(), j["commit"].as_u64()),
        (Some(2), Some(4))
    );
    assert_eq!(j["history"]["oldestReconstructable"], 0);
    assert_eq!(
        get(&s.app, "/$/stats/h?at=99").await.status,
        StatusCode::NOT_FOUND
    );
    // schema discovery of a past state
    let preds = |j: &J| j["predicates"]["items"].as_array().map_or(0, Vec::len);
    let r = get(&s.app, "/api/v1/datasets/h/schema?at=0").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(preds(&r.json()), 0);
    let r = get(&s.app, "/api/v1/datasets/h/schema?at=1").await;
    assert_eq!(preds(&r.json()), 1, "{}", r.text());
    assert_eq!(
        get(&s.app, "/api/v1/datasets/h/schema?at=abc").await.status,
        StatusCode::BAD_REQUEST
    );
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn shacl_at_a_commit() {
    let s = server(|_| {}).await;
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        <urn:S> a sh:NodeShape ; sh:targetSubjectsOf <urn:p> ;
          sh:property [ sh:path <urn:p> ; sh:datatype xsd:integer ] .";
    let validate = |at: &'static str| {
        let app = s.app.clone();
        async move {
            send(
                &app,
                Request::post(format!("/h/shacl?{at}"))
                    .header(header::CONTENT_TYPE, "text/turtle")
                    .header(header::ACCEPT, "application/json")
                    .body(Body::from(shapes))
                    .unwrap(),
            )
            .await
        }
    };
    // the head has "three", not an integer
    let r = validate("").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("\"conforms\":false"), "{}", r.text());
    let r = validate("at=commit:1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("\"conforms\":true"), "{}", r.text());
    assert_eq!(r.header("sparkles-commit").as_deref(), Some("1"));
    assert_eq!(r.header("sparkles-at").as_deref(), Some("commit:1"));
}

#[tokio::test]
async fn clone_and_backup_at_a_commit() {
    let s = server(|_| {}).await;
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/clone")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"h2","at":"commit:1"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json()["id"].as_str().unwrap().to_string();
    let t = wait_task(&s.state, &task).await;
    assert_eq!(t.state, "done", "{t:?}");
    let r = get(&s.app, "/h2/data").await;
    assert!(
        r.text().contains("urn:a") && !r.text().contains("urn:c"),
        "{}",
        r.text()
    );
    let j = get(&s.app, "/$/datasets/h2").await.json();
    assert_eq!(j["forkedFrom"]["seq"], 1, "{j}");
    // a commit that cannot be read is refused before a task starts
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/clone?name=h3&at=99")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    // a backup of a past state
    let r = send(
        &s.app,
        Request::post("/$/backup/h?at=2&compression=none")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json()["id"].as_str().unwrap().to_string();
    let t = wait_task(&s.state, &task).await;
    assert_eq!(t.state, "done", "{t:?}");
    let file = std::fs::read_dir(s._dir.path().join("backups"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("_commit-2"))
        .expect("a backup named after its commit");
    let nq = std::fs::read_to_string(file).unwrap();
    assert_eq!(nq.lines().count(), 2, "{nq}");
    assert!(nq.contains("urn:g1") && !nq.contains("urn:c"));
}

#[tokio::test]
async fn history_queries_over_http() {
    let s = server(|_| {}).await;
    let ops = |j: &J| -> Vec<String> {
        j["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                format!(
                    "{} {} {}",
                    c["commit"],
                    c["op"].as_str().unwrap(),
                    c["subject"].as_str().unwrap()
                )
            })
            .collect()
    };
    let r = get(&s.app, "/api/v1/datasets/h/changes").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        ops(&j),
        [
            "1 add <urn:a>",
            "2 add <urn:b>",
            "3 remove <urn:a>",
            "4 add <urn:c>"
        ]
    );
    assert_eq!(
        (j["from"].as_u64(), j["to"].as_u64(), j["head"].as_u64()),
        (Some(1), Some(4), Some(4))
    );
    assert_eq!(j["truncated"], false);
    assert_eq!(j["unrecorded"], json!([]));
    assert_eq!(j["changes"][0]["timestamp"], "2030-01-01T00:00:10.000Z");
    assert_eq!(j["changes"][0]["kind"], "update");
    assert_eq!(j["changes"][1]["graph"], "<urn:g1>");
    // filters: a bare IRI, an N-Triples literal, a graph, an operation, a range
    let j = get(&s.app, "/api/v1/datasets/h/changes?subject=urn:a")
        .await
        .json();
    assert_eq!(ops(&j), ["1 add <urn:a>", "3 remove <urn:a>"]);
    let j = get(
        &s.app,
        "/api/v1/datasets/h/changes?subject=%3Curn:a%3E&op=remove",
    )
    .await
    .json();
    assert_eq!(ops(&j), ["3 remove <urn:a>"]);
    let j = get(&s.app, "/api/v1/datasets/h/changes?object=%22three%22")
        .await
        .json();
    assert_eq!(ops(&j), ["4 add <urn:c>"]);
    let j = get(&s.app, "/api/v1/datasets/h/changes?graph=urn:g1")
        .await
        .json();
    assert_eq!(ops(&j), ["2 add <urn:b>"]);
    let j = get(
        &s.app,
        "/api/v1/datasets/h/changes?graph=default&from=2&to=commit:3",
    )
    .await
    .json();
    assert_eq!(ops(&j), ["3 remove <urn:a>"]);
    let j = get(
        &s.app,
        "/api/v1/datasets/h/changes?from=time:2030-01-01T00:00:25Z",
    )
    .await
    .json();
    assert_eq!(ops(&j), ["3 remove <urn:a>", "4 add <urn:c>"]);
    // the last change, newest first
    let j = get(&s.app, "/api/v1/datasets/h/changes?order=desc&limit=1")
        .await
        .json();
    assert_eq!(ops(&j), ["4 add <urn:c>"]);
    assert_eq!(j["truncated"], true);
    // bad parameters
    for q in [
        "op=maybe",
        "order=up",
        "limit=0",
        "subject=%3Curn:a",
        "predicate=%22x%22",
        "from=yesterday",
    ] {
        let r = get(&s.app, &format!("/api/v1/datasets/h/changes?{q}")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.text());
    }
    // SPARQL over the protocol
    let q = "PREFIX hist: <urn:x-sparkles:history#> SELECT (COUNT(*) AS ?n) WHERE { SERVICE hist:changes { << ?s ?p ?o >> hist:op ?op } }";
    let r = get_with(
        &s.app,
        &format!(
            "/h/sparql?query={}",
            form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        ),
        "accept",
        "text/csv",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.text().lines().nth(1), Some("4"));
    // a past state sees the history up to it
    let r = get_with(
        &s.app,
        &format!(
            "/h/sparql?at=2&query={}",
            form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        ),
        "accept",
        "text/csv",
    )
    .await;
    assert_eq!(r.text().lines().nth(1), Some("2"));
    // the settings and state in /$/history
    let j = get(&s.app, "/api/v1/datasets/h/settings/retention")
        .await
        .json();
    assert_eq!(j["changeLog"]["enabled"], true);
    assert_eq!(j["changeLog"]["last"], 4);
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"keepCommits": 10, "maxBytes": "64MiB"}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["changeLog"]["settings"]["keepCommits"], 10);
    assert_eq!(j["changeLog"]["maxBytes"], 64 << 20);
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"keep": 1}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"enabled": false}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get(&s.app, "/api/v1/datasets/h/changes").await;
    assert_eq!(r.status, StatusCode::NOT_IMPLEMENTED, "{}", r.text());
    assert_eq!(r.json()["code"], "history-unsupported");
}

#[tokio::test]
async fn diffs_keep_the_changes_of_some_terms() {
    let s = server(|_| {}).await;
    let count = |j: &J| (j["added"].as_u64().unwrap(), j["removed"].as_u64().unwrap());
    // a subject, an object, and the terms of both
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=0&term=urn:c")
        .await
        .json();
    assert_eq!(count(&j), (1, 0));
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=0&term=%22three%22")
        .await
        .json();
    assert_eq!(count(&j), (1, 0));
    let j = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=0&term=urn:c&term=urn:b",
    )
    .await
    .json();
    assert_eq!(count(&j), (2, 0));
    // a quad added and removed is no change; a removal alone is
    let j = get(&s.app, "/api/v1/datasets/h/diff?from=0&term=urn:a")
        .await
        .json();
    assert_eq!(count(&j), (0, 0));
    let j = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=1&to=4&term=urn:a&quads=true",
    )
    .await
    .json();
    assert_eq!(count(&j), (0, 1));
    assert_eq!(j["quads"][0]["subject"], "<urn:a>");
    // the filter is part of the entity tag
    let all = get(&s.app, "/api/v1/datasets/h/diff?from=1&to=4").await;
    let some = get(&s.app, "/api/v1/datasets/h/diff?from=1&to=4&term=urn:a").await;
    assert_ne!(all.header("etag"), some.header("etag"));
    // a patch lists every change
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=1&to=4&term=urn:a&format=patch",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=1&to=4&term=not%20an%20iri",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // states compared rather than logs read
    s.state.attach("m", DbType::Mem, None).unwrap();
    let r = put_json(
        &s.app,
        "/api/v1/datasets/m/settings/retention",
        r#"{"keepCommits":5}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    update(&s.app, "m", "INSERT DATA { <urn:x> <urn:p> 1 }").await;
    update(&s.app, "m", "INSERT DATA { <urn:y> <urn:p> 2 }").await;
    update(&s.app, "m", "DELETE DATA { <urn:x> <urn:p> 1 }").await;
    let j = get(&s.app, "/api/v1/datasets/m/diff?from=1&to=3&term=urn:y")
        .await
        .json();
    assert_eq!(j["method"], "compare");
    assert_eq!(count(&j), (1, 0));
    let j = get(&s.app, "/api/v1/datasets/m/diff?from=1&to=3&term=urn:x")
        .await
        .json();
    assert_eq!(count(&j), (0, 1));
}

#[tokio::test]
async fn timeline_refuses_an_unaffordable_page_before_returning_any_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::with_memory(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
        Some(4096),
    )
    .unwrap();
    state.limits.query_memory_bytes = Some(1);
    let state = Arc::new(state);
    state.attach("tiny", DbType::Mem, None).unwrap();
    let response = get(
        &router(state.clone()),
        "/api/v1/datasets/tiny/commits/timeline",
    )
    .await;
    assert_eq!(
        response.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        response.text()
    );
    assert!(response.json().get("buckets").is_none());
    assert_eq!(state.catalog.pool().unwrap().granted(), 0);
}

#[tokio::test]
async fn timeline_charges_history_ranges_even_for_an_empty_page() {
    let s = server(|state| state.query_memory_bytes = Some(1)).await;
    s.state.attach("empty", DbType::Mem, None).unwrap();
    let r = get(&s.app, "/api/v1/datasets/empty/commits/timeline?from=50").await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert!(r.json().get("readable").is_none());
}

#[tokio::test]
async fn timeline_pages_preserve_buckets_across_a_page_boundary() {
    let s = server(|_| {}).await;
    s.state.attach("m", DbType::Mem, None).unwrap();
    for n in 1..=514 {
        update(
            &s.app,
            "m",
            &format!("INSERT DATA {{ <urn:s> <urn:p> {n} }}"),
        )
        .await;
    }
    let j = get(
        &s.app,
        "/api/v1/datasets/m/commits/timeline?from=1&buckets=2",
    )
    .await
    .json();
    assert_eq!(j["commits"], 514, "{j}");
    assert_eq!(j["bucketWidth"], 257);
    assert_eq!(j["buckets"][1]["firstSeq"], 258);
    assert_eq!(j["buckets"][1]["lastSeq"], 514);
    assert_eq!(j["buckets"][1]["commits"], 257);
}

#[tokio::test]
async fn the_timeline_buckets_the_commits() {
    let s = server(|_| {}).await;
    let list = get(&s.app, "/api/v1/datasets/h/commits?limit=100")
        .await
        .json();
    let commits = list["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 5);
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline")
        .await
        .json();
    assert_eq!(j["head"], 4);
    assert_eq!(j["commits"], 5);
    // by default every commit has a bucket of its own
    let b = j["buckets"].as_array().unwrap();
    assert_eq!(b.len(), 5);
    assert_eq!(b[0]["firstSeq"], 0);
    assert_eq!(b[4]["lastSeq"], 4);
    assert_eq!(b[1]["kinds"]["update"], 1);
    assert_eq!(b[1]["inserted"], commits[3]["inserted"]);
    assert!(j["readable"].as_array().is_some());
    // two buckets of three and two commits
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline?buckets=2")
        .await
        .json();
    assert_eq!(j["bucketWidth"], 3);
    let b = j["buckets"].as_array().unwrap();
    assert_eq!(b.len(), 2);
    let ends = |x: &J| {
        (
            x["firstSeq"].as_u64().unwrap(),
            x["lastSeq"].as_u64().unwrap(),
        )
    };
    assert_eq!((ends(&b[0]), ends(&b[1])), ((0, 2), (3, 4)));
    assert_eq!(b[0]["commits"], 3);
    let sum: u64 = b.iter().map(|x| x["inserted"].as_u64().unwrap()).sum();
    let total: u64 = commits
        .iter()
        .map(|c| c["inserted"].as_u64().unwrap())
        .sum();
    assert_eq!(sum, total);
    // a range
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline?from=2&to=3")
        .await
        .json();
    assert_eq!(
        (j["firstSeq"].as_u64(), j["lastSeq"].as_u64()),
        (Some(2), Some(3))
    );
    assert_eq!(j["buckets"].as_array().unwrap().len(), 2);
    for bad in ["buckets=0", "buckets=2001", "from=x", "from=3&to=2"] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/h/commits/timeline?{bad}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
    // an in-memory dataset
    s.state.attach("m", DbType::Mem, None).unwrap();
    update(&s.app, "m", "INSERT DATA { <urn:x> <urn:p> 1 }").await;
    let j = get(&s.app, "/api/v1/datasets/m/commits/timeline")
        .await
        .json();
    assert!(j["commits"].as_u64().unwrap() >= 1);
}

async fn sparql_diff(app: &Router, uri: &str, query: &str) -> Resp {
    send(
        app,
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .body(Body::from(query.to_string()))
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn sparql_diff_lists_the_rows_one_state_lacks() {
    let s = server(|_| {}).await;
    let q = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    // commit 1 has (a, 1) and commit 4 has (c, "three")
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=1&to=4", q).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        (
            j["fromRows"].as_u64(),
            j["toRows"].as_u64(),
            j["same"].as_u64(),
            j["added"].as_u64(),
            j["removed"].as_u64()
        ),
        (Some(1), Some(1), Some(0), Some(1), Some(1))
    );
    assert_eq!(j["vars"], serde_json::json!(["s", "o"]));
    assert_eq!(j["addedRows"][0]["s"]["value"], "urn:c");
    assert_eq!(j["addedRows"][0]["o"]["value"], "three");
    assert_eq!(j["removedRows"][0]["s"]["value"], "urn:a");
    assert_eq!(j["from"]["commit"]["seq"], 1);
    assert_eq!(j["to"]["selector"], "commit:4");
    assert_eq!(j["truncated"]["added"], false);
    // commits 1 and 2 hold the same rows of the default graph
    let j = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=1&to=2", q)
        .await
        .json();
    assert_eq!(
        (
            j["same"].as_u64(),
            j["added"].as_u64(),
            j["removed"].as_u64()
        ),
        (Some(1), Some(0), Some(0))
    );
    // the other way round
    let j = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=4&to=1", q)
        .await
        .json();
    assert_eq!(j["addedRows"][0]["s"]["value"], "urn:a");
    assert_eq!(j["removedRows"][0]["s"]["value"], "urn:c");
    // rows are a bag: two rows against one differ once
    update(
        &s.app,
        "h",
        "INSERT DATA { <urn:d> <urn:p> 5 . <urn:e> <urn:p> 6 }",
    )
    .await;
    let p = "SELECT ?p WHERE { ?s ?p ?o }";
    let j = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=4&to=5", p)
        .await
        .json();
    assert_eq!(
        (
            j["same"].as_u64(),
            j["added"].as_u64(),
            j["removed"].as_u64()
        ),
        (Some(1), Some(2), Some(0))
    );
    // `limit` caps the rows listed, not the counts
    let j = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=4&to=5&limit=1",
        p,
    )
    .await
    .json();
    assert_eq!(j["added"], 2);
    assert_eq!(j["addedRows"].as_array().unwrap().len(), 1);
    assert_eq!(j["truncated"]["added"], true);
    // the query and the selectors may come in a form or in JSON
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/h/sparql/diff")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({ "query": q, "from": "1", "to": "4" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["added"], 1);
    // errors
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff", q).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=1", "ASK {}").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=1&limit=0", q).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=1",
        "SELECT nonsense",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=1", "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=99", q).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// The start of a response body, for the message of a failed assertion.
fn head_of(r: &Resp) -> String {
    r.text().chars().take(200).collect()
}

#[tokio::test]
async fn sparql_diff_keeps_the_result_byte_budget() {
    let s = server(|l| l.max_result_bytes = Some(4096)).await;
    let big = "x".repeat(10_000);
    update(
        &s.app,
        "h",
        &format!("INSERT DATA {{ <urn:d> <urn:p> \"{big}\" }}"),
    )
    .await;
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=4&to=5",
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        head_of(&r)
    );
    assert_eq!(r.json()["budget"], "result-bytes");
}

#[tokio::test]
async fn sparql_diff_keeps_the_result_budget_a_request_asks_for() {
    // no server limit: the request's own `max-result-mb` applies
    let s = server(|_| {}).await;
    let big = "x".repeat(2 << 20);
    update(
        &s.app,
        "h",
        &format!("INSERT DATA {{ <urn:d> <urn:p> \"{big}\" }}"),
    )
    .await;
    let q = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=4&to=5&max-result-mb=1",
        q,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        head_of(&r)
    );
    // without it, or with a larger one, the answer is the whole body
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=4&to=5&max-result-mb=8",
        q,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", head_of(&r));
    assert_eq!(r.json()["added"], 1);
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=4&to=5&max-result-mb=0",
        q,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

async fn big_server(memory: Option<u64>, n: usize) -> Server {
    let s = server(|l| l.query_memory_bytes = memory).await;
    let mut u = String::from("INSERT DATA {");
    for i in 0..n {
        u.push_str(&format!(" <urn:r{i}> <urn:q> <urn:o> ."));
    }
    u.push('}');
    update(&s.app, "h", &u).await;
    s
}

#[tokio::test]
async fn sparql_diff_charges_its_hashes_to_the_memory_budget() {
    let q = "SELECT ?s WHERE { ?s <urn:q> <urn:o> }";
    let n = 20_000;
    let probe = big_server(None, n).await;
    let ds = probe.state.datasets()["h"].clone();
    let (snap, _) = history::snapshot_for(&ds, None, &QueryOptions::default()).unwrap();
    let peak = sparkles::sparql::query_with_plan(snap, q, &QueryOptions::default())
        .ok()
        .unwrap()
        .mem_peak_bytes;
    let budget = (peak * 2).max(1);
    // a HashMap<u128, u32> of n entries takes at least 32 bytes a slot
    let map_bytes = (n as u64).next_power_of_two() * 32;
    assert!(
        map_bytes > budget,
        "precondition: the map ({map_bytes}) must exceed the budget ({budget})"
    );
    let s = big_server(Some(budget), n).await;
    // the query alone fits the budget
    let r = get(
        &s.app,
        "/h/sparql?query=SELECT%20%3Fs%20WHERE%20%7B%20%3Fs%20%3Curn%3Aq%3E%20%3Curn%3Ao%3E%20%7D",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=5&to=5", q).await;
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        head_of(&r)
    );
    assert_eq!(r.json()["budget"], "memory");
}

#[tokio::test]
async fn sparql_diff_charges_the_server_memory_pool() {
    const MIB: u64 = 1 << 20;
    let q = "SELECT ?s WHERE { ?s <urn:q> <urn:o> }";
    let s = server_with_pool(Some(4 * MIB), |_| {}).await;
    let pool = s.state.catalog.pool().expect("a pool").clone();
    let ds = s.state.datasets()["h"].clone();
    // 100,000 rows: the query fits the pool, and its hashes (about 4.8 MB) do not
    let nt: String = (0..100_000)
        .map(|i| format!("<urn:r{i}> <urn:q> <urn:o> .\n"))
        .collect();
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let head = ds.store.head_commit().seq;
    let uri = format!("/api/v1/datasets/h/sparql/diff?from={head}&to={head}");
    let r = sparql_diff(&s.app, &uri, q).await;
    // more than the whole pool: 507, and no Retry-After, since a retry cannot pass
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        head_of(&r)
    );
    assert_eq!(r.json()["budget"], "server-memory");
    assert!(r.headers.get("retry-after").is_none());
    // the grant went back to the pool on the error
    assert_eq!(pool.granted(), 0);
    // a comparison that fits is answered, and gives everything back too
    let small = sparql_diff(
        &s.app,
        &format!("/api/v1/datasets/h/sparql/diff?from={head}&to={head}"),
        "SELECT ?s WHERE { ?s <urn:q> <urn:o> } LIMIT 100",
    )
    .await;
    assert_eq!(small.status, StatusCode::OK, "{}", head_of(&small));
    assert_eq!(small.json()["same"], 100);
    assert_eq!(pool.granted(), 0);
}

#[tokio::test]
async fn sparql_diff_runs_under_one_timeout() {
    let q = "SELECT ?s WHERE { ?s <urn:q> <urn:o> }";
    let s = big_server(None, 20_000).await;
    // a request that cannot finish in a microsecond answers the timeout status
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=5&to=5&timeout=0.000001",
        q,
    )
    .await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", head_of(&r));
    // the body names the timeout that applied, as the query endpoint's does
    assert!(
        r.json()["timeoutSeconds"].as_f64().is_some(),
        "{}",
        head_of(&r)
    );
}

#[tokio::test]
async fn the_timeline_reads_only_the_range_and_stops_at_the_head() {
    let s = server(|_| {}).await;
    // two commits of the range, and the commit count says so
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline?from=2&to=3")
        .await
        .json();
    assert_eq!(j["commits"], 2);
    assert_eq!(j["firstSeq"], 2);
    assert_eq!(j["lastSeq"], 3);
    // a `to` past the head is the head, and no bucket passes it
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline?to=99")
        .await
        .json();
    assert_eq!(j["head"], 4);
    assert_eq!(j["lastSeq"], 4);
    for b in j["buckets"].as_array().unwrap() {
        assert!(b["lastSeq"].as_u64().unwrap() <= 4);
    }
    let j = get(
        &s.app,
        "/api/v1/datasets/h/commits/timeline?from=3&to=18446744073709551615",
    )
    .await
    .json();
    assert_eq!(
        (j["firstSeq"].as_u64(), j["lastSeq"].as_u64()),
        (Some(3), Some(4))
    );
    // a range after the head holds nothing
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline?from=50")
        .await
        .json();
    assert_eq!(j["commits"], 0);
    assert!(j["buckets"].as_array().unwrap().is_empty());
    // the first commit is in a range that starts at 0
    let j = get(&s.app, "/api/v1/datasets/h/commits/timeline?from=0&to=0")
        .await
        .json();
    assert_eq!(j["commits"], 1);
}

#[tokio::test]
async fn sparql_diff_refuses_a_query_that_is_not_repeatable() {
    let s = server(|_| {}).await;
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=1&to=2",
        "SELECT (STRUUID() AS ?id) WHERE {}",
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "not-repeatable");
    // a query that returns the same rows every time is not refused
    let q = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let r = sparql_diff(&s.app, "/api/v1/datasets/h/sparql/diff?from=1&to=4", q).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test]
async fn sparql_diff_gives_its_three_executions_one_deadline() {
    // a query no other test runs, so that its executions can be told apart
    let q = "SELECT ?s ?o WHERE { ?s <urn:p> ?o } # one-deadline";
    let s = server(|_| {}).await;
    let r = sparql_diff(
        &s.app,
        "/api/v1/datasets/h/sparql/diff?from=1&to=4&timeout=60",
        q,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", head_of(&r));
    // commit 1 has a row that commit 4 lacks, so the earlier state is read a second time
    assert_eq!(r.json()["removed"], 1);
    let runs: Vec<Option<std::time::Duration>> = super::sparql_diff::RUNS
        .lock()
        .unwrap()
        .iter()
        .filter(|(query, _)| query == q)
        .map(|(_, t)| *t)
        .collect();
    assert_eq!(runs.len(), 3, "{runs:?}");
    let [a, b, c] = [runs[0].unwrap(), runs[1].unwrap(), runs[2].unwrap()];
    // each execution gets the time that is left, not the whole timeout again
    let sixty = std::time::Duration::from_secs(60);
    assert!(a < sixty && b < a && c < b, "{a:?} {b:?} {c:?}");
}

#[tokio::test]
async fn the_timeline_range_is_clamped_to_the_head_before_it_is_capped() {
    // a ceiling of three commits, and a head of 4 (five commits)
    let s = server(|l| l.max_timeline_commits = 3).await;
    let uri = |q: &str| format!("/api/v1/datasets/h/commits/timeline?{q}");
    // all five commits are more than the ceiling
    let r = get(&s.app, &uri("")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("narrow it with from and to"));
    // a `to` far past the head is the head, so three commits are read and fit
    let r = get(&s.app, &uri("from=2&to=99999999999")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(
        (j["commits"].as_u64(), j["lastSeq"].as_u64()),
        (Some(3), Some(4))
    );
    // one commit more than the ceiling is still refused
    let r = get(&s.app, &uri("from=1&to=99999999999")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // and a range after the head reads nothing, whatever its size
    let r = get(&s.app, &uri("from=50&to=99999999999")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["commits"], 0);
}

// --- group=class (docs/specs/U01-time-slider.md, Phase 4) -----------------------------

const EX: &str = "http://ex/";
const RDF_TYPE_IRI: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// A local name under `http://ex/`, or an IRI as it is.
fn full_iri(n: &str) -> String {
    if n.contains(':') {
        n.to_string()
    } else {
        format!("{EX}{n}")
    }
}

/// The group of a grouped diff with this subject class, predicate and object, as
/// `(added, removed)`.
fn group_of(d: &J, s: Option<&str>, p: &str, o: J) -> Option<(u64, u64)> {
    let s = s.map(full_iri);
    let p = full_iri(p);
    d["groups"].as_array().unwrap().iter().find_map(|g| {
        (g["subjectClass"].as_str().map(str::to_string) == s
            && g["predicate"] == p.as_str()
            && g["object"] == o)
            .then(|| (g["added"].as_u64().unwrap(), g["removed"].as_u64().unwrap()))
    })
}

fn cls(n: &str) -> J {
    json!({ "class": full_iri(n) })
}

/// `h` with commit 5: people and an organization; 6: 600 people who work for acme and a
/// few links; 7: alice stops knowing bob, and bob loses his class.
async fn class_server(limits: impl FnOnce(&mut sparkles_runtime::state::Limits)) -> Server {
    let s = server(limits).await;
    update(
        &s.app,
        "h",
        "PREFIX ex: <http://ex/> INSERT DATA { ex:alice a ex:Person ; ex:knows ex:bob . \
         ex:bob a ex:Person . ex:acme a ex:Org . ex:carol a ex:Person , ex:Agent . \
         ex:dave a ex:Y , ex:X . }",
    )
    .await;
    let mut u = String::from("PREFIX ex: <http://ex/> INSERT DATA {");
    for i in 0..600 {
        u.push_str(&format!(
            " ex:p{i} a ex:Person ; ex:worksFor ex:acme ; ex:name \"p{i}\" ."
        ));
    }
    u.push_str(
        " ex:carol ex:worksFor ex:acme . ex:dave ex:knows ex:nobody . ex:zed ex:knows ex:carol . }",
    );
    update(&s.app, "h", &u).await;
    update(
        &s.app,
        "h",
        "PREFIX ex: <http://ex/> DELETE DATA { ex:alice ex:knows ex:bob . ex:bob a ex:Person . }",
    )
    .await;
    s
}

#[tokio::test]
async fn grouped_diffs_count_changes_by_class() {
    let s = class_server(|_| {}).await;
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let d = r.json();
    assert_eq!(d["group"], "class");
    assert_eq!(d["added"], 1803, "{d}");
    assert_eq!(d["removed"], 0);
    assert!(d.get("quads").is_none());
    // 600 people and carol working for an organization, their classes and their names
    assert_eq!(
        group_of(&d, Some("Person"), "worksFor", cls("Org")),
        Some((601, 0)),
        "{d}"
    );
    assert_eq!(
        group_of(&d, Some("Person"), RDF_TYPE_IRI, cls("Person")),
        Some((600, 0))
    );
    assert_eq!(
        group_of(
            &d,
            Some("Person"),
            "name",
            json!({ "literal": "http://www.w3.org/2001/XMLSchema#string" })
        ),
        Some((600, 0))
    );
    // of two classes, the one most resources share, and on a tie the smallest IRI; an
    // object without a class is an IRI
    assert_eq!(
        group_of(&d, Some("X"), "knows", json!({ "iri": true })),
        Some((1, 0)),
        "{d}"
    );
    // a subject without a class is in the null group
    assert_eq!(
        group_of(&d, None, "knows", cls("Person")),
        Some((1, 0)),
        "{d}"
    );
    // the largest group first
    assert_eq!(d["groups"][0]["added"], 601);
    assert_eq!(d["groupCount"], 5);
    assert_eq!(d["truncated"], false);
    // a removed quad is grouped by the classes of the earlier state: bob was a person
    let d = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:6&to=commit:7&group=class",
    )
    .await
    .json();
    assert_eq!(d["removed"], 2, "{d}");
    assert_eq!(
        group_of(&d, Some("Person"), "knows", cls("Person")),
        Some((0, 1)),
        "{d}"
    );
    assert_eq!(
        group_of(&d, Some("Person"), RDF_TYPE_IRI, cls("Person")),
        Some((0, 1)),
        "{d}"
    );
    // the grouped counts add up to the diff's
    let d = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:4&to=commit:7&group=class",
    )
    .await
    .json();
    let sum = |k: &str| {
        d["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g[k].as_u64().unwrap())
            .sum::<u64>()
    };
    assert_eq!(J::from(sum("added")), d["added"]);
    assert_eq!(J::from(sum("removed")), d["removed"]);
    // the term filter narrows what is grouped
    let d = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class&term=http%3A%2F%2Fex%2Fdave",
    )
    .await
    .json();
    assert_eq!(d["added"], 1, "{d}");
    assert_eq!(d["groupCount"], 1, "{d}");
}

#[tokio::test]
async fn grouped_diffs_refuse_other_formats_and_cap_their_groups() {
    let s = class_server(|_| {}).await;
    for q in [
        "group=class&quads=true",
        "group=class&format=patch",
        "group=class&format=patch-binary",
        "group=class&format=diff",
        "group=predicate",
        "group=class&limit=0",
        "group=class&limit=5001",
    ] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/h/diff?from=commit:5&to=commit:6&{q}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.text());
    }
    // nor do the lines that Accept would choose
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class",
        "accept",
        super::diff::DIFF_MEDIA_TYPE,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // at most `limit` groups, the largest first
    let d = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class&limit=2",
    )
    .await
    .json();
    assert_eq!(d["groups"].as_array().unwrap().len(), 2, "{d}");
    assert_eq!(d["groupCount"], 5);
    assert_eq!(d["truncated"], true);
    assert_eq!(d["groups"][0]["added"], 601);
    // a fixed pair of commits is tagged, apart from the plain diff and from other limits
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class",
    )
    .await;
    let tag = r.header("etag").unwrap();
    assert!(tag.contains("json+groups"), "{tag}");
    let plain = get(&s.app, "/api/v1/datasets/h/diff?from=commit:5&to=commit:6").await;
    assert_ne!(plain.header("etag").unwrap(), tag);
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class",
        "if-none-match",
        &tag,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    let r = get_with(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class&limit=2",
        "if-none-match",
        &tag,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn grouped_diffs_keep_the_row_and_memory_budgets() {
    // the diff itself is held under --max-rows, and under the max-rows a request asks for
    let s = class_server(|_| {}).await;
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:5&to=commit:6&group=class&max-rows=100",
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "rows");
    // the grouping and the diff it holds are charged to the memory budget
    let ds = s.state.datasets()["h"].clone();
    let nt: String = (0..20_000)
        .map(|i| format!("<urn:r{i}> <{RDF_TYPE_IRI}> <urn:C> .\n"))
        .collect();
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let head = ds.store.head_commit().seq;
    let uri = format!("/api/v1/datasets/h/diff?to=commit:{head}&group=class");
    let r = get(&s.app, &format!("{uri}&memory-mb=1")).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "memory");
    let r = get(&s.app, &uri).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        group_of(&r.json(), Some("urn:C"), RDF_TYPE_IRI, cls("urn:C")),
        Some((20_000, 0))
    );
    // a small grouping fits the same budget
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:6&to=commit:7&group=class&memory-mb=1",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a request that cannot finish in time stops
    let r = get(&s.app, &format!("{uri}&timeout=0.000001")).await;
    assert!(
        matches!(
            r.status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::SERVICE_UNAVAILABLE
        ),
        "{} {}",
        r.status,
        r.text()
    );
}

#[tokio::test]
async fn grouped_diffs_charge_the_server_memory_pool_and_give_it_back() {
    const MIB: u64 = 1 << 20;
    let s = server_with_pool(Some(4 * MIB), |_| {}).await;
    let pool = s.state.catalog.pool().expect("a pool").clone();
    let ds = s.state.datasets()["h"].clone();
    // 60,000 typed resources: the diff of their load is more than the pool holds
    let nt: String = (0..60_000)
        .map(|i| format!("<urn:r{i}> <{RDF_TYPE_IRI}> <urn:C> .\n"))
        .collect();
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    update(&s.app, "h", "INSERT DATA { <urn:r1> <urn:q> <urn:o> }").await;
    let head = ds.store.head_commit().seq;
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/diff?to=commit:{}&group=class", head - 1),
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "server-memory");
    assert_eq!(pool.granted(), 0);
    // one change among many typed resources: a seek for its class
    let r = get(
        &s.app,
        &format!("/api/v1/datasets/h/diff?to=commit:{head}&group=class"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let d = r.json();
    assert_eq!(
        group_of(&d, Some("urn:C"), "urn:q", json!({ "iri": true })),
        Some((1, 0)),
        "{d}"
    );
    assert_eq!(pool.granted(), 0);
}

#[tokio::test]
async fn grouped_diffs_of_a_gone_commit_are_410() {
    let s = server(|_| {}).await;
    // without the change log, the gone state cannot be diffed through it
    let r = put_json(
        &s.app,
        "/api/v1/datasets/h/settings/retention",
        r#"{"changeLog": {"enabled": false}}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    compact_until_gone(&s).await;
    let r = get(
        &s.app,
        "/api/v1/datasets/h/diff?from=commit:1&to=commit:2&group=class",
    )
    .await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.text());
    assert_eq!(r.json()["code"], "history-gone", "{}", r.text());
}

/// Numeric triple-term objects retain only their token, including at nested levels.
#[tokio::test]
async fn numeric_triple_terms_filter_history_and_diff() {
    fn enc(s: &str) -> String {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    }
    let s = server(|_| {}).await;
    for (i, (number, datatype)) in [
        ("1", oxrdf::vocab::xsd::INTEGER),
        ("-2", oxrdf::vocab::xsd::INTEGER),
        ("1.25", oxrdf::vocab::xsd::DECIMAL),
        ("-0.25", oxrdf::vocab::xsd::DECIMAL),
        ("1.2e3", oxrdf::vocab::xsd::DOUBLE),
        ("-1.2e-3", oxrdf::vocab::xsd::DOUBLE),
    ]
    .into_iter()
    .enumerate()
    {
        let direct = format!("<<( <urn:s> <urn:p> {number} )>>");
        let expected = oxrdf::Term::from(oxrdf::Triple::new(
            oxrdf::NamedNode::new_unchecked("urn:s"),
            oxrdf::NamedNode::new_unchecked("urn:p"),
            oxrdf::Literal::new_typed_literal(number, datatype),
        ));
        assert_eq!(
            super::hist::term_param("object", &direct)
                .unwrap_or_else(|_| panic!("invalid triple term: {direct}")),
            expected
        );
        for (depth, term) in [
            direct.clone(),
            format!("<<( <urn:outer> <urn:p> {direct} )>>"),
        ]
        .into_iter()
        .enumerate()
        {
            let subject = format!("urn:numeric:{i}:{depth}");
            update(
                &s.app,
                "h",
                &format!("INSERT DATA {{ <{subject}> <urn:quoted> {term} }}"),
            )
            .await;
            let history = get(
                &s.app,
                &format!("/api/v1/datasets/h/changes?object={}", enc(&term)),
            )
            .await;
            assert_eq!(history.status, StatusCode::OK, "{}", history.text());
            let history = history.json();
            let changes = history["changes"].as_array().unwrap();
            assert_eq!(changes.len(), 1, "{term}: {history}");
            assert_eq!(changes[0]["subject"], format!("<{subject}>"));
            let diff = get(
                &s.app,
                &format!(
                    "/api/v1/datasets/h/diff?from=0&quads=true&term={}",
                    enc(&term)
                ),
            )
            .await;
            assert_eq!(diff.status, StatusCode::OK, "{}", diff.text());
            let diff = diff.json();
            assert_eq!(diff["added"], 1, "{term}: {diff}");
            assert_eq!(diff["removed"], 0);
            assert_eq!(diff["quads"][0]["subject"], format!("<{subject}>"));
        }
    }
    for malformed in [
        "<<( <urn:s> <urn:p> 1.2e )>>",
        "<<( <urn:s> <urn:p> 1.2.3 )>>",
        "<<( <urn:s> <urn:p> 1 )>",
        "<<( <urn:s> <urn:p> 1 )>> trailing",
        "<<( <urn:s> <urn:p> <<( <urn:x> <urn:p> 2 )>> )>",
    ] {
        for endpoint in [
            format!("/api/v1/datasets/h/changes?object={}", enc(malformed)),
            format!("/api/v1/datasets/h/diff?from=0&term={}", enc(malformed)),
        ] {
            let response = get(&s.app, &endpoint).await;
            assert_eq!(
                response.status,
                StatusCode::BAD_REQUEST,
                "{malformed}: {}",
                response.text()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn change_feed_waits_for_encoding_credit_and_charges_shared_frames_until_last_drop() {
    use futures_util::StreamExt;
    let s = server(|_| {}).await;
    let report = |key: &str| {
        sparkles_runtime::server_memory::report(&s.state)["http"][key]
            .as_u64()
            .unwrap() as usize
    };
    let meter = s.state.admission.response_meter();
    let capacity = report("capacityBytesPerClass");
    let value = "x".repeat(128 << 10);
    update(
        &s.app,
        "h",
        &format!("INSERT DATA {{ <urn:wide> <urn:p> \"{value}\" }}"),
    )
    .await;
    for format in ["json", "patch"] {
        let uri = format!("/api/v1/datasets/h/change-feed?after=4&format={format}");
        let held = meter.reserve(capacity).unwrap();
        let mut a = open_feed(&s.app, &uri).await;
        let mut b = open_feed(&s.app, &uri).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), a.next())
                .await
                .is_err()
        );
        drop(held);
        let first = tokio::time::timeout(Duration::from_secs(3), a.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let second = b.next().await.unwrap().unwrap();
        assert_eq!(first.as_ptr(), second.as_ptr());
        assert_eq!(
            report("responseBytes"),
            crate::changes::share_tests::charge(1, first.len())
        );
        let frame = std::str::from_utf8(&first).unwrap();
        assert!(frame.starts_with("event: commit\nid: 5\ndata: "));
        assert!(frame.contains(&value));
        assert!(frame.ends_with("\n\n"));
        drop((a, b, first));
        // A receiver may keep a slice even after both subscribers and
        // the one-second sharing window have gone away.
        let tail = second.slice(second.len() - 2..);
        let len = second.len();
        drop(second);
        eventually("the page expires", || {
            !crate::changes::share_tests::retained(&s.state.get("h").unwrap())
        })
        .await;
        assert_eq!(report("responseBytes"), len);
        drop(tail);
        eventually("all frame owners release credit", || {
            report("responseBytes") == 0
        })
        .await;
    }
}
