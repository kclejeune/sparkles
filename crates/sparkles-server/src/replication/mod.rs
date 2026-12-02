//! F10 Phase 2a replication manager, HTTP handlers, follower runtime and CLI.

pub mod admin;
pub mod cli;
pub mod config;
pub mod follower;
pub mod primary;
#[cfg(test)]
mod tests;

use crate::state::AppState;
use arc_swap::ArcSwap;
use axum::Router;
use axum::routing::{get, post};
use config::{PeerRoster, ReplicaSpec, ReplicationConfig, StaticPeer};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sparkles::replication::{CaptureManifest, Role, boottime_ms};
use sparkles::store::BackupCapture;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// RFC 9651 Structured Field header naming replica status on responses (spec F10 §2.5).
pub const SPARKLES_REPLICATION: &str = "sparkles-replication";
/// Next commit sequence cursor returned by `GET /$/replication/{ds}/commits`.
pub const SPARKLES_REPLICATION_NEXT: &str = "sparkles-replication-next";
/// Followed settings SHA-256 tag returned by primary replication endpoints.
pub const SPARKLES_SETTINGS_TAG: &str = "sparkles-settings-tag";
/// Minimum commit required on a read request (`Sparkles-Min-Commit`).
pub const SPARKLES_MIN_COMMIT: &str = "sparkles-min-commit";
/// Maximum wait seconds for `Sparkles-Min-Commit` (`Sparkles-Min-Commit-Wait`).
pub const SPARKLES_MIN_COMMIT_WAIT: &str = "sparkles-min-commit-wait";
/// Previous record hash supplied by a follower on stream continuation.
pub const SPARKLES_REPLICATION_PREV_HASH: &str = "sparkles-replication-prev-hash";

/// Maximum entries retained in the primary's per-dataset `recordHash` ring buffer.
const MAX_CACHED_HASHES: usize = 4096;

/// Wait until `store`'s head commit reaches at least `target` or `timeout` elapses.
pub async fn wait_for_commit(
    store: &sparkles::store::Store,
    target: u64,
    timeout: Duration,
) -> u64 {
    let mut rx = store.subscribe_commits();
    if *rx.borrow() >= target {
        return *rx.borrow();
    }
    if timeout.is_zero() {
        return *rx.borrow();
    }
    let _ = tokio::time::timeout(timeout, async {
        while *rx.borrow_and_update() < target {
            if rx.changed().await.is_err() {
                break;
            }
        }
    })
    .await;
    *rx.borrow()
}

/// Live state of a follower task (spec F10 §2.4, §2.6, §13.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowerState {
    Bootstrapping,
    CatchingUp,
    Following,
    Paused,
    Disconnected,
    Stalled(String),
    Diverged(String),
}

impl FollowerState {
    pub fn as_str(&self) -> &'static str {
        match self {
            FollowerState::Bootstrapping => "bootstrapping",
            FollowerState::CatchingUp => "catching-up",
            FollowerState::Following => "following",
            FollowerState::Paused => "paused",
            FollowerState::Disconnected => "disconnected",
            FollowerState::Stalled(_) => "stalled",
            FollowerState::Diverged(_) => "diverged",
        }
    }

    pub fn is_diverged(&self) -> bool {
        matches!(self, FollowerState::Diverged(_))
    }

    pub fn is_healthy_state(&self) -> bool {
        matches!(self, FollowerState::Following | FollowerState::CatchingUp)
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            FollowerState::Stalled(m) | FollowerState::Diverged(m) => Some(m.as_str()),
            _ => None,
        }
    }
}

/// Snapshot of follower status for `/$/replication/{ds}`, `/$/ready/{ds}`, and headers.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowerSnapshot {
    pub state: String,
    pub primary_url: String,
    pub primary_dataset: String,
    pub advertise_primary: bool,
    pub applied: u64,
    pub primary_head: Option<u64>,
    pub lag_commits: Option<u64>,
    pub lag_ms: Option<u64>,
    pub last_contact_age_ms: Option<u64>,
    pub last_contact_boottime_ms: Option<u64>,
    pub max_lag_commits: Option<u64>,
    pub max_lag_seconds: Option<u64>,
    pub max_contact_age_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Shared state & control handle for one dataset's follower task.
