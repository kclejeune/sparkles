//! Environment proxies (`HTTP_PROXY`, `HTTPS_PROXY`) and the outbound policy: an S3
//! repository under a policy (registered through a server's API) connects to its
//! endpoint directly, never through the environment's proxy, which would reach the
//! endpoint past the policy's address checks; one without a policy (a config-file
//! repository, the CLI) keeps the environment's proxy. The requests come from child
//! processes that start with the proxy variables set.

#![cfg(feature = "s3")]

use object_store::ObjectStoreExt;
use sparkles_backup::repo::build_store_with;
use sparkles_backup::{Credentials, RepoConfig, RepoType};
use sparkles_core::outbound::OutboundPolicy;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A listener answering every request `404` (an S3 endpoint without the object, or a
/// proxy forwarding to one); its port and the connections it accepted.
async fn not_found() -> (u16, Arc<AtomicUsize>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let s2 = seen.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut c, _)) = l.accept().await {
            s2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf).await;
                let _ = c
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            });
        }
    });
    (port, seen)
}

/// The endpoint that a child process sends its request to.
const ENDPOINT: &str = "SPARKLES_TEST_PROXY_ENDPOINT";
/// Set in a child process that builds its repository under a policy.
const WITH_POLICY: &str = "SPARKLES_TEST_PROXY_POLICY";

/// Ask `endpoint` for an object it does not have.
async fn head_missing(endpoint: String, with_policy: bool) {
    let cfg = RepoConfig {
        name: "s3".into(),
        kind: RepoType::S3,
        bucket: Some("b".into()),
        region: Some("us-east-1".into()),
        endpoint: Some(endpoint),
        path_style: true,
        allow_http: true,
        credentials: Credentials::Env {
            access_key_id_var: "SPARKLES_TEST_KEY".into(),
            secret_access_key_var: "SPARKLES_TEST_SECRET".into(),
            session_token_var: None,
        },
        ..Default::default()
    };
    // a policy that admits the endpoint
    let policy = OutboundPolicy {
        allow_private: true,
        ..Default::default()
    };
    let store = build_store_with(&cfg, with_policy.then_some(&policy)).unwrap();
    let key = object_store::path::Path::from("sparkles-repo.json");
    let e = store.head(&key).await.unwrap_err();
    assert!(matches!(e, object_store::Error::NotFound { .. }), "{e}");
}

/// Run [`head_missing`] in a child process whose environment names `proxy`.
async fn head_missing_in_child(endpoint: u16, proxy: u16, with_policy: bool) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "policies_bypass_environment_proxies",
            "--nocapture",
        ])
        .env(ENDPOINT, format!("http://127.0.0.1:{endpoint}"))
        .env("SPARKLES_TEST_KEY", "k")
        .env("SPARKLES_TEST_SECRET", "s");
    for v in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
    ] {
        child.env(v, format!("http://127.0.0.1:{proxy}"));
    }
    for v in ["NO_PROXY", "no_proxy", WITH_POLICY] {
        child.env_remove(v);
    }
    if with_policy {
        child.env(WITH_POLICY, "1");
    }
    // the listeners answer on this runtime, so the wait must not block it
    let out = tokio::task::spawn_blocking(move || child.output().unwrap())
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn policies_bypass_environment_proxies() {
    if let Ok(endpoint) = std::env::var(ENDPOINT) {
        return head_missing(endpoint, std::env::var_os(WITH_POLICY).is_some()).await;
    }
    let (proxy, via_proxy) = not_found().await;
    let (endpoint, direct) = not_found().await;

    // under a policy: straight to the endpoint
    head_missing_in_child(endpoint, proxy, true).await;
    assert!(direct.load(Ordering::SeqCst) > 0);
    assert_eq!(via_proxy.load(Ordering::SeqCst), 0);

    // without one: through the environment's proxy
    let before = direct.load(Ordering::SeqCst);
    head_missing_in_child(endpoint, proxy, false).await;
    assert!(via_proxy.load(Ordering::SeqCst) > 0);
    assert_eq!(direct.load(Ordering::SeqCst), before);
}
