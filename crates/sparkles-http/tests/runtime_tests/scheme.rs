//! The scheme of a request: the server's own TLS, a trusted proxy, and clients that claim
//! one.

use crate::router;
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use sparkles::store::StoreOptions;
use sparkles_runtime::auth::Peer;
use sparkles_runtime::obs::Phase;
use sparkles_runtime::ratelimit::{Config, RateLimiter};
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

/// A server that trusts the proxies `trusted`, with an empty dataset `ds`.
fn server(trusted: &[&str]) -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let cfg = Config {
        trusted_proxies: trusted.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    st.rate_limit = Some(Arc::new(RateLimiter::new(&cfg).unwrap()));
    let st = Arc::new(st);
    st.attach("ds", DbType::Mem, None).unwrap();
    st.set_phase(Phase::Ready);
    (dir, router(st))
}

/// The scheme of the endpoint that the service description names.
async fn scheme(app: &Router, peer: &Option<Peer>, sent: &[&str]) -> &'static str {
    let mut req = Request::get("/ds/sparql")
        .header(header::HOST, "localhost")
        .header(header::ACCEPT, "application/n-triples");
    for v in sent {
        req = req.header("x-forwarded-proto", *v);
    }
    if let Some(p) = peer {
        req = req.extension(ConnectInfo(p.clone()));
    }
    let r = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(r.into_body(), usize::MAX)
        .await
        .unwrap();
    described(std::str::from_utf8(&body).unwrap())
}

fn described(text: &str) -> &'static str {
    let https = text.contains("<https://localhost/ds/sparql>");
    let http = text.contains("<http://localhost/ds/sparql>");
    assert!(https != http, "{text}");
    if https { "https" } else { "http" }
}

#[tokio::test]
async fn only_trusted_proxies_name_the_scheme() {
    let (_dir, app) = server(&["10.0.0.0/8"]);
    let tcp = |a: &str| Some(Peer::Tcp(a.parse().unwrap()));
    let proxy = tcp("10.0.0.5:1");
    assert_eq!(scheme(&app, &proxy, &["https"]).await, "https");
    assert_eq!(scheme(&app, &proxy, &["http"]).await, "http");
    assert_eq!(scheme(&app, &proxy, &[]).await, "http");
    // a client's own header, to which the proxy added its word
    assert_eq!(scheme(&app, &proxy, &["https, http"]).await, "http");
    assert_eq!(scheme(&app, &proxy, &["https", "http"]).await, "http");
    // no other peer is believed: a client, the Unix socket, an unknown peer
    for peer in [tcp("192.0.2.1:1"), Some(Peer::Unix), None] {
        assert_eq!(scheme(&app, &peer, &["https"]).await, "http", "{peer:?}");
    }
    let (_dir, app) = server(&["unix"]);
    assert_eq!(scheme(&app, &Some(Peer::Unix), &["https"]).await, "https");
}

#[tokio::test]
async fn native_tls_is_https_whatever_the_header_says() {
    let (_dir, app) = server(&["10.0.0.0/8"]);
    for addr in ["192.0.2.1:1", "10.0.0.5:1"] {
        let peer = Some(Peer::Tls(addr.parse().unwrap(), None));
        for sent in [&[][..], &["http"], &["https, http"], &["ftp"]] {
            assert_eq!(scheme(&app, &peer, sent).await, "https", "{addr} {sent:?}");
        }
    }
}

/// Over a real TLS connection, with `--hsts-max-age`.
#[cfg(feature = "tls")]
#[tokio::test]
async fn https_responses_carry_hsts() {
    use sparkles_runtime::{scheme::with_hsts, sparkles_tls::Profile, tls, transport};
    const CA: &str = include_str!("../../../sparkles-runtime/src/tls/testdata/ca.pem");
    const CERT: &str = include_str!("../../../sparkles-runtime/src/tls/testdata/cert-a.pem");
    const KEY: &str = include_str!("../../../sparkles-runtime/src/tls/testdata/key-a.pem");

    let (dir, app) = server(&[]);
    let (cert, key) = (dir.path().join("c.pem"), dir.path().join("k.pem"));
    std::fs::write(&cert, CERT).unwrap();
    std::fs::write(&key, KEY).unwrap();
    let certs = tls::Certs::open(Profile::default(), &cert, &key).unwrap();
    let client = reqwest::Client::builder()
        .http1_only()
        .tls_certs_only([reqwest::Certificate::from_pem(CA.as_bytes()).unwrap()])
        .build()
        .unwrap();
    for (app, hsts) in [
        (with_hsts(app.clone(), 31_536_000), Some("max-age=31536000")),
        (app, None),
    ] {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let limits = transport::Limits::default();
        let stats = Arc::<transport::Stats>::default();
        let admission = transport::Admission::new(&limits, stats.clone(), Box::new(|_| false));
        let config = tls::ServerTls::new(certs.clone(), None).unwrap();
        let l = tls::TlsListener::new(tcp, config, admission);
        tokio::spawn(transport::serve(
            l,
            app,
            limits,
            stats,
            std::future::pending(),
        ));
        for (path, status) in [
            ("/ds/sparql", 200),
            ("/ds/sparql?query=nonsense", 400),
            ("/nope/sparql", 404),
        ] {
            let r = client
                .get(format!("https://localhost:{port}{path}"))
                .header("host", "localhost")
                .header("accept", "application/n-triples")
                .header("x-forwarded-proto", "http")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), status, "{path}");
            let sent = r.headers().get("strict-transport-security");
            assert_eq!(sent.map(|v| v.to_str().unwrap()), hsts, "{path}");
            if status == 200 {
                assert_eq!(described(&r.text().await.unwrap()), "https");
            }
        }
    }
}
