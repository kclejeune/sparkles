use anyhow::Result;
use clap::Parser;
use sparkles::outbound::OutboundPolicy;
use sparkles_runtime::outbound::OutboundArgs;
use std::time::Duration;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    outbound: OutboundArgs,
}

fn policy(args: &[&str]) -> Result<OutboundPolicy> {
    let cli = Cli::try_parse_from(std::iter::once("sparkles").chain(args.iter().copied()))?;
    cli.outbound.policy()
}

/// The server's queries and updates go through its policy: loopback is refused by
/// default (403, never contacted) and reached once allowed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_requests_follow_the_policy() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use sparkles_runtime::state::{AppState, DbType};
    use std::io::{Read, Write};
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(AtomicUsize::new(0));
    let n = conns.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            n.fetch_add(1, Ordering::SeqCst);
            let _ = c.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            let body = "<urn:a> <urn:p> <urn:b> .";
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\ncontent-type: text/turtle\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let call = |app: axum::Router, update: bool| async move {
        let text = if update {
            format!("LOAD <http://127.0.0.1:{port}/d.ttl>")
        } else {
            format!("SELECT * {{ SERVICE SILENT <http://127.0.0.1:{port}/x> {{ ?s ?p ?o }} }}")
        };
        let (path, key) = if update {
            ("/ds/update", "update")
        } else {
            ("/ds/sparql", "query")
        };
        let body = format!(
            "{key}={}",
            percent_encoding::utf8_percent_encode(&text, percent_encoding::NON_ALPHANUMERIC)
        );
        let mut req = Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap();
        let addr: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(addr));
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let b = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&b).into_owned())
    };
    let app = |allow_private: bool| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::new(
            dir.path(),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        )
        .unwrap();
        if allow_private {
            st.outbound = policy(&["--outbound-allow-private"]).unwrap();
        }
        let st = Arc::new(st);
        st.attach("ds", DbType::Mem, None).unwrap();
        st.set_phase(sparkles_runtime::obs::Phase::Ready);
        (dir, crate::router(st))
    };
    let (_d, closed) = app(false);
    for update in [false, true] {
        let (status, body) = call(closed.clone(), update).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body.contains("127.0.0.1 is a loopback address"), "{body}");
    }
    assert_eq!(conns.load(Ordering::SeqCst), 0);
    let (_d, open) = app(true);
    for update in [false, true] {
        let (status, body) = call(open.clone(), update).await;
        assert!(status.is_success(), "{status}: {body}");
    }
    assert_eq!(conns.load(Ordering::SeqCst), 2);
}

/// The LOADs of one update share `--outbound-request-max-mb`: past it the update
/// answers 507 naming the budget, and commits nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loads_of_one_update_share_the_request_budget() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use sparkles_runtime::state::{AppState, DbType};
    use std::io::{Read, Write};
    use std::sync::Arc;
    use tower::ServiceExt;

    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            let body: String = (0..12_000)
                .map(|i| format!("<urn:s{i}> <urn:p> \"{i:0>20}\" .\n"))
                .collect();
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\ncontent-type: application/n-triples\r\nconnection: close\r\n\r\n{body}"
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut st = AppState::new(
        dir.path(),
        sparkles::store::StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    st.outbound = policy(&["--outbound-allow-private", "--outbound-request-max-mb", "1"]).unwrap();
    let st = Arc::new(st);
    st.attach("ds", DbType::Mem, None).unwrap();
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    let app = crate::router(st.clone());
    let update = format!(
        "LOAD <http://127.0.0.1:{port}/a.nt> INTO GRAPH <urn:a> ; \
             LOAD <http://127.0.0.1:{port}/b.nt> INTO GRAPH <urn:b>"
    );
    let mut req = Request::post("/ds/update")
        .header("content-type", "application/sparql-update")
        .body(Body::from(update))
        .unwrap();
    let addr: std::net::SocketAddr = "127.0.0.1:5555".parse().unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(addr));
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::INSUFFICIENT_STORAGE);
    let b = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let j: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(j["budget"], "outbound-bytes", "{j}");
    assert_eq!(j["limit"], 1 << 20);
    assert_eq!(st.get("ds").unwrap().store.snapshot().len(), 0);
}