pub struct FollowerHandle {
    pub dataset: String,
    pub spec: RwLock<ReplicaSpec>,
    pub state: RwLock<FollowerState>,
    pub primary_head: Mutex<Option<u64>>,
    pub last_primary_commit_ms: Mutex<Option<i64>>,
    pub last_contact_boottime_ms: Mutex<Option<u64>>,
    pub last_error: Mutex<Option<String>>,
    pub paused: Mutex<bool>,
    pub stopped: Mutex<bool>,
    pub wake: Arc<Notify>,
    pub task_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl FollowerHandle {
    pub fn new(dataset: String, spec: ReplicaSpec, initial_state: FollowerState) -> Arc<Self> {
        let paused = matches!(initial_state, FollowerState::Paused);
        Arc::new(Self {
            dataset,
            spec: RwLock::new(spec),
            state: RwLock::new(initial_state),
            primary_head: Mutex::new(None),
            last_primary_commit_ms: Mutex::new(None),
            last_contact_boottime_ms: Mutex::new(None),
            last_error: Mutex::new(None),
            paused: Mutex::new(paused),
            stopped: Mutex::new(false),
            wake: Arc::new(Notify::new()),
            task_handle: Mutex::new(None),
        })
    }

    pub fn set_state(&self, st: FollowerState) {
        *self.state.write() = st;
    }

    pub fn note_contact(&self, primary_head: Option<u64>, commit_ts_ms: Option<i64>) {
        *self.last_contact_boottime_ms.lock() = Some(boottime_ms());
        if let Some(h) = primary_head {
            *self.primary_head.lock() = Some(h);
        }
        if let Some(ts) = commit_ts_ms {
            *self.last_primary_commit_ms.lock() = Some(ts);
        }
    }

    pub fn snapshot(&self, applied: u64, settings_tag: Option<String>) -> FollowerSnapshot {
        let spec = self.spec.read().clone();
        let now_boot = boottime_ms();
        let last_contact = *self.last_contact_boottime_ms.lock();
        let last_contact_age_ms = last_contact.map(|t| now_boot.saturating_sub(t));
        let max_contact_age_ms = spec.effective_max_contact_age_ms();
        let mut state = self.state.read().clone();
        let mut primary_head = *self.primary_head.lock();

        // Spec F10 §13.3 / R16: once lastContactAgeMs exceeds max_contact_age_ms,
        // the replica is Disconnected and primaryHead is unknown (`null`).
        let contact_stale = last_contact_age_ms.is_some_and(|age| age > max_contact_age_ms);
        if contact_stale && matches!(state, FollowerState::Following | FollowerState::CatchingUp) {
            state = FollowerState::Disconnected;
            primary_head = None;
        }

        let lag_commits = primary_head.map(|h| h.saturating_sub(applied));
        let lag_ms = if matches!(
            state,
            FollowerState::Disconnected | FollowerState::Bootstrapping
        ) {
            None
        } else if lag_commits == Some(0) {
            Some(0)
        } else {
            let now_wall = chrono::Utc::now().timestamp_millis();
            (*self.last_primary_commit_ms.lock())
                .map(|ts| now_wall.saturating_sub(ts).max(0) as u64)
                .or(last_contact_age_ms)
        };

        let last_error = state
            .detail()
            .map(str::to_string)
            .or_else(|| self.last_error.lock().clone());

        FollowerSnapshot {
            state: state.as_str().into(),
            primary_url: spec.primary.clone(),
            primary_dataset: spec.primary_dataset(&self.dataset).into(),
            advertise_primary: spec.advertise,
            applied,
            primary_head,
            lag_commits,
            lag_ms,
            last_contact_age_ms,
            last_contact_boottime_ms: last_contact,
            max_lag_commits: spec.max_lag_commits,
            max_lag_seconds: spec.max_lag_seconds,
            max_contact_age_ms,
            settings_tag,
            last_error,
        }
    }

    pub fn is_ready(&self, applied: u64) -> (bool, Option<String>) {
        let snap = self.snapshot(applied, None);
        match snap.state.as_str() {
            "following" | "catching-up" => {}
            other => {
                return (false, Some(format!("replica state is '{other}'")));
            }
        }
        if let Some(max_c) = snap.max_lag_commits
            && let Some(lag_c) = snap.lag_commits
            && lag_c > max_c
        {
            return (
                false,
                Some(format!("replica lag {lag_c} commits exceeds limit {max_c}")),
            );
        }
        if let Some(max_s) = snap.max_lag_seconds
            && let Some(lag_ms) = snap.lag_ms
            && lag_ms > max_s.saturating_mul(1000)
        {
            return (
                false,
                Some(format!("replica lag {}ms exceeds limit {}s", lag_ms, max_s)),
            );
        }
        (true, None)
    }
}

/// An open primary capture lease held for a downloading replica (spec F10 §2.3.2).
pub struct ActiveCapture {
    pub id: String,
    pub dataset: String,
    pub manifest: CaptureManifest,
    pub capture: Arc<BackupCapture>,
    pub created_at: Instant,
    pub last_activity: Mutex<Instant>,
    pub ttl: Duration,
}

impl ActiveCapture {
    pub fn touch(&self) {
        *self.last_activity.lock() = Instant::now();
    }

