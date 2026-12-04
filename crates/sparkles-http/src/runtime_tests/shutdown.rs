use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::shutdown::*;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

/// A server on a loopback port with a dataset `chain` on which a path query runs for
/// seconds, and the shutdown plumbing of `serve`.
struct Running {
    _dir: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
    state: Arc<AppState>,
    url: String,
    signal: tokio::sync::oneshot::Sender<()>,
    serve: std::pin::Pin<Box<dyn Future<Output = std::io::Result<Drained>> + Send>>,
}

fn start(grace: Duration, nodes: usize) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(60)).unwrap(),
    );
    let chain = state.attach("chain", DbType::Mem, None).unwrap();
    let mut nt = String::new();
    for i in 0..nodes {
        nt.push_str(&format!("<urn:n{i}> <urn:next> <urn:n{}> .\n", i + 1));
    }
    chain
        .store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (signal, signalled) = tokio::sync::oneshot::channel::<()>();
    let (tx, draining) = tokio::sync::oneshot::channel();
    let st = state.clone();
    let shutdown = async move {
        let _ = signalled.await;
        st.set_phase(sparkles_runtime::obs::Phase::Draining);
        let _ = tx.send(());
    };
    let app = crate::router(state.clone())
        .into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>();
    let serve = Box::pin(drain(
        std::future::IntoFuture::into_future(
            axum::serve(listener, app).with_graceful_shutdown(shutdown),
        ),
        draining,
        grace,
    ));
    Running {
        _dir: dir,
        rt,
        state,
        url,
        signal,
        serve,
    }
}

/// Send `body` to `path` from another thread; the result says whether a response
/// came back, and with which status.
fn send(url: &str, path: &str, ct: &str, body: &str) -> std::thread::JoinHandle<Option<u16>> {
    let (url, path, ct, body) = (
        url.to_string(),
        path.to_string(),
        ct.to_string(),
        body.to_string(),
    );
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let addr = url.trim_start_matches("http://");
        let mut s = std::net::TcpStream::connect(addr).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(60))).ok()?;
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: {ct}\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).ok()?;
        let mut out = Vec::new();
        s.read_to_end(&mut out).ok()?;
        let head = String::from_utf8_lossy(&out);
        head.strip_prefix("HTTP/1.1 ")?.get(..3)?.parse().ok()
    })
}

/// Wait until `n` requests of the operation are in flight.
fn wait_active(state: &AppState, op: sparkles_runtime::obs::Op, n: i64) {
    let t0 = Instant::now();
    while state.metrics.active(op) != n {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "requests never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

const HEAVY_UPDATE: &str = "INSERT { <urn:result> <urn:pairs> ?n } WHERE { \
        SELECT (COUNT(*) AS ?n) WHERE { ?x <urn:next>* ?y } }";

#[test]
fn requests_past_the_grace_period_are_cancelled_and_commit_nothing() {
    let r = start(Duration::from_millis(100), 30_000);
    let before = r.state.get("chain").unwrap().store.snapshot().len();
    let head = r.state.get("chain").unwrap().store.head_commit().seq;
    // a write whose WHERE clause runs for seconds
    let write = send(
        &r.url,
        "/chain/update",
        "application/sparql-update",
        HEAVY_UPDATE,
    );
    let Running {
        rt,
        state,
        signal,
        serve,
        _dir,
        ..
    } = r;
    let serving = rt.spawn(serve);
    wait_active(&state, sparkles_runtime::obs::Op::Update, 1);
    signal.send(()).unwrap();
    let t0 = Instant::now();
    let drained = rt.block_on(serving).unwrap().unwrap();
    assert_eq!(drained, Drained::GraceElapsed);
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    // the runtime's shutdown cancels the write, which stops well within the wait
    let t1 = Instant::now();
    rt.shutdown_timeout(CANCEL_WAIT);
    assert!(t1.elapsed() < CANCEL_WAIT, "{:?}", t1.elapsed());
    assert_eq!(write.join().unwrap(), None, "the client got no response");
    let ds = state.get("chain").unwrap();
    assert_eq!(ds.store.snapshot().len(), before, "nothing was committed");
    assert_eq!(ds.store.head_commit().seq, head);
    assert_eq!(state.phase(), sparkles_runtime::obs::Phase::Draining);
}

#[test]
fn requests_within_the_grace_period_finish() {
    let r = start(Duration::from_secs(30), 800);
    let Running {
        rt,
        state,
        signal,
        serve,
        url,
        _dir,
    } = r;
    let serving = rt.spawn(serve);
    // a query that runs for a while
    let query = send(
        &url,
        "/chain/sparql",
        "application/sparql-query",
        "SELECT (COUNT(*) AS ?n) WHERE { ?x <urn:next>* ?y }",
    );
    wait_active(&state, sparkles_runtime::obs::Op::Query, 1);
    signal.send(()).unwrap();
    let drained = rt.block_on(serving).unwrap().unwrap();
    assert_eq!(drained, Drained::Finished);
    assert_eq!(query.join().unwrap(), Some(200));
    assert_eq!(state.metrics.active(sparkles_runtime::obs::Op::Query), 0);
    // no new connections once draining
    let late = send(&url, "/chain/sparql", "application/sparql-query", "ASK {}");
    assert_eq!(late.join().unwrap(), None);
    rt.shutdown_timeout(CANCEL_WAIT);
}
