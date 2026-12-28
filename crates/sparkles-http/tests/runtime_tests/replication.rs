//! End-to-end server integration tests for F10 Phase 2a replication (R1–R16, mTLS, CLI).

use crate::SPARKLES_DATASET_ID;
use serde_json::{Value as J, json};
use sparkles::replication::{Role, boottime_ms};
use sparkles::store::StoreOptions;
use sparkles_runtime::obs::Phase;
use sparkles_runtime::replication::cli::{offline_promote, offline_status};
#[cfg(all(feature = "auth", feature = "tls"))]
use sparkles_runtime::replication::config::StaticPeer;
use sparkles_runtime::replication::config::{BulkMode, PeerRoster, ReplicaSpec, ReplicationConfig};
use sparkles_runtime::replication::{
    FollowerState, ReplicationFailure, ReplicationManager, SPARKLES_REPLICATION,
};
use sparkles_runtime::state::{AppState, DbType};
#[cfg(all(feature = "auth", feature = "tls"))]
use sparkles_runtime::transport;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;

/// Supply the verified identity that the TLS transport attaches to peer
/// requests. The separate handshake tests exercise the real listener.
fn install_peer(st: &AppState) -> sparkles_runtime::auth::Peer {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    use sparkles_runtime::sparkles_tls::client_auth::{
        ClientAuth, ClientAuthOptions, VerifiedCert,
    };
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../sparkles-runtime/src/tls/testdata/mtls");
    let ca = ClientAuth::open(
        ClientAuthOptions::new(dir.join("ca.pem")),
        sparkles_runtime::sparkles_tls::Profile::default().provider(),
    )
    .unwrap();
    let leaf = CertificateDer::from_pem_file(dir.join("client-cert.pem")).unwrap();
    let cert = VerifiedCert::new(&[leaf], ca).unwrap();
    assert!(cert.valid());
    st.replication
        .peers
        .replace_inline(vec![sparkles_runtime::replication::config::StaticPeer {
            node_id: "test-peer".to_string(),
            role: "replica".to_string(),
            leaf_spki_sha256: sparkles::replication::hex_encode(&cert.cert.spki_sha256),
            datasets: vec![],
        }])
        .unwrap();
    sparkles_runtime::auth::Peer::Tls("127.0.0.1:443".parse().unwrap(), Some(cert))
}

pub(crate) fn peer_router(st: Arc<AppState>) -> axum::Router {
    let peer = install_peer(&st);
    crate::router(st).layer(axum::Extension(axum::extract::ConnectInfo(peer)))
}

struct TestServer {
    pub st: Arc<AppState>,
    pub url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn stop(self) {
        self.handle.abort();
        let followers = std::mem::take(&mut *self.st.replication.followers.write());
        for (_, fh) in followers {
            *fh.stopped.lock() = true;
            fh.wake.notify_one();
            let jh = fh.task_handle.lock().take();
            if let Some(jh) = jh {
                jh.abort();
                let _ = jh.await;
            }
            let _ = fh.work_lock.lock().await;
        }
        // Wait briefly for the aborted axum server task to release its Arc<AppState>.
        for _ in 0..40 {
            if Arc::strong_count(&self.st) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn start(
        data_dir: &Path,
        store_opts: StoreOptions,
        rep: Arc<ReplicationManager>,
    ) -> Self {
        Self::start_with_outbound(data_dir, store_opts, rep, false).await
    }

    async fn start_with_outbound(
        data_dir: &Path,
        store_opts: StoreOptions,
        rep: Arc<ReplicationManager>,
        allow_private: bool,
    ) -> Self {
        Self::start_configured(data_dir, store_opts, rep, allow_private, None).await
    }

    async fn start_configured(
        data_dir: &Path,
        store_opts: StoreOptions,
        rep: Arc<ReplicationManager>,
        allow_private: bool,
        metrics_max_datasets: Option<usize>,
    ) -> Self {
        let mut st = AppState::new(data_dir, store_opts, Duration::from_secs(30)).unwrap();
        if let Some(cap) = metrics_max_datasets {
            st.metrics = sparkles_runtime::obs::Metrics::new(true, cap);
        }
        st.replication = rep;
        st.outbound.allow_private = allow_private;
        st.set_phase(Phase::Ready);
        let st = Arc::new(st);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let app = peer_router(st.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
            )
            .await;
        });
        Self { st, url, handle }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
        let followers = std::mem::take(&mut *self.st.replication.followers.write());
        for (_, fh) in followers {
            *fh.stopped.lock() = true;
            fh.wake.notify_one();
            if let Some(jh) = fh.task_handle.lock().take() {
                jh.abort();
            }
        }
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

/// Panic-safe bounded synchronization barrier for concurrency tests (P2-3).
///
/// Guarantees that:
/// 1. Waiting for a worker hook to fire is always bounded by a timeout so a broken condition
///    fails fast instead of hanging the test binary.
/// 2. Dropping the barrier (including on early panic/assertion failure) clears any registered
///    hook and releases any parked worker thread so Tokio's blocking pool shuts down cleanly.
struct TestBarrier {
    state: Arc<(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)>,
    cleanup: Option<Box<dyn FnOnce() + Send>>,
}

impl TestBarrier {
    fn new(cleanup: impl FnOnce() + Send + 'static) -> Self {
        Self {
            state: Arc::new((
                std::sync::Mutex::new((false, false)),
                std::sync::Condvar::new(),
            )),
            cleanup: Some(Box::new(cleanup)),
        }
    }

    fn hook_state(&self) -> Arc<(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)> {
        Arc::clone(&self.state)
    }

    fn park_once(state: &(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)) {
        let (lock, cv) = state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !st.0 {
            st.0 = true;
            cv.notify_all();
            while !st.1 {
                st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    async fn wait_arrived(&self, timeout: Duration) -> bool {
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let (lock, cv) = &*state;
            let deadline = std::time::Instant::now() + timeout;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !st.0 {
                let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    return false;
                };
                let (guard, res) = cv.wait_timeout(st, rem).unwrap_or_else(|e| e.into_inner());
                st = guard;
                if res.timed_out() && !st.0 {
                    return false;
                }
            }
            true
        })
        .await
        .unwrap()
    }

    async fn expect_arrived(&self, timeout: Duration, context: &str) {
        assert!(
            self.wait_arrived(timeout).await,
            "timed out after {timeout:?} waiting for test barrier: {context}"
        );
    }

    fn release(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.1 = true;
        cv.notify_all();
    }
}

impl Drop for TestBarrier {
    fn drop(&mut self) {
        self.release();
    }
}

async fn resp_json(resp: reqwest::Response) -> J {
    let bytes = resp.bytes().await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn post_json(client: &reqwest::Client, url: String, val: &J) -> reqwest::Response {
    client
        .post(url)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(val).unwrap())
        .send()
        .await
        .unwrap()
}

fn replica_spec(ds: &str, primary_url: &str) -> ReplicaSpec {
    let mut s = ReplicaSpec::from_primary_url(ds.into(), primary_url.into());
    s.allow_http = true;
    s.wait_seconds = 1;
    s
}

async fn sparql_update(
    client: &reqwest::Client,
    base: &str,
    ds: &str,
    query: &str,
) -> reqwest::Response {
    client
        .post(format!("{base}/{ds}/update"))
        .header("content-type", "application/sparql-update")
        .body(query.to_string())
        .send()
        .await
        .unwrap()
}

async fn sparql_select(
    client: &reqwest::Client,
    base: &str,
    ds: &str,
    query: &str,
    extra_query: &str,
) -> reqwest::Response {
    let url = if extra_query.is_empty() {
        format!("{base}/{ds}/sparql")
    } else {
        format!("{base}/{ds}/sparql?{extra_query}")
    };
    client
        .post(url)
        .header("content-type", "application/sparql-query")
        .header("accept", "application/sparql-results+json")
        .body(query.to_string())
        .send()
        .await
        .unwrap()
}

async fn wait_for_replica_seq(
    client: &reqwest::Client,
    replica_url: &str,
    ds: &str,
    target_seq: u64,
) -> J {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut last_error = J::Null;
    loop {
        if let Ok(resp) = client
            .get(format!("{replica_url}/api/v1/datasets/{ds}/replication"))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(bytes) = resp.bytes().await
            && let Ok(v) = serde_json::from_slice::<J>(&bytes)
        {
            if v.get("applied").and_then(J::as_u64).unwrap_or(0) >= target_seq
                && v.get("state").and_then(J::as_str) != Some("bootstrapping")
            {
                return v;
            }
            last_error = v["lastError"].clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for replica {replica_url}/{ds} to reach commit {target_seq}, last error {last_error}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Configure SHACL validation in the idle database `root`. A build without SHACL refuses to
/// open or synchronize a dataset with this configuration.
#[cfg(feature = "shacl")]
fn write_validation_config(root: &Path) {
    use sha2::{Digest, Sha256};
    let shapes = b"@prefix sh: <http://www.w3.org/ns/shacl#> .\n@prefix ex: <http://example.org/> .\nex:S a sh:NodeShape ; sh:targetClass ex:Person .\n";
    let config = json!({
        "format": 2,
        "language": "shacl",
        "mode": "reject",
        "shapes": {
            "file": "validation-shapes.ttl",
            "sha256": sparkles::replication::hex_encode(Sha256::digest(shapes).as_slice()),
        }
    });
    std::fs::write(root.join("validation-shapes.ttl"), shapes).unwrap();
    std::fs::write(
        root.join("validation.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
}

/// Give the idle database `root` the files of a validation record, as a primary that
/// validated its commits has them, and the configuration that keeps them.
fn write_validation_record(root: &Path) {
    #[cfg(feature = "shacl")]
    write_validation_config(root);
    for name in sparkles::guard::quality::FILES {
        std::fs::write(
            root.join(name),
            b"{\"header\":{\"format\":1,\"language\":\"shacl\"}}\n",
        )
        .unwrap();
    }
}

fn assert_no_validation_record(root: &Path) {
    for name in sparkles::guard::quality::FILES {
        assert!(!root.join(name).exists(), "the replica has {name}");
    }
}

/// A replica starts with the Cypher settings of the capture, and with its validation
/// configuration when the build has SHACL, but without the validation record.
/// A later sync copies the followed settings and leaves the Cypher settings as they were.
#[tokio::test]
async fn a_replica_inherits_settings_but_no_validation_record() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();
    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let p_ds = primary.st.create("ds", DbType::Persistent).unwrap();
    let insert = "INSERT DATA { <http://example.org/s> <http://example.org/p> 1 }";
    let r = sparql_update(&client, &primary.url, "ds", insert).await;
    assert!(r.status().is_success(), "update: {}", r.status());
    let p_root = p_ds.store.root().unwrap().to_path_buf();
    write_validation_record(&p_root);
    let cypher = |length: u32| {
        let settings = json!({ "maxPathLength": length });
        sparkles::formats::settings_to_vec("cypher.json", &settings).unwrap()
    };
    std::fs::write(p_root.join("cypher.json"), cypher(3)).unwrap();

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let manager = ReplicationManager::new(cfg, PeerRoster::empty());
    let replica = TestServer::start(r_dir.path(), StoreOptions::default(), manager).await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;
    let r_ds = replica.st.get("ds").unwrap();
    let r_root = r_ds.store.root().unwrap().to_path_buf();
    assert_eq!(
        std::fs::read(r_root.join("cypher.json")).unwrap(),
        cypher(3)
    );
    #[cfg(feature = "shacl")]
    assert!(r_root.join("validation.json").exists());
    assert_no_validation_record(&r_root);

    std::fs::write(p_root.join("cypher.json"), cypher(4)).unwrap();
    let r = post_json(
        &client,
        format!("{}/ds/prefixes", primary.url),
        &json!({ "prefix": "later", "uri": "http://example.org/later/" }),
    )
    .await;
    assert!(r.status().is_success(), "prefix: {}", r.status());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let tag = loop {
        // A sync clears the tag, sets the prefixes, copies the files and records the new tag.
        if r_ds.store.prefixes().contains_key("later")
            && let Some(tag) = r_ds.store.replication_file().settings_tag
        {
            break tag;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the replica did not copy the followed settings"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let served = sparkles_runtime::replication::primary::collect_followed_settings(
        &p_ds.store,
        Some(&p_root),
    );
    assert_eq!(tag, served.tag);
    assert_eq!(
        std::fs::read(r_root.join("cypher.json")).unwrap(),
        cypher(3)
    );
    assert_no_validation_record(&r_root);
}

/// An older primary lists its validation record in the capture. The replica accepts the
/// capture and drops the record.
#[tokio::test]
async fn a_replica_drops_the_validation_record_of_an_older_primary() {
    use axum::extract::Path as AxPath;
    use base64::Engine as _;
    use sha2::{Digest, Sha256};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let served = TempDir::new().unwrap();
    let client = http_client();
    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let p_ds = primary.st.create("ds", DbType::Persistent).unwrap();
    let insert = "INSERT DATA { <http://example.org/s> <http://example.org/p> 1 }";
    let r = sparql_update(&client, &primary.url, "ds", insert).await;
    assert!(r.status().is_success(), "update: {}", r.status());

    let r = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/captures",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let mut manifest: sparkles::replication::CaptureManifest =
        serde_json::from_slice(&r.bytes().await.unwrap()).unwrap();
    let dir = served.path().join("capture");
    p_ds.store
        .replication_capture("older")
        .unwrap()
        .write_to(&dir)
        .unwrap();
    write_validation_record(&dir);
    let config: &[&str] = if cfg!(feature = "shacl") {
        &["validation.json", "validation-shapes.ttl"]
    } else {
        &[]
    };
    for name in config
        .iter()
        .copied()
        .chain(sparkles::guard::quality::FILES)
    {
        manifest
            .files
            .push(sparkles::replication::CaptureFileEntry {
                path: name.into(),
                kind: "meta".into(),
                size: std::fs::metadata(dir.join(name)).unwrap().len(),
            });
    }
    let body = serde_json::to_vec(&manifest).unwrap();
    let older = axum::Router::new()
        .route(
            "/api/v1/datasets/ds/replication/captures",
            axum::routing::post(move || {
                let body = body.clone();
                async move { (axum::http::StatusCode::CREATED, body) }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures/{id}/files/{*path}",
            axum::routing::get(move |AxPath((_, path)): AxPath<(String, String)>| {
                let file = dir.join(path);
                async move {
                    let bytes = std::fs::read(file).unwrap();
                    let digest =
                        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&bytes));
                    ([("content-digest", format!("sha-256=:{digest}:"))], bytes)
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, older).await;
    });

    let st = AppState::new(
        r_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let (staging, _) = sparkles_runtime::replication::follower::download_capture_to_dir(
        &st,
        &client,
        &replica_spec("ds", &url),
        "ds",
    )
    .await
    .unwrap();
    #[cfg(feature = "shacl")]
    assert!(staging.path().join("validation.json").exists());
    assert_no_validation_record(staging.path());
    server.abort();
}

/// R1, R2, R3, R4, R14a: bootstrap, streaming, minCommit wait & timeout, write &
/// followed-settings fencing, Sparkles-Replication header, health & metrics, settings sync.
#[tokio::test]
async fn r1_to_r4_and_r14a_bootstrap_stream_min_commit_fencing_and_settings_sync() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();

    // Seed 2 commits on primary before replica bootstraps.
    let r = sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }",
    )
    .await;
    assert!(r.status().is_success(), "update 1: {}", r.status());

    let r = sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"v2\" }",
    )
    .await;
    assert!(r.status().is_success(), "update 2: {}", r.status());

    // Set a prefix on primary (R14a followed setting).
    let pref_resp = post_json(
        &client,
        format!("{}/ds/prefixes", primary.url),
        &json!({ "prefix": "ex", "uri": "http://example.org/" }),
    )
    .await;
    assert!(
        pref_resp.status().is_success(),
        "set prefix failed: {}",
        pref_resp.status()
    );

    // Configure replica with advertise = true.
    let mut spec = replica_spec("ds", &primary.url);
    spec.advertise = true;
    let mut rep_cfg = ReplicationConfig::default();
    rep_cfg.replicas.push(spec);
    let rep_mgr = ReplicationManager::new(rep_cfg, PeerRoster::empty());
    let replica = TestServer::start(r_dir.path(), StoreOptions::default(), rep_mgr).await;
    replica.st.replication.start_background(replica.st.clone());

    // Wait for bootstrap to reach commit 2.
    let st_json = wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    assert_eq!(st_json["role"], "replica");
    assert_eq!(st_json["applied"], 2);

    // Verify health endpoints.
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/health/primary", primary.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/health/primary", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/health/replica", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/health/read", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // R4: Write & followed-settings mutations on replica return 409 read-replica with primary URL.
    let w_resp = sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/bad> <http://example.org/p> \"x\" }",
    )
    .await;
    assert_eq!(w_resp.status(), 409);
    let w_body = resp_json(w_resp).await;
    assert_eq!(w_body["code"], "read-replica");
    assert_eq!(w_body["primary"], primary.url);

    let pref_refused = post_json(
        &client,
        format!("{}/ds/prefixes", replica.url),
        &json!({ "prefix": "bad", "uri": "http://bad.example/" }),
    )
    .await;
    assert_eq!(pref_refused.status(), 409);
    let pref_body = resp_json(pref_refused).await;
    assert_eq!(pref_body["code"], "read-replica");

    // R4 additional mutations fenced on replica: Graph Store PUT, RDF Patch, reasoning, stored queries.
    let gsp_refused = client
        .put(format!("{}/ds/data?default", replica.url))
        .header("content-type", "text/turtle")
        .body("<http://example.org/g> <http://example.org/p> \"x\" .")
        .send()
        .await
        .unwrap();
    assert_eq!(gsp_refused.status(), 409);
    assert_eq!(resp_json(gsp_refused).await["code"], "read-replica");

    let patch_refused = client
        .post(format!("{}/ds/patch", replica.url))
        .header("content-type", "application/rdf-patch")
        .body("TX .\nA <http://example.org/g> <http://example.org/p> \"x\" .\nTC .\n")
        .send()
        .await
        .unwrap();
    assert_eq!(patch_refused.status(), 409);
    assert_eq!(resp_json(patch_refused).await["code"], "read-replica");

    let reason_refused = client
        .post(format!("{}/api/v1/datasets/ds/reasoning", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(reason_refused.status(), 409);
    assert_eq!(resp_json(reason_refused).await["code"], "read-replica");

    let sq_refused = client
        .put(format!(
            "{}/api/v1/datasets/ds/stored-queries/local_bad",
            replica.url
        ))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({ "query": "SELECT * WHERE { ?s ?p ?o }" })).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(sq_refused.status(), 409);
    assert_eq!(resp_json(sq_refused).await["code"], "read-replica");

    // R2: Write commit 3 on primary and query replica with minCommit=3 (waits & sees new data!).
    let u3 = sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s3> <http://example.org/p> \"v3\" }",
    )
    .await;
    assert!(u3.status().is_success());

    let q_resp = sparql_select(
        &client,
        &replica.url,
        "ds",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
        "minCommit=3&minCommitWait=10",
    )
    .await;
    assert_eq!(q_resp.status(), 200);
    let rep_hdr = q_resp
        .headers()
        .get(SPARKLES_REPLICATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        rep_hdr.contains("role=\"replica\""),
        "expected Sparkles-Replication header, got '{rep_hdr}'"
    );
    let q_json = resp_json(q_resp).await;
    assert_eq!(q_json["results"]["bindings"][0]["c"]["value"], "3");

    // P2-4: Sparkles-Min-Commit header & exact historical at=commit:2 on replica + write bypass on primary.
    let hdr_resp = client
        .post(format!("{}/ds/sparql", replica.url))
        .header("content-type", "application/sparql-query")
        .header("accept", "application/sparql-results+json")
        .header(sparkles_runtime::replication::SPARKLES_MIN_COMMIT, "3")
        .header(sparkles_runtime::replication::SPARKLES_MIN_COMMIT_WAIT, "5")
        .body("SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }")
        .send()
        .await
        .unwrap();
    assert_eq!(hdr_resp.status(), 200);
    assert_eq!(
        resp_json(hdr_resp).await["results"]["bindings"][0]["c"]["value"],
        "3"
    );

    let at_resp = sparql_select(
        &client,
        &replica.url,
        "ds",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
        "at=commit:2",
    )
    .await;
    assert_eq!(at_resp.status(), 200);
    assert_eq!(
        resp_json(at_resp).await["results"]["bindings"][0]["c"]["value"],
        "2"
    );

    // Primary write carrying minCommit=9999 must NOT block in minCommit middleware (P2-4).
    let write_bypass = client
        .post(format!(
            "{}/ds/update?minCommit=9999&minCommitWait=5",
            primary.url
        ))
        .header("content-type", "application/sparql-update")
        .body("INSERT DATA { <http://example.org/s4> <http://example.org/p> \"v4\" }")
        .send()
        .await
        .unwrap();
    assert!(
        write_bypass.status().is_success(),
        "primary write should bypass minCommit wait: {}",
        write_bypass.status()
    );
    wait_for_replica_seq(&client, &replica.url, "ds", 4).await;

    // R3: minCommit beyond head times out with 503 commit-not-visible + Retry-After: 1 + Sparkles-Head (P2-4).
    let timeout_resp = sparql_select(
        &client,
        &replica.url,
        "ds",
        "SELECT * WHERE { ?s ?p ?o } LIMIT 1",
        "minCommit=9999&minCommitWait=1",
    )
    .await;
    assert_eq!(timeout_resp.status(), 503);
    assert_eq!(
        timeout_resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        timeout_resp
            .headers()
            .get(crate::history::SPARKLES_HEAD)
            .and_then(|v| v.to_str().ok()),
        Some("4")
    );
    let t_body = resp_json(timeout_resp).await;
    assert_eq!(t_body["code"], "commit-not-visible");

    // R14a / P1-9: Post-bootstrap followed-settings sync: live prefix add/delete + stored query add/run/delete!
    let add_live_pref = post_json(
        &client,
        format!("{}/ds/prefixes", primary.url),
        &json!({ "prefix": "live", "uri": "http://live.example.org/" }),
    )
    .await;
    assert!(add_live_pref.status().is_success());

    let put_sq = client
        .put(format!(
            "{}/api/v1/datasets/ds/stored-queries/count_all",
            primary.url
        ))
        .header("content-type", "application/json")
        .body(
            serde_json::to_vec(&json!({
                "query": "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }"
            }))
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert!(
        put_sq.status().is_success(),
        "put stored query on primary failed: {}",
        put_sq.status()
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let pr = resp_json(
            client
                .get(format!(
                    "{}/api/v1/datasets/ds/settings/prefixes",
                    replica.url
                ))
                .send()
                .await
                .unwrap(),
        )
        .await;
        let sq_run = client
            .get(format!(
                "{}/api/v1/datasets/ds/stored-queries/count_all/run",
                replica.url
            ))
            .header("accept", "application/sparql-results+json")
            .send()
            .await
            .unwrap();
        if pr
            .get("prefixes")
            .and_then(|p| p.get("live"))
            .and_then(J::as_str)
            == Some("http://live.example.org/")
            && sq_run.status() == 200
        {
            let sq_json = resp_json(sq_run).await;
            assert_eq!(sq_json["results"]["bindings"][0]["c"]["value"], "4");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "post-bootstrap followed settings (prefix 'live' + live stored query) not synced to replica"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Delete both prefix and stored query on primary -> replica removes them live too!
    assert!(
        client
            .delete(format!("{}/ds/prefixes?prefix=live", primary.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        client
            .delete(format!(
                "{}/api/v1/datasets/ds/stored-queries/count_all",
                primary.url
            ))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let pr = resp_json(
            client
                .get(format!(
                    "{}/api/v1/datasets/ds/settings/prefixes",
                    replica.url
                ))
                .send()
                .await
                .unwrap(),
        )
        .await;
        let sq_run = client
            .get(format!(
                "{}/api/v1/datasets/ds/stored-queries/count_all/run",
                replica.url
            ))
            .send()
            .await
            .unwrap();
        if pr.get("prefixes").and_then(|p| p.get("live")).is_none() && sq_run.status() == 404 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "followed settings deletions not propagated to live replica"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Metrics endpoint includes replication metrics.
    let metrics_txt = client
        .get(format!("{}/$/metrics", replica.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for expected in [
        "sparkles_replication_role",
        "sparkles_replication_state",
        "sparkles_replication_lag_commits",
        "sparkles_replication_last_contact_age_seconds",
        "sparkles_replication_commits_applied_total",
        "sparkles_replication_min_commit_waits_total",
    ] {
        assert!(
            metrics_txt.contains(expected),
            "missing metric {expected} in /$/metrics"
        );
    }
}

/// R5 & R6: Restart recovery (resumes without re-bootstrap) and independent compaction.
#[tokio::test]
async fn r5_and_r6_restart_resume_and_independent_compaction() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/a> <http://example.org/p> \"1\" }",
    )
    .await;

    // First replica run.
    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    {
        let rep = TestServer::start(
            r_dir.path(),
            StoreOptions::default(),
            ReplicationManager::new(cfg.clone(), PeerRoster::empty()),
        )
        .await;
        rep.st.replication.start_background(rep.st.clone());
        wait_for_replica_seq(&client, &rep.url, "ds", 1).await;

        // Compact independently on the replica.
        let c_resp = client
            .post(format!("{}/$/compact/ds", rep.url))
            .send()
            .await
            .unwrap();
        assert!(c_resp.status().is_success());
        rep.stop().await;
    }

    // Write commit 2 while replica is stopped.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b> <http://example.org/p> \"2\" }",
    )
    .await;

    // Restart replica against the same data_dir.
    let rep2 = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    rep2.st.replication.start_background(rep2.st.clone());

    let st = wait_for_replica_seq(&client, &rep2.url, "ds", 2).await;
    assert_eq!(st["applied"], 2);
}

/// R7 & R8: Forced 410 history-gone online adopt_generation catch-up with monotonic concurrent
/// reads, plus real bulk commits (`commit.bulk == true`) in both `BulkMode::Copy` and `BulkMode::Stream`.
#[tokio::test]
async fn r7_and_r8_history_gone_online_catchup_and_bulk_modes() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let r_stream_dir = TempDir::new().unwrap();
    let client = http_client();

    let p_opts = StoreOptions {
        history_max_generations: 1,
        bulk_threshold: 1,
        ..StoreOptions::default()
    };
    let primary = TestServer::start(p_dir.path(), p_opts, ReplicationManager::disabled()).await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary.url);
    spec.name = "r7-copy".into();
    spec.bulk = BulkMode::Copy;
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Pause replica, clear its exact follower hold, and advance primary through multiple compactions
    // so commit 2 genuinely falls off history (verified by a direct 410 probe!).
    assert!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    if let sparkles_runtime::state::Lookup::Open(d) = primary.st.lookup("ds") {
        let _ = d.store.record_follower("r7-copy", 1, 1, None, None, 0);
    }
    for i in 2..=5 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/s{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
        if let sparkles_runtime::state::Lookup::Open(d) = primary.st.lookup("ds") {
            let d_c = Arc::clone(&d);
            tokio::task::spawn_blocking(move || d_c.store.compact())
                .await
                .unwrap()
                .expect("compact failed");
        }
    }

    // Prove that primary genuinely returns 410 history-gone at after=1 (P2-8 / R7).
    let probe_410 = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=1",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        probe_410.status(),
        410,
        "expected forced 410 history-gone on primary before resuming replica"
    );

    // Run concurrent reader verifying strictly monotonic counts across online adopt_generation.
    let stop_reader = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_c = Arc::clone(&stop_reader);
    let reader_client = http_client();
    let reader_url = replica.url.clone();
    let reader_task = tokio::spawn(async move {
        let mut last = 0u64;
        let mut samples = 0usize;
        while !stop_c.load(std::sync::atomic::Ordering::Relaxed) {
            let r = sparql_select(
                &reader_client,
                &reader_url,
                "ds",
                "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
                "",
            )
            .await;
            assert_eq!(r.status(), 200);
            let j = resp_json(r).await;
            let count: u64 = j["results"]["bindings"][0]["c"]["value"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                count >= last,
                "non-monotonic read during online catch-up: saw {count} after {last}"
            );
            last = count;
            samples += 1;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (last, samples)
    });

    // Resume replica: receives 410 Gone -> downloads capture -> adopt_generation online!
    assert!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/resume",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    wait_for_replica_seq(&client, &replica.url, "ds", 5).await;
    stop_reader.store(true, std::sync::atomic::Ordering::Relaxed);
    let (final_seen, samples) = reader_task.await.unwrap();
    assert!(samples >= 1);
    assert!(final_seen <= 5);

    // R8: Start a second replica in BulkMode::Stream alongside the BulkMode::Copy replica,
    // then execute a real bulk load (`commit.bulk == true`) on primary.
    let mut cfg_stream = ReplicationConfig::default();
    let mut spec_stream = replica_spec("ds", &primary.url);
    spec_stream.name = "r8-stream".into();
    spec_stream.bulk = BulkMode::Stream;
    cfg_stream.replicas.push(spec_stream);
    let replica_stream = TestServer::start(
        r_stream_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg_stream, PeerRoster::empty()),
    )
    .await;
    replica_stream
        .st
        .replication
        .start_background(replica_stream.st.clone());
    wait_for_replica_seq(&client, &replica_stream.url, "ds", 5).await;

    // Perform a real bulk load (`Store::load` sets `commit.bulk = true`).
    {
        let sparkles_runtime::state::Lookup::Open(p_ds) = primary.st.lookup("ds") else {
            panic!("primary ds missing");
        };
        p_ds.store
            .load(&[sparkles::io::Source::from_bytes(
                b"<http://example.org/bulk1> <http://example.org/p> \"bulk-value-1\" .\n\
                  <http://example.org/bulk2> <http://example.org/p> \"bulk-value-2\" .\n\
                  <http://example.org/bulk3> <http://example.org/p> \"bulk-value-3\" .\n\
                  <http://example.org/bulk4> <http://example.org/p> \"bulk-value-4\" .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        assert!(p_ds.store.head_commit().bulk, "expected bulk=true commit");
    }

    // Both BulkMode::Copy and BulkMode::Stream replicas reach commit 6 with identical data
    // AND identical canonical recordHash (P1-6 / R8)!
    wait_for_replica_seq(&client, &replica.url, "ds", 6).await;
    wait_for_replica_seq(&client, &replica_stream.url, "ds", 6).await;

    for (label, url) in [("copy", &replica.url), ("stream", &replica_stream.url)] {
        let q_resp = sparql_select(
            &client,
            url,
            "ds",
            "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
            "",
        )
        .await;
        let q = resp_json(q_resp).await;
        assert_eq!(
            q["results"]["bindings"][0]["c"]["value"], "9",
            "{label} replica count mismatch after bulk commit"
        );
    }

    let copy_hash = match replica.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d.store.replication_file().last_record_hash,
        _ => panic!("copy replica ds missing"),
    };
    let stream_hash = match replica_stream.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d.store.replication_file().last_record_hash,
        _ => panic!("stream replica ds missing"),
    };
    assert!(copy_hash.is_some());
    assert_eq!(
        copy_hash, stream_hash,
        "BulkMode::Copy and BulkMode::Stream must converge to the identical canonical recordHash"
    );
}

/// R10, R11, R12: Demote, Promote, Lineage Following, minCommit across Failover (409),
/// Diverged 503 readiness, and Reseed keeping `.replaced-ds-*`.
#[tokio::test]
async fn r10_r11_r12_failover_lineage_following_min_commit_409_and_reseed() {
    let p_dir = TempDir::new().unwrap();
    let r1_dir = TempDir::new().unwrap();
    let r2_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start_with_outbound(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
        true,
    )
    .await;
    let orig_id = primary
        .st
        .create("ds", DbType::Persistent)
        .unwrap()
        .store
        .dataset_id();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }",
    )
    .await;

    let mut cfg1 = ReplicationConfig::default();
    cfg1.replicas.push(replica_spec("ds", &primary.url));
    let r1 = TestServer::start(
        r1_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg1, PeerRoster::empty()),
    )
    .await;
    r1.st.replication.start_background(r1.st.clone());

    let mut cfg2 = ReplicationConfig::default();
    cfg2.replicas.push(replica_spec("ds", &primary.url));
    let r2 = TestServer::start_with_outbound(
        r2_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg2, PeerRoster::empty()),
        true,
    )
    .await;
    r2.st.replication.start_background(r2.st.clone());

    wait_for_replica_seq(&client, &r1.url, "ds", 1).await;
    wait_for_replica_seq(&client, &r2.url, "ds", 1).await;

    // Pause both replicas at seq 1 and write 2 un-replicated lost-tail commits (seq 2, 3) on old primary (R11).
    assert!(
        client
            .post(format!("{}/api/v1/datasets/ds/replication/pause", r1.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        client
            .post(format!("{}/api/v1/datasets/ds/replication/pause", r2.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        sparql_update(
            &client,
            &primary.url,
            "ds",
            "INSERT DATA { <http://example.org/lost2> <http://example.org/p> \"lost2\" }",
        )
        .await
        .status()
        .is_success()
    );
    assert!(
        sparql_update(
            &client,
            &primary.url,
            "ds",
            "INSERT DATA { <http://example.org/lost3> <http://example.org/p> \"lost3\" }",
        )
        .await
        .status()
        .is_success()
    );

    // Demote old primary -> refuses writes with 409 demoted.
    let dem = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/demote",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(dem.status(), 200);
    let w_dem = sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/x> <http://example.org/p> \"x\" }",
    )
    .await;
    assert_eq!(w_dem.status(), 409);
    assert_eq!(resp_json(w_dem).await["code"], "demoted");

    // Promote r1 at seq 1 -> new datasetId, forkedFrom { id: orig_id, seq: 1 }, accepts writes.
    let prom = post_json(
        &client,
        format!("{}/api/v1/datasets/ds/replication/promote", r1.url),
        &json!({ "catchUpSeconds": 0 }),
    )
    .await;
    assert_eq!(prom.status(), 200);
    let prom_body = resp_json(prom).await;
    assert_eq!(prom_body["role"], "primary");
    assert_eq!(prom_body["forkedFrom"]["id"], orig_id.to_string());
    assert_eq!(prom_body["forkedFrom"]["seq"], 1);
    assert_ne!(prom_body["datasetId"], orig_id.to_string());

    // Write post-promotion commit 2 on r1.
    let u2 = sparql_update(
        &client,
        &r1.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"post-promote\" }",
    )
    .await;
    assert!(u2.status().is_success());

    // R12: minCommit across failover with old Sparkles-Dataset-Id.
    let ok_anc = client
        .post(format!("{}/ds/sparql?minCommit=1", r1.url))
        .header("content-type", "application/sparql-query")
        .header("accept", "application/sparql-results+json")
        .header(SPARKLES_DATASET_ID, orig_id.to_string())
        .body("SELECT * WHERE { ?s ?p ?o } LIMIT 1")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_anc.status(), 200);

    let lost_anc = client
        .post(format!("{}/ds/sparql?minCommit=2", r1.url))
        .header("content-type", "application/sparql-query")
        .header("accept", "application/sparql-results+json")
        .header(SPARKLES_DATASET_ID, orig_id.to_string())
        .body("SELECT * WHERE { ?s ?p ?o } LIMIT 1")
        .send()
        .await
        .unwrap();
    assert_eq!(lost_anc.status(), 409);
    assert_eq!(resp_json(lost_anc).await["code"], "commit-not-in-lineage");

    let mismatch = client
        .post(format!("{}/ds/sparql?minCommit=1", r1.url))
        .header("content-type", "application/sparql-query")
        .header("accept", "application/sparql-results+json")
        .header(SPARKLES_DATASET_ID, uuid::Uuid::new_v4().to_string())
        .body("SELECT * WHERE { ?s ?p ?o } LIMIT 1")
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), 409);
    assert_eq!(resp_json(mismatch).await["code"], "dataset-id-mismatch");

    // R11: Repoint r2 (at seq 1 <= forkSeq 1) to follow promoted r1 -> adopts lineage automatically!
    let fol = post_json(
        &client,
        format!("{}/api/v1/datasets/ds/replication/follow", r2.url),
        &json!({ "primary": r1.url, "allowHttp": true }),
    )
    .await;
    assert_eq!(fol.status(), 200);
    wait_for_replica_seq(&client, &r2.url, "ds", 2).await;

    // R11 lost-tail + R10 real divergence detector: point demoted old primary (at seq 3 with 2 lost
    // commits past forkSeq 1) to follow promoted r1 -> follower ITSELF detects divergence!
    let fol_old = post_json(
        &client,
        format!("{}/api/v1/datasets/ds/replication/follow", primary.url),
        &json!({ "primary": r1.url, "allowHttp": true }),
    )
    .await;
    assert_eq!(fol_old.status(), 200);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st_p = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", primary.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st_p["state"] == "diverged" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected old primary with lost tail to auto-detect divergence, got {st_p}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // R10: Diverged replica returns 503 on `/api/v1/datasets/ds/ready`, increments diverged metric, and keeps serving reads!
    let ready_div = client
        .get(format!("{}/api/v1/datasets/ds/ready", primary.url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_div.status(), 503);
    let metrics_div = client
        .get(format!("{}/$/metrics", primary.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics_div
            .contains("sparkles_replication_errors_total{dataset=\"ds\",kind=\"diverged\"} 1"),
        "expected diverged error metric >= 1, got:\n{metrics_div}"
    );
    let read_while_div = sparql_select(
        &client,
        &primary.url,
        "ds",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
        "",
    )
    .await;
    assert_eq!(read_while_div.status(), 200);

    // Reseed old primary -> restores 200 readiness, catches up to r1, and preserves `.kept-ds-*`!
    let reseed = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/reseed",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reseed.status(), 200);
    let ready_ok = client
        .get(format!("{}/api/v1/datasets/ds/ready", primary.url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_ok.status(), 200);

    // Salvage the 2 lost commits (seq 2 and 3) from `.kept-ds-*` via `Store::diff` (R11)!
    let db_dir = primary.st.data_dir.join("databases");
    let kept_dir = std::fs::read_dir(&db_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.starts_with(".kept-ds-") || n.starts_with(".replaced-ds-")
        })
        .expect("expected .kept-ds-* or .replaced-ds-* directory on disk");
    let kept_store = sparkles::store::Store::open(&kept_dir, StoreOptions::default()).unwrap();
    assert_eq!(kept_store.head_commit().seq, 3);
    let lost_diff = kept_store
        .diff(
            &sparkles::history::At::Commit(1),
            &sparkles::history::At::Commit(3),
            &sparkles::store::DiffOptions::default(),
        )
        .unwrap();
    let lost_quads: Vec<_> = lost_diff.iter().collect();
    assert_eq!(
        lost_quads.len(),
        2,
        "expected 2 lost-tail quads salvaged from kept copy, got {lost_quads:?}"
    );
}

/// R15: Cascading replication `P -> R -> T`.
#[tokio::test]
async fn r15_cascading_replication_p_r_t() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let t_dir = TempDir::new().unwrap();
    let client = http_client();

    let p = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    p.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &p.url,
        "ds",
        "INSERT DATA { <http://example.org/c1> <http://example.org/p> \"cascade1\" }",
    )
    .await;

    let mut cfg_r = ReplicationConfig::default();
    cfg_r.replicas.push(replica_spec("ds", &p.url));
    let r = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg_r, PeerRoster::empty()),
    )
    .await;
    r.st.replication.start_background(r.st.clone());
    wait_for_replica_seq(&client, &r.url, "ds", 1).await;

    let mut cfg_t = ReplicationConfig::default();
    cfg_t.replicas.push(replica_spec("ds", &r.url));
    let t = TestServer::start(
        t_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg_t, PeerRoster::empty()),
    )
    .await;
    t.st.replication.start_background(t.st.clone());
    wait_for_replica_seq(&client, &t.url, "ds", 1).await;