    pub fn is_expired(&self) -> bool {
        self.last_activity.lock().elapsed() > self.ttl
    }
}

/// Per-dataset cache of recent `(seq, record_hash)` pairs emitted on the primary stream.
#[derive(Default)]
struct DatasetHashCache {
    dataset_id: Option<uuid::Uuid>,
    entries: BTreeMap<u64, [u8; 32]>,
    order: VecDeque<u64>,
}

impl DatasetHashCache {
    fn get(&self, dataset_id: uuid::Uuid, seq: u64) -> Option<[u8; 32]> {
        if self.dataset_id != Some(dataset_id) {
            return None;
        }
        self.entries.get(&seq).copied()
    }

    fn insert(&mut self, dataset_id: uuid::Uuid, seq: u64, hash: [u8; 32]) {
        if self.dataset_id != Some(dataset_id) {
            self.dataset_id = Some(dataset_id);
            self.entries.clear();
            self.order.clear();
        }
        if self.entries.insert(seq, hash).is_none() {
            self.order.push_back(seq);
            while self.order.len() > MAX_CACHED_HASHES {
                if let Some(old) = self.order.pop_front() {
                    self.entries.remove(&old);
                }
            }
        }
    }
}

/// Prometheus replication metrics (all 12 series from spec F10 §2.6).
#[derive(Default)]
pub struct ReplicationMetrics {
    /// Per-dataset counters keyed by dataset name.
    pub per_dataset: RwLock<BTreeMap<String, DatasetMetrics>>,
}

#[derive(Default)]
pub struct DatasetMetrics {
    pub commits_applied: AtomicU64,
    pub bytes_received: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub errors_network: AtomicU64,
    pub errors_auth: AtomicU64,
    pub errors_diverged: AtomicU64,
    pub errors_storage: AtomicU64,
    pub errors_other: AtomicU64,
    pub reseeds: AtomicU64,
    pub min_commit_waits: AtomicU64,
    pub min_commit_timeouts: AtomicU64,
    pub min_commit_wait_ms_sum: AtomicU64,
    pub apply_ms_sum: AtomicU64,
    pub apply_count: AtomicU64,
    pub active_streams: AtomicI64,
}

impl ReplicationMetrics {
    pub fn dataset(&self, ds: &str) -> Arc<DatasetMetricsSnapshot> {
        let _ = ds;
        Arc::new(DatasetMetricsSnapshot)
    }

    pub fn with_dataset<F: FnOnce(&DatasetMetrics)>(&self, ds: &str, f: F) {
        if let Some(m) = self.per_dataset.read().get(ds) {
            f(m);
            return;
        }
        let mut map = self.per_dataset.write();
        let entry = map.entry(ds.to_string()).or_default();
        f(entry);
    }
}

pub struct DatasetMetricsSnapshot;

/// Readiness view for one dataset, consumed by `/$/ready` and `/$/ready/{ds}`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetReplicationReadiness {
    pub role: String,
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lag_commits: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lag_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_contact_age_ms: Option<u64>,
}

/// Process-wide replication coordinator mounted on [`AppState`].
pub struct ReplicationManager {
    pub config: ArcSwap<ReplicationConfig>,
    pub peers: Arc<PeerRoster>,
    pub captures: Mutex<BTreeMap<String, Arc<ActiveCapture>>>,
    pub followers: RwLock<BTreeMap<String, Arc<FollowerHandle>>>,
    pub metrics: ReplicationMetrics,
    hash_cache: Mutex<BTreeMap<String, DatasetHashCache>>,
    auth_policy_digest: ArcSwap<String>,
}

