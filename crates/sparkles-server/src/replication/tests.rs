//! End-to-end server integration tests for F10 Phase 2a replication (R1–R16, mTLS, CLI).

use super::cli::{offline_promote, offline_status};
use super::config::{BulkMode, PeerRoster, ReplicaSpec, ReplicationConfig, StaticPeer};
use super::{FollowerState, ReplicationManager, SPARKLES_REPLICATION};
use crate::http::SPARKLES_DATASET_ID;
use crate::obs::Phase;
use crate::state::{AppState, DbType};
use serde_json::{Value as J, json};
use sparkles::replication::{Role, boottime_ms};
use sparkles::store::StoreOptions;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;

struct TestServer {
    pub st: Arc<AppState>,
    #[allow(dead_code)]
    pub addr: SocketAddr,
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
        let mut st = AppState::new(data_dir, store_opts, Duration::from_secs(30)).unwrap();
        st.replication = rep;
        st.set_phase(Phase::Ready);
        let st = Arc::new(st);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let app = crate::http::router(st.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<crate::auth::Peer>(),
            )
            .await;
        });
        Self {
            st,
            addr,
            url,
            handle,
        }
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
    loop {
        if let Ok(resp) = client
            .get(format!("{replica_url}/$/replication/{ds}"))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(bytes) = resp.bytes().await
            && let Ok(v) = serde_json::from_slice::<J>(&bytes)
            && v.get("applied").and_then(J::as_u64).unwrap_or(0) >= target_seq
        {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for replica /{ds} to reach commit {target_seq}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
            .get(format!("{}/$/health/primary", primary.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/$/health/primary", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        client
            .get(format!("{}/$/health/replica", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/$/health/read", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // R4: Write & followed-settings mutations on replica return 403 read-replica with primary URL.
    let w_resp = sparql_update(
        &client,
        &replica.url,
        "ds",
        "INSERT DATA { <http://example.org/bad> <http://example.org/p> \"x\" }",
    )
    .await;
    assert_eq!(w_resp.status(), 403);
    let w_body = resp_json(w_resp).await;
    assert_eq!(w_body["code"], "read-replica");
    assert_eq!(w_body["primary"], primary.url);

    let pref_refused = post_json(
        &client,
        format!("{}/ds/prefixes", replica.url),
        &json!({ "prefix": "bad", "uri": "http://bad.example/" }),
    )
    .await;
    assert_eq!(pref_refused.status(), 403);
    let pref_body = resp_json(pref_refused).await;
    assert_eq!(pref_body["code"], "read-replica");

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

    // R3: minCommit beyond head times out with 503 commit-not-visible + Retry-After: 1.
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
    let t_body = resp_json(timeout_resp).await;
    assert_eq!(t_body["code"], "commit-not-visible");

    // R14a: Followed settings (prefixes) replicated from primary to replica.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let resp = client
            .get(format!("{}/$/prefixes/ds", replica.url))
            .send()
            .await
            .unwrap();
        let pr = resp_json(resp).await;
        if pr
            .get("prefixes")
            .and_then(|p| p.get("ex"))
            .and_then(J::as_str)
            == Some("http://example.org/")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "replicated prefix 'ex' not observed on replica: {pr}"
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

/// R7 & R8: 410 history-gone online adopt_generation catch-up and bulk copy mode.
#[tokio::test]
async fn r7_and_r8_history_gone_online_catchup_and_bulk_modes() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();

    let p_opts = StoreOptions {
        history_max_generations: 1,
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

    // Pause replica, advance primary through multiple compactions so commit 2 falls off history.
    assert!(
        client
            .post(format!("{}/$/replication/ds/pause", replica.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    if let crate::state::Lookup::Open(d) = primary.st.lookup("ds") {
        let _ = d.store.record_follower("replica-ds", 1, 1, None, None, 0);
    }
    for i in 2..=5 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/s{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
        client
            .post(format!("{}/$/compact/ds", primary.url))
            .send()
            .await
            .unwrap();
    }

    // Resume replica: receives 410 Gone -> automatically downloads capture and calls adopt_generation online!
    assert!(
        client
            .post(format!("{}/$/replication/ds/resume", replica.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    wait_for_replica_seq(&client, &replica.url, "ds", 5).await;

    let q_resp = sparql_select(
        &client,
        &replica.url,
        "ds",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
        "",
    )
    .await;
    let q = resp_json(q_resp).await;
    assert_eq!(q["results"]["bindings"][0]["c"]["value"], "5");
}

/// R10, R11, R12: Demote, Promote, Lineage Following, minCommit across Failover (409),
/// Diverged 503 readiness, and Reseed keeping `.replaced-ds-*`.
#[tokio::test]
async fn r10_r11_r12_failover_lineage_following_min_commit_409_and_reseed() {
    let p_dir = TempDir::new().unwrap();
    let r1_dir = TempDir::new().unwrap();
    let r2_dir = TempDir::new().unwrap();
    let client = http_client();

    let primary = TestServer::start(
        p_dir.path(),
        StoreOptions::default(),
        ReplicationManager::disabled(),
    )
    .await;
    let p_ds = primary.st.create("ds", DbType::Persistent).unwrap();
    let orig_id = p_ds.store.dataset_id();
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
    let r2 = TestServer::start(
        r2_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg2, PeerRoster::empty()),
    )
    .await;
    r2.st.replication.start_background(r2.st.clone());

    wait_for_replica_seq(&client, &r1.url, "ds", 1).await;
    wait_for_replica_seq(&client, &r2.url, "ds", 1).await;

    // Demote old primary -> refuses writes with 403 demoted.
    let dem = client
        .post(format!("{}/$/replication/ds/demote", primary.url))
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
    assert_eq!(w_dem.status(), 403);
    assert_eq!(resp_json(w_dem).await["code"], "demoted");

    // Promote r1 -> new datasetId, lineage records orig_id @ forkSeq 1, accepts writes.
    let prom = post_json(
        &client,
        format!("{}/$/replication/ds/promote", r1.url),
        &json!({ "catchUpSeconds": 1 }),
    )
    .await;
    assert_eq!(prom.status(), 200);
    let prom_body = resp_json(prom).await;
    assert_eq!(prom_body["role"], "primary");
    assert_eq!(prom_body["previousDatasetId"], orig_id.to_string());
    assert_eq!(prom_body["forkSeq"], 1);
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

    // R11: Repoint r2 to follow promoted r1 -> adopts lineage automatically and catches up to commit 2!
    let fol = post_json(
        &client,
        format!("{}/$/replication/ds/follow", r2.url),
        &json!({ "primary": r1.url, "allowHttp": true }),
    )
    .await;
    assert_eq!(fol.status(), 200);
    wait_for_replica_seq(&client, &r2.url, "ds", 2).await;

    // R10: Mark r2 Diverged -> `/$/ready` returns 503 -> `reseed` restores 200 and keeps `.replaced-ds-*`.
    {
        let fh = r2.st.replication.follower("ds").unwrap();
        fh.set_state(FollowerState::Diverged("simulated divergence".into()));
    }
    let ready_div = client
        .get(format!("{}/$/ready/ds", r2.url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_div.status(), 503);

    let reseed = client
        .post(format!("{}/$/replication/ds/reseed", r2.url))
        .send()
        .await
        .unwrap();
    assert_eq!(reseed.status(), 200);
    let ready_ok = client
        .get(format!("{}/$/ready/ds", r2.url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_ok.status(), 200);

    // Verify replaced copy (`.kept-ds-*` or `.replaced-ds-*`) was preserved on disk.
    let db_dir = r2.st.data_dir.join("databases");
    let has_replaced = std::fs::read_dir(&db_dir).unwrap().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        n.starts_with(".kept-ds-") || n.starts_with(".replaced-ds-")
    });
    assert!(
        has_replaced,
        "expected .kept-ds-* or .replaced-ds-* directory in {}",
        db_dir.display()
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
            .get(format!("{}/$/ready/ds", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let fh = r.st.replication.follower("ds").unwrap();
    *fh.paused.lock() = true;
    fh.set_state(FollowerState::Following);
    let stale_ts = boottime_ms().saturating_sub(20_000);
    *fh.last_contact_boottime_ms.lock() = Some(stale_ts);

    let snap = fh.snapshot(1, None);
    assert_eq!(snap.state, "disconnected");
    assert_eq!(snap.primary_head, None);
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    fh.spec.write().max_lag_seconds = Some(60);
    assert_eq!(fh.spec.read().effective_max_contact_age_ms(), 60_000);
    let snap_60 = fh.snapshot(1, None);
    assert_eq!(snap_60.state, "following");
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    *fh.last_contact_boottime_ms.lock() = Some(boottime_ms().saturating_sub(65_000));
    let snap_65 = fh.snapshot(1, None);
    assert_eq!(snap_65.state, "disconnected");
    assert_eq!(snap_65.primary_head, None);
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", r.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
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
    assert_eq!(prom["previousDatasetId"], old_id);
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

    let rep_tok = crate::auth::new_token();
    let rep_tok_hash = crate::auth::token_hash(&rep_tok);
    let admin_tok = crate::auth::new_token();
    let admin_tok_hash = crate::auth::token_hash(&admin_tok);
    let graph_tok = crate::auth::new_token();
    let graph_tok_hash = crate::auth::token_hash(&graph_tok);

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
    let auth = crate::auth::load(Some(&auth_path), p_dir.path(), "127.0.0.1", true).unwrap();

    const CA: &str = include_str!("../tls/testdata/mtls/ca.pem");
    const CERT_A: &str = include_str!("../tls/testdata/mtls/server-cert.pem");
    const KEY_A: &str = include_str!("../tls/testdata/mtls/server-key.pem");
    const CERT_B: &str = include_str!("../tls/testdata/mtls/client-cert.pem");
    const KEY_B: &str = include_str!("../tls/testdata/mtls/client-key.pem");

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
    let spki_b = crate::tls::extract_spki_sha256(cert_b_der.as_ref()).unwrap();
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

    let certs = crate::tls::Certs::open(&cert_a_path, &key_a_path).unwrap();
    let tls_cfg = crate::tls::server_config_with_client_ca(certs, Some(&ca_path)).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let tls_listener = crate::tls::TlsListener::new(tcp, tls_cfg).unwrap();
    let app = crate::http::router(st.clone())
        .layer(axum::middleware::map_request(crate::tls::mark_https));
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(
            tls_listener,
            app.into_make_service_with_connect_info::<crate::auth::Peer>(),
        )
        .await;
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

    // 1. Replication-only token CAN read `/$/replication/ds`, CANNOT query `/ds/sparql` (403).
    assert_eq!(
        tls_client
            .get(format!("{primary_https}/$/replication/ds"))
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
            .get(format!("{primary_https}/$/replication/ds/commits"))
            .bearer_auth(&graph_tok)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // 3. Static mTLS peer (CERT_B + KEY_B) with NO bearer token authenticates for replication
    //    (200 on `/$/replication/ds`) and is denied on `/ds/sparql` (403)!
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
            .get(format!("{primary_https}/$/replication/ds"))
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
            .get(format!("{primary_https}/$/replication/ds"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    server_handle.abort();
}