    // Write commit 2 on P -> propagates P -> R -> T!
    sparql_update(
        &client,
        &p.url,
        "ds",
        "INSERT DATA { <http://example.org/c2> <http://example.org/p> \"cascade2\" }",
    )
    .await;
    wait_for_replica_seq(&client, &t.url, "ds", 2).await;

    let q_resp = sparql_select(
        &client,
        &t.url,
        "ds",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
        "",
    )
    .await;
    let q = resp_json(q_resp).await;
    assert_eq!(q["results"]["bindings"][0]["c"]["value"], "2");

    // R15 / V1: verify canonical N-Quads dump, commit catalog, recordHash, and next_bnode
    // match identically across P -> R -> T!
    let dump_sorted = |st: &AppState| -> std::collections::BTreeSet<String> {
        let sparkles_runtime::state::Lookup::Open(d) = st.lookup("ds") else {
            panic!("ds missing");
        };
        let mut buf = Vec::new();
        d.store.dump_nquads(&mut buf).unwrap();
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    };
    let p_dump = dump_sorted(&p.st);
    assert_eq!(dump_sorted(&r.st), p_dump);
    assert_eq!(dump_sorted(&t.st), p_dump);

    let (
        sparkles_runtime::state::Lookup::Open(pd),
        sparkles_runtime::state::Lookup::Open(rd),
        sparkles_runtime::state::Lookup::Open(td),
    ) = (p.st.lookup("ds"), r.st.lookup("ds"), t.st.lookup("ds"))
    else {
        panic!("ds missing");
    };
    assert_eq!(pd.store.dataset_id(), rd.store.dataset_id());
    assert_eq!(pd.store.dataset_id(), td.store.dataset_id());
    assert_eq!(pd.store.next_bnode_counter(), rd.store.next_bnode_counter());
    assert_eq!(pd.store.next_bnode_counter(), td.store.next_bnode_counter());
    for seq in 1..=2 {
        let pc = pd.store.commit(seq).unwrap();
        let rc = rd.store.commit(seq).unwrap();
        let tc = td.store.commit(seq).unwrap();
        assert_eq!(
            (pc.seq, pc.kind, pc.quads, pc.inserted, pc.deleted),
            (rc.seq, rc.kind, rc.quads, rc.inserted, rc.deleted)
        );
        assert_eq!(
            (pc.seq, pc.kind, pc.quads, pc.inserted, pc.deleted),
            (tc.seq, tc.kind, tc.quads, tc.inserted, tc.deleted)
        );
    }
    assert_eq!(
        rd.store.replication_file().last_record_hash,
        td.store.replication_file().last_record_hash
    );
    assert!(td.store.replication_file().last_record_hash.is_some());
}