impl ReplicationManager {
    pub fn new(config: ReplicationConfig, peers: Arc<PeerRoster>) -> Arc<Self> {
        Arc::new(Self {
            config: ArcSwap::from_pointee(config),
            peers,
            captures: Mutex::new(BTreeMap::new()),
            followers: RwLock::new(BTreeMap::new()),
            metrics: ReplicationMetrics::default(),
            hash_cache: Mutex::new(BTreeMap::new()),
            auth_policy_digest: ArcSwap::from_pointee(String::new()),
        })
    }

    pub fn disabled() -> Arc<Self> {
        Self::new(ReplicationConfig::default(), PeerRoster::empty())
    }

    /// Look up a static mTLS peer by its verified leaf SPKI SHA-256 bytes.
    pub fn lookup_peer(&self, spki_sha256: &[u8; 32]) -> Option<StaticPeer> {
        let hex = sparkles::replication::hex_encode(spki_sha256);
        self.peers.lookup(&hex)
    }

    /// Compute and store the SHA-256 digest of the server's auth policy for `/$/replication/{ds}`.
    pub fn set_auth_policy_digest(&self, policy_bytes: Option<&[u8]>) {
        let digest = match policy_bytes {
            Some(b) => {
                let d: [u8; 32] = Sha256::digest(b).into();
                format!("sha256:{}", sparkles::replication::hex_encode(&d))
            }
            None => "none".into(),
        };
        self.auth_policy_digest.store(Arc::new(digest));
    }

    pub fn auth_policy_digest(&self) -> String {
        (**self.auth_policy_digest.load()).clone()
    }

    pub fn cached_record_hash(
        &self,
        ds: &str,
        dataset_id: uuid::Uuid,
        seq: u64,
    ) -> Option<[u8; 32]> {
        self.hash_cache
            .lock()
            .get(ds)
            .and_then(|c| c.get(dataset_id, seq))
    }

    pub fn note_record_hash(&self, ds: &str, dataset_id: uuid::Uuid, seq: u64, hash: [u8; 32]) {
        self.hash_cache
            .lock()
            .entry(ds.to_string())
            .or_default()
            .insert(dataset_id, seq, hash);
    }

    /// Prune expired captures and return count of currently active captures for `ds`.
    pub fn prune_and_count_captures(&self, ds: &str) -> usize {
        let mut map = self.captures.lock();
        map.retain(|_, c| !c.is_expired());
        map.values().filter(|c| c.dataset == ds).count()
    }

    pub fn insert_capture(&self, cap: Arc<ActiveCapture>) {
        self.captures.lock().insert(cap.id.clone(), cap);
    }

    pub fn get_capture(&self, ds: &str, id: &str) -> Option<Arc<ActiveCapture>> {
        let mut map = self.captures.lock();
        map.retain(|_, c| !c.is_expired());
        let c = map.get(id)?.clone();
        if c.dataset != ds {
            return None;
        }
        c.touch();
        Some(c)
    }

    pub fn remove_capture(&self, ds: &str, id: &str) -> bool {
        let mut map = self.captures.lock();
        if map.get(id).is_some_and(|c| c.dataset == ds) {
            map.remove(id);
            true
        } else {
            false
        }
    }

    pub fn list_captures(&self, ds: &str) -> Vec<serde_json::Value> {
        let mut map = self.captures.lock();
        map.retain(|_, c| !c.is_expired());
        map.values()
            .filter(|c| c.dataset == ds)
            .map(|c| {
                serde_json::json!({
                    "id": c.id,
                    "commit": c.manifest.commit.seq,
                    "expires": c.manifest.expires,
                    "files": c.manifest.files.len(),
                })
            })
            .collect()
    }

    pub fn follower(&self, ds: &str) -> Option<Arc<FollowerHandle>> {
        self.followers.read().get(ds).cloned()
    }

