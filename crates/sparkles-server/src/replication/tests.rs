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
        let mut st = AppState::new(data_dir, store_opts, Duration::from_secs(30)).unwrap();
        st.replication = rep;
        st.outbound.allow_private = allow_private;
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
            && v.get("state").and_then(J::as_str) != Some("bootstrapping")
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

    // R4 additional mutations fenced on replica: Graph Store PUT, RDF Patch, reasoning, stored queries.
    let gsp_refused = client
        .put(format!("{}/ds/data?default", replica.url))
        .header("content-type", "text/turtle")
        .body("<http://example.org/g> <http://example.org/p> \"x\" .")
        .send()
        .await
        .unwrap();
    assert_eq!(gsp_refused.status(), 403);
    assert_eq!(resp_json(gsp_refused).await["code"], "read-replica");

    let patch_refused = client
        .post(format!("{}/ds/patch", replica.url))
        .header("content-type", "application/rdf-patch")
        .body("TX .\nA <http://example.org/g> <http://example.org/p> \"x\" .\nTC .\n")
        .send()
        .await
        .unwrap();
    assert_eq!(patch_refused.status(), 403);
    assert_eq!(resp_json(patch_refused).await["code"], "read-replica");

    let reason_refused = client
        .post(format!("{}/$/reason/ds", replica.url))
        .send()
        .await
        .unwrap();
    assert_eq!(reason_refused.status(), 403);
    assert_eq!(resp_json(reason_refused).await["code"], "read-replica");

    let sq_refused = client
        .put(format!("{}/$/queries/ds/local_bad", replica.url))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({ "query": "SELECT * WHERE { ?s ?p ?o }" })).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(sq_refused.status(), 403);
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
        .header(super::SPARKLES_MIN_COMMIT, "3")
        .header(super::SPARKLES_MIN_COMMIT_WAIT, "5")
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
            .get(crate::http::history::SPARKLES_HEAD)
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
        .put(format!("{}/$/queries/ds/count_all", primary.url))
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
                .get(format!("{}/$/prefixes/ds", replica.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        let sq_run = client
            .get(format!("{}/ds/queries/count_all", replica.url))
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
            .delete(format!("{}/$/queries/ds/count_all", primary.url))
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
                .get(format!("{}/$/prefixes/ds", replica.url))
                .send()
                .await
                .unwrap(),
        )
        .await;
        let sq_run = client
            .get(format!("{}/ds/queries/count_all", replica.url))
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
            .post(format!("{}/$/replication/ds/pause", replica.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    if let crate::state::Lookup::Open(d) = primary.st.lookup("ds") {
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
        if let crate::state::Lookup::Open(d) = primary.st.lookup("ds") {
            let d_c = Arc::clone(&d);
            tokio::task::spawn_blocking(move || d_c.store.compact())
                .await
                .unwrap()
                .expect("compact failed");
        }
    }

    // Prove that primary genuinely returns 410 history-gone at after=1 (P2-8 / R7).
    let probe_410 = client
        .get(format!("{}/$/replication/ds/commits?after=1", primary.url))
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
            .post(format!("{}/$/replication/ds/resume", replica.url))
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
        let crate::state::Lookup::Open(p_ds) = primary.st.lookup("ds") else {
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
        crate::state::Lookup::Open(d) => d.store.replication_file().last_record_hash,
        _ => panic!("copy replica ds missing"),
    };
    let stream_hash = match replica_stream.st.lookup("ds") {
        crate::state::Lookup::Open(d) => d.store.replication_file().last_record_hash,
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
            .post(format!("{}/$/replication/ds/pause", r1.url))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        client
            .post(format!("{}/$/replication/ds/pause", r2.url))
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

    // Promote r1 at seq 1 -> new datasetId, forkedFrom { id: orig_id, seq: 1 }, accepts writes.
    let prom = post_json(
        &client,
        format!("{}/$/replication/ds/promote", r1.url),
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
        format!("{}/$/replication/ds/follow", r2.url),
        &json!({ "primary": r1.url, "allowHttp": true }),
    )
    .await;
    assert_eq!(fol.status(), 200);
    wait_for_replica_seq(&client, &r2.url, "ds", 2).await;

    // R11 lost-tail + R10 real divergence detector: point demoted old primary (at seq 3 with 2 lost
    // commits past forkSeq 1) to follow promoted r1 -> follower ITSELF detects divergence!
    let fol_old = post_json(
        &client,
        format!("{}/$/replication/ds/follow", primary.url),
        &json!({ "primary": r1.url, "allowHttp": true }),
    )
    .await;
    assert_eq!(fol_old.status(), 200);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st_p = resp_json(
            client
                .get(format!("{}/$/replication/ds", primary.url))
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

    // R10: Diverged replica returns 503 on `/$/ready/ds`, increments diverged metric, and keeps serving reads!
    let ready_div = client
        .get(format!("{}/$/ready/ds", primary.url))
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
        .post(format!("{}/$/replication/ds/reseed", primary.url))
        .send()
        .await
        .unwrap();
    assert_eq!(reseed.status(), 200);
    let ready_ok = client
        .get(format!("{}/$/ready/ds", primary.url))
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
        let crate::state::Lookup::Open(d) = st.lookup("ds") else {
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
        crate::state::Lookup::Open(pd),
        crate::state::Lookup::Open(rd),
        crate::state::Lookup::Open(td),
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

    // Live disconnect proof (P2-8 / R16): restore live following with 1s max_contact_age,
    // stop the real primary, and verify `/$/ready/ds`, `/$/replication/ds`, and `/$/metrics`
    // transition to disconnected organically without manual timestamp edits!
    fh.spec.write().max_contact_age_seconds = Some(1);
    *fh.paused.lock() = false;
    fh.set_state(FollowerState::Following);
    fh.note_contact(1, 1);
    fh.wake.notify_one();
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", r.url))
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
            .get(format!("{}/$/ready/ds", r.url))
            .send()
            .await
            .unwrap();
        if ready.status() == 503 {
            let status = resp_json(
                client
                    .get(format!("{}/$/replication/ds", r.url))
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
            "live disconnect did not drain /$/ready/ds to 503 within 6s"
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

/// P1-1 & P1-2: Static mTLS peer allowlist is enforced on replication data routes EVEN WHEN
/// no general `--auth-config` policy is installed (while ordinary TLS reads stay open),
/// removing the final inline peer via `reload_on_sighup` revokes access immediately on an
/// existing keep-alive TLS connection, and anonymous read grants never authorize replication.
#[cfg(all(feature = "auth", feature = "tls"))]
#[tokio::test]
async fn p1_1_and_p1_2_mtls_without_auth_policy_inline_sighup_revocation_and_anonymous_refusal() {
    use rustls::pki_types::pem::PemObject as _;

    const CA: &str = include_str!("../tls/testdata/mtls/ca.pem");
    const CERT_A: &str = include_str!("../tls/testdata/mtls/server-cert.pem");
    const KEY_A: &str = include_str!("../tls/testdata/mtls/server-key.pem");
    const CERT_B: &str = include_str!("../tls/testdata/mtls/client-cert.pem");
    const KEY_B: &str = include_str!("../tls/testdata/mtls/client-key.pem");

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
        &crate::tls::extract_spki_sha256(cert_b_der.as_ref()).unwrap(),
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
    let rep_cfg = ReplicationConfig::from_cli(&super::config::ReplicationCliArgs {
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
    let base = format!("https://localhost:{port}");

    let ca_cert = reqwest::Certificate::from_pem(CA.as_bytes()).unwrap();
    let plain_tls_client = reqwest::Client::builder()
        .add_root_certificate(ca_cert.clone())
        .build()
        .unwrap();

    // 1. Without a client cert, replication data routes MUST be rejected (401) even with st.auth == None!
    assert_eq!(
        plain_tls_client
            .get(format!("{base}/$/replication/ds"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        plain_tls_client
            .get(format!("{base}/$/replication/ds/commits"))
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
            .get(format!("{base}/$/replication/ds"))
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
            .get(format!("{base}/$/replication/ds"))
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
    let auth = crate::auth::load(Some(&auth_path), anon_dir.path(), "127.0.0.1", false).unwrap();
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
    let anon_app = crate::http::router(anon_st.clone());
    let anon_handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            anon_app.into_make_service_with_connect_info::<crate::auth::Peer>(),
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
        .get(format!("http://{addr}/$/replication/ds/commits"))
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
        ReplicationConfig::from_cli(&super::config::ReplicationCliArgs {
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
            .post(format!("{}/$/replication/ds/promote", r.url))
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
                .post(format!("{}/$/replication/ds/demote", r2.url))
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
    assert_eq!(w_dem.status(), 403);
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
        let u = format!("{}/$/replication/ds/captures", primary.url);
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

    // Mock primary serving a valid manifest but corrupt Content-Digest on piece download.
    let real_manifest: sparkles::replication::CaptureManifest = {
        let list = primary.st.replication.list_captures("ds");
        let id = list[0]["id"].as_str().unwrap();
        let r = client
            .get(format!("{}/$/replication/ds/captures/{id}", primary.url))
            .send()
            .await
            .unwrap();
        serde_json::from_slice(&r.bytes().await.unwrap()).unwrap()
    };
    let manifest_json = Arc::new(serde_json::to_vec(&real_manifest).unwrap());
    let m_c = Arc::clone(&manifest_json);
    let mock_router = axum::Router::new()
        .route(
            "/$/replication/ds/captures",
            axum::routing::post(move || {
                let b = Arc::clone(&m_c);
                async move {
                    (
                        axum::http::StatusCode::CREATED,
                        [("content-type", "application/json")],
                        (*b).clone(),
                    )
                }
            }),
        )
        .route(
            "/$/replication/ds/captures/{id}/files/{*path}",
            axum::routing::get(|| async move {
                (
                    axum::http::StatusCode::OK,
                    [(
                        "content-digest",
                        "sha-256=:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=:",
                    )],
                    vec![0u8; 16],
                )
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
    let res = super::follower::download_capture_to_dir(&replica_st, &client, &spec, "ds").await;
    assert!(
        res.is_err(),
        "corrupt piece digest must fail capture download"
    );
    // Verify no `.seed-*` staging directory leaked.
    let db_dir = r_dir.path().join("databases");
    if db_dir.exists() {
        let leaked = std::fs::read_dir(&db_dir).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(sparkles::replication::SEED_DIR_PREFIX)
        });
        assert!(!leaked, "corrupt capture download leaked .seed-* dir");
    }
    mock_handle.abort();
}

/// P2-2: Readiness requires verified primary contact and lagMs is tracked monotonically
/// via `CLOCK_BOOTTIME` alone.
#[test]
fn p2_2_readiness_requires_verified_contact_and_monotonic_boottime_lag() {
    let spec = replica_spec("ds", "http://127.0.0.1:3030");
    let fh = super::FollowerHandle::new("ds".into(), spec, FollowerState::CatchingUp);
    // Uncontacted CatchingUp replica MUST NOT report ready.
    let (ready, reason) = fh.is_ready(0);
    assert!(!ready, "uncontacted CatchingUp replica must be unready");
    assert!(reason.is_some());

    // After verified contact with primary_head > applied, lag_ms tracks monotonically.
    fh.note_contact(1, 5);
    let snap1 = fh.snapshot(1, None);
    assert_eq!(snap1.lag_commits, Some(4));
    assert!(snap1.lag_ms.is_some());
    std::thread::sleep(Duration::from_millis(20));
    let snap2 = fh.snapshot(1, None);
    assert!(
        snap2.lag_ms.unwrap() >= snap1.lag_ms.unwrap() + 10,
        "lag_ms must advance monotonically with CLOCK_BOOTTIME: {:?} -> {:?}",
        snap1.lag_ms,
        snap2.lag_ms
    );

    // Once caught up, lag_ms drops back to 0 and readiness becomes true.
    fh.note_contact(5, 5);
    fh.set_state(FollowerState::Following);
    let snap3 = fh.snapshot(5, None);
    assert_eq!(snap3.lag_commits, Some(0));
    assert_eq!(snap3.lag_ms, Some(0));
    assert!(fh.is_ready(5).0);
}

/// P2-3: `POST /$/replication/{ds}/follow` enforces outbound URL policy even when `allowHttp: true`,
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
        format!("{}/$/replication/ds/follow", srv.url),
        &json!({
            "primary": "http://127.0.0.1:9999",
            "allowHttp": true,
        }),
    )
    .await;
    assert_eq!(resp.status(), 403);
    assert_eq!(resp_json(resp).await["code"], "outbound-blocked");

    let built = super::config::build_replication_url(
        "https://primary.example:3030",
        &["$", "replication", "ds", "commits"],
        &[("follower", "node#1&evil=yes".into())],
    )
    .unwrap();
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
        .post(format!("{}/$/replication/ds/reseed", replica.url))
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
        crate::backup::BackupState::new(p_dir.path(), Some(backup_cfg_path.clone()), 2).unwrap(),
    );
    p_st.backup = Some(Arc::clone(&b_mgr));
    p_st.set_phase(Phase::Ready);
    let p_st = Arc::new(p_st);
    let p_ds = p_st.create("ds", DbType::Persistent).unwrap();
    let other_ds = p_st.create("other", DbType::Persistent).unwrap();

    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_url = format!("http://{}", tcp.local_addr().unwrap());
    let app = crate::http::router(p_st.clone());
    let p_handle = tokio::spawn(async move {
        let _ = axum::serve(
            tcp,
            app.into_make_service_with_connect_info::<crate::auth::Peer>(),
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
    let cap_ds = p_ds.store.replication_capture("b1").unwrap();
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
    r1_spec.bootstrap = super::config::BootstrapSource::Backup {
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
    let r1_app = crate::http::router(r1_st.clone());
    let r1_handle = tokio::spawn(async move {
        let _ = axum::serve(
            r1_tcp,
            r1_app.into_make_service_with_connect_info::<crate::auth::Peer>(),
        )
        .await;
    });
    r1_st.replication.start_background(r1_st.clone());
    wait_for_replica_seq(&client, &r1_url, "ds", 5).await;

    let crate::state::Lookup::Open(r1_ds) = r1_st.lookup("ds") else {
        panic!("r1 ds missing");
    };
    assert_eq!(r1_ds.store.dataset_id(), p_ds.store.dataset_id());
    assert_eq!(r1_ds.store.head_commit().quads, 5);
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
    r2_spec.bootstrap = super::config::BootstrapSource::Backup {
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
    let r2_app = crate::http::router(r2_st.clone());
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(
            r2_tcp,
            r2_app.into_make_service_with_connect_info::<crate::auth::Peer>(),
        )
        .await;
    });
    r2_st.replication.start_background(r2_st.clone());
    wait_for_replica_seq(&client, &r2_url, "ds", 5).await;

    let crate::state::Lookup::Open(r2_ds) = r2_st.lookup("ds") else {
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

    let tok1 = crate::auth::new_token();
    let tok1_hash = crate::auth::token_hash(&tok1);
    let tok2 = crate::auth::new_token();
    let tok2_hash = crate::auth::token_hash(&tok2);
    let admin_tok = crate::auth::new_token();
    let admin_hash = crate::auth::token_hash(&admin_tok);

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
    p_st.auth = crate::auth::load(Some(&auth_path), p_dir.path(), "127.0.0.1", false).unwrap();
    p_st.set_phase(Phase::Ready);
    let p_st = Arc::new(p_st);
    p_st.create("ds", DbType::Persistent).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_url = format!("http://{}", tcp.local_addr().unwrap());
    let p_app = crate::http::router(p_st.clone());
    let p_handle = tokio::spawn(async move {
        let _ = axum::serve(
            tcp,
            p_app.into_make_service_with_connect_info::<crate::auth::Peer>(),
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
    use super::config::parse_duration_or_secs;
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
        super::follower::stop_follower_and_drain(&st_drain, "ds").await;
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
    let good_tag =
        super::primary::compute_followed_settings_tag(&good_prefixes, &BTreeSet::new(), &good_raw);
    let good_payload = super::primary::FollowedSettingsPayload {
        tag: good_tag.clone(),
        prefixes: good_prefixes.clone(),
        removed_prefixes: BTreeSet::new(),
        files: BTreeMap::from([(
            "queries.json".into(),
            base64::engine::general_purpose::STANDARD.encode(&good_queries),
        )]),
    };
    super::follower::apply_followed_settings(&ds, &good_payload, Some(&good_tag)).unwrap();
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
    let bad_tag =
        super::primary::compute_followed_settings_tag(&bad_prefixes, &BTreeSet::new(), &bad_raw);
    let bad_payload = super::primary::FollowedSettingsPayload {
        tag: bad_tag.clone(),
        prefixes: bad_prefixes,
        removed_prefixes: BTreeSet::new(),
        files: BTreeMap::from([(
            "queries.json".into(),
            base64::engine::general_purpose::STANDARD.encode(&bad_queries),
        )]),
    };
    assert!(
        super::follower::apply_followed_settings(&ds, &bad_payload, Some(&bad_tag)).is_err(),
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
    let bad_val_tag = super::primary::compute_followed_settings_tag(
        &good_prefixes,
        &BTreeSet::new(),
        &bad_val_raw,
    );
    let bad_val_payload = super::primary::FollowedSettingsPayload {
        tag: bad_val_tag.clone(),
        prefixes: good_prefixes.clone(),
        removed_prefixes: BTreeSet::new(),
        files: BTreeMap::from([(
            "validation.json".into(),
            base64::engine::general_purpose::STANDARD.encode(&bad_val),
        )]),
    };
    assert!(
        super::follower::apply_followed_settings(&ds, &bad_val_payload, Some(&bad_val_tag))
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
    super::follower::apply_followed_settings(&ds, &good_payload, Some(&good_tag)).unwrap();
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

    // Save/restore env vars around this check.
    let prev_upper = std::env::var_os("HTTP_PROXY");
    let prev_lower = std::env::var_os("http_proxy");
    let proxy_url = format!("http://{proxy_addr}");
    // SAFETY: test runs in its own nextest process and restores env vars before exit.
    unsafe {
        std::env::set_var("HTTP_PROXY", &proxy_url);
        std::env::set_var("http_proxy", &proxy_url);
    }

    let mut spec = ReplicaSpec::from_primary_url("ds".into(), "http://localhost:9".into());
    spec.allow_http = true;
    spec.enforce_outbound = true;
    let policy = sparkles::outbound::OutboundPolicy::default();
    let client = super::follower::build_client(&spec, Some(&policy)).unwrap();
    let res = client
        .get("http://localhost:9/$/replication/ds")
        .send()
        .await;

    unsafe {
        match prev_upper {
            Some(v) => std::env::set_var("HTTP_PROXY", v),
            None => std::env::remove_var("HTTP_PROXY"),
        }
        match prev_lower {
            Some(v) => std::env::set_var("http_proxy", v),
            None => std::env::remove_var("http_proxy"),
        }
    }
    proxy_task.abort();

    assert!(
        res.is_err(),
        "localhost must be rejected by OutboundPolicy DNS resolver even with HTTP_PROXY set"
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
        super::follower::DEFAULT_MAX_STREAM_BODY_BYTES as u64,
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
    let active = Arc::new(super::ActiveCapture {
        id: "cap-2".into(),
        dataset: "ds".into(),
        manifest: dummy_manifest,
        capture: Arc::new(cap),
        created_at: std::time::Instant::now(),
        last_activity: parking_lot::Mutex::new(std::time::Instant::now()),
        ttl: Duration::from_secs(60),
    });
    assert!(
        !res2.commit(active),
        "commit must refuse to publish when its Building slot is no longer present"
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
    let (guard, _manifest) =
        super::follower::download_capture_to_dir(&replica_st, &client, &spec, "ds")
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
        "/$/replication/ds/commits",
        get(move || {
            let m = mode_r.load(Ordering::SeqCst);
            hits_r.fetch_add(1, Ordering::SeqCst);
            let id = ds_id_hdr.clone();
            async move {
                match m {
                    0 => {
                        (StatusCode::CONFLICT, axum::Json(json!({"code": "bogus"}))).into_response()
                    }
                    1 => (StatusCode::GONE, axum::Json(json!({"head": 5}))).into_response(),
                    _ => {
                        let mut resp = (StatusCode::OK, Vec::<u8>::new()).into_response();
                        let h = resp.headers_mut();
                        h.insert(SPARKLES_DATASET_ID, id.parse().unwrap());
                        h.insert(crate::http::history::SPARKLES_HEAD, "1".parse().unwrap());
                        h.insert(super::SPARKLES_REPLICATION_NEXT, "2".parse().unwrap());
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
    // Make last contact 10s old (already past max_contact_age_seconds = 5).
    let old_ts = boottime_ms().saturating_sub(10_000);
    *fh.last_contact_boottime_ms.lock() = Some(old_ts);
    fh.spec.write().primary = mock_url;
    fh.wake.notify_one();

    // Exercise all 3 hostile modes; NONE may refresh `last_contact_boottime_ms`.
    for target_mode in [0usize, 1, 2] {
        mode.store(target_mode, Ordering::SeqCst);
        let before_hits = hits.load(Ordering::SeqCst);
        fh.wake.notify_one();
        for _ in 0..40 {
            if hits.load(Ordering::SeqCst) > before_hits {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            hits.load(Ordering::SeqCst) > before_hits,
            "mock mode {target_mode} must have been polled"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            *fh.last_contact_boottime_ms.lock(),
            Some(old_ts),
            "mode {target_mode} must not refresh last_contact_boottime_ms"
        );
        assert_eq!(
            client
                .get(format!("{}/$/ready/ds", replica.url))
                .send()
                .await
                .unwrap()
                .status(),
            503,
            "readiness must stay 503 under mode {target_mode}"
        );
    }

    // In mode 1 (410 with head=5), `note_progress` updated primary_head to 5 without refreshing contact.
    assert_eq!(*fh.primary_head.lock(), Some(5));

    mock_task.abort();
}

/// P2-3: `POST /{ds}` with `application/x-www-form-urlencoded` classifies `update=` vs `query=`
/// AFTER decoding the form body: primary form updates never wait on `minCommit`, form queries
/// enforce `minCommit`, and replica form updates are fenced with `403 read-replica`.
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
            .get(crate::http::history::SPARKLES_HEAD)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    let q_body = resp_json(q_resp).await;
    assert_eq!(q_body["code"], "commit-not-visible");

    // 3. Replica form-encoded SPARQL UPDATE MUST be fenced with `403 read-replica`.
    let rep_upd = client
        .post(format!("{}/ds", replica.url))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("update=INSERT+DATA+%7B+%3Chttp%3A%2F%2Fexample.org%2Fno%3E+%3Chttp%3A%2F%2Fexample.org%2Fp%3E+%22x%22+%7D")
        .send()
        .await
        .unwrap();
    assert_eq!(rep_upd.status(), 403);
    let rep_body = resp_json(rep_upd).await;
    assert_eq!(rep_body["code"], "read-replica");
}

/// P2-6 / R1: 1,000-commit compacted fixture with full bootstrap equivalence (dump,
/// `GET /$/commits/ds?limit=50` modulo `generation`, and `Sparkles-Dataset-Id`).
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
        .get(format!("{}/$/ready/ds", replica.url))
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

    // `GET /$/commits/ds?limit=50` matches on both except `generation`.
    let mut p_commits = resp_json(
        client
            .get(format!("{}/$/commits/ds?limit=50", primary.url))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let mut r_commits = resp_json(
        client
            .get(format!("{}/$/commits/ds?limit=50", replica.url))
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

/// P2-6 / R5: Repeated mid-apply abrupt drops/restarts under continuous writes with F06
/// digests enabled preserve exact catalog entries, per-commit digests, and quad dumps.
#[tokio::test]
async fn r5_repeated_mid_apply_kills_preserve_catalog_and_digests() {
    let p_dir = TempDir::new().unwrap();
    let r_dir = TempDir::new().unwrap();
    let client = http_client();
    let opts = StoreOptions {
        commit_digests: true,
        ..StoreOptions::default()
    };

    let primary =
        TestServer::start(p_dir.path(), opts.clone(), ReplicationManager::disabled()).await;
    primary.st.create("ds", DbType::Persistent).unwrap();
    let p_ds = primary.st.get("ds").unwrap();
    {
        let mut tx = p_ds.store.write();
        let s = oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/r5/0").unwrap());
        let p = oxrdf::Term::NamedNode(oxrdf::NamedNode::new("http://example.org/p").unwrap());
        let o = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("0"));
        let ids = [
            tx.intern(&s).unwrap(),
            tx.intern(&p).unwrap(),
            tx.intern(&o).unwrap(),
            sparkles::id::Id::DEFAULT_GRAPH,
        ];
        tx.insert(ids).unwrap();
        tx.commit().unwrap();
    }

    let mut cfg = ReplicationConfig::default();
    let mut spec = replica_spec("ds", &primary.url);
    spec.apply_batch = 2;
    cfg.replicas.push(spec);

    // Spawn continuous writer producing commits 2..=60.
    let writer_ds = Arc::clone(&p_ds);
    let writer = tokio::spawn(async move {
        for i in 2..=60u64 {
            let ds_c = Arc::clone(&writer_ds);
            tokio::task::spawn_blocking(move || {
                let opts = sparkles::guard::WriteOptions {
                    message: Some(Arc::from(format!("r5-{i}"))),
                    ..Default::default()
                };
                let mut tx = ds_c
                    .store
                    .write_with(sparkles::commit::CommitKind::Update, opts);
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
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    });

    // Run 2 abrupt mid-apply kills (dropping `TestServer` mid-stream without orderly drain).
    for _kill in 0..2 {
        let rep = TestServer::start(
            r_dir.path(),
            opts.clone(),
            ReplicationManager::new(cfg.clone(), PeerRoster::empty()),
        )
        .await;
        let weak_st = Arc::downgrade(&rep.st);
        rep.st.replication.start_background(rep.st.clone());
        tokio::time::sleep(Duration::from_millis(120)).await;
        // Abrupt drop (simulating mid-apply crash without orderly pause).
        drop(rep);
        // Wait for aborted in-process tasks to release their OS directory lock before reopen.
        for _ in 0..100 {
            if weak_st.strong_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    writer.await.unwrap();

    // Final restart: catches up to commit 60 with exact catalog & F06 digests.
    let rep_final = TestServer::start(
        r_dir.path(),
        opts.clone(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    rep_final
        .st
        .replication
        .start_background(rep_final.st.clone());
    wait_for_replica_seq(&client, &rep_final.url, "ds", 60).await;

    let r_ds = rep_final.st.get("ds").unwrap();
    assert_eq!(r_ds.store.head_commit().seq, 60);
    for seq in 1..=60u64 {
        let pc = p_ds.store.commit(seq).unwrap();
        let rc = r_ds.store.commit(seq).unwrap();
        assert_eq!(rc.seq, pc.seq);
        assert_eq!(rc.inserted, pc.inserted);
        assert_eq!(rc.deleted, pc.deleted);
        assert_eq!(rc.quads, pc.quads);
        assert_eq!(
            r_ds.store.annotation(seq),
            p_ds.store.annotation(seq),
            "annotation & digest mismatch at commit {seq}"
        );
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
    assert_eq!(dump_set(&r_ds.store), dump_set(&p_ds.store));
}

/// P2-6 / R6: Independent compaction policies on primary and replica produce identical
/// `at=commit:N` historical snapshots for every commit held by both.
#[tokio::test]
async fn r6_independent_compaction_policies_match_historical_snapshots() {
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

    // Seed commits 1..=3 and compact primary.
    for i in 1..=3 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/h/{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }
    primary.st.get("ds").unwrap().store.compact().unwrap();

    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 3).await;
    replica
        .st
        .get("ds")
        .unwrap()
        .store
        .set_retention(sparkles::history::Retention {
            keep_commits: Some(6),
            ..Default::default()
        })
        .unwrap();

    // Commits 4..=5, then compact REPLICA only.
    for i in 4..=5 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/h/{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }
    wait_for_replica_seq(&client, &replica.url, "ds", 5).await;
    replica.st.get("ds").unwrap().store.compact().unwrap();

    // Commits 6..=7, compact PRIMARY only.
    for i in 6..=7 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/h/{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }
    primary.st.get("ds").unwrap().store.compact().unwrap();

    // Commits 8..=9, compact REPLICA only.
    for i in 8..=9 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/h/{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }
    wait_for_replica_seq(&client, &replica.url, "ds", 9).await;
    replica.st.get("ds").unwrap().store.compact().unwrap();

    // Compare `at=commit:N` snapshot reads across every commit held by both primary & replica.
    let mut compared = 0usize;
    for n in 1..=9u64 {
        let p_resp = client
            .get(format!(
                "{}/ds/query?at=commit:{n}&query=SELECT+(COUNT(*)+AS+%3Fc)+WHERE+%7B+%3Fs+%3Fp+%3Fo+%7D",
                primary.url
            ))
            .header("accept", "application/sparql-results+json")
            .send()
            .await
            .unwrap();
        let r_resp = client
            .get(format!(
                "{}/ds/query?at=commit:{n}&query=SELECT+(COUNT(*)+AS+%3Fc)+WHERE+%7B+%3Fs+%3Fp+%3Fo+%7D",
                replica.url
            ))
            .header("accept", "application/sparql-results+json")
            .send()
            .await
            .unwrap();
        if p_resp.status().is_success() && r_resp.status().is_success() {
            let pj = resp_json(p_resp).await;
            let rj = resp_json(r_resp).await;
            assert_eq!(
                rj["results"]["bindings"], pj["results"]["bindings"],
                "at=commit:{n} snapshot mismatch between independently compacted primary and replica"
            );
            assert_eq!(rj["results"]["bindings"][0]["c"]["value"], n.to_string());
            compared += 1;
        }
    }
    assert!(
        compared >= 5,
        "expected at least 5 overlapping historical commits, compared {compared}"
    );
}

/// P2-6 / R16: Sustained writes while paused push lag past `max_lag_commits` -> `/$/ready/ds`
/// returns `503`, then resuming catches up and restores `200` with zero lag.
#[tokio::test]
async fn r16_sustained_write_pause_lag_drains_and_recovers_readiness() {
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
    let mut spec = replica_spec("ds", &primary.url);
    spec.max_lag_commits = Some(3);
    cfg.replicas.push(spec);
    let replica = TestServer::start(
        r_dir.path(),
        StoreOptions::default(),
        ReplicationManager::new(cfg, PeerRoster::empty()),
    )
    .await;
    replica.st.replication.start_background(replica.st.clone());
    wait_for_replica_seq(&client, &replica.url, "ds", 1).await;

    // Caught up -> ready 200.
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Pause follower and write 6 sustained commits on primary (lag = 6 > max_lag_commits = 3).
    assert_eq!(
        client
            .post(format!("{}/$/replication/ds/pause", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for i in 2..=7 {
        sparql_update(
            &client,
            &primary.url,
            "ds",
            &format!("INSERT DATA {{ <http://example.org/s{i}> <http://example.org/p> \"{i}\" }}"),
        )
        .await;
    }

    // While paused and lagging -> ready 503.
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );

    // Also verify lag-exceeded 503 directly when CatchingUp with observed lag 6 > 3.
    let fh = replica.st.replication.follower("ds").unwrap();
    fh.note_contact(1, 7);
    fh.set_state(FollowerState::CatchingUp);
    let (ready, reason) = fh.is_ready(1);
    assert!(!ready);
    assert!(reason.unwrap_or_default().contains("exceeds limit 3"));

    // Resume follower -> catches up to commit 7 and recovers ready 200 with lagCommits == 0.
    assert_eq!(
        client
            .post(format!("{}/$/replication/ds/resume", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let st = wait_for_replica_seq(&client, &replica.url, "ds", 7).await;
    assert_eq!(st["lagCommits"], 0);
    assert_eq!(
        client
            .get(format!("{}/$/ready/ds", replica.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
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
        .post(format!("{}/$/replication/ds/reseed", replica.url))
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