/// R16: Monotonic `CLOCK_BOOTTIME` contact-age readiness drain even at 0 commit lag.
#[tokio::test]
async fn r16_zero_lag_disconnect_contact_age_drains_readiness() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let p = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    p.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &p.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    let spec = replica_spec("ds", &p.url);
    assert_eq!(spec.effective_max_contact_age_ms(), 15_000);
    cfg.replicas.push(spec);
    let r = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    r.st.replication.start_background(r.st.clone());
    wait_for_replica_seq(&client, &r.url, "ds", 1).await;

    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let ds_id = r.st.get("ds").unwrap().store.dataset_id();
    let fh = r.st.replication.follower("ds").unwrap();
    *fh.paused.lock() = true;
    fh.set_state(FollowerState::Following);
    let stale_ts = boottime_ms().saturating_sub(20_000);
    *fh.last_contact_boottime_ms.lock() = Some(stale_ts);

    let snap = fh.snapshot(Some(ds_id), 1, None);
    assert_eq!(snap.state, "disconnected");
    assert_eq!(snap.primary_head, None);
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    fh.spec.write().max_lag_seconds = Some(60);
    assert_eq!(fh.spec.read().effective_max_contact_age_ms(), 60_000);
    let snap_60 = fh.snapshot(Some(ds_id), 1, None);
    assert_eq!(snap_60.state, "following");
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    *fh.last_contact_boottime_ms.lock() = Some(boottime_ms().saturating_sub(65_000));
    let snap_65 = fh.snapshot(Some(ds_id), 1, None);
    assert_eq!(snap_65.state, "disconnected");
    assert_eq!(snap_65.primary_head, None);
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Live disconnect proof (P2-8 / R16): restore live following with 1s max_contact_age,
    // stop the real primary, and verify `/api/v1/datasets/ds/ready`, `/api/v1/datasets/ds/replication`, and `/$/metrics`
    // transition to disconnected organically without manual timestamp edits!
    fh.spec.write().max_contact_age_seconds = Some(1);
    *fh.paused.lock() = false;
    fh.set_state(FollowerState::Following);
    fh.note_contact(r.st.get("ds").unwrap().store.dataset_id(), 1, 1);
    fh.wake.notify_one();
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    p.stop().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let ready = client
            .get(format!("{}/api/v1/datasets/ds/ready", r.url))
            .send()
            .await
            .unwrap();
        if ready.status() == 503 {
            let status = resp_json(
                client
                    .get(format!("{}/api/v1/datasets/ds/replication", r.url))
                    .send()
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(status["state"], "disconnected");
            assert!(status["primaryHead"].is_null());
            let metrics = client
                .get(format!("{}/$/metrics", r.url))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(
                metrics.contains(
                    "sparkles_replication_state{dataset=\"ds\",state=\"disconnected\"} 1"
                ),
                "expected disconnected state gauge in metrics:\n{metrics}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "live disconnect did not drain /api/v1/datasets/ds/ready to 503 within 6s"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// R13 (static mTLS peer roster hot reload + offline CLI `--loc` status & promote).
#[test]
fn r13_peer_roster_hot_reload_and_offline_cli_loc() {
    let dir = TempDir::new().unwrap();
    let roster_path = dir.path().join("peers.toml");
    let spki_a = "a".repeat(64);
    let spki_b = "b".repeat(64);

    std::fs::write(
        &roster_path,
        format!(
            "[[peers]]\nnode_id = \"replica-1\"\nrole = \"replica\"\nleaf_spki_sha256 = \"{spki_a}\"\n"
        ),
    )
    .unwrap();
    let roster = PeerRoster::open(&roster_path).unwrap();
    assert_eq!(roster.lookup(&spki_a).unwrap().node_id, "replica-1");
    assert!(roster.lookup(&spki_b).is_none());

    std::fs::write(
        &roster_path,
        format!(
            "[[peers]]\nnode_id = \"replica-2\"\nrole = \"promotable\"\nleaf_spki_sha256 = \"{spki_b}\"\n"
        ),
    )
    .unwrap();
    roster.reload().unwrap();
    assert!(roster.lookup(&spki_a).is_none());
    assert_eq!(roster.lookup(&spki_b).unwrap().node_id, "replica-2");

    let db = dir.path().join("offline_db");
    {
        let s = sparkles::store::Store::open(&db, StoreOptions::default()).unwrap();
        s.set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: "https://primary.example:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();
    }
    let st = offline_status(&db).unwrap();
    assert_eq!(st["role"], "replica");
    let old_id = st["datasetId"].as_str().unwrap().to_string();

    let prom = offline_promote(&db).unwrap();
    assert_eq!(prom["role"], "primary");
    assert_eq!(prom["forkedFrom"]["id"], old_id);
    assert_ne!(prom["datasetId"], old_id);
}

/// R13: C12 `replication` endpoint bearer auth (replication-only token cannot query SPARQL,
/// graph-limited token cannot replicate) and static mTLS peer allowlist over a real TLS listener.
#[cfg(all(feature = "auth", feature = "tls"))]
#[tokio::test]
async fn r13_c12_replication_endpoint_auth_and_static_mtls_peer_roster() {
    use rustls::pki_types::pem::PemObject as _;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let secrets = TempDir::new().unwrap();

    let rep_tok = sparkles_runtime::auth::new_token();
    let rep_tok_hash = sparkles_runtime::auth::token_hash(&rep_tok);
    let admin_tok = sparkles_runtime::auth::new_token();
    let admin_tok_hash = sparkles_runtime::auth::token_hash(&admin_tok);
    let graph_tok = sparkles_runtime::auth::new_token();
    let graph_tok_hash = sparkles_runtime::auth::token_hash(&graph_tok);

    let auth_toml = format!(
        r#"
version = 1

[[tokens]]
name = "admin"
hash = "{admin_tok_hash}"
server = ["server-admin"]

[[tokens]]
name = "rep-reader"
hash = "{rep_tok_hash}"
[[tokens.grants]]
dataset = "ds"
level = "read"
endpoints = ["replication"]

[[tokens]]
name = "graph-limited"
hash = "{graph_tok_hash}"
[[tokens.grants]]
dataset = "ds"
level = "read"
graphs = ["http://example.org/g/public"]
endpoints = ["replication"]
"#
    );
    let auth_path = p_dir.path().join("auth.toml");
    std::fs::write(&auth_path, &auth_toml).unwrap();
    let auth =
        sparkles_runtime::auth::load(Some(&auth_path), p_dir.path(), "127.0.0.1", true).unwrap();

    const CA: &str = include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/ca.pem");
    const CERT_A: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/server-cert.pem");
    const KEY_A: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/server-key.pem");
    const CERT_B: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/client-cert.pem");
    const KEY_B: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/client-key.pem");

    let ca_path = secrets.path().join("ca.pem");
    let cert_a_path = secrets.path().join("server-cert.pem");
    let key_a_path = secrets.path().join("server-key.pem");
    let cert_b_path = secrets.path().join("client-cert.pem");
    let key_b_path = secrets.path().join("client-key.pem");
    std::fs::write(&ca_path, CA).unwrap();
    std::fs::write(&cert_a_path, CERT_A).unwrap();
    std::fs::write(&key_a_path, KEY_A).unwrap();
    std::fs::write(&cert_b_path, CERT_B).unwrap();
    std::fs::write(&key_b_path, KEY_B).unwrap();

    let cert_b_der = rustls::pki_types::CertificateDer::from_pem_slice(CERT_B.as_bytes()).unwrap();
    let spki_b = sparkles_runtime::tls::extract_spki_sha256(cert_b_der.as_ref()).unwrap();
    let spki_b_hex = sparkles::replication::hex_encode(&spki_b);
    assert_eq!(
        spki_b_hex,
        "4d5dee98034c9856fc844928d8ebe7ded50ab573d7f49cb647f1cab20dc3afc5"
    );
    let roster = PeerRoster::from_peers(
        vec![StaticPeer {
            node_id: "mtls-replica".into(),
            role: "replica".into(),
            leaf_spki_sha256: spki_b_hex,
            datasets: vec!["ds".into()],
        }],
        None,
    )
    .unwrap();

    let mut st = AppState::new(
        p_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    st.auth = auth;
    st.replication = ReplicationManager::new(ReplicationConfig::default(), roster.clone());
    st.set_phase(Phase::Ready);
    let st = Arc::new(st);
    st.create("ds", DbType::Persistent).unwrap();

    let certs = sparkles_runtime::tls::Certs::open(
        sparkles_runtime::sparkles_tls::Profile::default(),
        &cert_a_path,
        &key_a_path,
    )
    .unwrap();
    let client_auth = sparkles_runtime::sparkles_tls::client_auth::ClientAuth::open(
        sparkles_runtime::sparkles_tls::client_auth::ClientAuthOptions::new(&ca_path),
        sparkles_runtime::sparkles_tls::Profile::default().provider(),
    )
    .unwrap();
    let tls_cfg = sparkles_runtime::tls::ServerTls::new(certs, Some(client_auth)).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let (limits, stats) = (
        transport::Limits::default(),
        Arc::<transport::Stats>::default(),
    );
    let admission = transport::Admission::new(&limits, stats.clone(), Box::new(|_| false));
    let tls_listener = sparkles_runtime::tls::TlsListener::new(tcp, tls_cfg, admission);
    let app = crate::router(st.clone());
    let server_handle = tokio::spawn(async move {
        let _ = transport::serve(tls_listener, app, limits, stats, std::future::pending()).await;
    });
    let primary_https = format!("https://localhost:{port}");

    let ca_cert = reqwest::Certificate::from_pem(CA.as_bytes()).unwrap();
    let tls_client = reqwest::Client::builder()
        .add_root_certificate(ca_cert.clone())
        .build()
        .unwrap();

    // Seed data with admin token.
    let u1 = tls_client
        .post(format!("{primary_https}/ds/update"))
        .bearer_auth(&admin_tok)
        .header("content-type", "application/sparql-update")
        .body("INSERT DATA { <http://example.org/s1> <http://example.org/p> \"secret\" }")
        .send()
        .await
        .unwrap();
    assert!(
        u1.status().is_success(),
        "admin update failed: {}",
        u1.status()
    );

    // 1. Replication-only token CAN read `/api/v1/datasets/ds/replication`, CANNOT query `/ds/sparql` (403).
    assert_eq!(
        tls_client
            .get(format!("{primary_https}/api/v1/datasets/ds/replication"))
            .bearer_auth(&rep_tok)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        tls_client
            .post(format!("{primary_https}/ds/sparql"))
            .bearer_auth(&rep_tok)
            .header("content-type", "application/sparql-query")
            .body("SELECT * WHERE { ?s ?p ?o }")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // 2. Graph-limited token CANNOT replicate (403 whole-dataset check).
    assert_eq!(
        tls_client
            .get(format!(
                "{primary_https}/api/v1/datasets/ds/replication/commits"
            ))
            .bearer_auth(&graph_tok)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // 3. Static mTLS peer (CERT_B + KEY_B) with NO bearer token authenticates for replication
    //    (200 on `/api/v1/datasets/ds/replication`) and is denied on `/ds/sparql` (403)!
    let mut mtls_pem = Vec::new();
    mtls_pem.extend_from_slice(CERT_B.as_bytes());
    mtls_pem.push(b'\n');
    mtls_pem.extend_from_slice(KEY_B.as_bytes());
    let mtls_ident = reqwest::Identity::from_pem(&mtls_pem).unwrap();
    let mtls_client = reqwest::Client::builder()
        .add_root_certificate(ca_cert)
        .identity(mtls_ident)
        .build()
        .unwrap();
    assert_eq!(
        mtls_client
            .get(format!("{primary_https}/api/v1/datasets/ds/replication"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        mtls_client
            .post(format!("{primary_https}/ds/sparql"))
            .header("content-type", "application/sparql-query")
            .body("SELECT * WHERE { ?s ?p ?o }")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // 4. Follower replicates over HTTPS using static mTLS client cert + CA (no bearer token!).
    let mut spec = ReplicaSpec::from_primary_url("ds".into(), primary_https.clone());
    spec.ca_file = Some(ca_path);
    spec.client_cert_file = Some(cert_b_path);
    spec.client_key_file = Some(key_b_path);
    spec.wait_seconds = 1;
    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    let plain_client = http_client();
    let st_json = wait_for_replica_seq(&plain_client, &replica.url, "ds", 1).await;
    assert_eq!(st_json["applied"], 1);

    // 5. Removing peer from PeerRoster revokes mTLS access immediately without restart.
    roster.replace_inline(Vec::new()).unwrap();
    assert_eq!(
        mtls_client
            .get(format!("{primary_https}/api/v1/datasets/ds/replication"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    server_handle.abort();
}

/// P1-1 & P1-2: Static mTLS peer allowlist is enforced on replication data routes EVEN WHEN
/// no general `--auth-config` policy is installed (while ordinary TLS reads stay open),
/// removing the final inline peer via `reload_on_sighup` revokes access immediately on an
/// existing keep-alive TLS connection, and anonymous read grants never authorize replication.
#[cfg(all(feature = "auth", feature = "tls"))]
#[tokio::test]
async fn p1_1_and_p1_2_mtls_without_auth_policy_inline_sighup_revocation_and_anonymous_refusal() {
    use rustls::pki_types::pem::PemObject as _;

    const CA: &str = include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/ca.pem");
    const CERT_A: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/server-cert.pem");
    const KEY_A: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/server-key.pem");
    const CERT_B: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/client-cert.pem");
    const KEY_B: &str =
        include_str!("../../../sparkles-runtime/src/tls/testdata/mtls/client-key.pem");

    let dir = TempDir::new().unwrap();
    let secrets = TempDir::new().unwrap();
    let ca_path = secrets.path().join("ca.pem");
    let cert_a_path = secrets.path().join("server-cert.pem");
    let key_a_path = secrets.path().join("server-key.pem");
    std::fs::write(&ca_path, CA).unwrap();
    std::fs::write(&cert_a_path, CERT_A).unwrap();
    std::fs::write(&key_a_path, KEY_A).unwrap();

    let cert_b_der = rustls::pki_types::CertificateDer::from_pem_slice(CERT_B.as_bytes()).unwrap();
    let spki_b_hex = sparkles::replication::hex_encode(
        &sparkles_runtime::tls::extract_spki_sha256(cert_b_der.as_ref()).unwrap(),
    );

    // Write replication.toml with one inline peer and NO auth.toml (`st.auth = None`).
    let rep_toml_path = dir.path().join("replication.toml");
    std::fs::write(
        &rep_toml_path,
        format!(
            "[[peers]]\nnode_id = \"r1\"\nrole = \"replica\"\nleaf_spki_sha256 = \"{spki_b_hex}\"\ndatasets = [\"ds\"]\n"
        ),
    )
    .unwrap();
    let rep_cfg =
        ReplicationConfig::from_cli(&sparkles_runtime::replication::config::ReplicationCliArgs {
            config_file: Some(rep_toml_path.clone()),
            ..Default::default()
        })
        .unwrap();
    let roster = PeerRoster::from_peers(rep_cfg.peers.clone(), None).unwrap();
    let rep_mgr = ReplicationManager::new(rep_cfg, roster);
    rep_mgr.set_peer_auth_enforced(true);

    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    assert!(st.auth.is_none());
    st.replication = rep_mgr;
    st.set_phase(Phase::Ready);
    let st = Arc::new(st);
    st.create("ds", DbType::Persistent).unwrap();

    let certs = sparkles_runtime::tls::Certs::open(
        sparkles_runtime::sparkles_tls::Profile::default(),
        &cert_a_path,
        &key_a_path,
    )
    .unwrap();
    let client_auth = sparkles_runtime::sparkles_tls::client_auth::ClientAuth::open(
        sparkles_runtime::sparkles_tls::client_auth::ClientAuthOptions::new(&ca_path),
        sparkles_runtime::sparkles_tls::Profile::default().provider(),
    )
    .unwrap();
    let tls_cfg = sparkles_runtime::tls::ServerTls::new(certs, Some(client_auth)).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let (limits, stats) = (
        transport::Limits::default(),
        Arc::<transport::Stats>::default(),
    );
    let admission = transport::Admission::new(&limits, stats.clone(), Box::new(|_| false));
    let tls_listener = sparkles_runtime::tls::TlsListener::new(tcp, tls_cfg, admission);
    let app = crate::router(st.clone());
    let server_handle = tokio::spawn(async move {
        let _ = transport::serve(tls_listener, app, limits, stats, std::future::pending()).await;
    });
    let base = format!("https://localhost:{port}");

    let ca_cert = reqwest::Certificate::from_pem(CA.as_bytes()).unwrap();
    let plain_tls_client = reqwest::Client::builder()
        .add_root_certificate(ca_cert.clone())
        .build()
        .unwrap();

    // 1. Without a client cert, replication data routes MUST be rejected (401) even with st.auth == None!
    assert_eq!(
        plain_tls_client
            .get(format!("{base}/api/v1/datasets/ds/replication"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        plain_tls_client
            .get(format!("{base}/api/v1/datasets/ds/replication/commits"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    // Ordinary non-replication TLS query stays open when no general auth policy is configured.
    assert_eq!(
        plain_tls_client
            .post(format!("{base}/ds/sparql"))
            .header("content-type", "application/sparql-query")
            .body("SELECT * WHERE { ?s ?p ?o }")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 2. Allowlisted mTLS client succeeds on keep-alive connection.
    let mut mtls_pem = Vec::new();
    mtls_pem.extend_from_slice(CERT_B.as_bytes());
    mtls_pem.push(b'\n');
    mtls_pem.extend_from_slice(KEY_B.as_bytes());
    let mtls_client = reqwest::Client::builder()
        .add_root_certificate(ca_cert)
        .identity(reqwest::Identity::from_pem(&mtls_pem).unwrap())
        .build()
        .unwrap();
    assert_eq!(
        mtls_client
            .get(format!("{base}/api/v1/datasets/ds/replication"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3. P1-2: Remove the final inline peer from replication.toml and run real `reload_on_sighup`:
    //    the SAME keep-alive mTLS client must immediately receive 401!
    std::fs::write(&rep_toml_path, "peers = []\n").unwrap();
    st.replication.reload_on_sighup(&st).await;
    assert_eq!(
        mtls_client
            .get(format!("{base}/api/v1/datasets/ds/replication"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    server_handle.abort();

    // 4. P1-1: Anonymous read grant in auth.toml MUST NOT authorize replication endpoints!
    let anon_dir = TempDir::new().unwrap();
    let auth_path = anon_dir.path().join("auth.toml");
    std::fs::write(
        &auth_path,
        r#"
version = 1

[anonymous]
[[anonymous.grants]]
dataset = "ds"
level = "read"
"#,
    )
    .unwrap();
    let auth = sparkles_runtime::auth::load(Some(&auth_path), anon_dir.path(), "127.0.0.1", false)
        .unwrap();
    let mut anon_st = AppState::new(
        anon_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    anon_st.auth = auth;
    anon_st.set_phase(Phase::Ready);
    let anon_st = Arc::new(anon_st);
    anon_st.create("ds", DbType::Persistent).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let anon_app = crate::router(anon_st.clone());
    let anon_handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            anon_app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
        )
        .await;
    });
    let c = http_client();
    // Anonymous CAN read SPARQL...
    assert_eq!(
        c.post(format!("http://{addr}/ds/sparql"))
            .header("content-type", "application/sparql-query")
            .body("SELECT * WHERE { ?s ?p ?o }")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    // ...but CANNOT access replication data routes!
    let rep_anon = c
        .get(format!(
            "http://{addr}/api/v1/datasets/ds/replication/commits"
        ))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(rep_anon.status().as_u16(), 401 | 403),
        "anonymous grant must be rejected on replication routes, got {}",
        rep_anon.status()
    );
    anon_handle.abort();
}

/// P1-8: Restart and `reload_on_sighup` honor persisted promoted `Primary` and `Demoted` roles
/// instead of silently forcing them back to `Replica`.
#[tokio::test]
async fn p1_8_persisted_promoted_and_demoted_roles_honored_on_restart_and_sighup() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }",
    )
    .await;

    let rep_toml = r_dir.path().join("replication.toml");
    std::fs::write(
        &rep_toml,
        format!(
            "[[replica]]\ndataset = \"ds\"\nprimary = \"{}\"\nallow_http = true\nwait_seconds = 1\n",
            primary.url
        ),
    )
    .unwrap();
    let load_cfg = || {
        ReplicationConfig::from_cli(&sparkles_runtime::replication::config::ReplicationCliArgs {
            config_file: Some(rep_toml.clone()),
            ..Default::default()
        })
        .unwrap()
    };

    // Bootstrap replica and promote it to Primary.
    {
        let r = TestServer::start(
            r_dir.path(),
            StoreOptions::default(),
            ReplicationManager::new(load_cfg(), PeerRoster::empty()),
        )
        .await;
        r.st.replication.start_background(r.st.clone());
        wait_for_replica_seq(&client, &r.url, "ds", 1).await;

        let prom = client
            .post(format!("{}/api/v1/datasets/ds/replication/promote", r.url))
            .send()
            .await
            .unwrap();
        assert_eq!(prom.status(), 200);
        r.stop().await;
    }

    // Restart with the SAME `[[replica]]` config file -> MUST remain Primary and accept writes!
    {
        let r2 = TestServer::start(
            r_dir.path(),
            StoreOptions::default(),
            ReplicationManager::new(load_cfg(), PeerRoster::empty()),
        )
        .await;
        r2.st.replication.start_background(r2.st.clone());
        assert!(r2.st.replication.follower("ds").is_none());
        // SIGHUP reload must ALSO keep it Primary!
        r2.st.replication.reload_on_sighup(&r2.st).await;
        // The scenario reloads an empty roster. Restore the test transport's peer.
        install_peer(&r2.st);
        assert!(r2.st.replication.follower("ds").is_none());
        let w = sparql_update(
            &client,
            &r2.url,
            "ds",
            "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"still-primary\" }",
        )
        .await;
        assert!(
            w.status().is_success(),
            "promoted dataset should stay writable across restart + SIGHUP, got {}",
            w.status()
        );

        // Now demote it, then restart with the same `[[replica]]` config -> MUST remain Demoted!
        assert_eq!(
            client
                .post(format!("{}/api/v1/datasets/ds/replication/demote", r2.url))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        r2.stop().await;
    }

    let r3 = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(load_cfg(), PeerRoster::empty()),
    )
    .await;
    r3.st.replication.start_background(r3.st.clone());
    assert!(r3.st.replication.follower("ds").is_none());
    let w_dem = sparql_update(
        &client,
        &r3.url,
        "ds",
        "INSERT DATA { <http://example.org/s3> <http://example.org/p> \"bad\" }",
    )
    .await;
    assert_eq!(w_dem.status(), 409);
    assert_eq!(resp_json(w_dem).await["code"], "demoted");
}

/// P1-10: Concurrent `POST /captures` atomically enforces `--replication-max-captures`,
/// and corrupt capture pieces are rejected without leaking `.seed-*` directories.
#[tokio::test]
async fn p1_10_capture_cap_concurrency_and_corrupt_piece_rejection() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let cfg = ReplicationConfig {
        max_captures: 2,
        ..ReplicationConfig::default()
    };
    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }",
    )
    .await;

    // Fire 6 concurrent capture requests against max_captures = 2.
    let mut futs = Vec::new();
    for _ in 0..6 {
        let c = client.clone();
        let u = format!("{}/api/v1/datasets/ds/replication/captures", primary.url);
        futs.push(tokio::spawn(async move {
            let r = c.post(u).send().await.unwrap();
            (
                r.status().as_u16(),
                r.headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
            )
        }));
    }
    let mut ok_count = 0usize;
    let mut limited_count = 0usize;
    for f in futs {
        let (st, ra) = f.await.unwrap();
        match st {
            201 => ok_count += 1,
            429 => {
                assert!(ra.is_some(), "429 must carry Retry-After header");
                limited_count += 1;
            }
            other => panic!("unexpected capture status {other}"),
        }
    }
    assert_eq!(
        ok_count, 2,
        "must never exceed max_captures=2 under concurrency"
    );
    assert_eq!(limited_count, 4);

    // A proxy in front of the primary's open capture. It passes every piece on with its
    // true length and `Content-Digest`, and once `corrupt` is set it flips one bit of each
    // body, so the digest is the only sign of the damage.
    let id = primary.st.replication.list_captures("ds")[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let manifest_json = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/captures/{id}",
            primary.url
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let corrupt = Arc::new(AtomicBool::new(false));
    let (flip, upstream, base) = (Arc::clone(&corrupt), client.clone(), primary.url.clone());
    let mock_router = axum::Router::new()
        .route(
            "/api/v1/datasets/ds/replication/captures",
            axum::routing::post(move || {
                let b = manifest_json.clone();
                async move {
                    (
                        axum::http::StatusCode::CREATED,
                        [("content-type", "application/json")],
                        b,
                    )
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures/{id}/files/{*path}",
            axum::routing::get(move |uri: axum::http::Uri| {
                let (flip, upstream, url) =
                    (Arc::clone(&flip), upstream.clone(), format!("{base}{uri}"));
                async move {
                    let r = upstream.get(url).send().await.unwrap();
                    assert!(r.status().is_success(), "{}", r.status());
                    let digest = r.headers()["content-digest"].to_str().unwrap().to_string();
                    let mut body = r.bytes().await.unwrap().to_vec();
                    if flip.load(Ordering::SeqCst)
                        && let Some(b) = body.first_mut()
                    {
                        *b ^= 1;
                    }
                    ([("content-digest", digest)], body)
                }
            }),
        );
    let mock_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_tcp.local_addr().unwrap();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_tcp, mock_router).await;
    });

    let replica_st = AppState::new(
        r_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let spec = replica_spec("ds", &format!("http://{mock_addr}"));
    let seed_dirs = || {
        std::fs::read_dir(r_dir.path().join("databases"))
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(sparkles::replication::SEED_DIR_PREFIX)
            })
            .count()
    };
    let download = || {
        sparkles_runtime::replication::follower::download_capture_to_dir(
            &replica_st,
            &client,
            &spec,
            "ds",
        )
    };
    // Intact pieces through the same proxy make a capture that opens, in a staging
    // directory that lives as long as its guard.
    let (staging, _) = download().await.expect("intact pieces download");
    assert_eq!(seed_dirs(), 1);
    drop(staging);
    assert_eq!(seed_dirs(), 0);

    corrupt.store(true, Ordering::SeqCst);
    let err = match download().await {
        Ok(_) => panic!("corrupt piece digest must fail capture download"),
        Err(e) => format!("{e:#}"),
    };
    assert!(err.contains("Content-Digest mismatch"), "{err}");
    assert_eq!(
        seed_dirs(),
        0,
        "corrupt capture download leaked .seed-* dir"
    );
    mock_handle.abort();
}

/// P2-2: Readiness requires verified primary contact and lagMs is tracked monotonically
/// via `CLOCK_BOOTTIME` alone.
#[test]
fn p2_2_readiness_requires_verified_contact_and_monotonic_boottime_lag() {
    let spec = replica_spec("ds", "http://127.0.0.1:3030");
    let fh = sparkles_runtime::replication::FollowerHandle::new(
        "ds".into(),
        spec,
        FollowerState::CatchingUp,
    );
    // Uncontacted CatchingUp replica MUST NOT report ready.
    let ds_id = uuid::Uuid::new_v4();
    let (ready, reason) = fh.is_ready(Some(ds_id), 0);
    assert!(!ready, "uncontacted CatchingUp replica must be unready");
    assert!(reason.is_some());

    // After verified contact with primary_head > applied, lag_ms tracks monotonically.
    fh.note_contact(ds_id, 1, 5);
    let snap1 = fh.snapshot(Some(ds_id), 1, None);
    assert_eq!(snap1.lag_commits, Some(4));
    assert!(snap1.lag_ms.is_some());
    std::thread::sleep(Duration::from_millis(20));
    let snap2 = fh.snapshot(Some(ds_id), 1, None);
    assert!(
        snap2.lag_ms.unwrap() >= snap1.lag_ms.unwrap() + 10,
        "lag_ms must advance monotonically with CLOCK_BOOTTIME: {:?} -> {:?}",
        snap1.lag_ms,
        snap2.lag_ms
    );

    // Once caught up, lag_ms drops back to 0 and readiness becomes true.
    fh.note_contact(ds_id, 5, 5);
    fh.set_state(FollowerState::Following);
    let snap3 = fh.snapshot(Some(ds_id), 5, None);
    assert_eq!(snap3.lag_commits, Some(0));
    assert_eq!(snap3.lag_ms, Some(0));
    assert!(fh.is_ready(Some(ds_id), 5).0);

    // Switching the store's dataset UUID invalidates prior-lineage contact/head immediately
    // even before `reset_observations()` runs (P2-2).
    let next_ds_id = uuid::Uuid::new_v4();
    let snap_other = fh.snapshot(Some(next_ds_id), 5, None);
    assert_eq!(snap_other.state, "catching-up");
    assert_eq!(snap_other.primary_head, None);
    assert_eq!(snap_other.last_contact_boottime_ms, None);
    assert_eq!(snap_other.lag_commits, None);
    assert!(!fh.is_ready(Some(next_ds_id), 5).0);
}

/// P2-3: `POST /api/v1/datasets/{ds}/replication/follow` enforces outbound URL policy even when `allowHttp: true`,
/// and URL construction percent-encodes special characters safely.
#[tokio::test]
async fn p2_3_follow_enforces_outbound_policy_even_with_allow_http() {
    let dir = TempDir::new().unwrap();
    let client = http_client();
    // Default outbound policy blocks loopback/private targets.
    let srv = TestServer::start(
        dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let resp = post_json(
        &client,
        format!("{}/api/v1/datasets/ds/replication/follow", srv.url),
        &json!({
            "primary": "http://127.0.0.1:9999",
            "allowHttp": true,
        }),
    )
    .await;
    assert_eq!(resp.status(), 403);
    assert_eq!(resp_json(resp).await["code"], "outbound-blocked");

    let built = sparkles_runtime::replication::config::replication_url(
        "https://primary.example:3030",
        "ds",
        &["commits"],
        &[("follower", "node#1&evil=yes".into())],
    )
    .unwrap();
    assert_eq!(built.path(), "/api/v1/datasets/ds/replication/commits");
    assert!(
        built.as_str().contains("follower=node%231%26evil%3Dyes"),
        "expected percent-encoded query parameter, got {built}"
    );
}

/// P2-6: Startup cleans abandoned `databases/.seed-*` dirs, and a failed `reseed` leaves
/// the follower registered and recoverable rather than permanently dead.
#[tokio::test]
async fn p2_6_startup_cleans_seed_dirs_and_failed_reseed_recovers_follower() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    // Pre-create an abandoned server staging directory.
    let abandoned = r_dir.path().join("databases").join(".seed-ds-abandoned");
    std::fs::create_dir_all(&abandoned).unwrap();
    std::fs::write(abandoned.join("partial.bin"), b"junk").unwrap();
    assert!(abandoned.exists());

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    assert!(
        !abandoned.exists(),
        "start_background must remove abandoned databases/.seed-* dirs"
    );
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Point replica spec at an unreachable port, trigger reseed -> fails with 500,
    // and follower MUST remain registered and alive!
    let orig_primary = primary.url.clone();
    replica
        .st
        .replication
        .follower("ds")
        .unwrap()
        .spec
        .write()
        .primary = "http://127.0.0.1:1".into();
    let bad_reseed = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/reseed",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_reseed.status(), 500);
    let fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower must remain registered after failed reseed");
    // Restore primary URL -> follower resumes and applies new commit 2 without restart!
    fh.spec.write().primary = orig_primary;
    fh.wake.notify_one();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"after-failed-reseed\" }",
    )
    .await;
    wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
}

/// R9 & P2-5: F05 backup bootstrap verifies upstream dataset identity & lineage for both
/// `latest` and named backups (rejecting higher-commit unrelated backups) and streams only
/// the post-backup suffix from primary.
#[cfg(feature = "backup")]
#[tokio::test]
async fn r9_f05_backup_bootstrap_verifies_identity_and_streams_suffix() {
    let p_dir = TempDir::new().unwrap();
    let r_latest_dir = TempDir::new().unwrap();
    let r_wrong_dir = TempDir::new().unwrap();
    let repo_dir = TempDir::new().unwrap();
    let client = http_client();

    let mut p_st = AppState::new(
        p_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let backup_cfg_path = p_dir.path().join("backup.toml");
    std::fs::write(
        &backup_cfg_path,
        format!(
            "version = 1\n[repositories.local]\ntype = \"fs\"\npath = \"{}\"\n",
            repo_dir.path().display()
        ),
    )
    .unwrap();
    // Initialize the filesystem backup repository.
    {
        let rcfg = sparkles_backup::RepoConfig::from_url(
            "local",
            &format!("file://{}", repo_dir.path().display()),
        )
        .unwrap();
        let _ = sparkles_backup::Repository::open(&rcfg, &sparkles_backup::OpenEnv::default())
            .await
            .unwrap();
    }
    let b_mgr = Arc::new(
        sparkles_runtime::backup::BackupState::new(p_dir.path(), Some(backup_cfg_path.clone()), 2)
            .unwrap(),
    );
    p_st.backup = Some(Arc::clone(&b_mgr));
    p_st.set_phase(Phase::Ready);
    let p_st = Arc::new(p_st);
    let p_ds = p_st.create("ds", DbType::Persistent).unwrap();
    let other_ds = p_st.create("other", DbType::Persistent).unwrap();

    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_url = format!("http://{}", tcp.local_addr().unwrap());
    let app = peer_router(p_st.clone());
    let p_handle = tokio::spawn(async move {
        let _ = axum::serve(
            tcp,
            app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
        )
        .await;
    });

    // Seed 3 commits on `ds` and back it up as `ds-b1`.
    for i in 1..=3 {
        assert!(
            sparql_update(
                &client,
                &p_url,
                "ds",
                &format!(
                    "INSERT DATA {{ <http://example.org/s{i}> <http://example.org/p> \"v{i}\" }}"
                ),
            )
            .await
            .status()
            .is_success()
        );
    }
    let repo = b_mgr.open_repo("local").await.unwrap();
    // The backup keeps the validation record of the primary, and the replica drops it.
    write_validation_record(p_ds.store.root().unwrap());
    let cap_ds = p_ds.store.backup_capture("b1").unwrap();
    for name in sparkles::guard::quality::FILES {
        assert!(cap_ds.file(name).is_some(), "the backup lacks {name}");
    }
    repo.create(
        sparkles_backup::Source::from(cap_ds),
        &sparkles_backup::CreateOptions {
            name: "ds-b1".into(),
            dataset_name: "ds".into(),
            note: None,
            policy: None,
            extra: Vec::new(),
            min_free_disk_bytes: None,
            ctl: sparkles_backup::Ctl::default(),
        },
    )
    .await
    .unwrap();

    // Seed 6 commits on UNRELATED dataset `other` and back it up as `other-higher` (seq 6 > 3!).
    for i in 1..=6 {
        assert!(
            sparql_update(
                &client,
                &p_url,
                "other",
                &format!(
                    "INSERT DATA {{ <http://example.org/o{i}> <http://example.org/p> \"o{i}\" }}"
                ),
            )
            .await
            .status()
            .is_success()
        );
    }
    let cap_other = other_ds.store.replication_capture("b_other").unwrap();
    repo.create(
        sparkles_backup::Source::from(cap_other),
        &sparkles_backup::CreateOptions {
            name: "other-higher".into(),
            dataset_name: "other".into(),
            note: None,
            policy: None,
            extra: Vec::new(),
            min_free_disk_bytes: None,
            ctl: sparkles_backup::Ctl::default(),
        },
    )
    .await
    .unwrap();

    // Add suffix commits 4 and 5 on `ds` AFTER backup `ds-b1`.
    for i in 4..=5 {
        assert!(
            sparql_update(
                &client,
                &p_url,
                "ds",
                &format!(
                    "INSERT DATA {{ <http://example.org/s{i}> <http://example.org/p> \"v{i}\" }}"
                ),
            )
            .await
            .status()
            .is_success()
        );
    }

    // Replica 1: bootstrap from `latest` -> MUST pick `ds-b1` (skipping higher-seq `other-higher`)
    // and stream ONLY suffix commits 4 and 5!
    let mut r1_spec = replica_spec("ds", &p_url);
    r1_spec.bootstrap = sparkles_runtime::replication::config::BootstrapSource::Backup {
        repository: "local".into(),
        backup: "latest".into(),
    };
    let mut r1_cfg = ReplicationConfig::default();
    r1_cfg.replicas.push(r1_spec);
    let mut r1_st = AppState::new(
        r_latest_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    r1_st.backup = Some(Arc::clone(&b_mgr));
    r1_st.replication = ReplicationManager::new(r1_cfg, PeerRoster::empty());
    r1_st.set_phase(Phase::Ready);
    let r1_st = Arc::new(r1_st);
    let r1_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r1_url = format!("http://{}", r1_tcp.local_addr().unwrap());
    let r1_app = peer_router(r1_st.clone());
    let r1_handle = tokio::spawn(async move {
        let _ = axum::serve(
            r1_tcp,
            r1_app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
        )
        .await;
    });
    r1_st.replication.start_background(r1_st.clone());
    wait_for_replica_seq(&client, &r1_url, "ds", 5).await;

    let sparkles_runtime::state::Lookup::Open(r1_ds) = r1_st.lookup("ds") else {
        panic!("r1 ds missing");
    };
    assert_eq!(r1_ds.store.dataset_id(), p_ds.store.dataset_id());
    assert_eq!(r1_ds.store.head_commit().quads, 5);
    let r1_root = r1_ds.store.root().unwrap();
    #[cfg(feature = "shacl")]
    assert!(r1_root.join("validation.json").exists());
    assert_no_validation_record(r1_root);
    let bytes_from_primary = r1_st
        .replication
        .metrics
        .per_dataset
        .read()
        .get("ds")
        .map(|m| m.bytes_received.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(0);
    // Streaming only 2 small commits from primary transfers far less than a full capture (>10 KB).
    assert!(
        bytes_from_primary > 0 && bytes_from_primary < 8_192,
        "expected small suffix transfer from primary after F05 backup bootstrap, got {bytes_from_primary} bytes"
    );

    // Replica 2: explicitly naming unrelated backup `other-higher` MUST reject it and fall back
    // to primary capture so `ds` gets the right dataset identity & data!
    let mut r2_spec = replica_spec("ds", &p_url);
    r2_spec.bootstrap = sparkles_runtime::replication::config::BootstrapSource::Backup {
        repository: "local".into(),
        backup: "other-higher".into(),
    };
    let mut r2_cfg = ReplicationConfig::default();
    r2_cfg.replicas.push(r2_spec);
    let mut r2_st = AppState::new(
        r_wrong_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    r2_st.backup = Some(Arc::clone(&b_mgr));
    r2_st.replication = ReplicationManager::new(r2_cfg, PeerRoster::empty());
    r2_st.set_phase(Phase::Ready);
    let r2_st = Arc::new(r2_st);
    let r2_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r2_url = format!("http://{}", r2_tcp.local_addr().unwrap());
    let r2_app = peer_router(r2_st.clone());
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(
            r2_tcp,
            r2_app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
        )
        .await;
    });
    r2_st.replication.start_background(r2_st.clone());
    wait_for_replica_seq(&client, &r2_url, "ds", 5).await;

    let sparkles_runtime::state::Lookup::Open(r2_ds) = r2_st.lookup("ds") else {
        panic!("r2 ds missing");
    };
    assert_eq!(r2_ds.store.dataset_id(), p_ds.store.dataset_id());
    assert_eq!(r2_ds.store.head_commit().quads, 5);

    r1_handle.abort();
    r2_handle.abort();
    p_handle.abort();
}

/// R13: Bearer token file is re-read on every request so rotating credentials works without restart.
#[cfg(feature = "auth")]
#[tokio::test]
async fn r13_bearer_token_file_hot_rotation() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let tok1 = sparkles_runtime::auth::new_token();
    let tok1_hash = sparkles_runtime::auth::token_hash(&tok1);
    let tok2 = sparkles_runtime::auth::new_token();
    let tok2_hash = sparkles_runtime::auth::token_hash(&tok2);
    let admin_tok = sparkles_runtime::auth::new_token();
    let admin_hash = sparkles_runtime::auth::token_hash(&admin_tok);

    let auth_path = p_dir.path().join("auth.toml");
    let write_auth = |active_hash: &str| {
        std::fs::write(
            &auth_path,
            format!(
                r#"
version = 1

[[tokens]]
name = "admin"
hash = "{admin_hash}"
server = ["server-admin"]

[[tokens]]
name = "rep"
hash = "{active_hash}"
[[tokens.grants]]
dataset = "ds"
level = "read"
endpoints = ["replication"]
"#
            ),
        )
        .unwrap();
    };
    write_auth(&tok1_hash);

    let mut p_st = AppState::new(
        p_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    p_st.auth =
        sparkles_runtime::auth::load(Some(&auth_path), p_dir.path(), "127.0.0.1", false).unwrap();
    p_st.set_phase(Phase::Ready);
    let p_st = Arc::new(p_st);
    p_st.create("ds", DbType::Persistent).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_url = format!("http://{}", tcp.local_addr().unwrap());
    let p_app = crate::router(p_st.clone());
    let p_handle = tokio::spawn(async move {
        let _ = axum::serve(
            tcp,
            p_app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>(),
        )
        .await;
    });

    assert!(
        client
            .post(format!("{p_url}/ds/update"))
            .bearer_auth(&admin_tok)
            .header("content-type", "application/sparql-update")
            .body("INSERT DATA { <http://example.org/s1> <http://example.org/p> \"v1\" }")
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    let tok_file = r_dir.path().join("rep.token");
    std::fs::write(&tok_file, format!("{tok1}\n")).unwrap();
    let mut spec = replica_spec("ds", &p_url);
    spec.token_file = Some(tok_file.clone());
    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Rotate primary auth policy to tok2 (invalidating tok1) and update follower's token file.
    write_auth(&tok2_hash);
    p_st.auth.as_ref().unwrap().reload().unwrap();
    std::fs::write(&tok_file, format!("{tok2}\n")).unwrap();

    assert!(
        client
            .post(format!("{p_url}/ds/update"))
            .bearer_auth(&admin_tok)
            .header("content-type", "application/sparql-update")
            .body("INSERT DATA { <http://example.org/s2> <http://example.org/p> \"after-rotate\" }")
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    p_handle.abort();
}

/// P3-1: Offline `sparkles replication status --loc` is strictly read-only (never creates or
/// mutates database files), and duration flags parse both duration strings and bare seconds.
#[test]
fn p3_1_offline_status_is_read_only_and_duration_flags_parse() {
    let dir = TempDir::new().unwrap();

    // Non-existent path fails and MUST NOT create the directory!
    let missing = dir.path().join("does-not-exist");
    assert!(offline_status(&missing).is_err());
    assert!(!missing.exists());

    // Existing database without replication.json must NOT gain replication.json or mutate files.
    let db = dir.path().join("db");
    {
        let _s = sparkles::store::Store::open(&db, StoreOptions::default()).unwrap();
    }
    assert!(!db.join("replication.json").exists());
    let before_entries: std::collections::BTreeSet<_> = std::fs::read_dir(&db)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let st = offline_status(&db).unwrap();
    assert_eq!(st["role"], "primary");
    assert_eq!(st["head"]["seq"], 0);
    let after_entries: std::collections::BTreeSet<_> = std::fs::read_dir(&db)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(before_entries, after_entries);
    assert!(!db.join("replication.json").exists());

    // Duration parser accepts bare seconds and suffixed duration strings.
    use sparkles_runtime::replication::config::parse_duration_or_secs;
    assert_eq!(parse_duration_or_secs("0").unwrap(), Duration::from_secs(0));
    assert_eq!(
        parse_duration_or_secs("3600").unwrap(),
        Duration::from_secs(3600)
    );
    assert_eq!(
        parse_duration_or_secs("10s").unwrap(),
        Duration::from_secs(10)
    );
    assert_eq!(
        parse_duration_or_secs("15m").unwrap(),
        Duration::from_secs(900)
    );
    assert_eq!(
        parse_duration_or_secs("1h").unwrap(),
        Duration::from_secs(3600)
    );
    assert_eq!(
        parse_duration_or_secs("1h30m").unwrap(),
        Duration::from_secs(5400)
    );
    assert_eq!(
        parse_duration_or_secs("2d").unwrap(),
        Duration::from_secs(172_800)
    );
    assert!(parse_duration_or_secs("").is_err());
    assert!(parse_duration_or_secs("abc").is_err());
    assert!(parse_duration_or_secs("5w").is_err());
}

/// P1-1: `stop_follower_and_drain` waits for a parked blocking mutation to finish even after
/// the async follower task is aborted, and `reload_on_sighup` serializes with `role_lock`.
#[tokio::test]
async fn p1_1_follower_drain_waits_for_parked_blocking_mutation_and_sighup_serializes() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Install a blocking barrier hook on `apply-batch` so the blocking job parks mid-mutation.
    let fh = replica.st.replication.follower("ds").unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let entered_tx = Arc::new(parking_lot::Mutex::new(Some(entered_tx)));
    let release = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
    let hook_finished = Arc::new(AtomicBool::new(false));
    {
        let entered_tx = Arc::clone(&entered_tx);
        let release = Arc::clone(&release);
        let hook_finished = Arc::clone(&hook_finished);
        *fh.blocking_hook.lock() = Some(Arc::new(move |phase| {
            if phase == "apply-batch" {
                if let Some(tx) = entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                let (lock, cvar) = &*release;
                let mut go = lock.lock();
                while !*go {
                    cvar.wait(&mut go);
                }
                hook_finished.store(true, Ordering::SeqCst);
            }
        }));
    }

    // Trigger commit 2 so the follower enters the blocking `apply-batch` closure and parks.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"2\" }",
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("follower should enter apply-batch")
        .unwrap();

    // Start `stop_follower_and_drain`: MUST NOT return while blocking closure is parked!
    let drain_done = Arc::new(AtomicBool::new(false));
    let drain_done_task = Arc::clone(&drain_done);
    let st_drain = Arc::clone(&replica.st);
    let drain_handle = tokio::spawn(async move {
        sparkles_runtime::replication::follower::stop_follower_and_drain(&st_drain, "ds").await;
        drain_done_task.store(true, Ordering::SeqCst);
    });

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !drain_done.load(Ordering::SeqCst),
        "stop_follower_and_drain must not return while a blocking mutation is still running"
    );

    // Release the parked blocking job -> drain completes strictly AFTER the job finishes.
    {
        let (lock, cvar) = &*release;
        *lock.lock() = true;
        cvar.notify_all();
    }
    tokio::time::timeout(Duration::from_secs(10), drain_handle)
        .await
        .expect("drain should complete after blocking job unparks")
        .unwrap();
    assert!(hook_finished.load(Ordering::SeqCst));
    assert!(drain_done.load(Ordering::SeqCst));

    // SIGHUP serialization: holding `role_lock` must block `reload_on_sighup` from spawning a
    // new follower while a role transition is in progress.
    let conf_path = r_dir.path().join("replication.toml");
    std::fs::write(
        &conf_path,
        format!(
            "[[replica]]\ndataset = \"ds\"\nprimary = \"{}\"\nallow_http = true\nwait_seconds = 1\n",
            primary.url
        ),
    )
    .unwrap();
    let mut cfg2 = (*replica.st.replication.config.load_full()).clone();
    cfg2.config_file = Some(conf_path);
    replica.st.replication.config.store(Arc::new(cfg2));

    let role_guard = replica.st.replication.role_lock("ds").lock_owned().await;
    let sighup_done = Arc::new(AtomicBool::new(false));
    let sighup_done_task = Arc::clone(&sighup_done);
    let st_hup = Arc::clone(&replica.st);
    let hup_handle = tokio::spawn(async move {
        st_hup.replication.reload_on_sighup(&st_hup).await;
        sighup_done_task.store(true, Ordering::SeqCst);
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !sighup_done.load(Ordering::SeqCst),
        "reload_on_sighup must serialize behind role_lock"
    );
    drop(role_guard);
    tokio::time::timeout(Duration::from_secs(5), hup_handle)
        .await
        .expect("reload_on_sighup should finish once role_lock releases")
        .unwrap();
}

/// P1-5: Malformed followed settings with a self-consistent tag are rejected BEFORE touching
/// live prefixes or files, failed validator install never persists the new tag, and an
/// interrupted install with cleared tag repairs even if upstream re-advertises the old tag.
#[tokio::test]
async fn p1_5_settings_preflight_validation_and_validator_failure_protect_tag() {
    use base64::Engine as _;
    use std::collections::{BTreeMap, BTreeSet};

    let dir = TempDir::new().unwrap();
    let st = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    st.create("ds", DbType::Persistent).unwrap();
    let ds = st.get("ds").unwrap();
    ds.store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // 1. Install a valid settings bundle with prefix `ex` and valid `queries.json`.
    let mut good_prefixes = BTreeMap::new();
    good_prefixes.insert("ex".into(), "http://example.org/".into());
    let good_queries = br#"{"format":2,"queries":{}}"#.to_vec();
    let mut good_raw = BTreeMap::new();
    good_raw.insert("queries.json".to_string(), good_queries.clone());
    let good_tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &good_prefixes,
        &BTreeSet::new(),
        &good_raw,
    );
    let good_payload = sparkles_runtime::replication::primary::FollowedSettingsPayload {
        tag: good_tag.clone(),
        prefixes: good_prefixes.clone(),
        removed_prefixes: BTreeSet::new(),
        files: BTreeMap::from([(
            "queries.json".into(),
            base64::engine::general_purpose::STANDARD.encode(&good_queries),
        )]),
    };
    sparkles_runtime::replication::follower::apply_followed_settings(
        &ds,
        &good_payload,
        Some(&good_tag),
    )
    .unwrap();
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );
    assert_eq!(
        ds.store.prefixes().get("ex").map(String::as_str),
        Some("http://example.org/")
    );

    // 2. Malformed `queries.json` with a self-consistent SHA-256 tag and a DIFFERENT prefix:
    //    MUST fail preflight BEFORE mutating prefixes or overwriting live `queries.json`!
    let mut bad_prefixes = good_prefixes.clone();
    bad_prefixes.insert("bad".into(), "http://bad.example/".into());
    let bad_queries = b"{ not valid json !!!".to_vec();
    let mut bad_raw = BTreeMap::new();
    bad_raw.insert("queries.json".to_string(), bad_queries.clone());
    let bad_tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &bad_prefixes,
        &BTreeSet::new(),
        &bad_raw,
    );
    let bad_payload = sparkles_runtime::replication::primary::FollowedSettingsPayload {
        tag: bad_tag.clone(),
        prefixes: bad_prefixes,
        removed_prefixes: BTreeSet::new(),
        files: BTreeMap::from([(
            "queries.json".into(),
            base64::engine::general_purpose::STANDARD.encode(&bad_queries),
        )]),
    };
    assert!(
        sparkles_runtime::replication::follower::apply_followed_settings(
            &ds,
            &bad_payload,
            Some(&bad_tag)
        )
        .is_err(),
        "malformed queries.json must fail typed preflight"
    );
    // Live prefixes, live file, and old tag must be completely untouched!
    assert!(
        !ds.store.prefixes().contains_key("bad"),
        "prefixes must not be mutated when settings preflight fails"
    );
    assert_eq!(
        std::fs::read(ds.store.root().unwrap().join("queries.json")).unwrap(),
        good_queries
    );
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );

    // 3. Broken `validation.json` (unsupported language) MUST fail and MUST NOT persist new tag.
    let bad_val = br#"{"format":2,"language":"nonexistent","mode":"reject"}"#.to_vec();
    let mut bad_val_raw = BTreeMap::new();
    bad_val_raw.insert("validation.json".to_string(), bad_val.clone());
    let bad_val_tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &good_prefixes,
        &BTreeSet::new(),
        &bad_val_raw,
    );
    let bad_val_payload = sparkles_runtime::replication::primary::FollowedSettingsPayload {
        tag: bad_val_tag.clone(),
        prefixes: good_prefixes.clone(),
        removed_prefixes: BTreeSet::new(),
        files: BTreeMap::from([(
            "validation.json".into(),
            base64::engine::general_purpose::STANDARD.encode(&bad_val),
        )]),
    };
    assert!(
        sparkles_runtime::replication::follower::apply_followed_settings(
            &ds,
            &bad_val_payload,
            Some(&bad_val_tag)
        )
        .is_err(),
        "invalid validation.json must fail and never persist its tag"
    );
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );
    assert!(!ds.store.root().unwrap().join("validation.json").exists());

    // 4. Clearing `settings_tag` (simulating interrupted install) allows repairing even when
    //    re-applying `good_tag`.
    ds.store.set_replication_settings_tag(None).unwrap();
    assert_eq!(ds.store.replication_file().settings_tag, None);
    sparkles_runtime::replication::follower::apply_followed_settings(
        &ds,
        &good_payload,
        Some(&good_tag),
    )
    .unwrap();
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );
}

/// P1-4: Valid SHACL and ShEx configurations paired with malformed shape/schema bytes
/// MUST be rejected during staged preflight BEFORE touching live prefixes, files, the
/// working live guard, or `settings_tag`.
#[cfg(all(feature = "shacl", feature = "shex"))]
#[tokio::test]
async fn p1_4_validator_preflight_rejects_malformed_shacl_and_shex_preserving_live_guard() {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeMap, BTreeSet};

    let dir = TempDir::new().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.create("ds", DbType::Persistent).unwrap();
    let ds = st.get("ds").unwrap();
    ds.store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // 1. Install a valid SHACL guard + prefix so we have live working settings and a live guard.
    let valid_shapes =
        b"@prefix sh: <http://www.w3.org/ns/shacl#> .\n@prefix ex: <http://example.org/> .\nex:S a sh:NodeShape ; sh:targetClass ex:Person .\n".to_vec();
    let valid_shapes_sha =
        sparkles::replication::hex_encode(Sha256::digest(&valid_shapes).as_slice());
    let valid_shacl_cfg = serde_json::to_vec(&json!({
        "format": 2,
        "language": "shacl",
        "mode": "reject",
        "shapes": {
            "file": "validation-shapes.ttl",
            "sha256": valid_shapes_sha,
        }
    }))
    .unwrap();
    let mut good_prefixes = BTreeMap::new();
    good_prefixes.insert("ex".to_string(), "http://example.org/".to_string());
    let mut good_files = BTreeMap::new();
    good_files.insert("validation.json".to_string(), valid_shacl_cfg.clone());
    good_files.insert("validation-shapes.ttl".to_string(), valid_shapes.clone());
    let good_tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &good_prefixes,
        &BTreeSet::new(),
        &good_files,
    );
    let good_payload = sparkles_runtime::replication::primary::FollowedSettingsPayload {
        tag: good_tag.clone(),
        prefixes: good_prefixes.clone(),
        removed_prefixes: BTreeSet::new(),
        files: good_files
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    base64::engine::general_purpose::STANDARD.encode(v),
                )
            })
            .collect(),
    };
    sparkles_runtime::replication::follower::apply_followed_settings(
        &ds,
        &good_payload,
        Some(&good_tag),
    )
    .unwrap();
    assert!(
        matches!(
            ds.dataset.write_guard(),
            Some(sparkles::write_guard::WriteGuard::Shacl(_))
        ),
        "valid SHACL bundle must install live SHACL guard"
    );
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );

    // 2. Valid enabled SHACL `validation.json` + MALFORMED Turtle in `validation-shapes.ttl`
    //    must fail in preflight and preserve live files, prefixes, live guard, and tag.
    let bad_turtle =
        b"@prefix sh: <http://www.w3.org/ns/shacl#> .\nTHIS IS NOT VALID TURTLE {{{\n".to_vec();
    let bad_turtle_sha = sparkles::replication::hex_encode(Sha256::digest(&bad_turtle).as_slice());
    let bad_shacl_cfg = serde_json::to_vec(&json!({
        "format": 2,
        "language": "shacl",
        "mode": "reject",
        "shapes": {
            "file": "validation-shapes.ttl",
            "sha256": bad_turtle_sha,
        }
    }))
    .unwrap();
    let mut mutated_prefixes = good_prefixes.clone();
    mutated_prefixes.insert("badshacl".to_string(), "http://bad.example/".to_string());
    let mut bad_shacl_files = BTreeMap::new();
    bad_shacl_files.insert("validation.json".to_string(), bad_shacl_cfg);
    bad_shacl_files.insert("validation-shapes.ttl".to_string(), bad_turtle);
    let bad_shacl_tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &mutated_prefixes,
        &BTreeSet::new(),
        &bad_shacl_files,
    );
    let bad_shacl_payload = sparkles_runtime::replication::primary::FollowedSettingsPayload {
        tag: bad_shacl_tag.clone(),
        prefixes: mutated_prefixes.clone(),
        removed_prefixes: BTreeSet::new(),
        files: bad_shacl_files
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    base64::engine::general_purpose::STANDARD.encode(v),
                )
            })
            .collect(),
    };
    assert!(
        sparkles_runtime::replication::follower::apply_followed_settings(
            &ds,
            &bad_shacl_payload,
            Some(&bad_shacl_tag)
        )
        .is_err(),
        "malformed SHACL shapes must be rejected during preflight"
    );
    let root = ds.store.root().unwrap();
    assert!(!ds.store.prefixes().contains_key("badshacl"));
    assert_eq!(
        std::fs::read(root.join("validation.json")).unwrap(),
        valid_shacl_cfg
    );
    assert_eq!(
        std::fs::read(root.join("validation-shapes.ttl")).unwrap(),
        valid_shapes
    );
    assert!(
        matches!(
            ds.dataset.write_guard(),
            Some(sparkles::write_guard::WriteGuard::Shacl(_))
        ),
        "existing live SHACL guard must remain installed after malformed SHACL bundle"
    );
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );

    // 3. Valid enabled ShEx `validation.json` + MALFORMED ShExC in `validation-schema.shex`
    //    must fail in preflight and preserve existing SHACL files, prefixes, guard, and tag.
    let bad_shex = b"PREFIX ex: <http://example.org/>\nex:Person { NOT VALID SHEX @@@\n".to_vec();
    let bad_shex_sha = sparkles::replication::hex_encode(Sha256::digest(&bad_shex).as_slice());
    let bad_shex_cfg = serde_json::to_vec(&json!({
        "format": 3,
        "language": "shex",
        "mode": "reject",
        "schema": {
            "file": "validation-schema.shex",
            "format": "shexc",
            "copySha256": bad_shex_sha,
        },
        "shapeMap": "{FOCUS a ex:Person}@ex:Person"
    }))
    .unwrap();
    let mut bad_shex_prefixes = good_prefixes.clone();
    bad_shex_prefixes.insert("badshex".to_string(), "http://badshex.example/".to_string());
    let mut bad_shex_files = BTreeMap::new();
    bad_shex_files.insert("validation.json".to_string(), bad_shex_cfg);
    bad_shex_files.insert("validation-schema.shex".to_string(), bad_shex);
    let bad_shex_tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &bad_shex_prefixes,
        &BTreeSet::new(),
        &bad_shex_files,
    );
    let bad_shex_payload = sparkles_runtime::replication::primary::FollowedSettingsPayload {
        tag: bad_shex_tag.clone(),
        prefixes: bad_shex_prefixes,
        removed_prefixes: BTreeSet::new(),
        files: bad_shex_files
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    base64::engine::general_purpose::STANDARD.encode(v),
                )
            })
            .collect(),
    };
    assert!(
        sparkles_runtime::replication::follower::apply_followed_settings(
            &ds,
            &bad_shex_payload,
            Some(&bad_shex_tag)
        )
        .is_err(),
        "malformed ShEx schema must be rejected during preflight"
    );
    assert!(!ds.store.prefixes().contains_key("badshex"));
    assert_eq!(
        std::fs::read(root.join("validation.json")).unwrap(),
        valid_shacl_cfg
    );
    assert_eq!(
        std::fs::read(root.join("validation-shapes.ttl")).unwrap(),
        valid_shapes
    );
    assert!(!root.join("validation-schema.shex").exists());
    assert!(
        matches!(
            ds.dataset.write_guard(),
            Some(sparkles::write_guard::WriteGuard::Shacl(_))
        ),
        "existing live SHACL guard must remain installed after malformed ShEx bundle"
    );
    assert_eq!(
        ds.store.replication_file().settings_tag.as_deref(),
        Some(good_tag.as_str())
    );
}

/// P1-6: Policy-enforced follower HTTP clients disable environment proxy discovery so
/// `HTTP_PROXY` cannot bypass destination `OutboundPolicy` DNS checks.
#[tokio::test]
async fn p1_6_outbound_policy_client_disables_env_proxy_discovery() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const CHILD_ENV: &str = "SPARKLES_P1_6_ENV_PROXY_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        assert!(
            std::env::var_os("HTTP_PROXY").is_some() && std::env::var_os("http_proxy").is_some(),
            "child test process must inherit HTTP_PROXY and http_proxy"
        );
        let mut spec = ReplicaSpec::from_primary_url("ds".into(), "http://localhost:9".into());
        spec.allow_http = true;
        spec.enforce_outbound = true;
        let policy = sparkles::outbound::OutboundPolicy::default();
        let client =
            sparkles_runtime::replication::follower::build_client(&spec, Some(&policy)).unwrap();
        let res = client
            .get("http://localhost:9/api/v1/datasets/ds/replication")
            .send()
            .await;
        assert!(
            res.is_err(),
            "localhost must be rejected by OutboundPolicy DNS resolver even with HTTP_PROXY set"
        );
        return;
    }

    // Start a local listener pretending to be an HTTP proxy and count any connections.
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_task = Arc::clone(&proxy_hits);
    let proxy_task = tokio::spawn(async move {
        while let Ok((_sock, _)) = proxy_listener.accept().await {
            proxy_hits_task.fetch_add(1, Ordering::SeqCst);
        }
    });

    // Run the client check in a dedicated child process with `HTTP_PROXY`/`http_proxy`
    // set via `Command::env`, avoiding unsafe process-wide `set_var` mutation under `cargo test`.
    let proxy_url = format!("http://{proxy_addr}");
    let exe = std::env::current_exe().expect("current test executable path");
    let output = tokio::process::Command::new(&exe)
        .args([
            "--exact",
            "runtime_tests::replication::p1_6_outbound_policy_client_disables_env_proxy_discovery",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env_remove("REQUEST_METHOD")
        .output()
        .await
        .expect("spawn child test process");

    proxy_task.abort();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("running 1 test"),
        "child proxy-bypass test failed: stdout={stdout}\nstderr={stderr}"
    );
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        0,
        "policy-enforced replication client must not route through HTTP_PROXY"
    );
}

/// P1-7: A single commit patch exceeding the follower's stream body ceiling falls back to
/// verified capture adoption instead of stalling in an infinite retry loop, then resumes
/// normal streaming for subsequent commits.
#[tokio::test]
async fn p1_7_oversized_single_commit_falls_back_to_verified_capture_and_progresses() {
    use std::sync::atomic::Ordering;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/init> <http://example.org/p> \"0\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Lower the follower's stream body ceiling to 512 bytes so a single multi-triple commit
    // exceeds the hard ceiling while remaining well within normal capture transfer.
    let fh = replica.st.replication.follower("ds").unwrap();
    fh.max_stream_body_bytes.store(512, Ordering::Relaxed);

    // Commit 2: single update whose RDF Patch body easily exceeds 512 bytes.
    let mut triples = String::from("INSERT DATA {\n");
    for i in 0..25 {
        triples.push_str(&format!(
            "  <http://example.org/oversized/{i}> <http://example.org/payload> \"payload-padding-{i:04}-0123456789abcdef\" .\n"
        ));
    }
    triples.push('}');
    let u2 = sparql_update(&client, &primary.url, "ds", &triples).await;
    assert!(u2.status().is_success());

    // Follower MUST make progress via verified capture fallback rather than stalling.
    let st2 = wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    assert_eq!(st2["applied"], 2);
    assert_eq!(
        replica.st.get("ds").unwrap().store.head_commit().quads,
        primary.st.get("ds").unwrap().store.head_commit().quads
    );

    // Restore normal body ceiling and verify commit 3 streams normally on top of the capture cut.
    fh.max_stream_body_bytes.store(
        sparkles_runtime::replication::follower::DEFAULT_MAX_STREAM_BODY_BYTES as u64,
        Ordering::Relaxed,
    );
    let u3 = sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/after> <http://example.org/p> \"ok\" }",
    )
    .await;
    assert!(u3.status().is_success());
    let st3 = wait_for_replica_seq(&client, &replica.url, "ds", 3).await;
    assert_eq!(st3["applied"], 3);
    assert_eq!(
        replica.st.get("ds").unwrap().store.head_commit().quads,
        primary.st.get("ds").unwrap().store.head_commit().quads
    );
}