    /// Evaluate a dataset's replication readiness for `/$/ready` and `/$/ready/{ds}`.
    pub fn dataset_readiness(
        &self,
        ds: &str,
        store: &sparkles::store::Store,
    ) -> DatasetReplicationReadiness {
        let role = store.role();
        match role {
            Role::Primary => DatasetReplicationReadiness {
                role: "primary".into(),
                ready: true,
                reason: None,
                state: None,
                lag_commits: None,
                lag_ms: None,
                last_contact_age_ms: None,
            },
            Role::Demoted => DatasetReplicationReadiness {
                role: "demoted".into(),
                ready: true,
                reason: None,
                state: Some("demoted".into()),
                lag_commits: None,
                lag_ms: None,
                last_contact_age_ms: None,
            },
            Role::Replica { .. } => {
                let applied = store.head_commit().seq;
                if let Some(fh) = self.follower(ds) {
                    let snap = fh.snapshot(applied, None);
                    let (ready, reason) = fh.is_ready(applied);
                    DatasetReplicationReadiness {
                        role: "replica".into(),
                        ready,
                        reason,
                        state: Some(snap.state),
                        lag_commits: snap.lag_commits,
                        lag_ms: snap.lag_ms,
                        last_contact_age_ms: snap.last_contact_age_ms,
                    }
                } else {
                    // Existing replica dataset without active follower config stays read-only paused.
                    DatasetReplicationReadiness {
                        role: "replica".into(),
                        ready: false,
                        reason: Some("replica follower is not configured (paused)".into()),
                        state: Some("paused".into()),
                        lag_commits: None,
                        lag_ms: None,
                        last_contact_age_ms: None,
                    }
                }
            }
        }
    }

    /// Check if a dataset is currently a replica whose configured `advertise` is true,
    /// returning its primary URL for `403 read-replica` error bodies.
    pub fn advertised_primary(&self, ds: &str, store: &sparkles::store::Store) -> Option<String> {
        if let Some(fh) = self.follower(ds) {
            let spec = fh.spec.read();
            if spec.advertise {
                return Some(spec.primary.clone());
            }
            return None;
        }
        let _ = store;
        None
    }