/// P2-1: `Building` capture reservations are never swept by TTL, `commit` is conditional
/// under the lock, and `download_capture_to_dir` returns an armed `StagingGuard` that
/// cleans up its directory on drop.
#[tokio::test]
async fn p2_1_capture_reservation_lifetime_and_receiver_staging_guard() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    // 1. Building slot is NOT swept by `prune_and_count_captures` and enforces `max_captures = 1`.
    let res1 = primary
        .st
        .replication
        .try_reserve_capture("ds", "cap-1", 1)
        .expect("first reservation must succeed");
    assert_eq!(primary.st.replication.prune_and_count_captures("ds"), 1);
    assert_eq!(
        primary
            .st
            .replication
            .try_reserve_capture("ds", "cap-2", 1)
            .err(),
        Some(1)
    );

    // Dropping reservation without commit releases the Building slot immediately.
    drop(res1);
    assert_eq!(primary.st.replication.prune_and_count_captures("ds"), 0);

    // 2. Conditional `commit`: if slot disappeared before commit, `commit` returns false.
    let res2 = primary
        .st
        .replication
        .try_reserve_capture("ds", "cap-2", 1)
        .unwrap();
    assert!(primary.st.replication.remove_capture("ds", "cap-2"));
    let ds = primary.st.get("ds").unwrap();
    let cap = ds.store.replication_capture("cap-2").unwrap();
    let dummy_manifest = sparkles::replication::CaptureManifest {
        format: 1,
        capture_kind: "single".into(),
        requires: Vec::new(),
        minimum_reader: 1,
        id: "cap-2".into(),
        expires: "2099-01-01T00:00:00.000Z".into(),
        dataset: sparkles::replication::CaptureDatasetInfo {
            name: "ds".into(),
            id: cap.dataset_id,
            kind: "persistent".into(),
        },
        commit: sparkles::replication::CaptureCommitInfo {
            seq: cap.commit.seq,
            timestamp: "2026-01-01T00:00:00.000Z".into(),
            kind: "update".into(),
            inserted: 1,
            deleted: 0,
            quads: 1,
            bulk: false,
            exact: true,
            unvalidated: false,
        },
        generation: cap.generation.clone(),
        index_format: 1,
        index_features: Vec::new(),
        piece_bytes: 1024,
        cut_stream_pos: 1,
        cut_record_hash: None,
        files: Vec::new(),
    };
    let active = Arc::new(sparkles_runtime::replication::ActiveCapture {
        id: "cap-2".into(),
        dataset: "ds".into(),
        manifest: dummy_manifest,
        capture: Arc::new(cap),
        created_at: std::time::Instant::now(),
        last_activity: parking_lot::Mutex::new(std::time::Instant::now()),
        ttl: Duration::from_secs(60),
    });
    assert!(
        matches!(
            res2.commit_for_epoch(active, &ds.store, ds.store.history_epoch()),
            sparkles_runtime::replication::CaptureCommitOutcome::ReservationMissing
        ),
        "commit_for_epoch must refuse to publish when its Building slot is no longer present"
    );
    assert_eq!(primary.st.replication.prune_and_count_captures("ds"), 0);

    // 3. `download_capture_to_dir` returns an armed `StagingGuard`: dropping it deletes the dir.
    let replica_st = AppState::new(
        r_dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let spec = replica_spec("ds", &primary.url);
    let (guard, _manifest) = sparkles_runtime::replication::follower::download_capture_to_dir(
        &replica_st,
        &client,
        &spec,
        "ds",
    )
    .await
    .unwrap();
    let staged_path = guard.path().to_path_buf();
    assert!(staged_path.is_dir());
    drop(guard);
    assert!(
        !staged_path.exists(),
        "dropping armed StagingGuard must remove the staged directory"
    );
}

/// P2-1 / P2-2: Exercise real cancellation DURING (1) `create_capture`'s blocking build and
/// (2) `download_capture_to_dir`'s async lease `DELETE`, verifying no leaked capture slots
/// or leftover `.seed-*` directories.
#[tokio::test]
async fn p2_1_capture_cancellation_during_blocking_build_and_lease_delete() {
    use axum::Router;
    use axum::extract::Path as AxPath;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::{delete, get, post};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let p_cfg = ReplicationConfig {
        max_captures: 1,
        ..Default::default()
    };
    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(p_cfg, PeerRoster::empty()),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    // 1. Cancel HTTP POST /captures WHILE `spawn_blocking` is actively inside the build.
    let rep_cleanup = Arc::clone(&primary.st.replication);
    let mut barrier = TestBarrier::new(move || {
        *rep_cleanup.capture_build_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *primary.st.replication.capture_build_hook.lock() = Some(Arc::new(move |_id: &str| {
        TestBarrier::park_once(&gate_hook);
    }));

    let c1 = client.clone();
    let create_url = format!("{}/api/v1/datasets/ds/replication/captures", primary.url);
    let req_task = tokio::spawn(async move { c1.post(create_url).send().await });

    // Wait until the blocking builder actually entered the build.
    barrier
        .expect_arrived(Duration::from_secs(10), "capture_build_hook")
        .await;

    // While build is running, slot is held (`Building`) and a 2nd capture gets 429.
    assert_eq!(primary.st.replication.prune_and_count_captures("ds"), 1);
    let too_many = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/captures",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(too_many.status(), 429);

    // Abort the HTTP client request mid-build; slot MUST stay reserved until the blocking
    // build exits, then release cleanly without publishing a `Ready` entry.
    req_task.abort();
    let _ = req_task.await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        primary.st.replication.prune_and_count_captures("ds"),
        1,
        "Building slot must remain owned by the blocking job until it finishes"
    );

    // Release the blocking builder and clear hook.
    barrier.release();
    for _ in 0..60 {
        if primary.st.replication.prune_and_count_captures("ds") == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        primary.st.replication.prune_and_count_captures("ds"),
        0,
        "cancelled blocking capture build must release its Building slot and never publish Ready"
    );

    // A fresh capture must now succeed (slot was not leaked).
    let fresh = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/captures",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(fresh.status(), 201);
    let fresh_manifest = resp_json(fresh).await;
    let fresh_id = fresh_manifest["id"].as_str().unwrap();
    let _ = client
        .delete(format!(
            "{}/api/v1/datasets/ds/replication/captures/{fresh_id}",
            primary.url
        ))
        .send()
        .await;

    // 2. Cancel `download_capture_to_dir` WHILE suspended inside the best-effort lease DELETE.
    let delete_entered = Arc::new(tokio::sync::Notify::new());
    let delete_entered_srv = Arc::clone(&delete_entered);
    let upstream_url = primary.url.clone();
    let upstream_client = http_client();

    let proxy_app = Router::new()
        .route(
            "/api/v1/datasets/ds/replication/captures",
            post({
                let up = upstream_url.clone();
                let cl = upstream_client.clone();
                move || {
                    let up = up.clone();
                    let cl = cl.clone();
                    async move {
                        let r = cl
                            .post(format!("{up}/api/v1/datasets/ds/replication/captures"))
                            .send()
                            .await
                            .unwrap();
                        let st = r.status();
                        let b = r.bytes().await.unwrap();
                        (st, b).into_response()
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures/{id}/files/{*path}",
            get({
                let up = upstream_url.clone();
                let cl = upstream_client.clone();
                move |AxPath((id, path)): AxPath<(String, String)>,
                      axum::extract::RawQuery(q): axum::extract::RawQuery| {
                    let up = up.clone();
                    let cl = cl.clone();
                    async move {
                        let qs = q.map(|s| format!("?{s}")).unwrap_or_default();
                        let r = cl
                            .get(format!(
                                "{up}/api/v1/datasets/ds/replication/captures/{id}/files/{path}{qs}"
                            ))
                            .send()
                            .await
                            .unwrap();
                        let st = r.status();
                        let digest = r.headers().get("content-digest").cloned();
                        let b = r.bytes().await.unwrap();
                        let mut out = (st, b).into_response();
                        if let Some(d) = digest {
                            out.headers_mut().insert("content-digest", d);
                        }
                        out
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures/{id}",
            delete(move |AxPath(_id): AxPath<String>| {
                let notify = Arc::clone(&delete_entered_srv);
                async move {
                    notify.notify_waiters();
                    std::future::pending::<()>().await;
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());
    let proxy_task = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_app).await;
    });

    let replica_st = Arc::new(
        AppState::new(
            r_dir.path(),
            StoreOptions::default(),
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let proxy_spec = replica_spec("ds", &proxy_url);
    let dl_st = Arc::clone(&replica_st);
    let dl_client = client.clone();
    let dl_task = tokio::spawn(async move {
        sparkles_runtime::replication::follower::download_capture_to_dir(
            &dl_st,
            &dl_client,
            &proxy_spec,
            "ds",
        )
        .await
    });

    // Wait until all pieces finished downloading + Store::open verification passed and
    // `download_capture_to_dir` is suspended inside `DELETE /captures/{id}`.
    tokio::time::timeout(Duration::from_secs(15), delete_entered.notified())
        .await
        .expect("download_capture_to_dir must reach lease DELETE");

    let count_seed_dirs = || -> usize {
        std::fs::read_dir(r_dir.path().join("databases"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".seed-"))
            .count()
    };
    assert_eq!(
        count_seed_dirs(),
        1,
        "staging directory must exist while awaiting lease DELETE"
    );

    // Abort the download task mid-DELETE: armed `StagingGuard` MUST clean up `.seed-*`.
    dl_task.abort();
    let _ = dl_task.await;
    assert_eq!(
        count_seed_dirs(),
        0,
        "aborting download_capture_to_dir during lease DELETE must remove .seed-* directory"
    );

    proxy_task.abort();
}

/// P2-2: Unvalidated 409 / failed 410 / incoherent empty 200 (`Sparkles-Head < local_head`)
/// do NOT refresh `last_contact_boottime_ms`, and failed applies still update observed lag.
#[tokio::test]
async fn p2_2_readiness_ignores_unvalidated_conflict_gone_and_incoherent_head() {
    use axum::Router;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"2\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary.url);
    spec.max_contact_age_seconds = Some(5);
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 2).await;

    let local_id = replica.st.get("ds").unwrap().store.dataset_id().to_string();

    // Stand up a hostile mock peer that cycles through:
    //  0: 409 with bogus body
    //  1: 410 Gone with head=5 (while POST /captures returns 500)
    //  2: 200 OK empty body with Sparkles-Head=1 (< local_head=2!)
    let mode = Arc::new(AtomicUsize::new(0));
    let hits = Arc::new(AtomicUsize::new(0));
    let mode_r = Arc::clone(&mode);
    let hits_r = Arc::clone(&hits);
    let ds_id_hdr = local_id.clone();
    let mock_app = Router::new().route(
        "/api/v1/datasets/ds/replication/commits",
        get(move || {
            let m = mode_r.load(Ordering::SeqCst);
            hits_r.fetch_add(1, Ordering::SeqCst);
            let id = ds_id_hdr.clone();
            async move {
                match m {
                    0 => {
                        (StatusCode::CONFLICT, axum::Json(json!({"code": "bogus", "error": "open /srv/marker-secret/db: Permission denied (os error 13)"}))).into_response()
                    }
                    1 => (StatusCode::GONE, axum::Json(json!({"head": 5}))).into_response(),
                    _ => {
                        let mut resp = (StatusCode::OK, Vec::<u8>::new()).into_response();
                        let h = resp.headers_mut();
                        h.insert(SPARKLES_DATASET_ID, id.parse().unwrap());
                        h.insert(crate::history::SPARKLES_HEAD, "1".parse().unwrap());
                        h.insert(
                            sparkles_runtime::replication::SPARKLES_REPLICATION_NEXT,
                            "2".parse().unwrap(),
                        );
                        resp
                    }
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let fh = replica.st.replication.follower("ds").unwrap();
    // Wait until bootstrap has published its initial contact and entered `Following`,
    // then pause the follower and stop the real primary so no in-flight bootstrap or
    // commits poll from the old primary can race and refresh `last_contact_boottime_ms`.
    for _ in 0..80 {
        if *fh.primary_head.lock() == Some(2)
            && matches!(*fh.state.read(), FollowerState::Following)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(*fh.primary_head.lock(), Some(2));
    let pause_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    primary.stop().await;

    // Make last contact 10s old (already past max_contact_age_seconds = 5), point the
    // follower at the hostile mock peer, and resume in `Following` so readiness stays
    // 503 solely due to stale contact unless a hostile response wrongly refreshes it.
    let old_ts = boottime_ms().saturating_sub(10_000);
    {
        let _stopped = fh.stopped.lock();
        let mut paused = fh.paused.lock();
        *fh.last_contact_boottime_ms.lock() = Some(old_ts);
        fh.spec.write().primary = mock_url;
        *paused = false;
        fh.set_state(FollowerState::Following);
    }
    fh.wake.notify_one();

    // Exercise all 3 hostile modes; NONE may refresh `last_contact_boottime_ms`.
    // Wait for the follower-side error from each hostile response rather than a fixed sleep.
    for (target_mode, expected_err) in [
        (0usize, ReplicationFailure::PrimaryRefused),
        (1, ReplicationFailure::CatchUp),
        (2, ReplicationFailure::InvalidResponse),
    ] {
        *fh.last_error.lock() = None;
        mode.store(target_mode, Ordering::SeqCst);
        let before_hits = hits.load(Ordering::SeqCst);
        fh.wake.notify_one();
        let mut observed_err = None;
        for _ in 0..160 {
            if hits.load(Ordering::SeqCst) > before_hits {
                let err = *fh.last_error.lock();
                if err == Some(expected_err) {
                    observed_err = err;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            observed_err.is_some(),
            "mode {target_mode} must process hostile response and record {expected_err:?}, got {:?}",
            *fh.last_error.lock()
        );
        let status = client
            .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
            .send()
            .await
            .unwrap();
        let status = resp_json(status).await;
        assert_eq!(status["lastErrorCode"], expected_err.code(), "{status}");
        assert_eq!(status["lastError"], expected_err.message(), "{status}");
        for private in ["marker-secret", "os error", "bogus"] {
            assert!(!status.to_string().contains(private), "{status}");
        }
        assert_eq!(
            *fh.last_contact_boottime_ms.lock(),
            Some(old_ts),
            "mode {target_mode} must not refresh last_contact_boottime_ms"
        );
        assert_eq!(
            client
                .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
                .send()
                .await
                .unwrap()
                .status(),
            503,
            "readiness must stay 503 under mode {target_mode}"
        );
    }

    // Mode 1 (unverified 410 with head=5) MUST NOT overwrite the previously validated head (2).
    assert_eq!(*fh.primary_head.lock(), Some(2));

    mock_task.abort();
}

/// P2-1: An unverified `410 Gone` containing a misleading numeric `head` equal to `local_head`
/// MUST NOT overwrite previously validated lag or turn readiness green while capture fails
/// (even with a still-fresh prior contact), and an inflated `410` head MUST NOT inflate
/// `primaryHead` after a verified capture succeeds.
#[tokio::test]
async fn p2_1_unverified_410_retains_validated_lag_and_does_not_inflate_head() {
    use axum::Router;
    use axum::extract::Path as AxPath;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::{delete, get, post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    for i in 1..=2 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/s{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }

    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary.url);
    spec.max_lag_commits = Some(5);
    spec.max_contact_age_seconds = Some(60);
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 2).await;

    // Mock peer modes:
    //   0 -> GET /commits returns 410 {"head": 2} (misleading local_head); POST /captures returns 500
    //   1 -> GET /commits returns 410 {"head": 999999} (inflated); captures forward to real primary (head 3)
    let mode = Arc::new(AtomicUsize::new(0));
    let gone_hits = Arc::new(AtomicUsize::new(0));
    // whether the peer refuses to send its settings
    let refuse_settings = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let up_url = primary.url.clone();
    let up_client = http_client();

    let mock_app = Router::new()
        .route(
            "/api/v1/datasets/ds/replication/commits",
            get({
                let mode = Arc::clone(&mode);
                let hits = Arc::clone(&gone_hits);
                move || {
                    let m = mode.load(Ordering::SeqCst);
                    hits.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if m == 0 {
                            (StatusCode::GONE, axum::Json(json!({"head": 2}))).into_response()
                        } else {
                            (StatusCode::GONE, axum::Json(json!({"head": 999_999}))).into_response()
                        }
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures",
            post({
                let mode = Arc::clone(&mode);
                let up = up_url.clone();
                let cl = up_client.clone();
                move || {
                    let m = mode.load(Ordering::SeqCst);
                    let up = up.clone();
                    let cl = cl.clone();
                    async move {
                        if m == 0 {
                            (StatusCode::INTERNAL_SERVER_ERROR, "capture failed").into_response()
                        } else {
                            let r = cl
                                .post(format!("{up}/api/v1/datasets/ds/replication/captures"))
                                .send()
                                .await
                                .unwrap();
                            let st = r.status();
                            let b = r.bytes().await.unwrap();
                            (st, b).into_response()
                        }
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures/{id}/files/{*path}",
            get({
                let up = up_url.clone();
                let cl = up_client.clone();
                move |AxPath((id, path)): AxPath<(String, String)>,
                      axum::extract::RawQuery(q): axum::extract::RawQuery| {
                    let up = up.clone();
                    let cl = cl.clone();
                    async move {
                        let qs = q.map(|s| format!("?{s}")).unwrap_or_default();
                        let r = cl
                            .get(format!(
                                "{up}/api/v1/datasets/ds/replication/captures/{id}/files/{path}{qs}"
                            ))
                            .send()
                            .await
                            .unwrap();
                        let st = r.status();
                        let digest = r.headers().get("content-digest").cloned();
                        let b = r.bytes().await.unwrap();
                        let mut out = (st, b).into_response();
                        if let Some(d) = digest {
                            out.headers_mut().insert("content-digest", d);
                        }
                        out
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures/{id}",
            delete({
                let up = up_url.clone();
                let cl = up_client.clone();
                move |AxPath(id): AxPath<String>| {
                    let up = up.clone();
                    let cl = cl.clone();
                    async move {
                        let r = cl
                            .delete(format!("{up}/api/v1/datasets/ds/replication/captures/{id}"))
                            .send()
                            .await
                            .unwrap();
                        r.status().into_response()
                    }
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/settings/replication",
            get({
                let up = up_url.clone();
                let cl = up_client.clone();
                let refuse = Arc::clone(&refuse_settings);
                move || {
                    let up = up.clone();
                    let cl = cl.clone();
                    let refuse = refuse.load(Ordering::SeqCst);
                    async move {
                        if refuse {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        let r = cl
                            .get(format!("{up}/api/v1/datasets/ds/settings/replication"))
                            .send()
                            .await
                            .unwrap();
                        let st = r.status();
                        let b = r.bytes().await.unwrap();
                        (st, b).into_response()
                    }
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    // Wait until replica is at commit 2, then redirect it to the mock peer BEFORE writing
    // commit 3 on the real primary so the follower cannot race to stream commit 3 directly.
    let fh = replica.st.replication.follower("ds").unwrap();
    fh.spec.write().primary = mock_url;
    fh.wake.notify_one();
    for _ in 0..60 {
        if gone_hits.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone_hits.load(Ordering::SeqCst) >= 1);

    // Advance primary to commit 3 for the verified-capture phase later (follower is on mock_url).
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s3> <http://example.org/p> \"3\" }",
    )
    .await;

    // Establish validated lag evidence with a still-fresh contact (applied=2, primary_head=50).
    let ds_id = primary.st.get("ds").unwrap().store.dataset_id();
    fh.note_contact(ds_id, 2, 50);
    fh.set_state(FollowerState::CatchingUp);
    let contact_before = *fh.last_contact_boottime_ms.lock();
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Poll mode-0 peer returning 410 {"head": 2} with failing capture at least twice more.
    let hits_before = gone_hits.load(Ordering::SeqCst);
    fh.wake.notify_one();
    for _ in 0..60 {
        if gone_hits.load(Ordering::SeqCst) >= hits_before + 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone_hits.load(Ordering::SeqCst) > hits_before);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Validated lag (head 50, lag 48) and 503 readiness MUST be preserved; contact NOT refreshed.
    assert_eq!(*fh.primary_head.lock(), Some(50));
    assert_eq!(*fh.last_contact_boottime_ms.lock(), contact_before);
    let st_mid = resp_json(
        client
            .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_mid["primaryHead"], 50);
    assert_eq!(st_mid["lagCommits"], 48);
    assert!(st_mid["lagMs"].is_u64());
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503,
        "misleading 410 head=local_head with failing capture must NEVER turn readiness green"
    );

    // Reset synthetic validated head to 2 so mode-1 tests inflated 410 {"head": 999999} with real capture at 3.
    fh.reset_observations();
    fh.note_contact(ds_id, 2, 2);
    refuse_settings.store(true, Ordering::SeqCst);
    mode.store(1, Ordering::SeqCst);
    fh.wake.notify_one();

    // The capture succeeds and the copy of the settings after it does not, which shows.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while fh.last_failure() != Some(ReplicationFailure::SettingsSync) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "a failed settings sync after a capture was not recorded: {:?}",
            fh.last_failure()
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    refuse_settings.store(false, Ordering::SeqCst);

    // Wait for verified capture adoption at head 3 and state transition to following.
    let mut st_after = json!({});
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["applied"].as_u64() == Some(3) && st["state"].as_str() == Some("following") {
            st_after = st;
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for verified capture adoption at head 3; last status: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(st_after["applied"], 3);
    assert_eq!(
        st_after["primaryHead"], 3,
        "unverified 410 body head=999999 must NOT inflate primaryHead after verified capture"
    );
    assert_eq!(st_after["lagCommits"], 0);
    assert_eq!(st_after["state"], "following");
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    mock_task.abort();
}

/// P2-3: `POST /{ds}` with `application/x-www-form-urlencoded` classifies `update=` vs `query=`
/// AFTER decoding the form body: primary form updates never wait on `minCommit`, form queries
/// enforce `minCommit`, and replica form updates are fenced with `409 read-replica`.
#[tokio::test]
async fn p2_3_form_encoded_post_classifies_update_vs_query_after_decoding() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/base> <http://example.org/p> \"1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // 1. Primary form-encoded SPARQL UPDATE with a future `minCommit=99999&minCommitWait=2`
    //    MUST NOT wait or return 503; it executes immediately as a write!
    let t0 = std::time::Instant::now();
    let upd_resp = client
        .post(format!("{}/ds?minCommit=99999&minCommitWait=2", primary.url))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("update=INSERT+DATA+%7B+%3Chttp%3A%2F%2Fexample.org%2Fform%3E+%3Chttp%3A%2F%2Fexample.org%2Fp%3E+%22written%22+%7D")
        .send()
        .await
        .unwrap();
    assert!(
        upd_resp.status().is_success(),
        "primary form update with future minCommit must succeed immediately, got {}",
        upd_resp.status()
    );
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "form update must not block in minCommit wait"
    );
    assert_eq!(primary.st.get("ds").unwrap().store.head_commit().seq, 2);

    // 2. Primary form-encoded SPARQL QUERY with future `minCommit=99999&minCommitWait=1`
    //    MUST wait and return 503 commit-not-visible with Retry-After and Sparkles-Head!
    let q_resp = client
        .post(format!(
            "{}/ds?minCommit=99999&minCommitWait=1",
            primary.url
        ))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("query=SELECT+*+WHERE+%7B+%3Fs+%3Fp+%3Fo+%7D")
        .send()
        .await
        .unwrap();
    assert_eq!(q_resp.status(), 503);
    assert!(q_resp.headers().get("retry-after").is_some());
    assert_eq!(
        q_resp
            .headers()
            .get(crate::history::SPARKLES_HEAD)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    let q_body = resp_json(q_resp).await;
    assert_eq!(q_body["code"], "commit-not-visible");

    // 3. Replica form-encoded SPARQL UPDATE MUST be fenced with `409 read-replica`.
    let rep_upd = client
        .post(format!("{}/ds", replica.url))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("update=INSERT+DATA+%7B+%3Chttp%3A%2F%2Fexample.org%2Fno%3E+%3Chttp%3A%2F%2Fexample.org%2Fp%3E+%22x%22+%7D")
        .send()
        .await
        .unwrap();
    assert_eq!(rep_upd.status(), 409);
    let rep_body = resp_json(rep_upd).await;
    assert_eq!(rep_body["code"], "read-replica");
}

/// P2-6 / R1: 1,000-commit compacted fixture with full bootstrap equivalence (dump,
/// `GET /api/v1/datasets/ds/commits?limit=50` modulo `generation`, and `Sparkles-Dataset-Id`).
#[tokio::test]
async fn r1_thousand_commit_compacted_bootstrap_equivalence() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    {
        let ds = primary.st.get("ds").unwrap();
        for i in 1..=1_000u64 {
            let mut tx = ds.store.write();
            let s = oxrdf::Term::NamedNode(
                oxrdf::NamedNode::new(format!("http://example.org/r1/{i}")).unwrap(),
            );
            let p = oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/p").unwrap());
            let o = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(format!("v{i}")));
            let ids = [
                tx.intern(&s).unwrap(),
                tx.intern(&p).unwrap(),
                tx.intern(&o).unwrap(),
                sparkles::id::Id::DEFAULT_GRAPH,
            ];
            tx.insert(ids).unwrap();
            tx.commit().unwrap();
        }
        ds.store.compact().unwrap();
    }

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1_000).await;

    // Ready endpoint returns 200.
    let ready = client
        .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status(), 200);

    // Sparkles-Dataset-Id matches.
    assert_eq!(
        replica.st.get("ds").unwrap().store.dataset_id(),
        primary.st.get("ds").unwrap().store.dataset_id()
    );

    // Full quad dumps match identically.
    let dump_set = |store: &sparkles::store::Store| -> std::collections::BTreeSet<String> {
        let mut buf = Vec::new();
        store.dump_nquads(&mut buf).unwrap();
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    };
    let p_dump = dump_set(&primary.st.get("ds").unwrap().store);
    let r_dump = dump_set(&replica.st.get("ds").unwrap().store);
    assert_eq!(p_dump.len(), 1_000);
    assert_eq!(r_dump, p_dump);

    // `GET /api/v1/datasets/ds/commits?limit=50` matches on both except `generation`.
    let mut p_commits = resp_json(
        client
            .get(format!(
                "{}/api/v1/datasets/ds/commits?limit=50",
                primary.url
            ))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let mut r_commits = resp_json(
        client
            .get(format!(
                "{}/api/v1/datasets/ds/commits?limit=50",
                replica.url
            ))
            .send()
            .await
            .unwrap(),
    )
    .await;
    for doc in [&mut p_commits, &mut r_commits] {
        if let Some(arr) = doc.get_mut("commits").and_then(|v| v.as_array_mut()) {
            for item in arr {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("generation");
                }
            }
        }
    }
    assert_eq!(r_commits["commits"], p_commits["commits"]);
    assert_eq!(r_commits["commits"].as_array().unwrap().len(), 50);
}

/// Subprocess helper for R5 (`kill -9` crash-and-resume acceptance test).
/// No-op unless `SPARKLES_R5_PRIMARY_URL` is set in the environment.
#[tokio::test]
async fn r5_replica_subprocess_helper() {
    use std::io::Write as _;

    let Ok(primary_url) = std::env::var("SPARKLES_R5_PRIMARY_URL") else {
        return;
    };
    let replica_dir = std::path::PathBuf::from(
        std::env::var("SPARKLES_R5_REPLICA_DIR").expect("SPARKLES_R5_REPLICA_DIR"),
    );
    let notify_min_seq: u64 = std::env::var("SPARKLES_R5_NOTIFY_MIN_SEQ")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let apply_batch: usize = std::env::var("SPARKLES_R5_APPLY_BATCH")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(16);
    let kill_stage = std::env::var("SPARKLES_R5_KILL_STAGE").ok();
    let stop_at_seq: Option<u64> = std::env::var("SPARKLES_R5_STOP_AT_SEQ")
        .ok()
        .and_then(|s| s.parse().ok());

    if let Some(target_stage) = kill_stage {
        let signaled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        sparkles::store::set_replication_apply_hook(Some(Arc::new(
            move |stage: &str, base_seq: u64, end_seq: u64| {
                if stage != target_stage {
                    return;
                }
                if base_seq >= notify_min_seq
                    && end_seq > base_seq
                    && !signaled.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    println!("APPLY_BOUNDARY:{stage}:{base_seq}:{end_seq}");
                    let _ = std::io::stdout().flush();
                    // Park deterministically inside the durable mid-apply boundary so
                    // parent `SIGKILL` always lands with the exact on-disk journal/WAL
                    // state intact.
                    loop {
                        std::thread::park();
                    }
                }
            },
        )));
    } else {
        sparkles::store::set_replication_apply_hook(None);
    }

    let opts = StoreOptions {
        commit_digests: true,
        ..StoreOptions::default()
    };
    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary_url);
    spec.apply_batch = apply_batch;
    cfg.replicas.push(spec);

    let rep = TestServer::start(
        &replica_dir,
        opts,
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    rep.st.replication.start_background(rep.st.clone());

    println!("READY:{}", rep.url);
    let _ = std::io::stdout().flush();

    if let Some(target) = stop_at_seq {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            let seq = rep
                .st
                .get("ds")
                .map(|d| d.store.head_commit().seq)
                .unwrap_or(0);
            if seq >= target {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "final replica subprocess timed out waiting for commit {target} (at {seq})"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        rep.stop().await;
        println!("DONE:{target}");
        let _ = std::io::stdout().flush();
    } else {
        // Wait indefinitely until parent terminates us with SIGKILL.
        std::future::pending::<()>().await;
    }
}

/// P2-2 / R5: While a client writes 5,000 single-quad commits to `P` with F06 digests
/// enabled, `SIGKILL` (`kill -9`) the replica subprocess twice at deterministic durable
/// mid-apply boundaries (`after-pending-batch` before WAL write, and `after-wal-sync`
/// before clearing `pending_batch`), verifying on-disk journal/WAL state before each
/// restart. After final restart, every commit `1..=5000`, every F06 digest, and the
/// full N-Quads dump match `P` identically with no gap or duplicate.
#[tokio::test]
async fn r5_repeated_mid_apply_kills_preserve_catalog_and_digests() {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    const TOTAL_COMMITS: u64 = 5_000;

    struct ChildGuard(Option<Child>);
    impl ChildGuard {
        fn new(c: Child) -> Self {
            Self(Some(c))
        }
        fn kill_and_wait(&mut self) -> std::process::ExitStatus {
            let mut c = self.0.take().expect("child already reaped");
            c.kill().expect("SIGKILL replica subprocess");
            c.wait().expect("wait SIGKILL replica subprocess")
        }
        fn wait(&mut self) -> std::process::ExitStatus {
            let mut c = self.0.take().expect("child already reaped");
            c.wait().expect("wait replica subprocess")
        }
    }
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    struct AbortWritersGuard(Arc<AtomicBool>);
    impl Drop for AbortWritersGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let r_ds_dir = r_dir.path().join("databases").join("ds");
    let client = http_client();
    let opts = StoreOptions {
        commit_digests: true,
        ..StoreOptions::default()
    };

    let primary =
        TestServer::start(p_dir.path(), opts.clone(), ReplicationManager::disabled()).await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();

    // Commit 1 so the replica bootstraps cleanly before continuous writes begin.
    {
        let mut tx = p_ds.store.write();
        let s = oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/r5/1").unwrap());
        let p = oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/p").unwrap());
        let o = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("1"));
        let ids = [
            tx.intern(&s).unwrap(),
            tx.intern(&p).unwrap(),
            tx.intern(&o).unwrap(),
            sparkles::id::Id::DEFAULT_GRAPH,
        ];
        tx.insert(ids).unwrap();
        tx.commit().unwrap();
    }

    let exe = std::env::current_exe().expect("current test executable path");
    let spawn_replica =
        |notify_min: u64, apply_batch: usize, kill_stage: Option<&str>, stop_at: Option<u64>| {
            let mut cmd = Command::new(&exe);
            cmd.args([
                "--exact",
                "runtime_tests::replication::r5_replica_subprocess_helper",
                "--nocapture",
            ])
            .env("SPARKLES_R5_PRIMARY_URL", &primary.url)
            .env("SPARKLES_R5_REPLICA_DIR", r_dir.path())
            .env("SPARKLES_R5_NOTIFY_MIN_SEQ", notify_min.to_string())
            .env("SPARKLES_R5_APPLY_BATCH", apply_batch.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            if let Some(stage) = kill_stage {
                cmd.env("SPARKLES_R5_KILL_STAGE", stage);
            } else {
                cmd.env_remove("SPARKLES_R5_KILL_STAGE");
            }
            if let Some(s) = stop_at {
                cmd.env("SPARKLES_R5_STOP_AT_SEQ", s.to_string());
            } else {
                cmd.env_remove("SPARKLES_R5_STOP_AT_SEQ");
            }
            let mut child = cmd.spawn().expect("spawn replica subprocess");
            let stdout = child.stdout.take().expect("piped stdout");
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            std::thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    let _ = tx.send(line);
                }
            });
            (ChildGuard::new(child), rx)
        };

    let parse_boundary = |line: &str, expected_stage: &str| -> Option<(u64, u64)> {
        let rest = line.strip_prefix("APPLY_BOUNDARY:")?;
        let mut parts = rest.split(':');
        let stage = parts.next()?;
        if stage != expected_stage {
            return None;
        }
        let base = parts.next()?.parse::<u64>().ok()?;
        let end = parts.next()?.parse::<u64>().ok()?;
        Some((base, end))
    };

    // Start replica subprocess 1 (configured to park at `after-pending-batch`) and wait for commit 1.
    let (mut child1, mut rx1) = spawn_replica(150, 16, Some("after-pending-batch"), None);
    let url1 = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(line) = rx1.recv().await {
            if let Some(u) = line.strip_prefix("READY:") {
                return u.to_string();
            }
        }
        panic!("replica subprocess 1 exited before READY");
    })
    .await
    .expect("timed out waiting for subprocess 1 READY");
    wait_for_replica_seq(&client, &url1, "ds", 1).await;

    // Spawn 4 concurrent single-quad writers producing commits 2..=5000 while pacing around
    // the two kill milestones so both SIGKILLs land during live streaming writes.
    // `abort_writers` is armed in a drop guard so any failure/timeout releases the writers.
    let next_idx = Arc::new(AtomicU64::new(2));
    let kills_done = Arc::new(AtomicUsize::new(0));
    let abort_writers = Arc::new(AtomicBool::new(false));
    let _abort_guard = AbortWritersGuard(Arc::clone(&abort_writers));
    let mut writer_handles = Vec::new();
    for _ in 0..4 {
        let ds_c = Arc::clone(&p_ds);
        let idx_c = Arc::clone(&next_idx);
        let kd_c = Arc::clone(&kills_done);
        let abort_c = Arc::clone(&abort_writers);
        writer_handles.push(tokio::task::spawn_blocking(move || {
            loop {
                if abort_c.load(Ordering::SeqCst) {
                    break;
                }
                // Keep writes streaming through both kill windows without finishing all 5000
                // commits before the second SIGKILL fires.
                let cur = idx_c.load(Ordering::Relaxed);
                let kd = kd_c.load(Ordering::SeqCst);
                if (kd == 0 && cur > 1_800) || (kd == 1 && cur > 3_500) {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let i = idx_c.fetch_add(1, Ordering::Relaxed);
                if i > TOTAL_COMMITS {
                    break;
                }
                let wopts = sparkles::guard::WriteOptions {
                    message: Some(Arc::from(format!("r5-{i}"))),
                    ..Default::default()
                };
                let mut tx = ds_c
                    .store
                    .write_with(sparkles::commit::CommitKind::Update, wopts);
                let s = oxrdf::Term::NamedNode(
                    oxrdf::NamedNode::new(format!("http://example.org/r5/{i}")).unwrap(),
                );
                let p =
                    oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/p").unwrap());
                let o = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(format!("{i}")));
                let ids = [
                    tx.intern(&s).unwrap(),
                    tx.intern(&p).unwrap(),
                    tx.intern(&o).unwrap(),
                    sparkles::id::Id::DEFAULT_GRAPH,
                ];
                tx.insert(ids).unwrap();
                tx.commit().unwrap();
            }
        }));
    }

    // Kill #1: wait for deterministic `after-pending-batch` durable boundary, then SIGKILL.
    let (base1, end1) = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = rx1.recv().await {
            if let Some(pair) = parse_boundary(&line, "after-pending-batch") {
                return pair;
            }
        }
        panic!("subprocess 1 closed stdout before after-pending-batch APPLY_BOUNDARY");
    })
    .await
    .expect("timed out waiting for kill #1 after-pending-batch APPLY_BOUNDARY");
    assert!((150..TOTAL_COMMITS).contains(&base1));
    assert!(end1 > base1);
    let status1 = child1.kill_and_wait();
    assert!(
        !status1.success(),
        "subprocess 1 must terminate via SIGKILL"
    );

    // Verify on-disk journal & WAL state BEFORE restart: `pending_batch` intent is durable
    // in `replication.json` for `(base1+1)..=end1` while WAL head is still at `base1`.
    {
        let rep1 = sparkles::replication::read_replication_file(&r_ds_dir)
            .expect("read replication.json after kill #1")
            .expect("replication.json must exist after kill #1");
        let pb1 = rep1
            .pending_batch
            .as_ref()
            .expect("kill #1 must leave durable pending_batch intent on disk");
        assert_eq!(pb1.base_seq, base1);
        assert_eq!(pb1.entries.last().map(|e| e.seq), Some(end1));
        assert_eq!(rep1.applied_stream_pos, base1);
        let wal_head1 = sparkles::store::inspect_wal_committed_head(&r_ds_dir)
            .expect("inspect WAL head after kill #1");
        assert_eq!(
            wal_head1, base1,
            "kill #1 must land before WAL write commits the pending batch"
        );
    }
    kills_done.store(1, Ordering::SeqCst);

    // Kill #2: restart replica subprocess on same directory (configured to park at
    // `after-wal-sync`, strictly between WAL fsync and clearing `pending_batch`), then SIGKILL.
    let (mut child2, mut rx2) = spawn_replica(end1 + 150, 16, Some("after-wal-sync"), None);
    let (base2, end2) = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = rx2.recv().await {
            if let Some(pair) = parse_boundary(&line, "after-wal-sync") {
                return pair;
            }
        }
        panic!("subprocess 2 closed stdout before after-wal-sync APPLY_BOUNDARY");
    })
    .await
    .expect("timed out waiting for kill #2 after-wal-sync APPLY_BOUNDARY");
    assert!(((end1 + 150)..TOTAL_COMMITS).contains(&base2));
    assert!(end2 > base2);
    let status2 = child2.kill_and_wait();
    assert!(
        !status2.success(),
        "subprocess 2 must terminate via SIGKILL"
    );

    // Verify on-disk journal & WAL state BEFORE restart: `pending_batch` is STILL present
    // in `replication.json` (`applied_stream_pos == base2`), while `wal.log` ALREADY durably
    // contains committed batch entries up to `end2`.
    {
        let rep2 = sparkles::replication::read_replication_file(&r_ds_dir)
            .expect("read replication.json after kill #2")
            .expect("replication.json must exist after kill #2");
        let pb2 = rep2
            .pending_batch
            .as_ref()
            .expect("kill #2 must leave durable pending_batch uncleared on disk");
        assert_eq!(pb2.base_seq, base2);
        assert_eq!(pb2.entries.last().map(|e| e.seq), Some(end2));
        assert_eq!(rep2.applied_stream_pos, base2);
        let wal_head2 = sparkles::store::inspect_wal_committed_head(&r_ds_dir)
            .expect("inspect WAL head after kill #2");
        assert_eq!(
            wal_head2, end2,
            "kill #2 must land after WAL fsync committed batch end {end2} and before pending_batch clear"
        );
    }
    kills_done.store(2, Ordering::SeqCst);

    for h in writer_handles {
        h.await.unwrap();
    }
    assert_eq!(p_ds.store.head_commit().seq, TOTAL_COMMITS);

    // Final restart: recover from the 2nd SIGKILL and catch up cleanly to commit 5,000.
    let (mut child3, mut rx3) = spawn_replica(0, 256, None, Some(TOTAL_COMMITS));
    tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(line) = rx3.recv().await {
            if line.starts_with("DONE:") {
                return;
            }
        }
        panic!("final replica subprocess exited before DONE");
    })
    .await
    .expect("timed out waiting for final replica catch-up to 5,000 commits");
    let status3 = child3.wait();
    assert!(
        status3.success(),
        "final replica subprocess must exit cleanly"
    );

    // Open the recovered replica store directly and verify all 5,000 commits, digests, and quads.
    let r_store =
        sparkles::store::Store::open(&r_ds_dir, opts).expect("reopen recovered replica store");
    assert_eq!(r_store.head_commit().seq, TOTAL_COMMITS);
    for seq in 1..=TOTAL_COMMITS {
        let pc = p_ds.store.commit(seq).unwrap();
        let rc = r_store.commit(seq).unwrap();
        assert_eq!(rc.seq, pc.seq);
        assert_eq!(rc.inserted, pc.inserted);
        assert_eq!(rc.deleted, pc.deleted);
        assert_eq!(rc.quads, pc.quads);
        let pa = p_ds.store.annotation(seq);
        let ra = r_store.annotation(seq);
        assert!(
            pa.as_ref().and_then(|a| a.digest).is_some(),
            "commit {seq} must carry an F06 digest"
        );
        assert_eq!(ra, pa, "annotation & F06 digest mismatch at commit {seq}");
    }
    let dump_set = |store: &sparkles::store::Store| -> std::collections::BTreeSet<String> {
        let mut buf = Vec::new();
        store.dump_nquads(&mut buf).unwrap();
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    };
    let r_dump = dump_set(&r_store);
    let p_dump = dump_set(&p_ds.store);
    assert_eq!(r_dump.len(), TOTAL_COMMITS as usize);
    assert_eq!(r_dump, p_dump);
}

/// P2-2 / R6: Independent compaction policies on primary and replica produce identical
/// full quad dumps at every intermediate head AND identical full triple sets at every
/// expected shared `at=commit:N` snapshot (including same-count value substitutions).
#[tokio::test]
async fn r6_independent_compaction_policies_match_historical_snapshots() {
    use std::collections::BTreeSet;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let p_opts = StoreOptions {
        history_max_generations: 6,
        ..StoreOptions::default()
    };
    let r_opts = StoreOptions {
        history_max_generations: 4,
        ..StoreOptions::default()
    };

    let primary = TestServer::start(p_dir.path(), p_opts, ReplicationManager::disabled()).await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    primary
        .st
        .get("ds")
        .unwrap()
        .store
        .set_retention(sparkles::history::Retention {
            keep_commits: Some(100),
            ..Default::default()
        })
        .unwrap();

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        r_opts,
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;

    let dump_set = |store: &sparkles::store::Store| -> BTreeSet<String> {
        let mut buf = Vec::new();
        store.dump_nquads(&mut buf).unwrap();
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    };

    let mut expected_snapshots: std::collections::BTreeMap<
        u64,
        BTreeSet<(String, String, String)>,
    > = std::collections::BTreeMap::new();
    let mut cur_triples: BTreeSet<(String, String, String)> = BTreeSet::new();

    let apply_and_record =
        |seq: u64,
         add: (String, String, String),
         del: Option<(String, String, String)>,
         cur: &mut BTreeSet<(String, String, String)>,
         hist: &mut std::collections::BTreeMap<u64, BTreeSet<(String, String, String)>>| {
            if let Some(d) = del {
                assert!(cur.remove(&d));
            }
            assert!(cur.insert(add));
            hist.insert(seq, cur.clone());
        };

    // Commit 1 -> start replica, verify full dump at head 1, and set distinct replica retention.
    {
        let s = "http://example.org/h/1".to_string();
        let p = "http://example.org/p".to_string();
        let o = "v1".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <{s}> <{p}> \"{o}\" }}"),
        )
        .await;
        apply_and_record(
            1,
            (s, p, o),
            None,
            &mut cur_triples,
            &mut expected_snapshots,
        );
    }
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;
    assert_eq!(
        dump_set(&replica.st.get("ds").unwrap().store),
        dump_set(&primary.st.get("ds").unwrap().store),
        "head dump mismatch at head 1"
    );
    replica
        .st
        .get("ds")
        .unwrap()
        .store
        .set_retention(sparkles::history::Retention {
            keep_commits: Some(10),
            ..Default::default()
        })
        .unwrap();

    // Commit 2 -> verify full dump at head 2; Commit 3 -> compact PRIMARY only, verify head 3.
    for i in 2..=3u64 {
        let s = format!("http://example.org/h/{i}");
        let p = "http://example.org/p".to_string();
        let o = format!("v{i}");
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <{s}> <{p}> \"{o}\" }}"),
        )
        .await;
        apply_and_record(
            i,
            (s, p, o),
            None,
            &mut cur_triples,
            &mut expected_snapshots,
        );
        if i == 3 {
            primary.st.get("ds").unwrap().store.compact().unwrap();
        }
        wait_for_replica_seq(&client, &replica.url, "ds", i).await;
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at head {i}"
        );
    }

    // Commit 4 (insert) -> verify head 4; Commit 5 (same-count substitution on h/1) -> verify
    // head 5, then compact REPLICA only.
    {
        let s = "http://example.org/h/4".to_string();
        let p = "http://example.org/p".to_string();
        let o = "v4".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <{s}> <{p}> \"{o}\" }}"),
        )
        .await;
        apply_and_record(
            4,
            (s, p, o),
            None,
            &mut cur_triples,
            &mut expected_snapshots,
        );
        wait_for_replica_seq(&client, &replica.url, "ds", 4).await;
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at head 4"
        );

        let s1 = "http://example.org/h/1".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!(
                "DELETE DATA {{ <{s1}> <http://example.org/p> \"v1\" }} ; INSERT DATA {{ <{s1}> <http://example.org/p> \"v1-updated\" }}"
            ),
        )
        .await;
        apply_and_record(
            5,
            (
                s1.clone(),
                "http://example.org/p".into(),
                "v1-updated".into(),
            ),
            Some((s1, "http://example.org/p".into(), "v1".into())),
            &mut cur_triples,
            &mut expected_snapshots,
        );
        wait_for_replica_seq(&client, &replica.url, "ds", 5).await;
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at head 5"
        );
        replica.st.get("ds").unwrap().store.compact().unwrap();
    }

    // Commit 6 (insert) -> verify head 6; Commit 7 (same-count substitution on h/2) -> compact
    // PRIMARY only, verify head 7.
    {
        let s = "http://example.org/h/6".to_string();
        let p = "http://example.org/p".to_string();
        let o = "v6".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <{s}> <{p}> \"{o}\" }}"),
        )
        .await;
        apply_and_record(
            6,
            (s, p, o),
            None,
            &mut cur_triples,
            &mut expected_snapshots,
        );
        wait_for_replica_seq(&client, &replica.url, "ds", 6).await;
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at head 6"
        );

        let s2 = "http://example.org/h/2".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!(
                "DELETE DATA {{ <{s2}> <http://example.org/p> \"v2\" }} ; INSERT DATA {{ <{s2}> <http://example.org/p> \"v2-updated\" }}"
            ),
        )
        .await;
        apply_and_record(
            7,
            (
                s2.clone(),
                "http://example.org/p".into(),
                "v2-updated".into(),
            ),
            Some((s2, "http://example.org/p".into(), "v2".into())),
            &mut cur_triples,
            &mut expected_snapshots,
        );
        primary.st.get("ds").unwrap().store.compact().unwrap();
        wait_for_replica_seq(&client, &replica.url, "ds", 7).await;
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at head 7"
        );
    }

    // Commit 8 (insert) -> verify head 8; Commit 9 (same-count substitution on h/4) -> compact
    // REPLICA only, verify head 9.
    {
        let s = "http://example.org/h/8".to_string();
        let p = "http://example.org/p".to_string();
        let o = "v8".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <{s}> <{p}> \"{o}\" }}"),
        )
        .await;
        apply_and_record(
            8,
            (s, p, o),
            None,
            &mut cur_triples,
            &mut expected_snapshots,
        );
        wait_for_replica_seq(&client, &replica.url, "ds", 8).await;
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at head 8"
        );

        let s4 = "http://example.org/h/4".to_string();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!(
                "DELETE DATA {{ <{s4}> <http://example.org/p> \"v4\" }} ; INSERT DATA {{ <{s4}> <http://example.org/p> \"v4-updated\" }}"
            ),
        )
        .await;
        apply_and_record(
            9,
            (
                s4.clone(),
                "http://example.org/p".into(),
                "v4-updated".into(),
            ),
            Some((s4, "http://example.org/p".into(), "v4".into())),
            &mut cur_triples,
            &mut expected_snapshots,
        );
        wait_for_replica_seq(&client, &replica.url, "ds", 9).await;
        replica.st.get("ds").unwrap().store.compact().unwrap();
        assert_eq!(
            dump_set(&replica.st.get("ds").unwrap().store),
            dump_set(&primary.st.get("ds").unwrap().store),
            "head dump mismatch at final head 9"
        );
    }

    // Confirm primary and replica actually hold different compacted generation layouts.
    let p_bases: Vec<u64> = primary
        .st
        .get("ds")
        .unwrap()
        .store
        .history()
        .generations
        .iter()
        .map(|g| g.base_seq)
        .collect();
    let r_bases: Vec<u64> = replica
        .st
        .get("ds")
        .unwrap()
        .store
        .history()
        .generations
        .iter()
        .map(|g| g.base_seq)
        .collect();
    assert_ne!(
        p_bases, r_bases,
        "primary and replica must have independently compacted generation layouts"
    );
    assert_eq!(
        p_bases,
        vec![0, 3, 7],
        "primary must retain generations compacted at 0, 3, and 7"
    );
    assert_eq!(
        r_bases,
        vec![0, 5, 9],
        "replica must retain generations compacted at 0, 5, and 9"
    );

    let parse_triples = |v: &J| -> BTreeSet<(String, String, String)> {
        v["results"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["s"]["value"].as_str().unwrap().to_string(),
                    row["p"]["value"].as_str().unwrap().to_string(),
                    row["o"]["value"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };

    // Every single commit 1..=9 MUST return 200 on BOTH primary and replica with identical
    // full triple contents matching ground truth (no skipping early commits 1 or 2; P2-4).
    for n in 1..=9u64 {
        let q = "SELECT+%3Fs+%3Fp+%3Fo+WHERE+%7B+%3Fs+%3Fp+%3Fo+%7D+ORDER+BY+%3Fs+%3Fp+%3Fo";
        let p_resp = client
            .get(format!("{}/ds/query?at=commit:{n}&query={q}", primary.url))
            .header("accept", "application/sparql-results+json")
            .send()
            .await
            .unwrap();
        assert_eq!(
            p_resp.status(),
            200,
            "primary must serve retained snapshot at=commit:{n}"
        );
        let r_resp = client
            .get(format!("{}/ds/query?at=commit:{n}&query={q}", replica.url))
            .header("accept", "application/sparql-results+json")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_resp.status(),
            200,
            "replica must serve retained snapshot at=commit:{n}"
        );
        let p_triples = parse_triples(&resp_json(p_resp).await);
        let r_triples = parse_triples(&resp_json(r_resp).await);
        assert_eq!(
            r_triples, p_triples,
            "at=commit:{n} triple contents mismatch between primary and replica"
        );
        assert_eq!(
            r_triples, expected_snapshots[&n],
            "at=commit:{n} triple contents mismatch against ground truth"
        );
    }
}

/// P2-2 / R16: With `P` taking real sustained writes while `R` is paused (zero manual
/// `note_contact` injection), `R`'s paused loop observes real `primaryHead`, `lagCommits`,
/// `lagMs`, `/api/v1/datasets/ds/ready` (`503`), and Prometheus `sparkles_replication_lag_commits` /
/// `sparkles_replication_lag_seconds`. Resuming triggers real unpaused `max_lag_commits`
/// `503` while catching up, then drains back to `0` lag and `200` readiness.
#[tokio::test]
async fn r16_sustained_write_pause_lag_drains_and_recovers_readiness() {
    const PAUSED_WRITES: u64 = 2_000;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary.url);
    spec.max_lag_commits = Some(10);
    spec.apply_batch = 256;
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    let extract_metric = |body: &str, name: &str| -> Option<f64> {
        body.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?;
            rest.trim().parse::<f64>().ok()
        })
    };

    // Caught up -> ready 200 and metric lag == 0.
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let m0 = client
        .get(format!("{}/$/metrics", replica.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        extract_metric(&m0, "sparkles_replication_lag_commits{dataset=\"ds\"}"),
        Some(0.0)
    );

    // Pause follower and write 2,000 real commits at ~200 commits/sec across 10 seconds (R16).
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let pause_start = std::time::Instant::now();
    let next_write = Arc::new(std::sync::atomic::AtomicU64::new(2));
    let mut write_tasks = Vec::new();
    for _ in 0..2 {
        let writer_ds = Arc::clone(&p_ds);
        let counter = Arc::clone(&next_write);
        write_tasks.push(tokio::task::spawn_blocking(move || {
            loop {
                let i = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i > 1 + PAUSED_WRITES {
                    break;
                }
                let mut tx = writer_ds.store.write();
                let s = oxrdf::Term::NamedNode(
                    oxrdf::NamedNode::new(format!("http://example.org/r16/{i}")).unwrap(),
                );
                let p =
                    oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/p").unwrap());
                let o = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(format!("{i}")));
                let ids = [
                    tx.intern(&s).unwrap(),
                    tx.intern(&p).unwrap(),
                    tx.intern(&o).unwrap(),
                    sparkles::id::Id::DEFAULT_GRAPH,
                ];
                tx.insert(ids).unwrap();
                tx.commit().unwrap();
                // Pace to ~200 commits/sec so 2,000 commits span ~10 seconds.
                let target_elapsed = Duration::from_millis((i - 1) * 5);
                if let Some(rem) = target_elapsed.checked_sub(pause_start.elapsed()) {
                    std::thread::sleep(rem);
                }
            }
        }));
    }
    for task in write_tasks {
        task.await.unwrap();
    }

    // Wait for the paused follower's real status probe to observe primary head 2,001 and
    // ~10s of real elapsed lag (no manual injection!).
    let mut paused_status = json!({});
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["lagCommits"].as_u64().unwrap_or(0) >= PAUSED_WRITES
            && st["lagMs"].as_u64().unwrap_or(0) >= 9_000
        {
            paused_status = st;
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "paused follower failed to observe real lag of {PAUSED_WRITES} commits and >=9000ms; last status: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(paused_status["state"], "paused");
    assert_eq!(paused_status["applied"], 1);
    assert_eq!(paused_status["primaryHead"], 1 + PAUSED_WRITES);
    assert_eq!(paused_status["lagCommits"], PAUSED_WRITES);
    let lag_ms = paused_status["lagMs"].as_u64().unwrap_or(0);
    assert!(
        lag_ms >= 9_000,
        "expected real paused lagMs >= 9000ms over 10s of writes, got {lag_ms}ms"
    );

    // Readiness is 503 while paused, and Prometheus lag gauges match real observed lag.
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    let m_paused = client
        .get(format!("{}/$/metrics", replica.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        extract_metric(
            &m_paused,
            "sparkles_replication_lag_commits{dataset=\"ds\"}"
        ),
        Some(PAUSED_WRITES as f64)
    );
    let metric_lag_secs = extract_metric(
        &m_paused,
        "sparkles_replication_lag_seconds{dataset=\"ds\"}",
    )
    .expect("sparkles_replication_lag_seconds must be exported while paused");
    assert!(
        metric_lag_secs >= 9.0,
        "expected sparkles_replication_lag_seconds >= 9.0s, got {metric_lag_secs}"
    );

    // Install a one-shot panic-safe barrier on the first unpaused `apply-batch` so we also
    // verify `max_lag_commits` triggers 503 during real unpaused `catching-up` (zero manual injection).
    let fh = replica.st.replication.follower("ds").unwrap();
    let fh_cleanup = Arc::clone(&fh);
    let mut barrier = TestBarrier::new(move || {
        *fh_cleanup.blocking_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *fh.blocking_hook.lock() = Some(Arc::new(move |phase: &str| {
        if phase != "apply-batch" {
            return;
        }
        TestBarrier::park_once(&gate_hook);
    }));

    // Resume follower -> enters real CatchingUp with lag 2,000 > max_lag_commits (10).
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/resume",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    barrier
        .expect_arrived(Duration::from_secs(15), "R16 apply-batch catch-up barrier")
        .await;

    // While unpaused and catching up with real lag > 10, `/api/v1/datasets/ds/ready` MUST return 503
    // specifically because of the `max_lag_commits` threshold (not because it is paused).
    let replica_ds = replica.st.get("ds").unwrap();
    let (is_ready_mid, reason_mid) = fh.is_ready(
        Some(replica_ds.store.dataset_id()),
        replica_ds.store.head_commit().seq,
    );
    assert!(!is_ready_mid);
    assert!(
        reason_mid
            .as_deref()
            .unwrap_or("")
            .contains("exceeds limit 10"),
        "expected lag-limit non-ready reason during real catch-up, got: {reason_mid:?}"
    );
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Release the barrier and let catch-up finish.
    barrier.release();

    let st_done = wait_for_replica_seq(&client, &replica.url, "ds", 1 + PAUSED_WRITES).await;
    assert_eq!(st_done["lagCommits"], 0);
    assert_eq!(st_done["lagMs"], 0);
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let m_done = client
        .get(format!("{}/$/metrics", replica.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        extract_metric(&m_done, "sparkles_replication_lag_commits{dataset=\"ds\"}"),
        Some(0.0)
    );
    assert_eq!(
        extract_metric(&m_done, "sparkles_replication_lag_seconds{dataset=\"ds\"}"),
        Some(0.0)
    );
}

/// P2-6: Reseed failure DURING cutover (after capture download succeeds and active follower
/// drains) cleans up staging, restores the live follower, and replicates subsequent commits.
#[tokio::test]
async fn reseed_cutover_failure_restores_follower_and_cleans_staging() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Hold a conflicting restore reservation on `ds` so capture download succeeds, follower
    // drains, and `replace_staged_in_place` fails DURING cutover!
    let blocker = replica
        .st
        .reserve_restore("ds", "test-cutover-blocker")
        .unwrap();
    let resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/reseed",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 500);
    drop(blocker);

    // No `.seed-*` staging directories may remain under `databases/`.
    let leftovers: Vec<_> = std::fs::read_dir(r_dir.path().join("databases"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".seed-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "failed cutover reseed must clean up .seed-* staging dir: {leftovers:?}"
    );

    // Follower must have been restored automatically and replicate commit 2 without restart.
    assert!(replica.st.replication.follower("ds").is_some());
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/c2> <http://example.org/p> \"after-cutover-fail\" }",
    )
    .await;
    let st = wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    assert_eq!(st["applied"], 2);
}

/// P1-2: An in-flight cascade `/commits` worker held after constructing an envelope from old
/// history must be fenced when a same-head adoption replaces history and installs a new cut
/// hash. Releasing the worker must NOT return stale envelopes or overwrite the persisted cut
/// hash, and the next downstream `/commits` envelope must chain from the new cut hash.
#[tokio::test]
async fn cascade_inflight_commits_fenced_against_same_head_adoption() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let stage_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    // Bootstrap replica from primary at commit 0 so both share the exact same dataset UUID
    // and `catalog.json` registration, then pause the follower and create divergent commits 1..=2.
    let r_ds_dir = r_dir.path().join("databases").join("ds");
    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Write commits 1..=2 on primary with primary quads, and divergent commits 1..=2 on replica.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"primary-1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"primary-2\" }",
    )
    .await;
    let new_hash_2 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 2).unwrap();

    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store.set_role(Role::Primary).unwrap();
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"old-1\" }",
    )
    .await;
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/s2> <http://example.org/p> \"old-2\" }",
    )
    .await;
    r_store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: primary.url.clone(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // Hold the cascade `/commits?after=0` worker right AFTER it constructs the old envelope
    // for commit 2 and BEFORE it publishes to `record_hashes`.
    let rep_cleanup = Arc::clone(&replica.st.replication);
    let mut barrier = TestBarrier::new(move || {
        *rep_cleanup.commits_before_cache_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *replica.st.replication.commits_before_cache_hook.lock() =
        Some(Arc::new(move |ds: &str, seq: u64| {
            if ds != "ds" || seq != 2 {
                return;
            }
            TestBarrier::park_once(&gate_hook);
        }));

    // Fire the downstream cascade request in the background and wait until it hits commit 2.
    let cascade_client = client.clone();
    let cascade_url = format!(
        "{}/api/v1/datasets/ds/replication/commits?after=0&datasetId={}",
        replica.url,
        r_store.dataset_id()
    );
    let inflight =
        tokio::spawn(async move { cascade_client.get(cascade_url).send().await.unwrap() });
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "commits_before_cache_hook at commit 2",
        )
        .await;

    // While the cascade response is paused after constructing old envelope 2, complete a
    // same-head adoption of primary's verified capture at head 2 (`new_hash_2`).
    {
        let cap2 = p_store.replication_capture("cut2").unwrap();
        for f in &cap2.files {
            let out = stage_dir.path().join(&f.path);
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            let mut buf = vec![0u8; f.len as usize];
            if !buf.is_empty() {
                let mut off = 0usize;
                while off < buf.len() {
                    let n = f.read_at(off as u64, &mut buf[off..]).unwrap();
                    assert!(n > 0);
                    off += n;
                }
            }
            std::fs::write(&out, &buf).unwrap();
        }
        r_store
            .adopt_generation_with_cut(stage_dir.path(), Some(2), Some(new_hash_2))
            .unwrap();
    }

    // Release the paused cascade worker and verify it is rejected rather than polluting cache.
    barrier.release();
    let stale_resp = inflight.await.unwrap();
    assert_eq!(
        stale_resp.status(),
        503,
        "in-flight cascade response built before same-head cutover must be aborted"
    );
    let stale_body = resp_json(stale_resp).await;
    assert_eq!(stale_body["code"], "history-superseded");

    // Verify the persisted cut hash in memory AND on disk still equals `new_hash_2`.
    assert_eq!(
        r_store.canonical_record_hash(2).unwrap(),
        Some(new_hash_2),
        "live canonical hash at cut must remain new_hash_2"
    );
    let on_disk_rep = sparkles::replication::read_replication_file(&r_ds_dir)
        .unwrap()
        .unwrap();
    assert_eq!(
        on_disk_rep.hash_at(2).unwrap(),
        Some(new_hash_2),
        "persisted replication.json must retain new_hash_2 at the replacement cut"
    );

    // Write commit 3 on primary, replicate it onto replica, and verify the next downstream
    // cascade envelope for commit 3 chains `parent_hash == new_hash_2`!
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s3> <http://example.org/p> \"primary-3\" }",
    )
    .await;
    let p_resp3 = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=2&datasetId={}",
            primary.url,
            p_store.dataset_id()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(p_resp3.status(), 200);
    let p_bytes3 = p_resp3.bytes().await.unwrap();
    let p_envs3 =
        sparkles::replication::read_envelopes(&mut p_bytes3.as_ref(), false, p_store.dataset_id())
            .unwrap();
    assert_eq!(p_envs3.len(), 1);
    assert_eq!(p_envs3[0].parent_record_hash, new_hash_2);
    assert_eq!(r_store.apply_replicated_envelopes(&p_envs3).unwrap(), 3);

    // Fetch commit 3 from the cascading replica (after restart too, to verify durable map).
    drop(r_ds);
    replica.stop().await;
    let replica2 = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let r_ds2 = replica2.st.get("ds").unwrap();
    let r_store2 = &r_ds2.store;
    assert_eq!(
        r_store2.canonical_record_hash(2).unwrap(),
        Some(new_hash_2),
        "reopened store must still resolve cut hash to new_hash_2"
    );
    let next_resp = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=2&datasetId={}",
            replica2.url,
            r_store2.dataset_id()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(next_resp.status(), 200);
    let next_bytes = next_resp.bytes().await.unwrap();
    let next_envs = sparkles::replication::read_envelopes(
        &mut next_bytes.as_ref(),
        false,
        r_store2.dataset_id(),
    )
    .unwrap();
    assert_eq!(next_envs.len(), 1);
    assert_eq!(
        next_envs[0].parent_record_hash, new_hash_2,
        "next downstream cascade envelope must chain from verified cut hash new_hash_2"
    );
    assert_eq!(next_envs[0].record_hash, p_envs3[0].record_hash);
}