    /// Start configured follower tasks, guard unconfigured existing replicas, and start
    /// periodic capture TTL & peer-roster maintenance tasks.
    pub fn start_background(self: &Arc<Self>, st: Arc<AppState>) {
        // 1. Spawn configured followers.
        let cfg = self.config.load_full();
        for spec in &cfg.replicas {
            follower::spawn_or_replace(st.clone(), spec.dataset.clone(), spec.clone());
        }

        // 2. Warn about existing replica datasets on disk that have no configured follower:
        // they stay read-only and paused, never silently turning into primaries (§2.1, §6).
        for (name, ds) in st.open_datasets() {
            if ds.store.role().is_replica() && !cfg.replicas.iter().any(|r| r.dataset == name) {
                tracing::warn!(
                    target: "sparkles::replication",
                    dataset = %name,
                    "dataset is a replica on disk but has no configured upstream; staying read-only (paused)"
                );
            }
        }

        // 3. Periodic capture sweeper + peer roster mtime reloader (every 30s).
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.tick().await;
            loop {
                interval.tick().await;
                {
                    let mut map = mgr.captures.lock();
                    map.retain(|_, c| !c.is_expired());
                }
                if let Some(res) = mgr.peers.reload_if_changed() {
                    match res {
                        Ok(()) => tracing::info!(
                            target: "sparkles::replication",
                            "peer roster reloaded (file changed)"
                        ),
                        Err(e) => tracing::error!(
                            target: "sparkles::replication",
                            "peer roster reload failed: {e:#}"
                        ),
                    }
                }
            }
        });
    }

    /// Reload replication config & peer roster on SIGHUP (spec F10 §7).
    pub fn reload_on_sighup(&self, st: &Arc<AppState>) {
        if let Err(e) = self.peers.reload() {
            tracing::error!(target: "sparkles::replication", "peer roster reload failed: {e:#}");
        }
        let cfg = self.config.load_full();
        if cfg.config_file.is_some() {
            match cfg.reload_file() {
                Ok((new_replicas, inline_peers)) => {
                    if !inline_peers.is_empty()
                        && let Err(e) = self.peers.replace_inline(inline_peers)
                    {
                        tracing::error!(
                            target: "sparkles::replication",
                            "inline peer roster reload failed: {e:#}"
                        );
                    }
                    // Update existing follower specs dynamically (lag bounds, token file, etc.).
                    for spec in &new_replicas {
                        if let Some(fh) = self.follower(&spec.dataset) {
                            *fh.spec.write() = spec.clone();
                            fh.wake.notify_one();
                        } else {
                            follower::spawn_or_replace(
                                st.clone(),
                                spec.dataset.clone(),
                                spec.clone(),
                            );
                        }
                    }
                    let mut updated = (*cfg).clone();
                    updated.replicas = new_replicas;
                    self.config.store(Arc::new(updated));
                    tracing::info!(
                        target: "sparkles::replication",
                        "replication configuration reloaded"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        target: "sparkles::replication",
                        "replication configuration reload failed: {e:#}"
                    );
                }
            }
        }
    }

    /// Render the 12 Prometheus replication metrics specified in F10 §2.6.
    pub fn render_metrics(&self, st: &AppState, out: &mut String) {
        use std::fmt::Write as _;

        let mut roles: Vec<(String, &'static str, u64, Option<FollowerSnapshot>, usize)> =
            Vec::new();
        for (name, ds) in st.open_datasets() {
            let role = ds.store.role();
            let applied = ds.store.head_commit().seq;
            let snap = if role.is_replica() {
                self.follower(&name).map(|f| f.snapshot(applied, None))
            } else {
                None
            };
            let followers = ds.store.replication_file().followers.len();
            roles.push((name, role.as_str(), applied, snap, followers));
        }
        // Also include bootstrapping replicas not yet opened in AppState.
        for (name, fh) in self.followers.read().iter() {
            if !roles.iter().any(|(n, _, _, _, _)| n == name) {
                roles.push((name.clone(), "replica", 0, Some(fh.snapshot(0, None)), 0));
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_role Current replication role per dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_role gauge");
        for (ds, role, _, _, _) in &roles {
            for r in ["primary", "replica", "demoted"] {
                let v = i32::from(*role == r);
                let _ = writeln!(
                    out,
                    "sparkles_replication_role{{dataset=\"{ds}\",role=\"{r}\"}} {v}"
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_state Current replica follower state per dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_state gauge");
        for (ds, _, _, snap, _) in &roles {
            if let Some(s) = snap {
                for st_name in [
                    "bootstrapping",
                    "catching-up",
                    "following",
                    "paused",
                    "disconnected",
                    "stalled",
                    "diverged",
                ] {
                    let v = i32::from(s.state == st_name);
                    let _ = writeln!(
                        out,
                        "sparkles_replication_state{{dataset=\"{ds}\",state=\"{st_name}\"}} {v}"
                    );
                }
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_lag_commits Commits behind the primary."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_lag_commits gauge");
        for (ds, _, _, snap, _) in &roles {
            if let Some(s) = snap
                && let Some(lag) = s.lag_commits
            {
                let _ = writeln!(
                    out,
                    "sparkles_replication_lag_commits{{dataset=\"{ds}\"}} {lag}"
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_lag_seconds Estimated replication lag in seconds."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_lag_seconds gauge");
        for (ds, _, _, snap, _) in &roles {
            if let Some(s) = snap
                && let Some(lag_ms) = s.lag_ms
            {
                let _ = writeln!(
                    out,
                    "sparkles_replication_lag_seconds{{dataset=\"{ds}\"}} {:.6}",
                    lag_ms as f64 / 1000.0
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_last_contact_age_seconds Monotonic seconds since last primary contact."
        );
        let _ = writeln!(
            out,
            "# TYPE sparkles_replication_last_contact_age_seconds gauge"
        );
        for (ds, _, _, snap, _) in &roles {
            if let Some(s) = snap
                && let Some(age_ms) = s.last_contact_age_ms
            {
                let _ = writeln!(
                    out,
                    "sparkles_replication_last_contact_age_seconds{{dataset=\"{ds}\"}} {:.6}",
                    age_ms as f64 / 1000.0
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_followers Known replication followers per primary dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_followers gauge");
        for (ds, role, _, _, followers) in &roles {
            if *role == "primary" {
                let _ = writeln!(
                    out,
                    "sparkles_replication_followers{{dataset=\"{ds}\"}} {followers}"
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_captures_active Active capture leases per dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_captures_active gauge");
        for (ds, _, _, _, _) in &roles {
            let active = self.prune_and_count_captures(ds);
            let _ = writeln!(
                out,
                "sparkles_replication_captures_active{{dataset=\"{ds}\"}} {active}"
            );
        }

        let per = self.metrics.per_dataset.read();
        let _ = writeln!(
            out,
            "# HELP sparkles_replication_commits_applied_total Total commits applied by replication."
        );
        let _ = writeln!(
            out,
            "# TYPE sparkles_replication_commits_applied_total counter"
        );
        for (ds, m) in per.iter() {
            let _ = writeln!(
                out,
                "sparkles_replication_commits_applied_total{{dataset=\"{ds}\"}} {}",
                m.commits_applied.load(Ordering::Relaxed)
            );
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_bytes_total Bytes transferred for replication."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_bytes_total counter");
        for (ds, m) in per.iter() {
            let _ = writeln!(
                out,
                "sparkles_replication_bytes_total{{dataset=\"{ds}\",direction=\"in\"}} {}",
                m.bytes_received.load(Ordering::Relaxed)
            );
            let _ = writeln!(
                out,
                "sparkles_replication_bytes_total{{dataset=\"{ds}\",direction=\"out\"}} {}",
                m.bytes_sent.load(Ordering::Relaxed)
            );
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_errors_total Replication errors by kind."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_errors_total counter");
        for (ds, m) in per.iter() {
            for (kind, val) in [
                ("network", m.errors_network.load(Ordering::Relaxed)),
                ("auth", m.errors_auth.load(Ordering::Relaxed)),
                ("diverged", m.errors_diverged.load(Ordering::Relaxed)),
                ("storage", m.errors_storage.load(Ordering::Relaxed)),
                ("other", m.errors_other.load(Ordering::Relaxed)),
            ] {
                let _ = writeln!(
                    out,
                    "sparkles_replication_errors_total{{dataset=\"{ds}\",kind=\"{kind}\"}} {val}"
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_reseeds_total Total replica reseeds."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_reseeds_total counter");
        for (ds, m) in per.iter() {
            let _ = writeln!(
                out,
                "sparkles_replication_reseeds_total{{dataset=\"{ds}\"}} {}",
                m.reseeds.load(Ordering::Relaxed)
            );
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_min_commit_waits_total Read-your-writes minCommit waits and timeouts."
        );
        let _ = writeln!(
            out,
            "# TYPE sparkles_replication_min_commit_waits_total counter"
        );
        for (ds, m) in per.iter() {
            let _ = writeln!(
                out,
                "sparkles_replication_min_commit_waits_total{{dataset=\"{ds}\",outcome=\"ok\"}} {}",
                m.min_commit_waits
                    .load(Ordering::Relaxed)
                    .saturating_sub(m.min_commit_timeouts.load(Ordering::Relaxed))
            );
            let _ = writeln!(
                out,
                "sparkles_replication_min_commit_waits_total{{dataset=\"{ds}\",outcome=\"timeout\"}} {}",
                m.min_commit_timeouts.load(Ordering::Relaxed)
            );
        }
    }
}

/// Mount all replication HTTP and health routes.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/$/replication/{ds}", get(primary::status))
        .route("/$/replication/{ds}/commits", get(primary::commits))
        .route(
            "/$/replication/{ds}/captures",
            post(primary::create_capture),
        )
        .route(
            "/$/replication/{ds}/captures/{id}",
            get(primary::get_capture).delete(primary::delete_capture),
        )
        .route(
            "/$/replication/{ds}/captures/{id}/files/{*path}",
            get(primary::download_piece),
        )
        .route("/$/replication/{ds}/settings", get(primary::settings))
        .route("/$/replication/{ds}/promote", post(admin::promote))
        .route("/$/replication/{ds}/demote", post(admin::demote))
        .route("/$/replication/{ds}/follow", post(admin::follow))
        .route("/$/replication/{ds}/pause", post(admin::pause))
        .route("/$/replication/{ds}/resume", post(admin::resume))
        .route("/$/replication/{ds}/reseed", post(admin::reseed))
        .route("/$/health/primary", get(admin::health_primary))
        .route("/$/health/replica", get(admin::health_replica))
        .route("/$/health/read", get(admin::health_read))
}