/// P2-1: A stale same-UUID status probe while paused must NEVER erase previously validated
/// lag or refresh contact, so resuming into a failing `410` capture path keeps `/api/v1/datasets/ds/ready`
/// at `503` instead of turning green.
#[tokio::test]
async fn paused_stale_status_probe_preserves_validated_lag_and_503_readiness_after_resume() {
    use axum::{Router, routing::get, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    for i in 1..=10u64 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!(
                "INSERT DATA {{ <http://example.org/p21/{i}> <http://example.org/p> \"{i}\" }}"
            ),
        )
        .await;
    }
    let primary_id = primary.st.get("ds").unwrap().store.dataset_id();

    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary.url);
    spec.max_lag_commits = Some(5);
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 10).await;

    // Spin up a mock upstream returning:
    // - `GET /api/v1/datasets/ds/replication`: same UUID, stale `head.seq = 10` (equal to applied head)
    // - `GET /api/v1/datasets/ds/replication/commits`: `410 Gone {"head": 10}`
    // - `POST /api/v1/datasets/ds/replication/captures`: `500` (capture failure)
    let status_hits = Arc::new(AtomicUsize::new(0));
    let gone_hits = Arc::new(AtomicUsize::new(0));
    let s_hits_c = Arc::clone(&status_hits);
    let g_hits_c = Arc::clone(&gone_hits);
    let mock_app = Router::new()
        .route(
            "/api/v1/datasets/ds/replication",
            get(move || {
                let hits = Arc::clone(&s_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(json!({
                            "dataset": "ds",
                            "datasetId": primary_id.to_string(),
                            "role": "primary",
                            "lineage": [],
                            "head": { "seq": 10 },
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/commits",
            get(move || {
                let hits = Arc::clone(&g_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        axum::http::StatusCode::GONE,
                        axum::Json(json!({
                            "error": "history gone",
                            "code": "history-gone",
                            "head": 10,
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/replication/captures",
            post(|| async {
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "capture failed",
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_url = format!("http://{mock_addr}");
    let _mock_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    // Establish validated primary head 50 (lag = 40 > max_lag_commits = 5) and redirect to mock.
    let fh = replica.st.replication.follower("ds").unwrap();
    fh.spec.write().primary = mock_url;
    fh.note_contact(primary_id, 10, 50);
    let contact_before = *fh.last_contact_boottime_ms.lock();
    let lag_since_before = *fh.lag_since_boottime_ms.lock();
    assert!(lag_since_before.is_some());
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Pause follower and wait for at least 2 stale status probes (`head.seq = 10`) to complete.
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for _ in 0..60 {
        if status_hits.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        status_hits.load(Ordering::SeqCst) >= 2,
        "paused follower must have probed the stale status endpoint"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Validated lag (head 50, lag 40) and original lag_since/contact MUST be preserved!
    assert_eq!(*fh.primary_head.lock(), Some(50));
    assert_eq!(*fh.lag_since_boottime_ms.lock(), lag_since_before);
    assert_eq!(*fh.last_contact_boottime_ms.lock(), contact_before);
    let st_paused = resp_json(
        client
            .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_paused["primaryHead"], 50);
    assert_eq!(st_paused["lagCommits"], 40);
    assert!(st_paused["lagMs"].is_u64());
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Resume follower -> immediately check readiness AND wait for >= 2 failing 410+capture rounds.
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/resume",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503,
        "resuming after stale paused status probes must NOT turn readiness green"
    );
    for _ in 0..80 {
        if gone_hits.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone_hits.load(Ordering::SeqCst) >= 2);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // After failing 410 + capture rounds, validated lag & 503 readiness must STILL hold.
    let st_after = resp_json(
        client
            .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_after["primaryHead"], 50);
    assert_eq!(st_after["lagCommits"], 40);
    assert!(st_after["lagMs"].is_u64());
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503,
        "readiness must stay 503 when resumed follower hits 410 and capture fails"
    );
}

fn stage_capture_to_dir(store: &sparkles::store::Store, id: &str, dst: &Path) {
    let cap = store.replication_capture(id).unwrap();
    for f in &cap.files {
        let out = dst.join(&f.path);
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        let mut buf = vec![0u8; f.len as usize];
        if !buf.is_empty() {
            let mut off = 0usize;
            while off < buf.len() {
                let n = f.read_at(off as u64, &mut buf[off..]).unwrap();
                assert!(n > 0);
                off += n;
            }
        }
        std::fs::write(&out, &buf).unwrap();
    }
}

/// P1-1: Pausing a cascade `/commits` handler AFTER its final fenced hash write and
/// `collect_followed_settings` (right at HTTP 200 response publication), completing a
/// same-head replacement, and resuming must reject the stale response with `503
/// history-superseded` rather than serving the old envelope under the same dataset UUID.
#[tokio::test]
async fn cascade_commits_fenced_at_response_publication_boundary() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let stage_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/pub1> <http://example.org/p> \"primary-1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/pub2> <http://example.org/p> \"primary-2\" }",
    )
    .await;
    let new_hash_2 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 2).unwrap();

    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store.set_role(Role::Primary).unwrap();
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/pub1> <http://example.org/p> \"old-1\" }",
    )
    .await;
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/pub2> <http://example.org/p> \"old-2\" }",
    )
    .await;
    r_store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: primary.url.clone(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // Pause AFTER the final fenced hash write and `collect_followed_settings`, right before
    // HTTP 200 publication.
    let rep_cleanup = Arc::clone(&replica.st.replication);
    let mut barrier = TestBarrier::new(move || {
        *rep_cleanup.commits_before_publish_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *replica.st.replication.commits_before_publish_hook.lock() =
        Some(Arc::new(move |ds: &str, last_seq: u64| {
            if ds != "ds" || last_seq != 2 {
                return;
            }
            TestBarrier::park_once(&gate_hook);
        }));

    let cascade_client = client.clone();
    let cascade_url = format!(
        "{}/api/v1/datasets/ds/replication/commits?after=0",
        replica.url
    );
    let inflight =
        tokio::spawn(async move { cascade_client.get(cascade_url).send().await.unwrap() });
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "commits_before_publish_hook at seq 2",
        )
        .await;

    // Complete same-head replacement while the worker is paused right at publication.
    stage_capture_to_dir(p_store, "pub-cut2", stage_dir.path());
    r_store
        .adopt_generation_with_cut(stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();

    barrier.release();
    let stale_resp = inflight.await.unwrap();
    assert_eq!(
        stale_resp.status(),
        503,
        "superseded cascade response paused after hash write and settings collection must be rejected with 503"
    );
    let stale_body = resp_json(stale_resp).await;
    assert_eq!(stale_body["code"], "history-superseded");
    assert_eq!(r_store.canonical_record_hash(2).unwrap(), Some(new_hash_2));
}

/// P1-1 & P2-2: Capture creation interrupted by a same-head replacement BOTH during capture
/// build AND right before `reservation.commit_for_epoch` publication must return `503
/// history-superseded` (never `409` or `201`) and never register an obsolete snapshot.
#[tokio::test]
async fn cascade_capture_fenced_during_build_and_at_publication_boundary() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/cap1> <http://example.org/p> \"primary-1\" }",
    )
    .await;
    let new_hash_1 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 1).unwrap();

    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store.set_role(Role::Primary).unwrap();
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/cap1> <http://example.org/p> \"old-1\" }",
    )
    .await;
    r_store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: primary.url.clone(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // 1. Pause DURING capture build (`capture_build_hook`), replace history, release -> 503 history-superseded.
    {
        let stage1 = TempDir::new().unwrap();
        let rep_cleanup = Arc::clone(&replica.st.replication);
        let mut barrier = TestBarrier::new(move || {
            *rep_cleanup.capture_build_hook.lock() = None;
        });
        let gate_hook = barrier.hook_state();
        *replica.st.replication.capture_build_hook.lock() = Some(Arc::new(move |_id: &str| {
            TestBarrier::park_once(&gate_hook);
        }));

        let c = client.clone();
        let url = format!("{}/api/v1/datasets/ds/replication/captures", replica.url);
        let inflight = tokio::spawn(async move { c.post(url).send().await.unwrap() });
        barrier
            .expect_arrived(Duration::from_secs(10), "capture_build_hook")
            .await;

        stage_capture_to_dir(p_store, "cap-build-cut", stage1.path());
        r_store
            .adopt_generation_with_cut(stage1.path(), Some(1), Some(new_hash_1))
            .unwrap();

        barrier.release();
        let resp = inflight.await.unwrap();
        assert_eq!(
            resp.status(),
            503,
            "capture interrupted mid-build by same-head replacement must return 503 (not 409)"
        );
        let body = resp_json(resp).await;
        assert_eq!(body["code"], "history-superseded");
        assert!(replica.st.replication.list_captures("ds").is_empty());
        assert_eq!(replica.st.replication.prune_and_count_captures("ds"), 0);
    }

    // 2. Pause AFTER manifest construction right before `reservation.commit_for_epoch`,
    //    complete another same-head replacement, release -> 503 history-superseded and NO capture registered.
    {
        let stage2 = TempDir::new().unwrap();
        let captured_id = Arc::new(parking_lot::Mutex::new(None::<String>));
        let captured_id_hook = Arc::clone(&captured_id);
        let rep_cleanup = Arc::clone(&replica.st.replication);
        let mut barrier = TestBarrier::new(move || {
            *rep_cleanup.capture_before_publish_hook.lock() = None;
        });
        let gate_hook = barrier.hook_state();
        *replica.st.replication.capture_before_publish_hook.lock() =
            Some(Arc::new(move |id: &str| {
                *captured_id_hook.lock() = Some(id.to_string());
                TestBarrier::park_once(&gate_hook);
            }));

        let c = client.clone();
        let url = format!("{}/api/v1/datasets/ds/replication/captures", replica.url);
        let inflight = tokio::spawn(async move { c.post(url).send().await.unwrap() });
        barrier
            .expect_arrived(Duration::from_secs(10), "capture_before_publish_hook")
            .await;

        stage_capture_to_dir(p_store, "cap-pub-cut", stage2.path());
        r_store
            .adopt_generation_with_cut(stage2.path(), Some(1), Some(new_hash_1))
            .unwrap();

        barrier.release();
        let resp = inflight.await.unwrap();
        assert_eq!(
            resp.status(),
            503,
            "capture paused between final epoch check and reservation.commit must return 503"
        );
        let body = resp_json(resp).await;
        assert_eq!(body["code"], "history-superseded");
        assert!(
            replica.st.replication.list_captures("ds").is_empty(),
            "obsolete capture must not be registered after same-head replacement"
        );
        assert_eq!(replica.st.replication.prune_and_count_captures("ds"), 0);
        let cid = captured_id.lock().clone();
        if let Some(cid) = cid {
            assert_eq!(
                client
                    .get(format!(
                        "{}/api/v1/datasets/ds/replication/captures/{cid}",
                        replica.url
                    ))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                404
            );
        }
    }
}

/// P1-2: Clean pre-switch rollback during same-head adoption re-enables cascade stream
/// requests (`200 OK`), while an incomplete post-switch cutover (`after-switch`) or a failed
/// rollback keeps the epoch fence permanently closed (`503 history-superseded`) until reopen.
#[tokio::test]
async fn incomplete_cutover_keeps_cascade_fenced_while_clean_rollback_reopens() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/cut1> <http://example.org/p> \"primary-1\" }",
    )
    .await;
    let new_hash_1 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 1).unwrap();

    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store.set_role(Role::Primary).unwrap();
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/cut1> <http://example.org/p> \"old-1\" }",
    )
    .await;
    r_store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: primary.url.clone(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    let r_ds_dir = r_dir.path().join("databases").join("ds");

    // 1. Clean pre-switch rollback: place a directory at `CURRENT.tmp` so `switch_generation`
    //    fails BEFORE touching `CURRENT` (`maybe_switched == false`) and rolls back cleanly.
    {
        let stage_rb = TempDir::new().unwrap();
        stage_capture_to_dir(p_store, "clean-rb", stage_rb.path());
        std::fs::create_dir(r_ds_dir.join("CURRENT.tmp")).unwrap();
        let err = r_store
            .adopt_generation_with_cut(stage_rb.path(), Some(1), Some(new_hash_1))
            .expect_err("CURRENT.tmp directory conflict must abort switch before CURRENT rename");
        assert!(matches!(err, sparkles::error::Error::Io(_)));
        std::fs::remove_dir(r_ds_dir.join("CURRENT.tmp")).unwrap();

        assert!(
            r_store.history_epoch().is_stable(),
            "clean pre-switch rollback must re-enable stable history epoch"
        );
        let ok_resp = client
            .get(format!(
                "{}/api/v1/datasets/ds/replication/commits?after=0",
                replica.url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            ok_resp.status(),
            200,
            "fresh cascade stream request must succeed after clean pre-switch rollback"
        );
    }

    // 2. Pre-switch `after-intent` fault: poisons writer and MUST also fail closed on
    //    cascade `/commits` and `/captures` (`503 history-superseded`, never 200 or 500)
    //    before reopen (P3-1).
    {
        let stage_intent = TempDir::new().unwrap();
        stage_capture_to_dir(p_store, "after-intent-fault", stage_intent.path());
        sparkles::store::set_adopt_crash_point(Some("after-intent"));
        let err = r_store
            .adopt_generation_with_cut(stage_intent.path(), Some(1), Some(new_hash_1))
            .expect_err("injected after-intent fault must fail");
        assert!(matches!(err, sparkles::error::Error::Invalid(_)));
        assert!(
            !r_store.history_epoch().is_stable(),
            "after-intent crash must keep history epoch fenced until reopen"
        );

        let fenced_commits = client
            .get(format!(
                "{}/api/v1/datasets/ds/replication/commits?after=0",
                replica.url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            fenced_commits.status(),
            503,
            "fresh cascade /commits after after-intent fault must return 503"
        );
        assert_eq!(
            resp_json(fenced_commits).await["code"],
            "history-superseded"
        );

        let fenced_capture = client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/captures",
                replica.url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            fenced_capture.status(),
            503,
            "fresh /captures after after-intent fault must return 503 (not 500)"
        );
        assert_eq!(
            resp_json(fenced_capture).await["code"],
            "history-superseded"
        );
    }

    // Reopen recovers from `after-intent` cleanly and serves requests again.
    drop(r_ds);
    replica.stop().await;
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    assert!(r_store.history_epoch().is_stable());
    assert_eq!(
        client
            .get(format!(
                "{}/api/v1/datasets/ds/replication/commits?after=0",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3. Post-switch fault (`after-switch`): `CURRENT` switched and catalog/annotations were
    //    replaced while old snapshot remains published. Fresh cascade `/commits` and `/captures`
    //    requests BEFORE reopen MUST be refused with `503 history-superseded`.
    {
        let stage_fault = TempDir::new().unwrap();
        stage_capture_to_dir(p_store, "post-switch-fault", stage_fault.path());
        sparkles::store::set_adopt_crash_point(Some("after-switch"));
        let err = r_store
            .adopt_generation_with_cut(stage_fault.path(), Some(1), Some(new_hash_1))
            .expect_err("injected after-switch fault must fail");
        assert!(matches!(err, sparkles::error::Error::Invalid(_)));
        assert!(
            !r_store.history_epoch().is_stable(),
            "incomplete cutover after switch must keep history epoch fenced"
        );

        let fenced_commits = client
            .get(format!(
                "{}/api/v1/datasets/ds/replication/commits?after=0",
                replica.url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            fenced_commits.status(),
            503,
            "fresh cascade /commits request must be rejected while store has incomplete cutover"
        );
        assert_eq!(
            resp_json(fenced_commits).await["code"],
            "history-superseded"
        );

        let fenced_capture = client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/captures",
                replica.url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            fenced_capture.status(),
            503,
            "fresh /captures request must be rejected while store has incomplete cutover"
        );
        assert_eq!(
            resp_json(fenced_capture).await["code"],
            "history-superseded"
        );
    }

    // Reopen recovers the post-switch cutover cleanly and serves requests again.
    drop(r_ds);
    replica.stop().await;
    let replica2 = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let ok_after_reopen = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=1",
            replica2.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_after_reopen.status(), 200);

    // 3. Failed rollback (`fail_catalog_writes(true)`): poisons writer and MUST also keep
    //    cascade readers fenced (`503 history-superseded`) before reopen.
    let r_ds2 = replica2.st.get("ds").unwrap();
    let stage_fail_rb = TempDir::new().unwrap();
    stage_capture_to_dir(p_store, "fail-rb", stage_fail_rb.path());
    r_ds2.store.fail_catalog_writes(true);
    let err = r_ds2
        .store
        .adopt_generation_with_cut(stage_fail_rb.path(), Some(1), Some(new_hash_1))
        .expect_err("catalog failure during same-head adoption must fail");
    assert!(matches!(err, sparkles::error::Error::Invalid(_)));
    assert!(!r_ds2.store.history_epoch().is_stable());
    let fenced_after_fail_rb = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=0",
            replica2.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(fenced_after_fail_rb.status(), 503);
    assert_eq!(
        resp_json(fenced_after_fail_rb).await["code"],
        "history-superseded"
    );
}

/// P2-1: A live SIGHUP repoint to a promoted primary whose head is behind the old primary's
/// previously observed head must reset monotonic lag/contact state upon lineage adoption so
/// the caught-up replica reports `lagCommits == 0`, `lagMs == 0`, and `/api/v1/datasets/ds/ready == 200`.
#[tokio::test]
async fn sighup_failover_to_promoted_primary_behind_old_head_recovers_readiness() {
    let p1_dir = TempDir::new().unwrap();
    let r1_dir = TempDir::new().unwrap();
    let r2_dir = TempDir::new().unwrap();
    let client = http_client();

    let p1 = TestServer::start(
        p1_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    p1.st.create("ds", DbType::Persistent).unwrap();
    for i in 1..=10u64 {
        sparql_update(
            &client,
            &p1.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/f/{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }

    // R1 replicates commits 1..=10, then promotes to P2 (new UUID D2 forked at 10) and writes commit 11.
    let mut r1_cfg = ReplicationConfig::default();
    r1_cfg.replicas.push(replica_spec("ds", &p1.url));
    let p2 = TestServer::start(
        r1_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r1_cfg, PeerRoster::empty()),
    )
    .await;
    p2.st.replication.start_background(p2.st.clone());
    wait_for_replica_seq(&client, &p2.url, "ds", 10).await;

    // R2 is configured via a TOML config file with `max_lag_commits = 5` and follows P1 to commit 10.
    let conf_path = r2_dir.path().join("replication.toml");
    std::fs::write(
        &conf_path,
        format!(
            "[[replica]]\ndataset = \"ds\"\nprimary = \"{}\"\nallow_http = true\nwait_seconds = 1\nmax_lag_commits = 5\n",
            p1.url
        ),
    )
    .unwrap();
    let mut r2_spec = replica_spec("ds", &p1.url);
    r2_spec.max_lag_commits = Some(5);
    let r2_cfg = ReplicationConfig {
        config_file: Some(conf_path.clone()),
        replicas: vec![r2_spec],
        ..Default::default()
    };
    let r2 = TestServer::start(
        r2_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r2_cfg, PeerRoster::empty()),
    )
    .await;
    r2.st.replication.start_background(r2.st.clone());
    wait_for_replica_seq(&client, &r2.url, "ds", 10).await;

    // Promote R1 -> P2 (D2, forked at 10) and write commit 11 on P2.
    let prom = client
        .post(format!("{}/api/v1/datasets/ds/replication/promote", p2.url))
        .send()
        .await
        .unwrap();
    assert_eq!(prom.status(), 200);
    let d2_id = resp_json(prom).await["datasetId"]
        .as_str()
        .unwrap()
        .to_string();
    sparql_update(
        &client,
        &p2.url,
        "ds",
        "INSERT DATA { <http://example.org/f/11> <http://example.org/p> \"promoted-11\" }",
    )
    .await;
    assert_eq!(p2.st.get("ds").unwrap().store.head_commit().seq, 11);

    // Pause R2 and advance P1 to head 50 so R2 organically observes primaryHead = 50 (lag 40 > 5).
    assert_eq!(
        client
            .post(format!("{}/api/v1/datasets/ds/replication/pause", r2.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for i in 11..=50u64 {
        sparql_update(
            &client,
            &p1.url,
            "ds",
            &format!(
                "INSERT DATA {{ <http://example.org/p1/{i}> <http://example.org/p> \"{i}\" }}"
            ),
        )
        .await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", r2.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["primaryHead"] == 50 && st["lagCommits"] == 40 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for paused R2 to observe P1 head 50; last status: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Stop P1 and resume R2 -> R2 is live at applied=10, primaryHead=50 (lag 40), unready (503).
    p1.stop().await;
    assert_eq!(
        client
            .post(format!("{}/api/v1/datasets/ds/replication/resume", r2.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r2.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Repoint R2 in place via SIGHUP config reload to promoted P2 (head 11 < old observed 50).
    std::fs::write(
        &conf_path,
        format!(
            "[[replica]]\ndataset = \"ds\"\nprimary = \"{}\"\nallow_http = true\nwait_seconds = 1\nmax_lag_commits = 5\n",
            p2.url
        ),
    )
    .unwrap();
    r2.st.replication.reload_on_sighup(&r2.st).await;
    // The scenario reloads an empty roster. Restore the test transport's peer.
    install_peer(&r2.st);

    // R2 must adopt D2, apply commit 11, clear the old D1 head 50, publish verified contact
    // + `following` state, and become ready (200 OK). Wait for identity + applied commit +
    // `following` state so assertions do not race between blocking apply and async contact
    // publication (P2-3).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let st_done = loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", r2.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["datasetId"] == d2_id
            && st["applied"].as_u64().unwrap_or(0) >= 11
            && st["state"] == "following"
        {
            break st;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for R2 to adopt D2 ({d2_id}), apply commit 11, and enter following; last status: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(st_done["datasetId"], d2_id);
    assert_eq!(st_done["applied"], 11);
    assert_eq!(
        st_done["primaryHead"], 11,
        "after adopting promoted lineage D2, primaryHead must reflect D2 (11), not old D1 (50)"
    );
    assert_eq!(st_done["lagCommits"], 0);
    assert_eq!(st_done["lagMs"], 0);
    assert_eq!(st_done["state"], "following");
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r2.url))
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "caught-up replica after valid SIGHUP failover must report 200 ready"
    );
}

/// P2-2: If same-head cutover completes after `resolve_canonical_hash_for_epoch`'s initial
/// epoch check and before lookup/diff, retiring the old generation so the requested parent
/// commit becomes `HistoryGone`, `/commits` must return retryable `503 history-superseded`
/// rather than `410 history-gone`.
#[tokio::test]
async fn cascade_parent_hash_reconstruction_superseded_returns_503_not_410() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let stage_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Primary writes commits 1 and 2, then compacts at commit 2 so its capture has base 2
    // (commit 1 is NOT reconstructable from the replacement generation).
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/hr1> <http://example.org/p> \"p1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/hr2> <http://example.org/p> \"p2\" }",
    )
    .await;
    let new_hash_2 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 2).unwrap();
    p_store.compact().unwrap();

    // Replica has local commits 1 and 2 in gen-0001 with NO cached hash for commit 1, so
    // `GET /commits?after=1` must enter `resolve_canonical_hash_for_epoch(store, 1, epoch)`.
    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store.set_role(Role::Primary).unwrap();
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/hr1> <http://example.org/p> \"old1\" }",
    )
    .await;
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/hr2> <http://example.org/p> \"old2\" }",
    )
    .await;
    r_store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: primary.url.clone(),
                dataset: "ds".into(),
            },
        })
        .unwrap();
    assert_eq!(r_store.canonical_record_hash(1).unwrap(), None);

    // Pause right after the initial epoch check inside `resolve_canonical_hash_for_epoch`
    // and BEFORE `store.commit(1)` / `store.diff(0, 1)`.
    let rep_cleanup = Arc::clone(&replica.st.replication);
    let mut barrier = TestBarrier::new(move || {
        *rep_cleanup.commits_before_hash_reconstruct_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *replica
        .st
        .replication
        .commits_before_hash_reconstruct_hook
        .lock() = Some(Arc::new(move |ds: &str, seq: u64| {
        if ds != "ds" || seq != 1 {
            return;
        }
        TestBarrier::park_once(&gate_hook);
    }));

    let c = client.clone();
    let url = format!(
        "{}/api/v1/datasets/ds/replication/commits?after=1",
        replica.url
    );
    let inflight = tokio::spawn(async move { c.get(url).send().await.unwrap() });
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "commits_before_hash_reconstruct_hook at seq 1",
        )
        .await;

    // Complete same-head replacement with primary's compacted capture (base 2, head 2),
    // superseding gen-0001 so commit 1 now raises `HistoryGone`.
    stage_capture_to_dir(p_store, "hr-cut2", stage_dir.path());
    r_store
        .adopt_generation_with_cut(stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();

    barrier.release();
    let resp = inflight.await.unwrap();
    assert_eq!(
        resp.status(),
        503,
        "HistoryGone caused by concurrent same-head cutover during parent-hash reconstruction must return 503 (not 410)"
    );
    let body = resp_json(resp).await;
    assert_eq!(body["code"], "history-superseded");
}

/// P1-1 (r6): Blocking on the replication metrics map write lock (e.g. while `/metrics` holds
/// the read lock for an uninitialized dataset entry) must NOT let a superseded cascade `/commits`
/// response escape as HTTP 200 after same-head adoption completes during the lock wait.
#[tokio::test]
async fn cascade_commits_metrics_lock_contention_does_not_bypass_epoch_fence() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let stage_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/ml1> <http://example.org/p> \"primary-1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/ml2> <http://example.org/p> \"primary-2\" }",
    )
    .await;
    let new_hash_2 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 2).unwrap();

    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store.set_role(Role::Primary).unwrap();
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/ml1> <http://example.org/p> \"old-1\" }",
    )
    .await;
    sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/ml2> <http://example.org/p> \"old-2\" }",
    )
    .await;
    r_store
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: primary.url.clone(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // Remove the metrics map entry so `commits` must take the write lock on `per_dataset`.
    replica
        .st
        .replication
        .metrics
        .per_dataset
        .write()
        .remove("ds");

    // Hold `per_dataset.read()` on a dedicated OS thread (simulating `/metrics` rendering).
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let rep_lock = Arc::clone(&replica.st.replication);
    let holder = std::thread::spawn(move || {
        let _read_guard = rep_lock.metrics.per_dataset.read();
        let _ = locked_tx.send(());
        let _ = release_rx.recv();
    });
    locked_rx.recv().unwrap();

    let cascade_client = client.clone();
    let cascade_url = format!(
        "{}/api/v1/datasets/ds/replication/commits?after=0",
        replica.url
    );
    let inflight =
        tokio::spawn(async move { cascade_client.get(cascade_url).send().await.unwrap() });

    // Because `parking_lot::RwLock` is writer-preferring, `try_read()` returns `None` as soon
    // as the `commits` handler queues on `per_dataset.write()`.
    let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while replica
        .st
        .replication
        .metrics
        .per_dataset
        .try_read()
        .is_some()
    {
        assert!(
            tokio::time::Instant::now() < wait_deadline,
            "timed out waiting for commits handler to block on metrics per_dataset write lock"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Complete same-head adoption while `commits` is blocked waiting on the metrics lock.
    stage_capture_to_dir(p_store, "metrics-lock-cut2", stage_dir.path());
    r_store
        .adopt_generation_with_cut(stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();

    // Release `/metrics` read lock and verify `commits` still fences with 503 (never 200).
    let _ = release_tx.send(());
    holder.join().unwrap();

    let resp = inflight.await.unwrap();
    assert_eq!(
        resp.status(),
        503,
        "superseded cascade response delayed on metrics lock must be rejected with 503"
    );
    let body = resp_json(resp).await;
    assert_eq!(body["code"], "history-superseded");
    let bytes_sent = replica
        .st
        .replication
        .metrics
        .per_dataset
        .read()
        .get("ds")
        .map(|m| m.bytes_sent.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(0);
    assert_eq!(
        bytes_sent, 0,
        "superseded 503 response must not increment bytes_sent"
    );
}

/// P2-1 (r6): If `Error::HistoryGone` is observed while `start_epoch` is still valid, and a
/// same-head replacement completes before or during `history_gone_error`'s retention metadata
/// read, `/commits` must return `503 history-superseded` rather than `410 history-gone`.
#[tokio::test]
async fn cascade_history_gone_410_construction_superseded_returns_503_not_410() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let old_stage_dir = TempDir::new().unwrap();
    let new_stage_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Primary writes commits 1 and 2 and compacts at 2 so its capture has base 2, head 2.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/hg1> <http://example.org/p> \"p1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/hg2> <http://example.org/p> \"p2\" }",
    )
    .await;
    let new_hash_2 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 2).unwrap();
    p_store.compact().unwrap();

    // Adopt the compacted capture onto `replica` so `replica` is at head 2 with base 2 and
    // commit 1 is genuinely `HistoryGone` under the matching dataset UUID.
    stage_capture_to_dir(p_store, "initial-base2", old_stage_dir.path());
    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store
        .adopt_generation_with_cut(old_stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();
    assert!(
        matches!(
            sparkles_runtime::replication::primary::resolve_canonical_hash(r_store, 1),
            Err(sparkles::error::Error::HistoryGone(_))
        ),
        "setup requires commit 1 to be genuinely HistoryGone before the request"
    );

    // Pause right after `Error::HistoryGone` is confirmed under a valid `start_epoch` and
    // BEFORE `history_gone_error` reads `store.history()`.
    let rep_cleanup = Arc::clone(&replica.st.replication);
    let mut barrier = TestBarrier::new(move || {
        *rep_cleanup.commits_before_history_gone_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *replica
        .st
        .replication
        .commits_before_history_gone_hook
        .lock() = Some(Arc::new(move |ds: &str, seq: u64| {
        if ds != "ds" || seq != 1 {
            return;
        }
        TestBarrier::park_once(&gate_hook);
    }));

    let c = client.clone();
    let url = format!(
        "{}/api/v1/datasets/ds/replication/commits?after=1",
        replica.url
    );
    let inflight = tokio::spawn(async move { c.get(url).send().await.unwrap() });
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "commits_before_history_gone_hook at seq 1",
        )
        .await;

    // Complete same-head replacement while the handler is paused before reading retention info.
    stage_capture_to_dir(p_store, "hg-cut2", new_stage_dir.path());
    r_store
        .adopt_generation_with_cut(new_stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();

    barrier.release();
    let resp = inflight.await.unwrap();
    assert_eq!(
        resp.status(),
        503,
        "epoch change during 410 history-gone construction must return 503 (not 410)"
    );
    let body = resp_json(resp).await;
    assert_eq!(body["code"], "history-superseded");

    // Without a concurrent epoch change, the same cursor returns 410 history-gone.
    let steady_resp = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=1",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(steady_resp.status(), 410);
    assert_eq!(resp_json(steady_resp).await["code"], "history-gone");
}

/// P2-1 (r7): Even after the blocking worker validates `start_epoch` and hands back a
/// prepared `410 history-gone` across the `spawn_blocking` join, a same-head replacement
/// completing before the async handler publishes the 410 response must convert it into
/// `503 history-superseded` (never `410`).
#[tokio::test]
async fn cascade_history_gone_410_handoff_superseded_returns_503_not_410() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let old_stage_dir = TempDir::new().unwrap();
    let new_stage_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    let p_store = &p_ds.store;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 0).await;
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Primary writes commits 1 and 2 and compacts at 2 so its capture has base 2, head 2.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/hg-handoff1> <http://example.org/p> \"p1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/hg-handoff2> <http://example.org/p> \"p2\" }",
    )
    .await;
    let new_hash_2 =
        sparkles_runtime::replication::primary::resolve_canonical_hash(p_store, 2).unwrap();
    p_store.compact().unwrap();

    // Adopt the compacted capture onto `replica` so `replica` is at head 2 with base 2 and
    // commit 1 is genuinely `HistoryGone` under the matching dataset UUID.
    stage_capture_to_dir(p_store, "initial-handoff-base2", old_stage_dir.path());
    let r_ds = replica.st.get("ds").unwrap();
    let r_store = &r_ds.store;
    r_store
        .adopt_generation_with_cut(old_stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();
    assert!(
        matches!(
            sparkles_runtime::replication::primary::resolve_canonical_hash(r_store, 1),
            Err(sparkles::error::Error::HistoryGone(_))
        ),
        "setup requires commit 1 to be genuinely HistoryGone before the request"
    );

    // Let the blocking worker finish reading retention metadata and validating `start_epoch`,
    // then pause the async handler AFTER the spawn_blocking join and 410 response assembly,
    // right before the final `check_history_epoch(start_epoch)` publication fence.
    let worker_validated_410 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_flag = Arc::clone(&worker_validated_410);
    let rep_cleanup = Arc::clone(&replica.st.replication);
    let mut barrier = TestBarrier::new(move || {
        *rep_cleanup.commits_before_history_gone_hook.lock() = None;
        *rep_cleanup.commits_before_history_gone_publish_hook.lock() = None;
    });
    *replica
        .st
        .replication
        .commits_before_history_gone_hook
        .lock() = Some(Arc::new(move |ds: &str, seq: u64| {
        if ds == "ds" && seq == 1 {
            worker_flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }));
    let gate_hook = barrier.hook_state();
    *replica
        .st
        .replication
        .commits_before_history_gone_publish_hook
        .lock() = Some(Arc::new(move |ds: &str, seq: u64| {
        if ds != "ds" || seq != 1 {
            return;
        }
        TestBarrier::park_once(&gate_hook);
    }));

    let c = client.clone();
    let url = format!(
        "{}/api/v1/datasets/ds/replication/commits?after=1",
        replica.url
    );
    let inflight = tokio::spawn(async move { c.get(url).send().await.unwrap() });
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "commits_before_history_gone_publish_hook at seq 1",
        )
        .await;
    assert!(
        worker_validated_410.load(std::sync::atomic::Ordering::Acquire),
        "blocking worker must have already constructed and epoch-validated the 410 before handoff"
    );

    // Complete same-head replacement after the blocking worker validated `start_epoch` and
    // returned the prepared 410 across the join.
    stage_capture_to_dir(p_store, "hg-handoff-cut2", new_stage_dir.path());
    r_store
        .adopt_generation_with_cut(new_stage_dir.path(), Some(2), Some(new_hash_2))
        .unwrap();

    barrier.release();
    let resp = inflight.await.unwrap();
    assert_eq!(
        resp.status(),
        503,
        "epoch change across 410 spawn_blocking handoff must return 503 (not 410)"
    );
    let body = resp_json(resp).await;
    assert_eq!(body["code"], "history-superseded");

    // Without a concurrent epoch change, the same cursor still returns 410 history-gone.
    let steady_resp = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after=1",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(steady_resp.status(), 410);
    assert_eq!(resp_json(steady_resp).await["code"], "history-gone");
}

/// P2-2 (r6): Immediately after `adopt_lineage` publishes a new dataset UUID (even while the
/// blocking worker is parked before `reset_observations()`, catalog save, and the first
/// verified poll of the new lineage), `/api/v1/datasets/{ds}/ready` must return 503 and `/api/v1/datasets/{ds}/replication`
/// must not expose the previous lineage's verified contact or primaryHead under the new UUID.
#[tokio::test]
async fn readiness_stays_503_after_lineage_uuid_change_before_first_verified_poll() {
    let p1_dir = TempDir::new().unwrap();
    let r1_dir = TempDir::new().unwrap();
    let r2_dir = TempDir::new().unwrap();
    let client = http_client();

    let p1 = TestServer::start(
        p1_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    p1.st.create("ds", DbType::Persistent).unwrap();
    for i in 1..=2u64 {
        sparql_update(
            &client,
            &p1.url,
            "ds",
            &format!(
                "INSERT DATA {{ <http://example.org/lin/{i}> <http://example.org/p> \"{i}\" }}"
            ),
        )
        .await;
    }

    // R1 replicates commits 1..=2, then promotes to P2 (new UUID D2 forked at 2) and writes commit 3.
    let mut r1_cfg = ReplicationConfig::default();
    r1_cfg.replicas.push(replica_spec("ds", &p1.url));
    let p2 = TestServer::start(
        r1_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r1_cfg, PeerRoster::empty()),
    )
    .await;
    p2.st.replication.start_background(p2.st.clone());
    wait_for_replica_seq(&client, &p2.url, "ds", 2).await;

    // R2 follows P1 to commit 2 and reaches 200 ready with fresh verified contact and zero lag.
    let conf_path = r2_dir.path().join("replication.toml");
    std::fs::write(
        &conf_path,
        format!(
            "[[replica]]\ndataset = \"ds\"\nprimary = \"{}\"\nallow_http = true\nwait_seconds = 1\n",
            p1.url
        ),
    )
    .unwrap();
    let r2_cfg = ReplicationConfig {
        config_file: Some(conf_path.clone()),
        replicas: vec![replica_spec("ds", &p1.url)],
        ..Default::default()
    };
    let r2 = TestServer::start(
        r2_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r2_cfg, PeerRoster::empty()),
    )
    .await;
    r2.st.replication.start_background(r2.st.clone());
    let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", r2.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["applied"] == 2 && st["state"] == "following" && st["primaryHead"] == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < ready_deadline,
            "timed out waiting for R2 to reach following on P1; last status: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r2.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Promote R1 -> P2 (D2) and write commit 3 on P2.
    let prom = client
        .post(format!("{}/api/v1/datasets/ds/replication/promote", p2.url))
        .send()
        .await
        .unwrap();
    assert_eq!(prom.status(), 200);
    let d2_id = resp_json(prom).await["datasetId"]
        .as_str()
        .unwrap()
        .to_string();
    sparql_update(
        &client,
        &p2.url,
        "ds",
        "INSERT DATA { <http://example.org/lin/3> <http://example.org/p> \"promoted-3\" }",
    )
    .await;

    // Park R2's blocking worker right AFTER `store.adopt_lineage` publishes D2 and BEFORE
    // `fh.reset_observations()`, catalog save, or any verified poll of D2.
    let fh = r2.st.replication.follower("ds").unwrap();
    let fh_cleanup = Arc::clone(&fh);
    let mut barrier = TestBarrier::new(move || {
        *fh_cleanup.blocking_hook.lock() = None;
    });
    let gate_hook = barrier.hook_state();
    *fh.blocking_hook.lock() = Some(Arc::new(move |phase: &str| {
        if phase != "after-adopt-lineage" {
            return;
        }
        TestBarrier::park_once(&gate_hook);
    }));

    // Repoint R2 in place via SIGHUP to P2 so the same FollowerHandle retains D1's fresh contact.
    std::fs::write(
        &conf_path,
        format!(
            "[[replica]]\ndataset = \"ds\"\nprimary = \"{}\"\nallow_http = true\nwait_seconds = 1\n",
            p2.url
        ),
    )
    .unwrap();
    r2.st.replication.reload_on_sighup(&r2.st).await;
    // The scenario reloads an empty roster. Restore the test transport's peer.
    install_peer(&r2.st);

    barrier
        .expect_arrived(Duration::from_secs(15), "after-adopt-lineage hook")
        .await;

    // While parked: the store already exposes D2, while `fh` has not yet run `reset_observations`.
    assert_eq!(
        r2.st.get("ds").unwrap().store.dataset_id().to_string(),
        d2_id
    );
    let ready_during = client
        .get(format!("{}/api/v1/datasets/ds/ready", r2.url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        ready_during.status(),
        503,
        "replica with newly published UUID D2 must NOT report 200 ready using D1's verified contact"
    );
    let st_during = resp_json(
        client
            .get(format!("{}/api/v1/datasets/ds/replication", r2.url))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_during["datasetId"], d2_id);
    assert_eq!(st_during["state"], "catching-up");
    assert!(
        st_during["primaryHead"].is_null(),
        "status under D2 must not expose D1's primaryHead: {st_during}"
    );
    assert!(
        st_during["lagCommits"].is_null(),
        "status under D2 must not expose D1's lagCommits: {st_during}"
    );
    assert!(
        st_during["lastContactAgeMs"].is_null(),
        "status under D2 must not expose D1's lastContactAgeMs: {st_during}"
    );

    // Release the worker; once R2 completes a verified poll on D2 and applies commit 3, it becomes ready.
    barrier.release();
    let catchup_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let st_done = loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", r2.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["datasetId"] == d2_id && st["applied"] == 3 && st["state"] == "following" {
            break st;
        }
        assert!(
            tokio::time::Instant::now() < catchup_deadline,
            "timed out waiting for R2 to catch up on D2; last status: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(st_done["primaryHead"], 3);
    assert_eq!(st_done["lagCommits"], 0);
    assert_eq!(st_done["lagMs"], 0);
    assert_eq!(
        client
            .get(format!("{}/api/v1/datasets/ds/ready", r2.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

/// P1 regression: managed quiescent (paused and diverged) replicas must refuse `DELETE`
/// and `rename` with `409 Conflict` while a follower is registered, and succeed cleanly
/// once the follower is removed (via demote or promote), leaving no stale follower and
/// keeping `/api/v1/server/ready` healthy.
#[tokio::test]
async fn managed_quiescent_replica_refuses_delete_and_rename_until_follower_removed() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    primary.st.create("ds_p", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v1\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds_p",
        "INSERT DATA { <http://example.org/s> <http://example.org/p> \"p1\" }",
    )
    .await;

    let mut r_cfg = ReplicationConfig::default();
    r_cfg.replicas.push(replica_spec("ds", &primary.url));
    r_cfg.replicas.push(replica_spec("ds_p", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(r_cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;
    wait_for_replica_seq(&client, &replica.url, "ds_p", 1).await;

    // 1. Paused quiescent replica: refuse DELETE and rename with 409 Conflict.
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let del_paused = client
        .delete(format!("{}/$/datasets/ds", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        del_paused.status(),
        409,
        "deleting a paused replica with a registered follower must return 409 Conflict"
    );
    let ren_paused = client
        .patch(format!("{}/api/v1/datasets/ds", replica.url))
        .header("content-type", "application/json")
        .body(json!({ "name": "ds_renamed" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        ren_paused.status(),
        409,
        "renaming a paused replica with a registered follower must return 409 Conflict"
    );
    assert!(replica.st.replication.follower("ds").is_some());
    assert!(matches!(
        replica.st.lookup("ds"),
        sparkles_runtime::state::Lookup::Open(_)
    ));

    // Also refuse renaming another dataset onto a target alias that already has a follower.
    replica.st.create("other", DbType::Persistent).unwrap();
    let ren_onto_follower = client
        .patch(format!("{}/api/v1/datasets/other", replica.url))
        .header("content-type", "application/json")
        .body(json!({ "name": "ds" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        ren_onto_follower.status(),
        409,
        "renaming onto a target with a registered follower must return 409 Conflict"
    );
    assert!(matches!(
        replica.st.lookup("other"),
        sparkles_runtime::state::Lookup::Open(_)
    ));

    // 2. Diverged quiescent replica (waits with no dataset handle): still refuse with 409.
    let fh = replica.st.replication.follower("ds").unwrap();
    *fh.paused.lock() = false;
    fh.set_state(FollowerState::Diverged("test divergence".into()));
    fh.wake.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let del_diverged = client
        .delete(format!("{}/$/datasets/ds", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        del_diverged.status(),
        409,
        "deleting a diverged replica with a registered follower must return 409 Conflict"
    );
    let ren_diverged = client
        .patch(format!("{}/api/v1/datasets/ds", replica.url))
        .header("content-type", "application/json")
        .body(json!({ "name": "ds_renamed" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        ren_diverged.status(),
        409,
        "renaming a diverged replica with a registered follower must return 409 Conflict"
    );
    assert!(replica.st.replication.follower("ds").is_some());

    // 3. Demote removes the follower; rename and delete then succeed cleanly with healthy /$/ready.
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds/replication/demote",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(replica.st.replication.follower("ds").is_none());

    let ren_ok = client
        .patch(format!("{}/api/v1/datasets/ds", replica.url))
        .header("content-type", "application/json")
        .body(json!({ "name": "ds_renamed" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(ren_ok.status(), 200);
    assert!(matches!(
        replica.st.lookup("ds"),
        sparkles_runtime::state::Lookup::Missing
    ));
    assert!(matches!(
        replica.st.lookup("ds_renamed"),
        sparkles_runtime::state::Lookup::Open(_)
    ));
    assert!(replica.st.replication.follower("ds").is_none());
    assert!(replica.st.replication.follower("ds_renamed").is_none());
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let del_ok = client
        .delete(format!("{}/$/datasets/ds_renamed", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(del_ok.status(), 200);
    assert!(matches!(
        replica.st.lookup("ds_renamed"),
        sparkles_runtime::state::Lookup::Missing
    ));
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 4. Promote removes the follower on `ds_p`; delete then succeeds and `/api/v1/server/ready` stays 200.
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds_p/replication/pause",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .delete(format!("{}/$/datasets/ds_p", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        client
            .post(format!(
                "{}/api/v1/datasets/ds_p/replication/promote",
                replica.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(replica.st.replication.follower("ds_p").is_none());
    assert_eq!(
        client
            .delete(format!("{}/$/datasets/ds_p", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(replica.st.replication.follower("ds_p").is_none());
    assert_eq!(
        client
            .get(format!("{}/api/v1/server/ready", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

/// P2 regression: deleting the only dataset after replication counter traffic must drop its
/// named counter series so a subsequent `/$/metrics` scrape cannot resurrect its label or
/// consume the freed named slot before a new dataset is created.
#[tokio::test]
async fn deleted_dataset_replication_metrics_do_not_reappear_or_consume_slot_on_scrape() {
    let dir = TempDir::new().unwrap();
    let client = http_client();
    let srv = TestServer::start_configured(
        dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
        false,
        Some(1),
    )
    .await;

    srv.st.create("alpha", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &srv.url,
        "alpha",
        "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v1\" }",
    )
    .await;
    // Generate real replication counter traffic on `alpha`.
    let commits_resp = client
        .get(format!(
            "{}/api/v1/datasets/alpha/replication/commits?after=0",
            srv.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(commits_resp.status(), 200);

    let before = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        before.contains("sparkles_replication_bytes_total{dataset=\"alpha\",direction=\"out\"}"),
        "expected named replication counter for alpha before delete:\n{before}"
    );

    // Seed retained compaction state for `alpha` (as exists until the next scheduler tick)
    // to verify `/$/metrics` scrapes never re-allocate a deleted name from compaction state.
    srv.st.compaction.seed_test_published("alpha");

    // Delete `alpha`, then scrape `/$/metrics`.
    assert_eq!(
        client
            .delete(format!("{}/$/datasets/alpha", srv.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let after_delete = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !after_delete.contains("dataset=\"alpha\""),
        "scrape must not resurrect deleted dataset label alpha:\n{after_delete}"
    );
    assert_eq!(
        srv.st.metrics.named_dataset_count(),
        0,
        "freed named slot must remain free immediately after scrape before further traffic"
    );
    assert_eq!(
        srv.st.metrics.existing_dataset_label("alpha"),
        sparkles_runtime::obs::OTHER,
        "deleted dataset alpha must not hold a named slot after scrape"
    );

    // Create a new dataset `beta` and record replication traffic; with cap=1 it must get
    // the freed named slot rather than overflowing to `$other`.
    srv.st.create("beta", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &srv.url,
        "beta",
        "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v2\" }",
    )
    .await;
    assert_eq!(
        client
            .get(format!(
                "{}/api/v1/datasets/beta/replication/commits?after=0",
                srv.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let after_beta = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !after_beta.contains("dataset=\"alpha\""),
        "deleted dataset alpha must stay absent:\n{after_beta}"
    );
    assert!(
        after_beta.contains("sparkles_replication_role{dataset=\"beta\",role=\"primary\"} 1"),
        "beta must claim the freed named slot:\n{after_beta}"
    );
    assert!(
        after_beta.contains("sparkles_replication_bytes_total{dataset=\"beta\",direction=\"out\"}"),
        "beta replication counters must appear under beta, not $other:\n{after_beta}"
    );
    assert!(
        !after_beta.contains("sparkles_replication_bytes_total{dataset=\"$other\""),
        "beta must not overflow to $other when alpha's slot was freed:\n{after_beta}"
    );
}

/// P2 regression: with `cap = 1`, recording replication traffic on 1 named + 2 overflow
/// datasets and then deleting the named dataset must keep `$other` replication counters
/// monotonically non-decreasing across scrapes even when an overflow dataset claims the
/// freed named slot.
#[tokio::test]
async fn freeing_named_slot_keeps_other_replication_counters_monotonic() {
    use std::sync::atomic::Ordering;

    let dir = TempDir::new().unwrap();
    let client = http_client();
    let srv = TestServer::start_configured(
        dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
        false,
        Some(1),
    )
    .await;

    srv.st.create("named", DbType::Persistent).unwrap();
    srv.st.create("over1", DbType::Persistent).unwrap();
    srv.st.create("over2", DbType::Persistent).unwrap();

    // Claim the single named slot with `named`, then record overflow traffic on `over1` & `over2`.
    srv.st
        .replication
        .metrics
        .with_dataset(&srv.st.metrics, "named", |m| {
            m.commits_applied.fetch_add(5, Ordering::Relaxed);
            m.bytes_sent.fetch_add(50, Ordering::Relaxed);
        });
    srv.st
        .replication
        .metrics
        .with_dataset(&srv.st.metrics, "over1", |m| {
            m.commits_applied.fetch_add(10, Ordering::Relaxed);
            m.bytes_sent.fetch_add(100, Ordering::Relaxed);
        });
    srv.st
        .replication
        .metrics
        .with_dataset(&srv.st.metrics, "over2", |m| {
            m.commits_applied.fetch_add(20, Ordering::Relaxed);
            m.bytes_sent.fetch_add(200, Ordering::Relaxed);
        });

    let scrape_before = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        scrape_before.contains("sparkles_replication_commits_applied_total{dataset=\"named\"} 5"),
        "missing named counter:\n{scrape_before}"
    );
    assert!(
        scrape_before.contains("sparkles_replication_commits_applied_total{dataset=\"$other\"} 30"),
        "expected $other commits_applied == 30 before delete:\n{scrape_before}"
    );
    assert!(
        scrape_before
            .contains("sparkles_replication_bytes_total{dataset=\"$other\",direction=\"out\"} 300"),
        "expected $other bytes_sent == 300 before delete:\n{scrape_before}"
    );

    // Delete `named` to free the single named slot.
    assert_eq!(
        client
            .delete(format!("{}/$/datasets/named", srv.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        srv.st.metrics.named_dataset_count(),
        0,
        "deleting named must immediately free the single named slot"
    );

    // Scrape the full `/$/metrics` HTTP endpoint immediately after deleting `named` (with
    // retained compaction state for `named` and live overflow datasets `over1` & `over2`).
    // `named` must stay absent, and even though `gauges()` promotes live `over1` into the
    // freed named slot during the full scrape, `$other` replication counters must remain
    // monotonically non-decreasing with the full accumulated `over1 + over2` overflow total.
    srv.st.compaction.seed_test_published("named");
    let scrape_after_delete = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !scrape_after_delete.contains("dataset=\"named\""),
        "deleted dataset named must not reappear in full /$/metrics scrape:\n{scrape_after_delete}"
    );
    assert_eq!(
        srv.st.metrics.existing_dataset_label("over1"),
        "over1",
        "full /$/metrics scrape promotes live overflow dataset over1 into the freed named slot"
    );
    assert_eq!(
        srv.st.metrics.existing_dataset_label("over2"),
        sparkles_runtime::obs::OTHER,
        "over2 must remain in $other while cap=1 is occupied by promoted over1"
    );
    assert!(
        scrape_after_delete
            .contains("sparkles_replication_commits_applied_total{dataset=\"$other\"} 30"),
        "$other commits_applied must stay >= 30 after freeing named slot:\n{scrape_after_delete}"
    );
    assert!(
        scrape_after_delete
            .contains("sparkles_replication_bytes_total{dataset=\"$other\",direction=\"out\"} 300"),
        "$other bytes_sent must stay >= 300 after freeing named slot:\n{scrape_after_delete}"
    );

    // Subsequent replication traffic on promoted `over1` increments `dataset="over1"` while
    // `$other` stays unchanged; subsequent traffic on `over2` increments `$other`.
    srv.st
        .replication
        .metrics
        .with_dataset(&srv.st.metrics, "over1", |m| {
            m.commits_applied.fetch_add(7, Ordering::Relaxed);
        });
    let scrape_after_over1 = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !scrape_after_over1.contains("dataset=\"named\""),
        "deleted dataset named must stay absent:\n{scrape_after_over1}"
    );
    assert!(
        scrape_after_over1
            .contains("sparkles_replication_commits_applied_total{dataset=\"over1\"} 7"),
        "expected promoted over1 named counter == 7:\n{scrape_after_over1}"
    );
    assert!(
        scrape_after_over1
            .contains("sparkles_replication_commits_applied_total{dataset=\"$other\"} 30"),
        "expected $other commits_applied to stay 30 after recording on promoted over1:\n{scrape_after_over1}"
    );
    assert!(
        scrape_after_over1
            .contains("sparkles_replication_bytes_total{dataset=\"$other\",direction=\"out\"} 300"),
        "expected $other bytes_sent to stay 300 after recording on promoted over1:\n{scrape_after_over1}"
    );

    srv.st
        .replication
        .metrics
        .with_dataset(&srv.st.metrics, "over2", |m| {
            m.commits_applied.fetch_add(4, Ordering::Relaxed);
        });

    let scrape_final = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !scrape_final.contains("dataset=\"named\""),
        "deleted dataset named must stay absent:\n{scrape_final}"
    );
    assert!(
        scrape_final.contains("sparkles_replication_commits_applied_total{dataset=\"over1\"} 7"),
        "expected over1 named counter == 7:\n{scrape_final}"
    );
    assert!(
        scrape_final.contains("sparkles_replication_commits_applied_total{dataset=\"$other\"} 34"),
        "expected $other commits_applied == 34 (monotonic):\n{scrape_final}"
    );
    assert!(
        scrape_final
            .contains("sparkles_replication_bytes_total{dataset=\"$other\",direction=\"out\"} 300"),
        "expected $other bytes_sent == 300 (monotonic):\n{scrape_final}"
    );

    // Deleting the remaining live datasets (even with retained compaction state) and scraping
    // the full `/$/metrics` endpoint must leave the freed named slot unoccupied.
    srv.st.compaction.seed_test_published("over1");
    srv.st.compaction.seed_test_published("over2");
    for ds in ["over2", "over1"] {
        assert_eq!(
            client
                .delete(format!("{}/$/datasets/{ds}", srv.url))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
    let scrape_empty = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !scrape_empty.contains("dataset=\"named\"")
            && !scrape_empty.contains("dataset=\"over2\"")
            && !scrape_empty.contains("dataset=\"over1\""),
        "deleted datasets must stay absent after full /$/metrics scrape:\n{scrape_empty}"
    );
    assert_eq!(
        srv.st.metrics.named_dataset_count(),
        0,
        "freed named slot must remain free immediately after full /$/metrics scrape with no live datasets"
    );
}

/// P2 regression: invalid and `$`-prefixed follower aliases must be rejected before
/// registering a follower (HTTP `follow`, CLI/TOML config) and must never bypass the
/// dataset label cap in `/$/metrics`.
#[tokio::test]
async fn follow_rejects_invalid_and_dollar_prefixed_aliases_before_registering() {
    let dir = TempDir::new().unwrap();
    let client = http_client();
    let srv = TestServer::start_configured(
        dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
        true,
        Some(1),
    )
    .await;

    for bad in ["$bad", "$", ".hidden", "ui"] {
        let resp = client
            .post(format!(
                "{}/api/v1/datasets/{bad}/replication/follow",
                srv.url
            ))
            .header("content-type", "application/json")
            .body(
                json!({
                    "primary": "http://127.0.0.1:9",
                    "allowHttp": true,
                })
                .to_string(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            400,
            "POST /api/v1/datasets/{bad}/replication/follow must be rejected with 400 Bad Request"
        );
        assert!(
            srv.st.replication.follower(bad).is_none(),
            "rejected alias '{bad}' must not register a follower"
        );
    }

    // CLI `--replicate` and TOML config loading must also reject `$`-prefixed local aliases.
    let cli_err =
        ReplicationConfig::from_cli(&sparkles_runtime::replication::config::ReplicationCliArgs {
            replica_of: Some("http://127.0.0.1:9".into()),
            replicate: vec!["$bad=ds".into()],
            ..Default::default()
        });
    assert!(
        cli_err.is_err(),
        "--replicate $bad=ds must be rejected by config validation"
    );

    let toml_path = dir.path().join("bad-replication.toml");
    std::fs::write(
        &toml_path,
        "[[replica]]\ndataset = \"$bad\"\nprimary = \"http://127.0.0.1:9\"\nallow_http = true\n",
    )
    .unwrap();
    let toml_err = sparkles_runtime::replication::config::load_toml_config(&toml_path);
    assert!(
        toml_err.is_err(),
        "TOML [[replica]] with dataset = \"$bad\" must be rejected"
    );

    // Defensive check: even if a `$`-prefixed entry were somehow present in metrics or
    // followers, `render_metrics` must fold it into `$other` and never emit `dataset="$bad"`.
    srv.st.replication.metrics.per_dataset.write().insert(
        "$bad".into(),
        Arc::new(sparkles_runtime::replication::DatasetMetrics::default()),
    );
    srv.st.replication.followers.write().insert(
        "$bad".into(),
        sparkles_runtime::replication::FollowerHandle::new(
            "$bad".into(),
            ReplicaSpec::from_primary_url("$bad".into(), "http://127.0.0.1:9".into()),
            FollowerState::Bootstrapping,
        ),
    );
    let m = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !m.contains("dataset=\"$bad\""),
        "metrics output must never emit a $-prefixed dataset label:\n{m}"
    );
    assert!(
        m.contains("sparkles_replication_role{dataset=\"$other\",role=\"replica\"} 1"),
        "defensive $-prefixed follower gauge must fold into $other:\n{m}"
    );
    assert!(
        m.contains("sparkles_replication_commits_applied_total{dataset=\"$other\"} 0"),
        "defensive $-prefixed counter must fold into $other:\n{m}"
    );
    srv.st.replication.followers.write().remove("$bad");

    // Valid bootstrapping aliases must still respect the `cap = 1` dataset label limit.
    for alias in ["boot1", "boot2"] {
        let resp = client
            .post(format!(
                "{}/api/v1/datasets/{alias}/replication/follow",
                srv.url
            ))
            .header("content-type", "application/json")
            .body(
                json!({
                    "primary": "http://127.0.0.1:9",
                    "allowHttp": true,
                })
                .to_string(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }
    let m_boot = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        m_boot.contains("sparkles_replication_role{dataset=\"boot1\",role=\"replica\"} 1"),
        "first bootstrapping alias should claim the single named slot:\n{m_boot}"
    );
    assert!(
        !m_boot.contains("dataset=\"boot2\""),
        "second bootstrapping alias must overflow to $other under cap=1:\n{m_boot}"
    );
    assert!(
        m_boot.contains("sparkles_replication_role{dataset=\"$other\",role=\"replica\"} 1"),
        "second bootstrapping alias must appear under $other:\n{m_boot}"
    );
}

/// P1 regression: with a 1-thread Tokio blocking pool, concurrent `DELETE /$/datasets/{ds}`
/// and `POST /api/v1/datasets/{ds}` requests arriving while a replication role transition
/// (`promote` with catch-up wait) holds the dataset's role lock and still needs to dispatch
/// blocking work must return `409 Conflict` immediately rather than exhausting the blocking
/// pool and deadlocking the role transition. Direct contended calls on a `current_thread`
/// async runtime must also return `Conflict` without panicking.
#[test]
fn catalog_delete_and_rename_do_not_exhaust_blocking_pool_during_role_transition() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let p_dir = TempDir::new().unwrap();
        let r_dir = TempDir::new().unwrap();
        let client = http_client();

        let primary = TestServer::start(
            p_dir.path(),
            StoreOptions::default(),
            ReplicationManager::disabled(),
        )
        .await;
        primary.st.create("ds", DbType::Persistent).unwrap();
        sparql_update(
            &client,
            &primary.url,
            "ds",
            "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v1\" }",
        )
        .await;

        let mut r_cfg = ReplicationConfig::default();
        r_cfg.replicas.push(replica_spec("ds", &primary.url));
        let replica = TestServer::start(
            r_dir.path(),
            StoreOptions::default(),
            ReplicationManager::new(r_cfg, PeerRoster::empty()),
        )
        .await;
        replica.st.create("other", DbType::Persistent).unwrap();
        replica.st.replication.start_background(replica.st.clone());
        wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

        // Pause the follower, advance the primary by one commit, and record lag=1 so
        // `promote?catchUp=1` holds `role_lock("ds")` across its catch-up loop before
        // dispatching `store.promote()` onto the single-thread blocking pool.
        assert_eq!(
            client
                .post(format!(
                    "{}/api/v1/datasets/ds/replication/pause",
                    replica.url
                ))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        sparql_update(
            &client,
            &primary.url,
            "ds",
            "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v2\" }",
        )
        .await;
        let ds_id = replica.st.get("ds").expect("ds open").store.dataset_id();
        replica
            .st
            .replication
            .follower("ds")
            .expect("follower registered")
            .note_contact(ds_id, 1, 2);

        let promote_client = client.clone();
        let promote_url = format!(
            "{}/api/v1/datasets/ds/replication/promote?catchUp=1",
            replica.url
        );
        let promote_task = tokio::spawn(async move {
            promote_client
                .post(&promote_url)
                .send()
                .await
                .unwrap()
                .status()
        });

        // Wait until `promote` owns `role_lock("ds")`.
        let lock = replica.st.replication.role_lock("ds");
        let wait_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while lock.try_lock().is_ok() {
            assert!(
                std::time::Instant::now() < wait_deadline,
                "timed out waiting for promote to acquire role_lock"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Fire concurrent DELETE and rename requests (both source and target = `ds`) while
        // `promote` holds the role lock and still needs the single blocking thread.
        let del_fut = client
            .delete(format!("{}/$/datasets/ds", replica.url))
            .send();
        let ren_src_fut = client
            .patch(format!("{}/api/v1/datasets/ds", replica.url))
            .header("content-type", "application/json")
            .body(json!({ "name": "ds_renamed" }).to_string())
            .send();
        let ren_dst_fut = client
            .patch(format!("{}/api/v1/datasets/other", replica.url))
            .header("content-type", "application/json")
            .body(json!({ "name": "ds" }).to_string())
            .send();

        let (del_resp, ren_src_resp, ren_dst_resp) =
            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(del_fut, ren_src_fut, ren_dst_fut)
            })
            .await
            .expect("catalog requests must fail fast with 409 instead of blocking the pool");

        for (label, resp) in [
            ("DELETE /$/datasets/ds", del_resp.unwrap()),
            ("POST /api/v1/datasets/ds", ren_src_resp.unwrap()),
            ("POST /api/v1/datasets/other -> ds", ren_dst_resp.unwrap()),
        ] {
            let status = resp.status();
            let body = resp.text().await.unwrap();
            assert_eq!(
                status, 409,
                "{label} must immediately return 409 Conflict during role transition; body: {body}"
            );
            assert!(
                body.contains("replication role transition in progress"),
                "{label} should return retryable role-transition conflict message; body: {body}"
            );
        }

        // All three catalog requests must have failed fast while `promote` is still
        // holding the role lock and before its blocking promotion step completes.
        assert!(
            !promote_task.is_finished(),
            "promote should still be in its catch-up wait when catalog requests fail fast"
        );

        // The role transition must acquire the single blocking thread and finish cleanly.
        let promote_status = tokio::time::timeout(Duration::from_secs(10), promote_task)
            .await
            .expect("promote deadlocked or timed out waiting for the blocking pool")
            .unwrap();
        assert_eq!(promote_status, 200);
        assert!(replica.st.replication.follower("ds").is_none());
        let ds = replica.st.get("ds").expect("ds still open after promote");
        assert!(ds.store.role().is_primary());
    });

    // Also verify direct contended catalog calls on a current-thread Tokio runtime return
    // `Conflict` immediately without panicking.
    let ct_rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    ct_rt.block_on(async {
        let dir = TempDir::new().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.create("ds", DbType::Memory).unwrap();
        st.create("other", DbType::Memory).unwrap();
        let _held = st.replication.role_lock("ds").lock_owned().await;

        let del_err = st.delete("ds").unwrap_err();
        assert!(
            matches!(
                del_err.downcast_ref::<sparkles::Error>(),
                Some(sparkles::Error::Conflict(_))
            ),
            "expected Conflict on contended current-thread delete, got: {del_err:?}"
        );
        let ren_err = st.rename("ds", "ds_new").unwrap_err();
        assert!(
            matches!(
                ren_err.downcast_ref::<sparkles::Error>(),
                Some(sparkles::Error::Conflict(_))
            ),
            "expected Conflict on contended current-thread rename, got: {ren_err:?}"
        );
        let ren_target_err = st.rename("other", "ds").unwrap_err();
        assert!(
            matches!(
                ren_target_err.downcast_ref::<sparkles::Error>(),
                Some(sparkles::Error::Conflict(_))
            ),
            "expected Conflict on contended current-thread rename onto target, got: {ren_target_err:?}"
        );
    });
}

/// P2 regression: an in-flight commit-stream request on a catalog-created memory dataset
/// (whose `DELETE` completes without draining live handles) parked right before counter-handle
/// resolution must not resurrect the deleted dataset's named label or consume the freed named
/// slot at `cap = 1`; instead it records into `$other` so the next dataset claims the slot.
#[tokio::test]
async fn inflight_memory_commit_stream_after_delete_does_not_resurrect_label_or_consume_slot() {
    let dir = TempDir::new().unwrap();
    let client = http_client();
    let srv = TestServer::start_configured(
        dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
        false,
        Some(1),
    )
    .await;

    srv.st.create("alpha", DbType::Memory).unwrap();
    sparql_update(
        &client,
        &srv.url,
        "alpha",
        "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v1\" }",
    )
    .await;

    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered_tx = std::sync::Mutex::new(Some(entered_tx));
    let release_rx = std::sync::Mutex::new(Some(release_rx));
    *srv.st.replication.commits_before_metrics_hook.lock() =
        Some(Arc::new(move |ds: &str, _seq: u64| {
            if ds == "alpha"
                && let Some(tx) = entered_tx.lock().unwrap().take()
                && let Some(rx) = release_rx.lock().unwrap().take()
            {
                let _ = tx.send(());
                let _ = rx.recv();
            }
        }));

    let stream_client = client.clone();
    let stream_url = format!(
        "{}/api/v1/datasets/alpha/replication/commits?after=0",
        srv.url
    );
    let stream_task = tokio::spawn(async move {
        let resp = stream_client.get(&stream_url).send().await.unwrap();
        let status = resp.status();
        let body = resp.bytes().await.unwrap();
        (status, body)
    });

    // Wait until the commit-stream worker has captured `alpha`'s handle and is parked right
    // before counter-handle resolution.
    tokio::task::spawn_blocking(move || {
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("commit stream did not reach commits_before_metrics_hook");
    })
    .await
    .unwrap();

    // Delete memory dataset `alpha` while the commit stream is parked in flight.
    assert_eq!(
        client
            .delete(format!("{}/$/datasets/alpha", srv.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        srv.st.metrics.named_dataset_count(),
        0,
        "delete of alpha must free the single named slot"
    );

    // Release the parked commit stream and wait for it to finish recording and responding.
    release_tx.send(()).unwrap();
    let (stream_status, stream_body) = stream_task.await.unwrap();
    assert_eq!(stream_status, 200);
    assert!(
        !stream_body.is_empty(),
        "expected non-empty commit stream payload"
    );
    *srv.st.replication.commits_before_metrics_hook.lock() = None;

    // Scrape `/$/metrics` immediately before creating any next dataset.
    let after_delete = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !after_delete.contains("dataset=\"alpha\""),
        "in-flight commit stream must not resurrect deleted dataset alpha:\n{after_delete}"
    );
    assert_eq!(
        srv.st.metrics.named_dataset_count(),
        0,
        "freed named slot at cap=1 must remain free after in-flight stream finishes and scrape runs"
    );
    let other_out_bytes: u64 = after_delete
        .lines()
        .find_map(|line| {
            line.strip_prefix(
                "sparkles_replication_bytes_total{dataset=\"$other\",direction=\"out\"} ",
            )
            .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0);
    assert!(
        other_out_bytes >= stream_body.len() as u64,
        "expected in-flight deleted stream bytes ({}) to be recorded in $other, got {other_out_bytes}:\n{after_delete}",
        stream_body.len()
    );

    // Create `beta` and record replication traffic; with cap=1 it must claim the freed slot.
    srv.st.create("beta", DbType::Memory).unwrap();
    sparql_update(
        &client,
        &srv.url,
        "beta",
        "INSERT DATA { <http://example.org/s> <http://example.org/p> \"v2\" }",
    )
    .await;
    assert_eq!(
        client
            .get(format!(
                "{}/api/v1/datasets/beta/replication/commits?after=0",
                srv.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let after_beta = client
        .get(format!("{}/$/metrics", srv.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !after_beta.contains("dataset=\"alpha\""),
        "deleted dataset alpha must stay absent:\n{after_beta}"
    );
    assert!(
        after_beta.contains("sparkles_replication_role{dataset=\"beta\",role=\"primary\"} 1"),
        "beta must claim the freed named slot:\n{after_beta}"
    );
    assert!(
        after_beta.contains("sparkles_replication_bytes_total{dataset=\"beta\",direction=\"out\"}"),
        "beta replication counters must appear under beta, not $other:\n{after_beta}"
    );
}

/// Helper: forwarding proxy in front of `upstream_url` that pauses one `POST .../captures`
/// request behind a `Notify` barrier when armed, so tests can deterministically inject
/// concurrent admin calls while `reseed_dataset` is inside `download_capture_to_dir`.
async fn start_capture_gating_proxy(
    upstream_url: String,
) -> (
    String,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
    tokio::task::JoinHandle<()>,
) {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::Method;
    use axum::response::Response;
    use std::sync::atomic::{AtomicBool, Ordering};

    let armed = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let forward_client = http_client();

    let armed_c = Arc::clone(&armed);
    let entered_c = Arc::clone(&entered);
    let release_c = Arc::clone(&release);
    let app = Router::new().fallback(move |req: Request| {
        let upstream = upstream_url.clone();
        let client = forward_client.clone();
        let armed = Arc::clone(&armed_c);
        let entered = Arc::clone(&entered_c);
        let release = Arc::clone(&release_c);
        async move {
            let method = req.method().clone();
            let path_and_query = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| "/".to_string());
            if method == Method::POST
                && path_and_query.ends_with("/captures")
                && armed.swap(false, Ordering::SeqCst)
            {
                entered.notify_one();
                release.notified().await;
            }
            let headers = req.headers().clone();
            let body_bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let mut rb = client.request(method, format!("{upstream}{path_and_query}"));
            for (k, v) in &headers {
                if k != axum::http::header::HOST && k != axum::http::header::CONTENT_LENGTH {
                    rb = rb.header(k, v);
                }
            }
            if !body_bytes.is_empty() {
                rb = rb.body(body_bytes);
            }
            let resp = rb.send().await.expect("proxy upstream request failed");
            let status = resp.status();
            let resp_headers = resp.headers().clone();
            let resp_bytes = resp.bytes().await.expect("proxy upstream body failed");
            let mut builder = Response::builder().status(status);
            for (k, v) in &resp_headers {
                if k != axum::http::header::TRANSFER_ENCODING
                    && k != axum::http::header::CONTENT_LENGTH
                {
                    builder = builder.header(k, v);
                }
            }
            builder.body(Body::from(resp_bytes)).unwrap()
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), armed, entered, release, handle)
}

/// B5: A follower pause acknowledged before or during a reseed capture download must remain
/// paused after a successful reseed instead of silently resuming and applying new commits.
#[tokio::test]
async fn reseed_preserves_acknowledged_pause_on_success() {
    use std::sync::atomic::Ordering;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b5/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    let (proxy_url, gate_armed, gate_entered, gate_release, proxy_jh) =
        start_capture_gating_proxy(primary.url.clone()).await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &proxy_url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Arm the capture barrier and start reseed; once reseed is inside `download_capture_to_dir`,
    // issue `POST /api/v1/datasets/ds/replication/pause` and verify it is acknowledged.
    gate_armed.store(true, Ordering::SeqCst);
    let reseed_client = client.clone();
    let reseed_url = format!("{}/api/v1/datasets/ds/replication/reseed", replica.url);
    let reseed_task = tokio::spawn(async move { reseed_client.post(reseed_url).send().await });

    tokio::time::timeout(Duration::from_secs(10), gate_entered.notified())
        .await
        .expect("reseed did not reach capture download");

    let pause_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    let pause_body = resp_json(pause_resp).await;
    assert_eq!(pause_body["state"], "paused");

    // Release capture download so reseed completes successfully.
    gate_release.notify_one();
    let reseed_resp = tokio::time::timeout(Duration::from_secs(15), reseed_task)
        .await
        .expect("reseed task timed out")
        .unwrap()
        .unwrap();
    assert_eq!(reseed_resp.status(), 200);
    let reseed_body = resp_json(reseed_resp).await;
    assert_eq!(reseed_body["head"], 1);
    assert_eq!(
        reseed_body["state"], "paused",
        "successful reseed must report preserved paused state: {reseed_body}"
    );

    let fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower must remain registered after successful reseed");
    assert!(
        *fh.paused.lock(),
        "acknowledged pause must be preserved on replacement follower handle"
    );
    assert_eq!(*fh.state.read(), FollowerState::Paused);

    // Commit 2 on primary must NOT be applied while the replica remains paused, while the
    // paused status probe still observes primaryHead == 2.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b5/c2> <http://example.org/p> \"2\" }",
    )
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            st["state"], "paused",
            "follower must stay paused after reseed: {st}"
        );
        assert_eq!(
            st["applied"], 1,
            "paused follower must not apply commit 2 after reseed: {st}"
        );
        if st["primaryHead"] == 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "paused follower did not observe primaryHead=2: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Explicit resume must catch up to commit 2 cleanly.
    let resume_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), 200);
    let resumed = wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    assert_eq!(resumed["applied"], 2);

    proxy_jh.abort();
}

/// B5: A follower pause acknowledged during a reseed capture download must also remain
/// paused when cutover fails and restores the follower.
#[tokio::test]
async fn reseed_cutover_failure_preserves_concurrent_pause() {
    use std::sync::atomic::Ordering;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b5f/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    let (proxy_url, gate_armed, gate_entered, gate_release, proxy_jh) =
        start_capture_gating_proxy(primary.url.clone()).await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &proxy_url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    gate_armed.store(true, Ordering::SeqCst);
    let reseed_client = client.clone();
    let reseed_url = format!("{}/api/v1/datasets/ds/replication/reseed", replica.url);
    let reseed_task = tokio::spawn(async move { reseed_client.post(reseed_url).send().await });

    tokio::time::timeout(Duration::from_secs(10), gate_entered.notified())
        .await
        .expect("reseed did not reach capture download");

    let pause_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), 200);

    // Hold a restore reservation so cutover fails AFTER download completes.
    let blocker = replica
        .st
        .reserve_restore("ds", "test-b5-cutover-blocker")
        .unwrap();

    gate_release.notify_one();
    let reseed_resp = tokio::time::timeout(Duration::from_secs(15), reseed_task)
        .await
        .expect("reseed task timed out")
        .unwrap()
        .unwrap();
    assert_eq!(reseed_resp.status(), 500);
    drop(blocker);

    let fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower must be restored after failed cutover");
    assert!(
        *fh.paused.lock(),
        "concurrent pause acknowledged during download must survive failed reseed cutover"
    );
    assert_eq!(*fh.state.read(), FollowerState::Paused);

    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b5f/c2> <http://example.org/p> \"2\" }",
    )
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let st = resp_json(
            client
                .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st["state"], "paused");
        assert_eq!(st["applied"], 1);
        if st["primaryHead"] == 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "restored paused follower did not observe primaryHead=2: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let resume_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), 200);
    let resumed = wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    assert_eq!(resumed["applied"], 2);

    proxy_jh.abort();
}

/// B5 (round-2 P2-1): A failed reseed cutover must never undo an acknowledged `resume`
/// even if the drained handle still carried a stale `FollowerState::Paused` status while
/// `paused == false`.
#[tokio::test]
async fn reseed_cutover_failure_preserves_acknowledged_resume_despite_stale_paused_state() {
    use std::sync::atomic::Ordering;

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b5r/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    let (proxy_url, gate_armed, gate_entered, gate_release, proxy_jh) =
        start_capture_gating_proxy(primary.url.clone()).await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &proxy_url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    gate_armed.store(true, Ordering::SeqCst);
    let reseed_client = client.clone();
    let reseed_url = format!("{}/api/v1/datasets/ds/replication/reseed", replica.url);
    let reseed_task = tokio::spawn(async move { reseed_client.post(reseed_url).send().await });

    tokio::time::timeout(Duration::from_secs(10), gate_entered.notified())
        .await
        .expect("reseed did not reach capture download");

    // Pause, then resume so `paused == false`, and simulate a stale `FollowerState::Paused`
    // status left on the handle right before `reseed` drains and fails cutover.
    let pause_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    let resume_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), 200);

    let old_fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower must be active during capture download");
    assert!(!*old_fh.paused.lock());
    old_fh.set_state(FollowerState::Paused);

    // Block cutover so `reseed_dataset` enters its failure restoration branch.
    let blocker = replica
        .st
        .reserve_restore("ds", "test-b5-resume-cutover-blocker")
        .unwrap();
    gate_release.notify_one();

    let reseed_resp = tokio::time::timeout(Duration::from_secs(15), reseed_task)
        .await
        .expect("reseed task timed out")
        .unwrap()
        .unwrap();
    assert_eq!(reseed_resp.status(), 500);
    drop(blocker);

    let restored = replica
        .st
        .replication
        .follower("ds")
        .expect("follower must be restored after failed cutover");
    assert!(
        !*restored.paused.lock(),
        "failed reseed must not re-pause an acknowledged resume"
    );
    assert_ne!(
        *restored.state.read(),
        FollowerState::Paused,
        "restored follower must normalize stale Paused state to unpaused"
    );

    // Subsequent primary commits must replicate without another manual resume.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/b5r/c2> <http://example.org/p> \"2\" }",
    )
    .await;
    let caught_up = wait_for_replica_seq(&client, &replica.url, "ds", 2).await;
    assert_eq!(caught_up["applied"], 2);

    proxy_jh.abort();
}

/// Model-check counterexample regression: pausing a diverged follower must preserve the
/// sticky divergence latch so `resume` still returns 409 and a failed `reseed` restores
/// both divergence and pause, while a subsequent successful `reseed` clears divergence
/// and preserves the acknowledged pause.
#[tokio::test]
async fn paused_diverged_follower_preserves_sticky_divergence_across_resume_and_failed_reseed() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/div/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Latch divergence on the follower handle.
    let fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower active");
    fh.set_state(FollowerState::Diverged("model-check divergence".into()));

    // Pause while diverged: pause intent is recorded, but state stays diverged.
    let pause_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    assert!(*fh.paused.lock());
    assert!(fh.is_diverged());

    // Resume MUST still be refused with 409 Conflict ("diverged")!
    let resume_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), 409);
    assert!(fh.is_diverged());

    // Failed reseed while paused+diverged MUST preserve BOTH divergence AND pause.
    let blocker = replica
        .st
        .reserve_restore("ds", "test-sticky-div-reseed-fail")
        .unwrap();
    let failed_reseed = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/reseed",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(failed_reseed.status(), 500);
    drop(blocker);

    let after_fail = replica
        .st
        .replication
        .follower("ds")
        .expect("follower restored after failed reseed");
    assert!(after_fail.is_diverged());
    assert!(*after_fail.paused.lock());
    let resume_after_fail = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_after_fail.status(), 409);

    // Successful reseed clears divergence while preserving the acknowledged pause.
    let ok_reseed = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/reseed",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_reseed.status(), 200);
    let after_ok = replica
        .st
        .replication
        .follower("ds")
        .expect("follower active after reseed");
    assert!(!after_ok.is_diverged());
    assert!(*after_ok.paused.lock());
    assert_eq!(*after_ok.state.read(), FollowerState::Paused);
}

/// P2-5 regression: an already-admitted `apply-batch` that fails with `Diverged` AFTER
/// `admin::pause` has set `paused = true` and while `pause` is draining `work_lock` must
/// latch sticky divergence BEFORE releasing `work_lock`, so `pause` sees `"diverged"` and
/// an immediate external `POST /resume` is refused with `409 Conflict ("diverged")`.
#[tokio::test]
async fn in_flight_apply_divergence_during_pause_drain_latches_and_blocks_resume() {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::Method;
    use axum::response::Response;
    use std::sync::atomic::{AtomicBool, Ordering};

    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p25/c1> <http://example.org/p> \"1\" }",
    )
    .await;

    let primary_ds_id = match primary.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d.store.dataset_id(),
        _ => panic!("expected open primary dataset"),
    };

    // Start a forwarding proxy that re-signs commit-2's envelope with a mismatched
    // `parent_record_hash` (while keeping a valid self `record_hash`) so wire decoding passes
    // and `apply_replicated_envelopes` returns `Error::Diverged` inside `apply-batch`.
    let tamper_armed = Arc::new(AtomicBool::new(false));
    let tamper_armed_c = Arc::clone(&tamper_armed);
    let upstream_url = primary.url.clone();
    let forward_client = http_client();
    let proxy_app = Router::new().fallback(move |req: Request| {
        let upstream = upstream_url.clone();
        let fwd = forward_client.clone();
        let armed = Arc::clone(&tamper_armed_c);
        async move {
            let method = req.method().clone();
            let path_and_query = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| "/".to_string());
            let headers = req.headers().clone();
            let body_bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let mut rb = fwd.request(method.clone(), format!("{upstream}{path_and_query}"));
            for (k, v) in &headers {
                if k != axum::http::header::HOST && k != axum::http::header::CONTENT_LENGTH {
                    rb = rb.header(k, v);
                }
            }
            if !body_bytes.is_empty() {
                rb = rb.body(body_bytes);
            }
            let resp = rb.send().await.expect("proxy upstream request failed");
            let status = resp.status();
            let resp_headers = resp.headers().clone();
            let mut resp_bytes = resp.bytes().await.expect("proxy upstream body failed");

            if method == Method::GET
                && path_and_query.starts_with("/api/v1/datasets/ds/replication/commits")
                && status.is_success()
                && !resp_bytes.is_empty()
                && armed.load(Ordering::SeqCst)
            {
                let is_binary = resp_headers
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("binary"));
                let envs = sparkles::replication::read_envelopes(
                    &resp_bytes[..],
                    is_binary,
                    primary_ds_id,
                )
                .expect("upstream commit stream should decode cleanly");
                if !envs.is_empty() {
                    let mut out = Vec::new();
                    for env in envs {
                        let rewritten = match env.variant {
                            sparkles::replication::EnvelopeVariant::DataCommit(rc) => {
                                sparkles::replication::ReplicationEnvelope::data_commit(
                                    env.dataset_id,
                                    env.stream_pos,
                                    [0xAA; 32],
                                    rc,
                                )
                            }
                            _ => env,
                        };
                        let mut pw = sparkles::patch::PatchWriter::new(&mut out, is_binary);
                        sparkles::replication::write_envelope(&mut pw, &rewritten).unwrap();
                    }
                    resp_bytes = out.into();
                }
            }

            let mut builder = Response::builder().status(status);
            for (k, v) in &resp_headers {
                if k != axum::http::header::TRANSFER_ENCODING
                    && k != axum::http::header::CONTENT_LENGTH
                {
                    builder = builder.header(k, v);
                }
            }
            builder.body(Body::from(resp_bytes)).unwrap()
        }
    });
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    let _proxy_guard = AbortOnDrop(tokio::spawn(async move {
        let _ = axum::serve(listener, proxy_app).await;
    }));

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &proxy_url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Park the follower inside `spawn_blocking` at `apply-batch` (holding `work_lock`),
    // and arm the proxy so commit 2 arrives with a broken `parent_record_hash`.
    // `TestBarrier` guarantees that any assertion failure or timeout clears the hook and
    // unblocks the parked blocking task on unwind before Tokio shuts down.
    let fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower active");
    let fh_cleanup = Arc::clone(&fh);
    let mut barrier = TestBarrier::new(move || {
        *fh_cleanup.blocking_hook.lock() = None;
    });
    let hook_state = barrier.hook_state();
    *fh.blocking_hook.lock() = Some(Arc::new(move |phase| {
        if phase == "apply-batch" {
            TestBarrier::park_once(&hook_state);
        }
    }));
    tamper_armed.store(true, Ordering::SeqCst);

    // Commit 2 on primary: follower decodes the parent-hash-broken envelope and parks in
    // `apply-batch` BEFORE calling `apply_replicated_envelopes`.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p25/c2> <http://example.org/p> \"2\" }",
    )
    .await;
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "follower did not reach apply-batch",
        )
        .await;

    // Initiate `POST /pause`: it sets `paused = true` and `state = Paused` immediately,
    // then blocks on `fh.work_lock.lock().await` waiting for the parked apply!
    let pause_client = client.clone();
    let pause_url = format!("{}/api/v1/datasets/ds/replication/pause", replica.url);
    let pause_task = tokio::spawn(async move { pause_client.post(pause_url).send().await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !*fh.paused.lock() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "pause did not set paused=true while apply-batch was parked"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !pause_task.is_finished(),
        "pause must wait for in-flight apply-batch work_lock before returning"
    );

    // Release the diverging apply-batch! It must latch `Diverged` BEFORE releasing `work_lock`.
    barrier.release();

    let pause_resp = tokio::time::timeout(Duration::from_secs(10), pause_task)
        .await
        .expect("pause task timed out")
        .unwrap()
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    let pause_body = resp_json(pause_resp).await;
    assert_eq!(
        pause_body["state"], "diverged",
        "pause completing after in-flight divergence must report diverged: {pause_body}"
    );
    assert!(*fh.paused.lock());
    assert!(fh.is_diverged());

    // Immediate external `POST /resume` MUST be refused with 409 Conflict ("diverged")!
    let resume_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), 409);
    let resume_body = resp_json(resume_resp).await;
    assert_eq!(resume_body["code"], "diverged");

    // Status endpoint also reports diverged (never masked as paused or catching-up).
    let status_resp = client
        .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), 200);
    let status_body = resp_json(status_resp).await;
    assert_eq!(status_body["state"], "diverged");
}

/// Sol Review r2 P2 regression: with `apply_batch = 1` and two data envelopes delivered in
/// a single primary `/commits` response, `POST /pause` arriving while chunk 1 holds
/// `work_lock` must acknowledge `"paused"` once chunk 1 finishes AND chunk 2 must recheck
/// `paused` under its `work_lock` permit so it does NOT apply while paused, leaving commit 3
/// for the next poll after `POST /resume`.
#[tokio::test]
async fn pause_during_two_envelope_apply_batch_one_stops_before_second_chunk_and_resumes_cleanly() {
    use axum::body::Body;
    use axum::http::{Method, Request, Response};
    use sparkles_runtime::replication::FollowerHandle;
    use std::sync::atomic::Ordering;

    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    let p_dir = tempfile::tempdir().unwrap();
    let r_dir = tempfile::tempdir().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p2chunk/c1> <http://example.org/p> \"1\" }",
    )
    .await;
    let primary_ds_id = match primary.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d.store.dataset_id(),
        _ => panic!("expected open primary dataset"),
    };

    // Transparent proxy that counts how many `/commits` responses carried >= 2 envelopes in
    // one HTTP body, proving commits 2 and 3 arrive in the same decoded response.
    let multi_env_responses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let upstream_url = primary.url.clone();
    let multi_count = Arc::clone(&multi_env_responses);
    let fwd_client = http_client();
    let proxy_app = axum::Router::new().fallback(move |req: Request<Body>| {
        let upstream = upstream_url.clone();
        let fwd = fwd_client.clone();
        let multi = Arc::clone(&multi_count);
        async move {
            let method = req.method().clone();
            let path_and_query = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| "/".to_string());
            let headers = req.headers().clone();
            let body_bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let mut rb = fwd.request(method.clone(), format!("{upstream}{path_and_query}"));
            for (k, v) in &headers {
                if k != axum::http::header::HOST && k != axum::http::header::CONTENT_LENGTH {
                    rb = rb.header(k, v);
                }
            }
            if !body_bytes.is_empty() {
                rb = rb.body(body_bytes);
            }
            let resp = rb.send().await.expect("proxy upstream request failed");
            let status = resp.status();
            let resp_headers = resp.headers().clone();
            let resp_bytes = resp.bytes().await.expect("proxy upstream body failed");

            if method == Method::GET
                && path_and_query.starts_with("/api/v1/datasets/ds/replication/commits")
                && status.is_success()
                && !resp_bytes.is_empty()
            {
                let is_binary = resp_headers
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("binary"));
                let envs = sparkles::replication::read_envelopes(
                    &resp_bytes[..],
                    is_binary,
                    primary_ds_id,
                )
                .expect("upstream commit stream should decode cleanly");
                if envs.len() >= 2 {
                    multi.fetch_add(1, Ordering::SeqCst);
                }
            }

            let mut builder = Response::builder().status(status);
            for (k, v) in &resp_headers {
                if k != axum::http::header::TRANSFER_ENCODING
                    && k != axum::http::header::CONTENT_LENGTH
                {
                    builder = builder.header(k, v);
                }
            }
            builder.body(Body::from(resp_bytes)).unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    let _proxy_guard = AbortOnDrop(tokio::spawn(async move {
        let _ = axum::serve(listener, proxy_app).await;
    }));

    let mut spec = replica_spec("ds", &proxy_url);
    spec.apply_batch = 1;
    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Pause cleanly at seq 1 so commits 2 and 3 accumulate and are returned together in one
    // `/commits` response on resume.
    let p0 = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(p0.status(), 200);

    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p2chunk/c2> <http://example.org/p> \"2\" }",
    )
    .await;
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p2chunk/c3> <http://example.org/p> \"3\" }",
    )
    .await;

    struct ClearHookOnDrop(Arc<FollowerHandle>);
    impl Drop for ClearHookOnDrop {
        fn drop(&mut self) {
            *self.0.blocking_hook.lock() = None;
        }
    }

    let fh = replica
        .st
        .replication
        .follower("ds")
        .expect("follower active");
    let apply_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _clear_hook = ClearHookOnDrop(Arc::clone(&fh));
    let mut barrier = TestBarrier::new(|| {});
    let hook_state = barrier.hook_state();
    let calls_hook = Arc::clone(&apply_calls);
    *fh.blocking_hook.lock() = Some(Arc::new(move |phase| {
        if phase == "apply-batch" {
            calls_hook.fetch_add(1, Ordering::SeqCst);
            TestBarrier::park_once(&hook_state);
        }
    }));

    // Resume: follower fetches commits 2 and 3 in a single HTTP response and parks on chunk 1.
    let r0 = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r0.status(), 200);
    barrier
        .expect_arrived(
            Duration::from_secs(10),
            "follower did not enter apply-batch for chunk 1",
        )
        .await;
    assert!(
        multi_env_responses.load(Ordering::SeqCst) >= 1,
        "expected a single /commits response containing both commits 2 and 3"
    );

    // Queue `POST /pause` on `work_lock` while chunk 1 is parked.
    let pause_client = client.clone();
    let pause_url = format!("{}/api/v1/datasets/ds/replication/pause", replica.url);
    let pause_task = tokio::spawn(async move { pause_client.post(pause_url).send().await });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !*fh.paused.lock() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "pause did not set paused=true while chunk 1 was parked"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !pause_task.is_finished(),
        "pause must wait for chunk 1 work_lock permit before returning"
    );

    // Release chunk 1 (keeping the apply-batch counter hook clear only after barrier.release).
    barrier.release();
    let pause_resp = tokio::time::timeout(Duration::from_secs(10), pause_task)
        .await
        .expect("pause task timed out")
        .unwrap()
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    let pause_body = resp_json(pause_resp).await;
    assert_eq!(pause_body["state"], "paused");

    // Give the follower loop time to try admitting chunk 2 if the per-chunk pause check were
    // missing: it MUST NOT apply commit 3 while paused.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let replica_ds = match replica.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d,
        _ => panic!("expected open replica dataset"),
    };
    assert_eq!(
        replica_ds.store.head_commit().seq,
        2,
        "chunk 2 from the same 2-envelope response must not apply after pause acknowledged"
    );
    assert_eq!(
        apply_calls.load(Ordering::SeqCst),
        1,
        "chunk 2 must not enter apply-batch while paused"
    );
    let status_resp = client
        .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), 200);
    assert_eq!(resp_json(status_resp).await["state"], "paused");

    // Resume again: the unapplied commit 3 must be fetched on the next poll and applied cleanly.
    let r1 = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);
    wait_for_replica_seq(&client, &replica.url, "ds", 3).await;
    assert_eq!(replica_ds.store.head_commit().seq, 3);
}

/// Sol Review r3 P2 regression: during a 410 Gone online catch-up, generation adoption drops
/// its `work_lock` permit before `fetch_and_apply_settings` fetches `/api/v1/datasets/{ds}/settings/replication`.
/// If `POST /pause` runs and acknowledges `"paused"` while that settings GET is parked in flight,
/// releasing the GET must NOT mutate live prefixes or settings while paused; once `POST /resume`
/// runs, the next poll syncs and installs the new settings cleanly.
#[tokio::test]
async fn pause_during_410_catchup_settings_get_keeps_live_settings_unchanged_until_resume() {
    use axum::body::Body;
    use axum::http::{Method, Request, Response, StatusCode};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    struct NotifyOnDrop(Arc<tokio::sync::Notify>);
    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            self.0.notify_waiters();
        }
    }

    let p_dir = tempfile::tempdir().unwrap();
    let r_dir = tempfile::tempdir().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p410/c1> <http://example.org/p> \"1\" }",
    )
    .await;
    let primary_ds = match primary.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d,
        _ => panic!("expected open primary dataset"),
    };

    // Transparent proxy that:
    // 1. Parks the first post-bootstrap `/commits?after=1...` request (proving bootstrap and its
    //    own settings GET have already finished), waits for the test to stage commit 2 + prefix
    //    `after410`, arms `park_settings`, and returns `410 Gone`.
    // 2. Parks the 410 catch-up's `/settings` GET so the single `POST /pause` can drain and
    //    acknowledge before the GET completes.
    // 3. Signals once the follower issues its first paused status probe (`GET /api/v1/datasets/ds/replication`),
    //    which can only occur AFTER the 410 catch-up continuation finishes processing the response.
    let park_first_commits = Arc::new(AtomicBool::new(true));
    let park_settings = Arc::new(AtomicBool::new(false));
    let arm_paused_probe = Arc::new(AtomicBool::new(false));
    let (commits_arrived_tx, commits_arrived_rx) = tokio::sync::oneshot::channel::<()>();
    let commits_arrived_tx = Arc::new(parking_lot::Mutex::new(Some(commits_arrived_tx)));
    let commits_release = Arc::new(tokio::sync::Notify::new());
    let _release_commits_on_drop = NotifyOnDrop(Arc::clone(&commits_release));
    let (settings_arrived_tx, settings_arrived_rx) = tokio::sync::oneshot::channel::<()>();
    let settings_arrived_tx = Arc::new(parking_lot::Mutex::new(Some(settings_arrived_tx)));
    let (paused_probe_tx, paused_probe_rx) = tokio::sync::oneshot::channel::<()>();
    let paused_probe_tx = Arc::new(parking_lot::Mutex::new(Some(paused_probe_tx)));
    let settings_release = Arc::new(tokio::sync::Notify::new());
    let _release_settings_on_drop = NotifyOnDrop(Arc::clone(&settings_release));

    let upstream_url = primary.url.clone();
    let park_commits_c = Arc::clone(&park_first_commits);
    let park_settings_c = Arc::clone(&park_settings);
    let arm_probe_c = Arc::clone(&arm_paused_probe);
    let commits_arrived_c = Arc::clone(&commits_arrived_tx);
    let commits_release_c = Arc::clone(&commits_release);
    let arrived_c = Arc::clone(&settings_arrived_tx);
    let probe_tx_c = Arc::clone(&paused_probe_tx);
    let release_c = Arc::clone(&settings_release);
    let fwd_client = http_client();
    let proxy_app = axum::Router::new().fallback(move |req: Request<Body>| {
        let upstream = upstream_url.clone();
        let fwd = fwd_client.clone();
        let park_commits = Arc::clone(&park_commits_c);
        let park = Arc::clone(&park_settings_c);
        let arm_probe = Arc::clone(&arm_probe_c);
        let commits_arrived = Arc::clone(&commits_arrived_c);
        let commits_release = Arc::clone(&commits_release_c);
        let arrived = Arc::clone(&arrived_c);
        let probe_tx = Arc::clone(&probe_tx_c);
        let release = Arc::clone(&release_c);
        async move {
            let method = req.method().clone();
            let path_and_query = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| "/".to_string());
            let headers = req.headers().clone();
            let body_bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
                .await
                .unwrap_or_default();

            if method == Method::GET
                && path_and_query == "/api/v1/datasets/ds/replication"
                && arm_probe.swap(false, Ordering::SeqCst)
                && let Some(tx) = probe_tx.lock().take()
            {
                let _ = tx.send(());
            }

            if method == Method::GET
                && path_and_query.starts_with("/api/v1/datasets/ds/replication/commits?")
                && path_and_query.contains("after=1")
                && park_commits.swap(false, Ordering::SeqCst)
            {
                if let Some(tx) = commits_arrived.lock().take() {
                    let _ = tx.send(());
                }
                let _ =
                    tokio::time::timeout(Duration::from_secs(10), commits_release.notified()).await;
                // Arm `park_settings` only when injecting the 410 so the bootstrap settings GET
                // can never consume it.
                park.store(true, Ordering::SeqCst);
                return Response::builder()
                    .status(StatusCode::GONE)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"code":"history-gone"}"#))
                    .unwrap();
            }

            if method == Method::GET
                && path_and_query.starts_with("/api/v1/datasets/ds/settings/replication")
                && park.swap(false, Ordering::SeqCst)
            {
                if let Some(tx) = arrived.lock().take() {
                    let _ = tx.send(());
                }
                let _ = tokio::time::timeout(Duration::from_secs(10), release.notified()).await;
            }

            let mut rb = fwd.request(method, format!("{upstream}{path_and_query}"));
            for (k, v) in &headers {
                if k != axum::http::header::HOST && k != axum::http::header::CONTENT_LENGTH {
                    rb = rb.header(k, v);
                }
            }
            if !body_bytes.is_empty() {
                rb = rb.body(body_bytes);
            }
            let resp = rb.send().await.expect("proxy upstream request failed");
            let status = resp.status();
            let resp_headers = resp.headers().clone();
            let resp_bytes = resp.bytes().await.expect("proxy upstream body failed");

            let mut builder = Response::builder().status(status);
            for (k, v) in &resp_headers {
                if k != axum::http::header::TRANSFER_ENCODING
                    && k != axum::http::header::CONTENT_LENGTH
                {
                    builder = builder.header(k, v);
                }
            }
            builder.body(Body::from(resp_bytes)).unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    let _proxy_guard = AbortOnDrop(tokio::spawn(async move {
        let _ = axum::serve(listener, proxy_app).await;
    }));

    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &proxy_url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());

    // Wait for the first post-bootstrap `/commits?after=1` request to park at the proxy:
    // bootstrap and its initial settings GET have both completed before this poll fires.
    tokio::time::timeout(Duration::from_secs(10), commits_arrived_rx)
        .await
        .expect("follower did not reach first post-bootstrap /commits?after=1 poll")
        .unwrap();

    let replica_ds = match replica.st.lookup("ds") {
        sparkles_runtime::state::Lookup::Open(d) => d,
        _ => panic!("expected open replica dataset"),
    };
    assert_eq!(replica_ds.store.head_commit().seq, 1);
    assert!(
        !replica_ds.store.prefixes().contains_key("after410"),
        "prefix after410 must not exist initially"
    );

    // Stage commit 2 + a new followed prefix on the primary while `/commits?after=1` is parked,
    // then release it so the proxy arms `park_settings` and injects `410 Gone`.
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/p410/c2> <http://example.org/p> \"2\" }",
    )
    .await;
    primary_ds
        .store
        .set_prefix("after410", "http://example.org/after410/")
        .unwrap();
    commits_release.notify_waiters();

    // Follower hits 410 Gone, completes `catch_up_via_capture` (seq 2, dropping its `work_lock`
    // permit), and parks inside the 410 catch-up's GET `/settings`.
    tokio::time::timeout(Duration::from_secs(10), settings_arrived_rx)
        .await
        .expect("410 catch-up did not reach GET /settings")
        .unwrap();

    // Pause now: generation adoption already released `work_lock`, so `POST /pause` drains
    // immediately and acknowledges `"paused"` while GET `/settings` is still in flight!
    let pause_resp = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/pause",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), 200);
    assert_eq!(resp_json(pause_resp).await["state"], "paused");

    // Arm the paused-status-probe signal, release GET `/settings`, and wait deterministically
    // for the follower to finish processing the settings response and enter its next paused
    // status probe (`GET /api/v1/datasets/ds/replication`) before checking live prefixes.
    arm_paused_probe.store(true, Ordering::SeqCst);
    settings_release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(10), paused_probe_rx)
        .await
        .expect("follower did not reach next paused status probe after 410 settings GET")
        .unwrap();

    assert_eq!(replica_ds.store.head_commit().seq, 2);
    assert!(
        !replica_ds.store.prefixes().contains_key("after410"),
        "410 catch-up settings GET completing after pause ack must not mutate live prefixes"
    );
    let status_resp = client
        .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), 200);
    assert_eq!(resp_json(status_resp).await["state"], "paused");

    // Resume: the next poll observes the updated settings tag and installs prefix `after410`.
    let r1 = client
        .post(format!(
            "{}/api/v1/datasets/ds/replication/resume",
            replica.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if replica_ds
            .store
            .prefixes()
            .get("after410")
            .map(String::as_str)
            == Some("http://example.org/after410/")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "prefix after410 was not synced after resume"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `/commits` from a nonzero resume position whose parent hash the primary has not cached
/// reconstructs that hash and then emits the batch. Both read `next_bnode` counters with
/// one forward walk of the log each, on the blocking worker, and the response matches the
/// envelopes built from per-commit `commit_next_bnode` lookups byte for byte.
#[tokio::test]
async fn commits_resume_reconstructs_uncached_parent_hash_with_one_wal_walk_per_reader() {
    use sparkles::history::At;
    use sparkles::patch::PatchWriter;
    use sparkles::replication::{ReplicatedCommit, ReplicationEnvelope, write_envelope};
    use sparkles::store::{DiffOptions, next_bnode_stats};

    let p_dir = TempDir::new().unwrap();
    let client = http_client();
    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let sparkles_runtime::state::Lookup::Open(ds) = primary.st.lookup("ds") else {
        panic!("dataset ds is open");
    };
    let store = &ds.store;
    let head: u64 = 300;
    for i in 0..head {
        let mut w = store.write_with(
            sparkles::commit::CommitKind::Update,
            sparkles::guard::WriteOptions::default(),
        );
        let p = w
            .intern(&oxrdf::NamedNode::new_unchecked("http://example.org/p").into())
            .unwrap();
        let o = w
            .intern(&oxrdf::Literal::new_simple_literal(format!("v{i}")).into())
            .unwrap();
        let s = if i % 2 == 0 {
            w.new_bnode()
        } else {
            w.intern(&oxrdf::NamedNode::new_unchecked(format!("http://example.org/s{i}")).into())
                .unwrap()
        };
        w.insert([s, p, o, sparkles::id::Id::DEFAULT_GRAPH])
            .unwrap();
        w.commit().unwrap();
    }
    assert_eq!(store.head_commit().seq, head);

    // The envelopes of every commit, chained from genesis with per-commit lookups.
    let mut legacy_hashes = vec![[0u8; 32]];
    let mut legacy_wire = vec![Vec::new()];
    for seq in 1..=head {
        let info = store.commit(seq).unwrap();
        let ann = store.annotation(seq);
        let diff = store
            .diff(
                &At::Commit(seq - 1),
                &At::Commit(seq),
                &DiffOptions::default(),
            )
            .unwrap();
        let rc = ReplicatedCommit {
            commit: info,
            next_bnode: store.commit_next_bnode(seq).unwrap(),
            message: ann.as_ref().and_then(|a| a.message.clone()),
            digest: ann.as_ref().and_then(|a| a.digest),
            changes: diff.iter().collect(),
        };
        let env = ReplicationEnvelope::data_commit(
            store.origin_dataset_id(seq),
            seq,
            legacy_hashes[(seq - 1) as usize],
            rc,
        );
        let mut wire = Vec::new();
        {
            let mut pw = PatchWriter::new(&mut wire, false);
            write_envelope(&mut pw, &env).unwrap();
        }
        legacy_hashes.push(env.record_hash);
        legacy_wire.push(wire);
    }

    let root = store.root().unwrap().to_path_buf();
    let after: u64 = 120;
    assert_eq!(
        store.canonical_record_hash(after).unwrap(),
        None,
        "the resume position's hash is not cached"
    );
    next_bnode_stats::reset_root(&root);
    let resp = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after={after}",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();
    let expected: Vec<u8> = legacy_wire[(after + 1) as usize..].concat();
    assert!(
        body.as_ref() == expected.as_slice(),
        "response bytes differ from the per-commit envelopes"
    );
    // Hash reconstruction walked commits 1 to 120 and the batch walked 1 to 300, each in
    // one pass, and nothing read a whole log per commit.
    let stats = next_bnode_stats::for_root(&root);
    assert_eq!(stats.whole_log_scans, 0, "{stats:?}");
    assert_eq!(stats.walks_opened, 2, "{stats:?}");
    assert_eq!(stats.walk_transactions, after + head, "{stats:?}");
    assert_eq!(
        store.canonical_record_hash(after).unwrap(),
        Some(legacy_hashes[after as usize]),
        "the reconstructed hash chains as the per-commit envelopes do"
    );
    assert_eq!(
        store.canonical_record_hash(head).unwrap(),
        Some(legacy_hashes[head as usize])
    );

    // Resuming again from a position whose hash the first response cached reads the log
    // once, for the batch.
    let again: u64 = 200;
    next_bnode_stats::reset_root(&root);
    let resp = client
        .get(format!(
            "{}/api/v1/datasets/ds/replication/commits?after={again}",
            primary.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();
    assert!(body.as_ref() == legacy_wire[(again + 1) as usize..].concat().as_slice());
    let stats = next_bnode_stats::for_root(&root);
    assert_eq!(stats.whole_log_scans, 0, "{stats:?}");
    assert_eq!(stats.walks_opened, 1, "{stats:?}");
    assert_eq!(stats.walk_transactions, head, "{stats:?}");
}

/// The status of a follower names the kind of its last failure and has a fixed message.
/// The cause can name files and hosts, and only the log holds it.
#[test]
fn a_follower_reports_failures_without_their_causes() {
    let fh = sparkles_runtime::replication::FollowerHandle::new(
        "ds".into(),
        replica_spec("ds", "http://127.0.0.1:9"),
        FollowerState::CatchingUp,
    );
    let cause = "write /srv/marker-secret/wal.log: No space left on device (os error 28)";
    let check = |code: &str| {
        let status = serde_json::to_value(fh.snapshot(None, 0, None)).unwrap();
        assert_eq!(status["lastErrorCode"], code, "{status}");
        let message = status["lastError"].as_str().unwrap();
        assert!(message.contains("the server's log"), "{status}");
        assert!(!status.to_string().contains("marker-secret"), "{status}");
        assert!(!status.to_string().contains("os error"), "{status}");
    };
    fh.fail(ReplicationFailure::Apply, cause);
    check("apply-failed");
    // a failed copy of the settings outlives a failure after it
    fh.fail(ReplicationFailure::SettingsSync, cause);
    check("settings-sync-failed");
    fh.fail(ReplicationFailure::PrimaryUnreachable, cause);
    check("primary-unreachable");
    fh.recovered();
    check("settings-sync-failed");
    fh.settings_synced();
    assert_eq!(fh.last_failure(), None);
    fh.set_state(FollowerState::Stalled(cause.into()));
    check("storage-full");
    fh.set_state(FollowerState::Diverged(cause.into()));
    check("diverged");
}

/// A follower whose polls succeed while the settings do not copy keeps reporting
/// `settings-sync-failed`, until a copy succeeds. Another failure between two polls hides
/// it for as long as that one lasts.
#[tokio::test]
async fn a_failed_settings_sync_stays_in_the_status_until_one_succeeds() {
    use axum::Router;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let (p_dir, r_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let client = http_client();
    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    sparql_update(
        &client,
        &primary.url,
        "ds",
        "INSERT DATA { <http://example.org/s1> <http://example.org/p> \"1\" }",
    )
    .await;
    let mut cfg = ReplicationConfig::default();
    cfg.replicas.push(replica_spec("ds", &primary.url));
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // a primary with nothing new whose settings have another tag, and which first refuses
    // to send them
    let prefixes = BTreeMap::from([("ex".to_string(), "http://example.org/".to_string())]);
    let tag = sparkles_runtime::replication::primary::compute_followed_settings_tag(
        &prefixes,
        &BTreeSet::new(),
        &BTreeMap::new(),
    );
    let payload = serde_json::to_value(
        sparkles_runtime::replication::primary::FollowedSettingsPayload {
            tag: tag.clone(),
            prefixes,
            removed_prefixes: BTreeSet::new(),
            files: BTreeMap::new(),
        },
    )
    .unwrap();
    let refuse = Arc::new(AtomicBool::new(true));
    let polls = Arc::new(AtomicUsize::new(0));
    // whether polls fail, and whether their answers name the settings
    let down = Arc::new(AtomicBool::new(false));
    let tagged = Arc::new(AtomicBool::new(true));
    let id = replica.st.get("ds").unwrap().store.dataset_id().to_string();
    let (refused, polled) = (refuse.clone(), polls.clone());
    let (is_down, is_tagged) = (down.clone(), tagged.clone());
    let mock = Router::new()
        .route(
            "/api/v1/datasets/ds/replication/commits",
            get(move || {
                polled.fetch_add(1, Ordering::SeqCst);
                let (id, tag) = (id.clone(), tag.clone());
                let (down, tagged) = (
                    is_down.load(Ordering::SeqCst),
                    is_tagged.load(Ordering::SeqCst),
                );
                async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    if down {
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    let mut resp = (StatusCode::OK, Vec::<u8>::new()).into_response();
                    let h = resp.headers_mut();
                    h.insert(SPARKLES_DATASET_ID, id.parse().unwrap());
                    h.insert(crate::history::SPARKLES_HEAD, "1".parse().unwrap());
                    h.insert(
                        sparkles_runtime::replication::SPARKLES_REPLICATION_NEXT,
                        "1".parse().unwrap(),
                    );
                    if tagged {
                        h.insert(
                            sparkles_runtime::replication::SPARKLES_SETTINGS_TAG,
                            tag.parse().unwrap(),
                        );
                    }
                    resp
                }
            }),
        )
        .route(
            "/api/v1/datasets/ds/settings/replication",
            get(move || {
                let (refuse, payload) = (refused.load(Ordering::SeqCst), payload.clone());
                async move {
                    if refuse {
                        (StatusCode::INTERNAL_SERVER_ERROR, "/srv/marker-secret").into_response()
                    } else {
                        axum::Json(payload).into_response()
                    }
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });
    let fh = replica.st.replication.follower("ds").unwrap();
    fh.spec.write().primary = mock_url;
    fh.wake.notify_one();

    let status = || async {
        let r = client
            .get(format!("{}/api/v1/datasets/ds/replication", replica.url))
            .send()
            .await
            .unwrap();
        resp_json(r).await
    };
    let wait = async |code: J| {
        let until = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let st = status().await;
            if st["lastErrorCode"] == code && polls.load(Ordering::SeqCst) > 0 {
                return st;
            }
            assert!(tokio::time::Instant::now() < until, "{code}: {st}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let st = wait(json!("settings-sync-failed")).await;
    assert_eq!(
        st["lastError"],
        ReplicationFailure::SettingsSync.message(),
        "{st}"
    );
    assert!(!st.to_string().contains("marker-secret"), "{st}");
    // later polls succeed and do not hide it
    for _ in 0..5 {
        let before = polls.load(Ordering::SeqCst);
        while polls.load(Ordering::SeqCst) < before + 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let st = status().await;
        assert_eq!(st["lastErrorCode"], "settings-sync-failed", "{st}");
        assert_eq!(st["state"], "following", "{st}");
    }
    // another failure takes its place, and answers without a settings tag bring it back
    tagged.store(false, Ordering::SeqCst);
    down.store(true, Ordering::SeqCst);
    let until = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let st = status().await;
        if st["lastErrorCode"] != "settings-sync-failed" {
            assert!(st["lastErrorCode"].is_string(), "{st}");
            break;
        }
        assert!(tokio::time::Instant::now() < until, "{st}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    down.store(false, Ordering::SeqCst);
    fh.wake.notify_one();
    wait(json!("settings-sync-failed")).await;
    let before = polls.load(Ordering::SeqCst);
    while polls.load(Ordering::SeqCst) < before + 3 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let st = status().await;
    assert_eq!(st["lastErrorCode"], "settings-sync-failed", "{st}");
    assert_eq!(st["state"], "following", "{st}");
    // only a copy clears it
    refuse.store(false, Ordering::SeqCst);
    tagged.store(true, Ordering::SeqCst);
    wait(J::Null).await;
    mock_task.abort();
}
