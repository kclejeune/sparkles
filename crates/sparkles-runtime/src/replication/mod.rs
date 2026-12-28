//! F10 Phase 2a replication manager, HTTP handlers, follower runtime and CLI.

pub mod admin;
pub mod cli;
pub mod config;
pub mod follower;
pub mod primary;

use crate::state::AppState;
use arc_swap::ArcSwap;
use axum::Router;
use axum::routing::{get, post};
use config::{PeerRoster, ReplicaSpec, ReplicationConfig, StaticPeer};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sparkles::replication::{CaptureManifest, Role, SEED_DIR_PREFIX, boottime_ms};
use sparkles::store::BackupCapture;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// RFC 9651 Structured Field header naming replica status on responses (spec F10 §2.5).
pub const SPARKLES_REPLICATION: &str = "sparkles-replication";
/// Next commit sequence cursor returned by `GET /api/v1/datasets/{ds}/replication/commits`.
pub const SPARKLES_REPLICATION_NEXT: &str = "sparkles-replication-next";
/// Followed settings SHA-256 tag returned by primary replication endpoints.
pub const SPARKLES_SETTINGS_TAG: &str = "sparkles-settings-tag";
/// Minimum commit required on a read request (`Sparkles-Min-Commit`).
pub const SPARKLES_MIN_COMMIT: &str = "sparkles-min-commit";
/// Maximum wait seconds for `Sparkles-Min-Commit` (`Sparkles-Min-Commit-Wait`).
pub const SPARKLES_MIN_COMMIT_WAIT: &str = "sparkles-min-commit-wait";
/// Previous record hash supplied by a follower on stream continuation.
pub const SPARKLES_REPLICATION_PREV_HASH: &str = "sparkles-replication-prev-hash";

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

    /// The failure that this state itself reports.
    fn failure(&self) -> Option<ReplicationFailure> {
        match self {
            FollowerState::Stalled(_) => Some(ReplicationFailure::StorageFull),
            FollowerState::Diverged(_) => Some(ReplicationFailure::Diverged),
            _ => None,
        }
    }
}

/// Why a follower last failed, as its status reports it. The cause can name files, hosts
/// and what the primary answered, so [`FollowerHandle::fail`] writes it to the log only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicationFailure {
    /// the replica's own settings, such as its primary URL, credentials or certificates
    ReplicaConfiguration,
    /// no answer, or one that broke off
    PrimaryUnreachable,
    /// `401` or `403`
    PrimaryAuth,
    /// another status that is no success
    PrimaryRefused,
    /// an answer that is not a valid part of the commit stream
    InvalidResponse,
    /// the first copy of the dataset
    Bootstrap,
    /// a copy of a capture in place of commits
    CatchUp,
    Apply,
    SettingsSync,
    StorageFull,
    Diverged,
}

impl ReplicationFailure {
    /// The `lastErrorCode` of the status.
    pub fn code(self) -> &'static str {
        match self {
            Self::ReplicaConfiguration => "replica-configuration",
            Self::PrimaryUnreachable => "primary-unreachable",
            Self::PrimaryAuth => "primary-auth",
            Self::PrimaryRefused => "primary-refused",
            Self::InvalidResponse => "invalid-response",
            Self::Bootstrap => "bootstrap-failed",
            Self::CatchUp => "catch-up-failed",
            Self::Apply => "apply-failed",
            Self::SettingsSync => "settings-sync-failed",
            Self::StorageFull => "storage-full",
            Self::Diverged => "diverged",
        }
    }

    /// The `lastError` of the status.
    pub fn message(self) -> &'static str {
        match self {
            Self::ReplicaConfiguration => {
                "the replica cannot connect with its primary URL, credentials or TLS settings; the server's log holds the details"
            }
            Self::PrimaryUnreachable => {
                "the primary did not answer or its answer broke off; the server's log holds the details"
            }
            Self::PrimaryAuth => {
                "the primary refused the replica's credentials; the server's log holds the details"
            }
            Self::PrimaryRefused => {
                "the primary refused the request for commits; the server's log holds the details"
            }
            Self::InvalidResponse => {
                "the primary's answer is not a valid commit stream; the server's log holds the details"
            }
            Self::Bootstrap => {
                "the first copy of the dataset from the primary failed; the server's log holds the details"
            }
            Self::CatchUp => {
                "the copy of a capture from the primary failed; the server's log holds the details"
            }
            Self::Apply => {
                "commits of the primary could not be applied; the server's log holds the details"
            }
            Self::SettingsSync => {
                "the settings of the primary could not be applied; the server's log holds the details"
            }
            Self::StorageFull => {
                "the replica has too little free disk space for the next commits; the server's log holds the details"
            }
            Self::Diverged => {
                "the replica diverged from its primary and needs a reseed; the server's log holds the details"
            }
        }
    }
}

/// Snapshot of follower status for `/api/v1/datasets/{ds}/replication`, `/api/v1/datasets/{ds}/ready`, and headers.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<String>,
}

#[cfg(any(test, feature = "failpoints"))]
pub type BlockingHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Shared state & control handle for one dataset's follower task.
pub struct FollowerHandle {
    pub dataset: String,
    pub spec: RwLock<ReplicaSpec>,
    pub state: RwLock<FollowerState>,
    /// Validated dataset UUID that current `primary_head` / lag / contact evidence belongs to.
    pub observed_dataset_id: Mutex<Option<uuid::Uuid>>,
    pub primary_head: Mutex<Option<u64>>,
    /// `CLOCK_BOOTTIME` millisecond when the follower first observed `primary_head > applied`,
    /// cleared to `None` once caught up (`applied >= primary_head`; spec F10 §13.3, P2-2).
    pub lag_since_boottime_ms: Mutex<Option<u64>>,
    pub last_contact_boottime_ms: Mutex<Option<u64>>,
    /// The last failure other than one of the settings.
    pub last_error: Mutex<Option<ReplicationFailure>>,
    /// Whether the last copy of the settings failed. It is kept apart from `last_error`,
    /// because other failures come and go before the next copy succeeds.
    settings_failed: AtomicBool,
    /// Sticky divergence reason preserved independently of the operator's `paused` flag
    /// until the follower handle is replaced by a successful reseed or role transition.
    pub diverged: Mutex<Option<String>>,
    pub paused: Mutex<bool>,
    pub stopped: Arc<Mutex<bool>>,
    pub wake: Arc<Notify>,
    pub task_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    running: Mutex<std::sync::Weak<follower::RunSlot>>,
    /// Held inside every blocking apply / settings / lineage / adoption / bootstrap job
    /// via `lock_owned()` so administrative role transitions wait for in-flight blocking
    /// work to finish even if the async follower task is aborted (P1-1, P1-8).
    pub work_lock: Arc<tokio::sync::Mutex<()>>,
    /// Maximum commit-stream HTTP response body size before falling back to verified
    /// capture adoption (defaults to 64 MiB; P1-7).
    pub max_stream_body_bytes: AtomicU64,
    /// Optional test hook invoked inside blocking follower mutations (for barrier tests).
    #[cfg(any(test, feature = "failpoints"))]
    pub blocking_hook: Mutex<Option<BlockingHook>>,
}

impl FollowerHandle {
    pub fn new(dataset: String, spec: ReplicaSpec, initial_state: FollowerState) -> Arc<Self> {
        let paused = matches!(initial_state, FollowerState::Paused);
        let diverged = match &initial_state {
            FollowerState::Diverged(msg) => Some(msg.clone()),
            _ => None,
        };
        Arc::new(Self {
            dataset,
            spec: RwLock::new(spec),
            state: RwLock::new(initial_state),
            observed_dataset_id: Mutex::new(None),
            primary_head: Mutex::new(None),
            lag_since_boottime_ms: Mutex::new(None),
            last_contact_boottime_ms: Mutex::new(None),
            last_error: Mutex::new(None),
            settings_failed: AtomicBool::new(false),
            diverged: Mutex::new(diverged),
            paused: Mutex::new(paused),
            stopped: Arc::new(Mutex::new(false)),
            wake: Arc::new(Notify::new()),
            task_handle: Mutex::new(None),
            running: Default::default(),
            work_lock: Arc::new(tokio::sync::Mutex::new(())),
            max_stream_body_bytes: AtomicU64::new(follower::DEFAULT_MAX_STREAM_BODY_BYTES as u64),
            #[cfg(any(test, feature = "failpoints"))]
            blocking_hook: Mutex::new(None),
        })
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_blocking_hook(&self, phase: &str) {
        let hook = self.blocking_hook.lock().clone();
        if let Some(h) = hook {
            h(phase);
        }
    }

    /// Report `failure` in the status and write its `cause` to the log.
    pub fn fail(&self, failure: ReplicationFailure, cause: impl std::fmt::Display) {
        tracing::warn!(
            target: "sparkles::replication",
            dataset = %self.dataset,
            code = failure.code(),
            "replication failed: {cause}"
        );
        if failure == ReplicationFailure::SettingsSync {
            self.settings_failed.store(true, Ordering::Release);
            // the primary answered before the copy, so an older failure is over
            *self.last_error.lock() = None;
        } else {
            *self.last_error.lock() = Some(failure);
        }
    }

    /// The failure that the status reports. A failed copy of the settings shows once no
    /// other failure hides it.
    pub fn last_failure(&self) -> Option<ReplicationFailure> {
        let last = *self.last_error.lock();
        last.or_else(|| {
            self.settings_failed
                .load(Ordering::Acquire)
                .then_some(ReplicationFailure::SettingsSync)
        })
    }

    /// Clear the last failure once the primary's answer was used. A failed copy of the
    /// settings stays until [`settings_synced`](Self::settings_synced).
    pub fn recovered(&self) {
        *self.last_error.lock() = None;
    }

    /// Clear a failed copy of the settings, since the replica now has the primary's.
    pub fn settings_synced(&self) {
        self.settings_failed.store(false, Ordering::Release);
    }

    pub fn set_state(&self, st: FollowerState) {
        if let FollowerState::Diverged(ref msg) = st {
            *self.diverged.lock() = Some(msg.clone());
        }
        *self.state.write() = st;
    }

    pub fn diverged_reason(&self) -> Option<String> {
        self.diverged
            .lock()
            .clone()
            .or_else(|| match &*self.state.read() {
                FollowerState::Diverged(m) => Some(m.clone()),
                _ => None,
            })
    }

    pub fn is_diverged(&self) -> bool {
        self.diverged_reason().is_some()
    }

    /// Clear cached primary head, contact time, and lag timer when the replica adopts a
    /// new dataset identity on failover so observations from the prior lineage cannot cause
    /// phantom lag against the replacement primary (P2-1).
    pub fn reset_observations(&self) {
        let mut obs_id = self.observed_dataset_id.lock();
        let mut head = self.primary_head.lock();
        let mut last_contact = self.last_contact_boottime_ms.lock();
        let mut lag_since = self.lag_since_boottime_ms.lock();
        *obs_id = None;
        *head = None;
        *last_contact = None;
        *lag_since = None;
    }

    /// Record verified primary contact with a validated `(dataset_id, primary_head)` and
    /// update `CLOCK_BOOTTIME`-based lag tracking coherently (P2-2, P2-1). Preserves the
    /// greatest validated `primary_head` within the same `dataset_id` so stale same-lineage
    /// responses cannot lower observed lag, while resetting monotonic state when the
    /// validated dataset identity changes.
    pub fn note_contact(&self, dataset_id: uuid::Uuid, applied: u64, primary_head: u64) -> u64 {
        let now = boottime_ms();
        let mut obs_id = self.observed_dataset_id.lock();
        let mut head = self.primary_head.lock();
        let mut last_contact = self.last_contact_boottime_ms.lock();
        let mut lag_since = self.lag_since_boottime_ms.lock();
        let same_lineage = *obs_id == Some(dataset_id);
        let effective = if same_lineage {
            head.map_or(primary_head, |prev| prev.max(primary_head))
        } else {
            *obs_id = Some(dataset_id);
            *lag_since = None;
            primary_head
        };
        *head = Some(effective);
        *last_contact = Some(now);
        if effective > applied {
            lag_since.get_or_insert(now);
        } else {
            *lag_since = None;
        }
        effective
    }

    /// Record verified primary contact and publish `CatchingUp`/`Following` atomically under
    /// the `stopped -> paused` control locks (matching `admin::pause` / `admin::resume`), so a
    /// concurrent pause or stop acknowledgement can never be overwritten. Returns `false` if the
    /// follower is already stopped, paused, or diverged.
    pub fn record_contact_and_state(
        &self,
        dataset_id: uuid::Uuid,
        applied: u64,
        primary_head: u64,
    ) -> bool {
        let stopped = self.stopped.lock();
        let paused = self.paused.lock();
        if *stopped || *paused || self.is_diverged() {
            return false;
        }
        let effective = self.note_contact(dataset_id, applied, primary_head);
        if effective > applied {
            self.set_state(FollowerState::CatchingUp);
        } else {
            self.set_state(FollowerState::Following);
        }
        true
    }

    /// Record a validated same-lineage status observation while paused.
    ///
    /// Ignores any response whose `remote_head` is strictly below previously validated
    /// `primary_head` evidence for the same `dataset_id` so a stale status probe while
    /// paused can neither erase existing lag nor refresh `last_contact_boottime_ms` across
    /// a pause/resume cycle.
    pub fn note_paused_observation(&self, dataset_id: uuid::Uuid, applied: u64, remote_head: u64) {
        let now = boottime_ms();
        let mut obs_id = self.observed_dataset_id.lock();
        let mut head = self.primary_head.lock();
        let mut last_contact = self.last_contact_boottime_ms.lock();
        let mut lag_since = self.lag_since_boottime_ms.lock();
        let same_lineage = *obs_id == Some(dataset_id);
        if same_lineage
            && let Some(prev) = *head
            && remote_head < prev
        {
            return;
        }
        let effective = if same_lineage {
            head.map_or(remote_head, |prev| prev.max(remote_head))
        } else {
            *obs_id = Some(dataset_id);
            *lag_since = None;
            remote_head
        };
        *head = Some(effective);
        *last_contact = Some(now);
        if effective > applied {
            lag_since.get_or_insert(now);
        } else {
            *lag_since = None;
        }
    }

    /// Update observed primary head without modifying last contact time (used when a
    /// response reports a newer primary head while catching up). Never lowers a previously
    /// validated primary head within the same `dataset_id`, while resetting monotonic state
    /// if the validated dataset identity changed.
    pub fn note_progress(&self, dataset_id: uuid::Uuid, applied: u64, primary_head: Option<u64>) {
        let now = boottime_ms();
        if let Some(h) = primary_head {
            let mut obs_id = self.observed_dataset_id.lock();
            let mut head = self.primary_head.lock();
            let mut last_contact = self.last_contact_boottime_ms.lock();
            let mut lag_since = self.lag_since_boottime_ms.lock();
            let same_lineage = *obs_id == Some(dataset_id);
            let effective = if same_lineage {
                head.map_or(h, |prev| prev.max(h))
            } else {
                *obs_id = Some(dataset_id);
                *last_contact = None;
                *lag_since = None;
                h
            };
            *head = Some(effective);
            if effective > applied {
                lag_since.get_or_insert(now);
            } else {
                *lag_since = None;
            }
        }
    }

    pub fn snapshot(
        &self,
        dataset_id: Option<uuid::Uuid>,
        applied: u64,
        settings_tag: Option<String>,
    ) -> FollowerSnapshot {
        let spec = self.spec.read().clone();
        let now_boot = boottime_ms();
        let mut state = self
            .diverged_reason()
            .map(FollowerState::Diverged)
            .unwrap_or_else(|| self.state.read().clone());
        // Acquire all four observation locks in canonical order so readers never see a
        // torn mix of prior- and replacement-lineage evidence, and scope observations to
        // the store's current dataset UUID (P2-2).
        let (obs_id, stored_primary_head, stored_last_contact, stored_lag_since) = {
            let obs_id = self.observed_dataset_id.lock();
            let head = self.primary_head.lock();
            let last_contact = self.last_contact_boottime_ms.lock();
            let lag_since = self.lag_since_boottime_ms.lock();
            (*obs_id, *head, *last_contact, *lag_since)
        };
        let lineage_matches = match dataset_id {
            Some(id) => obs_id == Some(id),
            None => true,
        };
        let (mut primary_head, last_contact, lag_since) = if lineage_matches {
            (stored_primary_head, stored_last_contact, stored_lag_since)
        } else {
            if matches!(state, FollowerState::Following) {
                state = FollowerState::CatchingUp;
            }
            (None, None, None)
        };
        let last_contact_age_ms = last_contact.map(|t| now_boot.saturating_sub(t));
        let max_contact_age_ms = spec.effective_max_contact_age_ms();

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
        ) || primary_head.is_none()
        {
            None
        } else if lag_commits == Some(0) {
            Some(0)
        } else {
            lag_since.map(|t0| now_boot.saturating_sub(t0))
        };

        let last_error = state.failure().or_else(|| self.last_failure());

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
            last_error: last_error.map(|f| f.message().into()),
            last_error_code: last_error.map(|f| f.code().into()),
        }
    }

    pub fn ready_from_snapshot(snap: &FollowerSnapshot) -> (bool, Option<String>) {
        match snap.state.as_str() {
            "following" | "catching-up" => {}
            other => {
                return (false, Some(format!("replica state is '{other}'")));
            }
        }
        // Require at least one verified primary contact and known head before reporting ready (P2-2).
        if snap.last_contact_boottime_ms.is_none() || snap.primary_head.is_none() {
            return (
                false,
                Some("replica has not established verified primary contact".into()),
            );
        }
        if (snap.max_lag_commits.is_some() && snap.lag_commits.is_none())
            || (snap.max_lag_seconds.is_some() && snap.lag_ms.is_none())
        {
            return (false, Some("replica lag is unknown".into()));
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

    pub fn is_ready(&self, dataset_id: Option<uuid::Uuid>, applied: u64) -> (bool, Option<String>) {
        let snap = self.snapshot(dataset_id, applied, None);
        Self::ready_from_snapshot(&snap)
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

/// Slot in the capture registry: reserved atomically while building so concurrent
/// `POST /captures` requests cannot exceed `--replication-max-captures` (P1-10).
pub enum CaptureSlot {
    Building { dataset: String },
    Ready(Arc<ActiveCapture>),
}

impl CaptureSlot {
    fn dataset(&self) -> &str {
        match self {
            CaptureSlot::Building { dataset, .. } => dataset,
            CaptureSlot::Ready(c) => &c.dataset,
        }
    }

    fn is_expired(&self) -> bool {
        match self {
            // Building slots are RAII-owned by the builder job via `CaptureReservation`
            // and must never be swept while the builder still holds capture resources (P2-1).
            CaptureSlot::Building { .. } => false,
            CaptureSlot::Ready(c) => c.is_expired(),
        }
    }
}

/// Outcome of epoch-synchronized capture publication.
pub enum CaptureCommitOutcome {
    Committed,
    Superseded,
    ReservationMissing,
}

/// RAII guard for a reserved capture slot; releases the slot if building fails or cancels.
pub struct CaptureReservation {
    mgr: Arc<ReplicationManager>,
    id: String,
    committed: bool,
}

impl CaptureReservation {
    /// Promote this `Building` slot to `Ready` atomically with store history-epoch
    /// validation so a concurrent same-head replacement cannot interleave between the final
    /// epoch check and capture registration (P1-1).
    pub fn commit_for_epoch(
        mut self,
        cap: Arc<ActiveCapture>,
        store: &sparkles::store::Store,
        expected: sparkles::store::HistoryEpoch,
    ) -> CaptureCommitOutcome {
        store
            .with_history_epoch_checked(expected, || {
                let mut map = self.mgr.captures.lock();
                if matches!(map.get(&self.id), Some(CaptureSlot::Building { .. })) {
                    map.insert(self.id.clone(), CaptureSlot::Ready(cap));
                    self.committed = true;
                    CaptureCommitOutcome::Committed
                } else {
                    CaptureCommitOutcome::ReservationMissing
                }
            })
            .unwrap_or(CaptureCommitOutcome::Superseded)
    }
}

impl Drop for CaptureReservation {
    fn drop(&mut self) {
        if !self.committed {
            let mut map = self.mgr.captures.lock();
            if matches!(map.get(&self.id), Some(CaptureSlot::Building { .. })) {
                map.remove(&self.id);
            }
        }
    }
}

/// Remove abandoned `databases/.seed-*` staging directories left behind by an interrupted
/// server-side bootstrap, catch-up, or reseed (P2-6).
pub fn cleanup_server_seed_dirs(data_dir: &Path) {
    let databases = data_dir.join("databases");
    let Ok(entries) = std::fs::read_dir(&databases) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(SEED_DIR_PREFIX)
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && let Err(e) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!(
                target: "sparkles::replication",
                dir = %entry.path().display(),
                error = %e,
                "failed to clean up abandoned server replication staging directory"
            );
        }
    }
}

/// Prometheus replication metrics (all 12 series from spec F10 §2.6).
#[derive(Default)]
pub struct ReplicationMetrics {
    /// Per-dataset counters keyed by dataset name.
    pub per_dataset: RwLock<BTreeMap<String, Arc<DatasetMetrics>>>,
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
    /// Resolve (or insert) the per-label atomic metrics handle at recording time so
    /// counters are bucketed into the active label (named slot or `$other`) without
    /// acquiring `per_dataset` locks across epoch fences.
    ///
    /// Resolves the `Metrics` label while holding `per_dataset.write()` so a concurrent
    /// `commit_delete_with` or `rename_with` cannot remove the shared label between
    /// label resolution and `per_dataset` insertion.
    pub fn dataset_handle(&self, metrics: &crate::obs::Metrics, ds: &str) -> Arc<DatasetMetrics> {
        if !ds.starts_with('$')
            && let Some(m) = self.per_dataset.read().get(ds)
        {
            return Arc::clone(m);
        }
        let mut map = self.per_dataset.write();
        let label = metrics.dataset_label(Some(ds));
        Arc::clone(map.entry(label).or_default())
    }

    pub fn with_dataset<F: FnOnce(&DatasetMetrics)>(
        &self,
        metrics: &crate::obs::Metrics,
        ds: &str,
        f: F,
    ) {
        let handle = self.dataset_handle(metrics, ds);
        f(&handle);
    }

    /// Resolve (or insert) the per-label atomic metrics handle bound to a specific dataset
    /// opening `(ds, open_id)`, synchronized with dataset deletion and rename.
    ///
    /// If `(ds, open_id)` is no longer the live catalog opening (for example, an in-flight
    /// commit stream on a catalog memory dataset whose deletion finished without draining),
    /// this returns the shared `$other` counter handle without allocating a named label for
    /// `ds` in `Metrics` or inserting a stale `ds` key into `per_dataset`.
    pub fn dataset_handle_for_opening(
        &self,
        st: &crate::state::AppState,
        ds: &str,
        open_id: u64,
    ) -> Arc<DatasetMetrics> {
        {
            let per = self.per_dataset.read();
            if st.is_live_opening(ds, open_id) {
                if !ds.starts_with('$')
                    && let Some(m) = per.get(ds)
                {
                    return Arc::clone(m);
                }
            } else if let Some(m) = per.get(crate::obs::OTHER) {
                return Arc::clone(m);
            }
        }
        let mut map = self.per_dataset.write();
        let label = if st.is_live_opening(ds, open_id) {
            st.metrics.dataset_label(Some(ds))
        } else {
            crate::obs::OTHER.to_string()
        };
        Arc::clone(map.entry(label).or_default())
    }

    pub fn with_dataset_for_opening<F: FnOnce(&DatasetMetrics)>(
        &self,
        st: &crate::state::AppState,
        ds: &str,
        open_id: u64,
        f: F,
    ) {
        let handle = self.dataset_handle_for_opening(st, ds, open_id);
        f(&handle);
    }

    /// Drop a deleted dataset's named counter series while preserving `$other`, running
    /// `f` (typically `Metrics::commit_delete`) under the same `per_dataset` write lock
    /// so concurrent writers cannot observe a stale label and re-insert `ds` after delete.
    pub fn commit_delete_with(&self, ds: &str, f: impl FnOnce()) {
        let mut map = self.per_dataset.write();
        if !ds.starts_with('$') {
            map.remove(ds);
        }
        f();
    }

    /// Move a renamed dataset's named counter series to `to` while preserving `$other`,
    /// running `f` (typically `Metrics::move_rename_series`) under the same `per_dataset`
    /// write lock so concurrent writers cannot split `Metrics` and `ReplicationMetrics`.
    pub fn rename_with(&self, from: &str, to: &str, f: impl FnOnce()) {
        let mut map = self.per_dataset.write();
        if from != to
            && !from.starts_with('$')
            && !to.starts_with('$')
            && let Some(entry) = map.remove(from)
        {
            map.insert(to.to_string(), entry);
        }
        f();
    }
}

/// Readiness view for one dataset, consumed by `/api/v1/server/ready` and `/api/v1/datasets/{ds}/ready`.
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

#[cfg(any(test, feature = "failpoints"))]
pub type CaptureBuildHook = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(any(test, feature = "failpoints"))]
pub type CommitsBeforeCacheHook = Arc<dyn Fn(&str, u64) + Send + Sync>;

/// Process-wide replication coordinator mounted on [`AppState`].
pub struct ReplicationManager {
    pub config: ArcSwap<ReplicationConfig>,
    pub peers: Arc<PeerRoster>,
    /// True when static mTLS peer allowlist authentication is active (even if all peers
    /// are later revoked via reload, so open-server fallback can never bypass it; P1-1/P1-2).
    peer_auth_enforced: AtomicBool,
    pub captures: Mutex<BTreeMap<String, CaptureSlot>>,
    pub followers: RwLock<BTreeMap<String, Arc<FollowerHandle>>>,
    /// Per-dataset async mutex serializing `promote`, `demote`, `follow`, and `reseed` (P1-8).
    role_locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Existing datasets configured as replicas whose durable role conversion failed at
    /// startup; fenced from accepting writes until resolved (P1-8).
    startup_fenced: RwLock<BTreeSet<String>>,
    pub metrics: ReplicationMetrics,
    auth_policy_digest: ArcSwap<String>,
    #[cfg(any(test, feature = "failpoints"))]
    pub capture_build_hook: Mutex<Option<CaptureBuildHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub capture_before_publish_hook: Mutex<Option<CaptureBuildHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub commits_before_cache_hook: Mutex<Option<CommitsBeforeCacheHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub commits_before_publish_hook: Mutex<Option<CommitsBeforeCacheHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub commits_before_hash_reconstruct_hook: Mutex<Option<CommitsBeforeCacheHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub commits_before_history_gone_hook: Mutex<Option<CommitsBeforeCacheHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub commits_before_history_gone_publish_hook: Mutex<Option<CommitsBeforeCacheHook>>,
    #[cfg(any(test, feature = "failpoints"))]
    pub commits_before_metrics_hook: Mutex<Option<CommitsBeforeCacheHook>>,
}

impl ReplicationManager {
    pub fn new(config: ReplicationConfig, peers: Arc<PeerRoster>) -> Arc<Self> {
        let enforced =
            config.peer_roster_file.is_some() || !config.peers.is_empty() || !peers.is_empty();
        Arc::new(Self {
            config: ArcSwap::from_pointee(config),
            peers,
            peer_auth_enforced: AtomicBool::new(enforced),
            captures: Mutex::new(BTreeMap::new()),
            followers: RwLock::new(BTreeMap::new()),
            role_locks: Mutex::new(BTreeMap::new()),
            startup_fenced: RwLock::new(BTreeSet::new()),
            metrics: ReplicationMetrics::default(),
            auth_policy_digest: ArcSwap::from_pointee(String::new()),
            #[cfg(any(test, feature = "failpoints"))]
            capture_build_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            capture_before_publish_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            commits_before_cache_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            commits_before_publish_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            commits_before_hash_reconstruct_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            commits_before_history_gone_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            commits_before_history_gone_publish_hook: Mutex::new(None),
            #[cfg(any(test, feature = "failpoints"))]
            commits_before_metrics_hook: Mutex::new(None),
        })
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_capture_build_hook(&self, capture_id: &str) {
        let hook = self.capture_build_hook.lock().clone();
        if let Some(h) = hook {
            h(capture_id);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_capture_before_publish_hook(&self, capture_id: &str) {
        let hook = self.capture_before_publish_hook.lock().clone();
        if let Some(h) = hook {
            h(capture_id);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_commits_before_cache_hook(&self, ds: &str, seq: u64) {
        let hook = self.commits_before_cache_hook.lock().clone();
        if let Some(h) = hook {
            h(ds, seq);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_commits_before_publish_hook(&self, ds: &str, seq: u64) {
        let hook = self.commits_before_publish_hook.lock().clone();
        if let Some(h) = hook {
            h(ds, seq);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_commits_before_hash_reconstruct_hook(&self, ds: &str, seq: u64) {
        let hook = self.commits_before_hash_reconstruct_hook.lock().clone();
        if let Some(h) = hook {
            h(ds, seq);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_commits_before_history_gone_hook(&self, ds: &str, seq: u64) {
        let hook = self.commits_before_history_gone_hook.lock().clone();
        if let Some(h) = hook {
            h(ds, seq);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_commits_before_history_gone_publish_hook(&self, ds: &str, seq: u64) {
        let hook = self.commits_before_history_gone_publish_hook.lock().clone();
        if let Some(h) = hook {
            h(ds, seq);
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn run_commits_before_metrics_hook(&self, ds: &str, seq: u64) {
        let hook = self.commits_before_metrics_hook.lock().clone();
        if let Some(h) = hook {
            h(ds, seq);
        }
    }

    pub fn disabled() -> Arc<Self> {
        Self::new(ReplicationConfig::default(), PeerRoster::empty())
    }

    /// Enable or query whether replication data routes require static mTLS peer auth
    /// independently of `--auth-config` (P1-1).
    pub fn set_peer_auth_enforced(&self, enforced: bool) {
        self.peer_auth_enforced.store(enforced, Ordering::Release);
    }

    pub fn peer_auth_enforced(&self) -> bool {
        self.peer_auth_enforced.load(Ordering::Acquire) || !self.peers.is_empty()
    }

    /// Per-dataset lock serializing administrative role transitions and reseeds (P1-8).
    pub fn role_lock(&self, ds: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.role_locks
            .lock()
            .entry(ds.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Try to acquire the per-dataset role lock without blocking a Tokio blocking thread.
    ///
    /// Returns `sparkles::Error::Conflict` immediately when a replication role transition
    /// is already in progress on `ds`, preventing synchronous catalog operations (`delete`,
    /// `rename`) from occupying blocking threads while a transition itself needs the pool.
    pub fn try_lock_role(
        &self,
        ds: &str,
    ) -> std::result::Result<tokio::sync::OwnedMutexGuard<()>, sparkles::Error> {
        let lock = self.role_lock(ds);
        Arc::clone(&lock).try_lock_owned().map_err(|_| {
            sparkles::Error::Conflict(format!(
                "dataset /{ds} has a replication role transition in progress; retry"
            ))
        })
    }

    /// Try to acquire per-dataset role locks for `a` and `b` in deterministic sorted order
    /// without blocking, returning `sparkles::Error::Conflict` immediately on contention.
    pub fn try_lock_roles(
        &self,
        a: &str,
        b: &str,
    ) -> std::result::Result<
        (
            tokio::sync::OwnedMutexGuard<()>,
            Option<tokio::sync::OwnedMutexGuard<()>>,
        ),
        sparkles::Error,
    > {
        if a == b {
            Ok((self.try_lock_role(a)?, None))
        } else if a < b {
            let first = self.try_lock_role(a)?;
            let second = self.try_lock_role(b)?;
            Ok((first, Some(second)))
        } else {
            let first = self.try_lock_role(b)?;
            let second = self.try_lock_role(a)?;
            Ok((first, Some(second)))
        }
    }

    /// Whether `ds` is fenced at startup because a configured replica conversion failed.
    pub fn is_startup_fenced(&self, ds: &str) -> bool {
        self.startup_fenced.read().contains(ds)
    }

    /// Simulate a failed startup conversion while the store is still primary.
    #[cfg(any(test, feature = "failpoints"))]
    pub fn inject_startup_fence(&self, ds: &str) {
        self.startup_fenced.write().insert(ds.to_owned());
    }

    /// Clear any startup conversion fence on `ds` after an explicit role transition.
    pub fn clear_startup_fence(&self, ds: &str) {
        self.startup_fenced.write().remove(ds);
    }

    /// Move any startup conversion fence from `from` to `to` when a dataset is renamed.
    pub fn rename_startup_fence(&self, from: &str, to: &str) {
        if from == to {
            return;
        }
        let mut set = self.startup_fenced.write();
        if set.remove(from) {
            set.insert(to.to_string());
        }
    }

    /// Look up a static mTLS peer by its verified leaf SPKI SHA-256 bytes.
    pub fn lookup_peer(&self, spki_sha256: &[u8; 32]) -> Option<StaticPeer> {
        let hex = sparkles::replication::hex_encode(spki_sha256);
        self.peers.lookup(&hex)
    }

    /// Compute and store the SHA-256 digest of the server's auth policy for `/api/v1/datasets/{ds}/replication`.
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

    /// Atomically prune expired captures, enforce `max_captures`, and reserve a slot for
    /// `id` before building the capture so concurrent requests cannot exceed the cap (P1-10).
    pub fn try_reserve_capture(
        self: &Arc<Self>,
        ds: &str,
        id: &str,
        max_captures: usize,
    ) -> std::result::Result<CaptureReservation, usize> {
        let mut map = self.captures.lock();
        map.retain(|_, slot| !slot.is_expired());
        let active = map.values().filter(|s| s.dataset() == ds).count();
        if active >= max_captures {
            return Err(active);
        }
        map.insert(
            id.to_string(),
            CaptureSlot::Building {
                dataset: ds.to_string(),
            },
        );
        Ok(CaptureReservation {
            mgr: Arc::clone(self),
            id: id.to_string(),
            committed: false,
        })
    }

    /// Prune expired captures and return count of currently active captures for `ds`.
    pub fn prune_and_count_captures(&self, ds: &str) -> usize {
        let mut map = self.captures.lock();
        map.retain(|_, c| !c.is_expired());
        map.values().filter(|c| c.dataset() == ds).count()
    }

    pub fn get_capture(&self, ds: &str, id: &str) -> Option<Arc<ActiveCapture>> {
        let mut map = self.captures.lock();
        map.retain(|_, c| !c.is_expired());
        let CaptureSlot::Ready(c) = map.get(id)? else {
            return None;
        };
        if c.dataset != ds {
            return None;
        }
        c.touch();
        Some(c.clone())
    }

    pub fn remove_capture(&self, ds: &str, id: &str) -> bool {
        let mut map = self.captures.lock();
        if map.get(id).is_some_and(|c| c.dataset() == ds) {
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
            .filter_map(|slot| match slot {
                CaptureSlot::Ready(c) if c.dataset == ds => Some(serde_json::json!({
                    "id": c.id,
                    "commit": c.manifest.commit.seq,
                    "expires": c.manifest.expires,
                    "files": c.manifest.files.len(),
                })),
                _ => None,
            })
            .collect()
    }

    pub fn follower(&self, ds: &str) -> Option<Arc<FollowerHandle>> {
        self.followers.read().get(ds).cloned()
    }

    /// Evaluate a dataset's replication readiness for `/api/v1/server/ready` and `/api/v1/datasets/{ds}/ready`.
    pub fn dataset_readiness(
        &self,
        ds: &str,
        store: &sparkles::store::Store,
    ) -> DatasetReplicationReadiness {
        let role = store.role();
        match role {
            Role::Primary => DatasetReplicationReadiness {
                role: "primary".into(),
                ready: !self.is_startup_fenced(ds),
                reason: self
                    .is_startup_fenced(ds)
                    .then(|| "configured replica conversion is unresolved".into()),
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
                let dataset_id = store.dataset_id();
                let applied = store.head_commit().seq;
                if let Some(fh) = self.follower(ds) {
                    let snap = fh.snapshot(Some(dataset_id), applied, None);
                    let (ready, reason) = FollowerHandle::ready_from_snapshot(&snap);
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

    /// Decide whether a configured `ReplicaSpec` should spawn a follower for `ds`, honoring
    /// persisted administrative transitions (`promote`, `demote`) and synchronously fencing
    /// non-promoted existing primaries before serving writes (P1-8).
    fn prepare_configured_follower(&self, st: &Arc<AppState>, spec: &ReplicaSpec) -> bool {
        if !crate::state::valid_name(&spec.dataset) {
            tracing::error!(
                target: "sparkles::replication",
                dataset = %spec.dataset,
                "ignoring configured replica with invalid dataset name"
            );
            return false;
        }
        match st.lookup(&spec.dataset) {
            crate::state::Lookup::Missing => true,
            crate::state::Lookup::Unavailable(_) => true,
            crate::state::Lookup::Open(d) => match d.store.role() {
                Role::Replica { .. } => true,
                Role::Demoted => {
                    tracing::warn!(
                        target: "sparkles::replication",
                        dataset = %spec.dataset,
                        "dataset is persisted as demoted; honoring persisted role instead of starting configured follower"
                    );
                    false
                }
                Role::Primary => {
                    let rep_file = d.store.replication_file();
                    if rep_file.last_transition.as_deref() == Some("promote")
                        || !d.store.lineage().is_empty()
                    {
                        tracing::warn!(
                            target: "sparkles::replication",
                            dataset = %spec.dataset,
                            "dataset was administratively promoted to primary; honoring persisted primary role"
                        );
                        return false;
                    }
                    // Non-promoted existing primary configured as replica: fence durably
                    // BEFORE building the HTTP client or opening writes (P1-8).
                    if let Err(e) = d.store.set_primary_ref(spec.primary_ref()) {
                        tracing::error!(
                            target: "sparkles::replication",
                            dataset = %spec.dataset,
                            error = %e,
                            "failed to convert existing primary to replica; fencing writes until resolved"
                        );
                        self.startup_fenced.write().insert(spec.dataset.clone());
                        return false;
                    }
                    true
                }
            },
        }
    }

    /// Start configured follower tasks, guard unconfigured existing replicas, sweep
    /// abandoned server staging dirs, and start periodic capture TTL & peer-roster tasks.
    pub fn start_background(self: &Arc<Self>, st: Arc<AppState>) {
        self.start_workers(st, true);
    }

    pub fn start_workers(self: &Arc<Self>, st: Arc<AppState>, watch_roster: bool) {
        // 0. Clean abandoned `databases/.seed-*` staging directories on startup (P2-6).
        cleanup_server_seed_dirs(&st.data_dir);

        // 1. Spawn configured followers while honoring persisted role transitions & fencing.
        let cfg = self.config.load_full();
        for spec in &cfg.replicas {
            if self.prepare_configured_follower(&st, spec) {
                follower::spawn_or_replace(st.clone(), spec.dataset.clone(), spec.clone());
            }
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
        let mgr = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.tick().await;
            loop {
                interval.tick().await;
                let Some(mgr) = mgr.upgrade() else { break };
                {
                    let mut map = mgr.captures.lock();
                    map.retain(|_, c| !c.is_expired());
                }
                if watch_roster && let Some(res) = mgr.peers.reload_if_changed() {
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

    /// Publish the staged roster and configuration inside the server's policy
    /// publication fences. This step must not acquire a dataset writer.
    pub(crate) fn publish_config(&self, cfg: Arc<ReplicationConfig>, peers: &PeerRoster) {
        self.peers.install(peers);
        if !self.peers.is_empty() {
            self.peer_auth_enforced.store(true, Ordering::Release);
        }
        self.config.store(cfg);
    }

    /// Perform durable conversions before entering the policy fences. If the
    /// publication callback fails, it drops both fences before rollback takes
    /// any dataset writer. Keep role locks until followers have been reconciled.
    pub(crate) fn reconcile(
        &self,
        st: &Arc<AppState>,
        cfg: &ReplicationConfig,
        publish: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        use crate::{
            reload::Transient,
            state::{Lookup, Unavailable},
        };
        let previous = self.config.load_full();
        let names: BTreeSet<_> = previous
            .replicas
            .iter()
            .chain(&cfg.replicas)
            .map(|s| s.dataset.as_str())
            .collect();
        // Never wait for administrative work that may need this blocking pool.
        let lock_work = |fh: &FollowerHandle| {
            fh.work_lock
                .clone()
                .try_lock_owned()
                .map_err(|_| Transient("replication store mutation in progress"))
        };
        let mut locks = Vec::new();
        let mut replace = BTreeMap::new();
        for &name in &names {
            locks.push(
                self.try_lock_role(name)
                    .map_err(|_| Transient("replication role transition in progress"))?,
            );
            if let Some(fh) = self.follower(name)
                && (fh
                    .task_handle
                    .lock()
                    .as_ref()
                    .is_some_and(|task| task.is_finished())
                    || !cfg
                        .replicas
                        .iter()
                        .any(|s| s.dataset == name && *s == *fh.spec.read()))
            {
                // Exclude bootstrap and upstream changes before reading the
                // store we will convert or restore on failure.
                locks.push(lock_work(&fh)?);
                replace.insert(name, fh);
            }
        }
        // Check every target before touching durable roles. An opening
        // dataset may still publish a primary that a follower cannot convert.
        let mut start = Vec::new();
        let mut transitions = Vec::new();
        for spec in &cfg.replicas {
            let name = spec.dataset.as_str();
            let target = st.lookup(name);
            if matches!(target, Lookup::Unavailable(Unavailable::Opening)) {
                return Err(Transient("replication target is still opening").into());
            }
            if let Lookup::Open(d) = target {
                let role = d.store.role();
                if role == Role::Demoted
                    || (role == Role::Primary
                        && (d.store.replication_file().last_transition.as_deref()
                            == Some("promote")
                            || !d.store.lineage().is_empty()))
                {
                    continue;
                }
                // Even a running, matching follower can observe Primary and
                // exit after the liveness check. Never reuse it on conversion.
                if role == Role::Primary
                    && let Entry::Vacant(entry) = replace.entry(name)
                    && let Some(fh) = self.follower(name)
                {
                    locks.push(lock_work(&fh)?);
                    entry.insert(fh);
                }
                let desired = Role::Replica {
                    primary: spec.primary_ref(),
                };
                if role != desired {
                    transitions.push((name, d, role, desired));
                }
            }
            start.push(spec);
        }
        let mut undo = Vec::new();
        let result = (|| {
            for (name, d, role, desired) in transitions {
                #[cfg(test)]
                if let Some(fh) = self.follower(name) {
                    fh.run_blocking_hook("before-role-conversion");
                }
                // Preserve administrative history. Record even the failing
                // store because its file may have been replaced before the
                // directory sync failed. A store that was already poisoned
                // refuses before writing, so it has nothing to undo.
                let changed = d.store.set_role_with_transition(desired, None);
                if !matches!(changed, Err(sparkles::Error::Poisoned)) {
                    undo.push((name, d, role));
                }
                changed.map_err(|e| {
                    crate::reload::rejected("replication role persistence failed", e.into())
                })?;
            }
            publish()
        })();
        if let Err(error) = result {
            for (name, d, old) in undo.into_iter().rev() {
                // This also runs on a store whose writer the failed change poisoned.
                if d.store.restore_role(old.clone()).is_err() && d.store.role() != old {
                    self.startup_fenced.write().insert(name.to_owned());
                    tracing::error!(
                        dataset = name,
                        "failed to restore replication role, fencing writes"
                    );
                }
            }
            return Err(error);
        }
        for name in replace.keys() {
            follower::stop_follower(st, name);
        }
        for spec in start {
            self.clear_startup_fence(&spec.dataset);
            if let Some(fh) = self.follower(&spec.dataset) {
                // The contents of a referenced token or certificate may have changed.
                fh.wake.notify_one();
            } else if let Some(old) = replace.get(spec.dataset.as_str()) {
                // Cancellation excludes stale upstream work. Preserve an operator
                // pause and sticky divergence until explicit resume or reseed.
                let paused = *old.paused.lock();
                let state = match old.diverged_reason() {
                    Some(reason) => FollowerState::Diverged(reason),
                    None if paused => FollowerState::Paused,
                    None => FollowerState::CatchingUp,
                };
                follower::spawn_or_replace_with_state(
                    st.clone(),
                    spec.dataset.clone(),
                    spec.clone(),
                    state,
                    paused,
                    None,
                );
            } else {
                follower::spawn_or_replace(st.clone(), spec.dataset.clone(), spec.clone());
            }
        }
        Ok(())
    }

    /// Reload replication config & peer roster on SIGHUP, serializing per-dataset follower
    /// updates with administrative role transitions via `role_lock` (spec F10 §7; P1-1, P1-2, P1-8).
    pub async fn reload_on_sighup(&self, st: &Arc<AppState>) {
        if let Err(e) = self.peers.reload() {
            tracing::error!(target: "sparkles::replication", "peer roster reload failed: {e:#}");
        }
        let cfg = self.config.load_full();
        if cfg.config_file.is_some() {
            match cfg.reload_file() {
                Ok((new_replicas, inline_peers)) => {
                    // Always replace the inline peer map on successful config reload,
                    // including when the final peer was removed (`inline_peers` empty; P1-2).
                    if !inline_peers.is_empty() {
                        self.peer_auth_enforced.store(true, Ordering::Release);
                    }
                    if let Err(e) = self.peers.replace_inline(inline_peers) {
                        tracing::error!(
                            target: "sparkles::replication",
                            "inline peer roster reload failed: {e:#}"
                        );
                    }
                    // Update existing follower specs dynamically and honor persisted roles
                    // under `role_lock` before spawning any new follower (P1-1, P1-8).
                    for spec in &new_replicas {
                        let _role_guard = self.role_lock(&spec.dataset).lock_owned().await;
                        if let Some(fh) = self.follower(&spec.dataset) {
                            *fh.spec.write() = spec.clone();
                            fh.wake.notify_one();
                        } else if self.prepare_configured_follower(st, spec) {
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

        let escape_label = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
        };

        const ROLE_NAMES: [&str; 3] = ["primary", "replica", "demoted"];
        const STATE_NAMES: [&str; 7] = [
            "bootstrapping",
            "catching-up",
            "following",
            "paused",
            "disconnected",
            "stalled",
            "diverged",
        ];

        #[derive(Default)]
        struct RoleAgg {
            roles: [u64; 3],
            has_replica_state: bool,
            states: [u64; 7],
            lag_commits: Option<u64>,
            lag_ms: Option<u64>,
            last_contact_age_ms: Option<u64>,
            has_primary: bool,
            followers: u64,
            captures_active: u64,
        }

        let mut raw_entries: Vec<(String, &'static str, Option<FollowerSnapshot>, usize)> =
            Vec::new();
        for (name, ds) in st.open_datasets() {
            let role = ds.store.role();
            let dataset_id = ds.store.dataset_id();
            let applied = ds.store.head_commit().seq;
            let snap = if role.is_replica() {
                self.follower(&name)
                    .map(|f| f.snapshot(Some(dataset_id), applied, None))
            } else {
                None
            };
            let followers = ds.store.replication_file().followers.len();
            raw_entries.push((name, role.as_str(), snap, followers));
        }
        // Also include bootstrapping replicas not yet opened in AppState.
        for (name, fh) in self.followers.read().iter() {
            if !raw_entries.iter().any(|(n, _, _, _)| n == name) {
                raw_entries.push((name.clone(), "replica", Some(fh.snapshot(None, 0, None)), 0));
            }
        }

        // Aggregate per existing capped dataset label without allocating new slots during
        // scrape, folding overflow datasets and any `$`-prefixed alias into `$other`.
        let mut by_label: BTreeMap<String, RoleAgg> = BTreeMap::new();
        for (name, role, snap, followers) in raw_entries {
            let label = st.metrics.existing_dataset_label(&name);
            let agg = by_label.entry(label).or_default();
            if let Some(i) = ROLE_NAMES.iter().position(|r| *r == role) {
                agg.roles[i] += 1;
            }
            if let Some(s) = snap {
                agg.has_replica_state = true;
                if let Some(i) = STATE_NAMES.iter().position(|st_name| *st_name == s.state) {
                    agg.states[i] += 1;
                }
                if let Some(lag) = s.lag_commits {
                    agg.lag_commits = Some(agg.lag_commits.map_or(lag, |prev| prev.max(lag)));
                }
                if let Some(lag_ms) = s.lag_ms {
                    agg.lag_ms = Some(agg.lag_ms.map_or(lag_ms, |prev| prev.max(lag_ms)));
                }
                if let Some(age_ms) = s.last_contact_age_ms {
                    agg.last_contact_age_ms = Some(
                        agg.last_contact_age_ms
                            .map_or(age_ms, |prev| prev.max(age_ms)),
                    );
                }
            }
            if role == "primary" {
                agg.has_primary = true;
                agg.followers += followers as u64;
            }
            agg.captures_active += self.prune_and_count_captures(&name) as u64;
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_role Current replication role per dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_role gauge");
        for (ds, agg) in &by_label {
            let ds = escape_label(ds);
            for (r, v) in ROLE_NAMES.iter().zip(agg.roles) {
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
        for (ds, agg) in &by_label {
            if agg.has_replica_state {
                let ds = escape_label(ds);
                for (st_name, v) in STATE_NAMES.iter().zip(agg.states) {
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
        for (ds, agg) in &by_label {
            if let Some(lag) = agg.lag_commits {
                let _ = writeln!(
                    out,
                    "sparkles_replication_lag_commits{{dataset=\"{}\"}} {lag}",
                    escape_label(ds)
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_lag_seconds Estimated replication lag in seconds."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_lag_seconds gauge");
        for (ds, agg) in &by_label {
            if let Some(lag_ms) = agg.lag_ms {
                let _ = writeln!(
                    out,
                    "sparkles_replication_lag_seconds{{dataset=\"{}\"}} {:.6}",
                    escape_label(ds),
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
        for (ds, agg) in &by_label {
            if let Some(age_ms) = agg.last_contact_age_ms {
                let _ = writeln!(
                    out,
                    "sparkles_replication_last_contact_age_seconds{{dataset=\"{}\"}} {:.6}",
                    escape_label(ds),
                    age_ms as f64 / 1000.0
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_followers Known replication followers per primary dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_followers gauge");
        for (ds, agg) in &by_label {
            if agg.has_primary {
                let _ = writeln!(
                    out,
                    "sparkles_replication_followers{{dataset=\"{}\"}} {}",
                    escape_label(ds),
                    agg.followers
                );
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_captures_active Active capture leases per dataset."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_captures_active gauge");
        for (ds, agg) in &by_label {
            let _ = writeln!(
                out,
                "sparkles_replication_captures_active{{dataset=\"{}\"}} {}",
                escape_label(ds),
                agg.captures_active
            );
        }

        #[derive(Default)]
        struct CounterAgg {
            commits_applied: u64,
            bytes_received: u64,
            bytes_sent: u64,
            errors_network: u64,
            errors_auth: u64,
            errors_diverged: u64,
            errors_storage: u64,
            errors_other: u64,
            reseeds: u64,
            min_commit_ok: u64,
            min_commit_timeouts: u64,
        }

        let mut counters_by_label: BTreeMap<String, CounterAgg> = BTreeMap::new();
        {
            let per = self.metrics.per_dataset.read();
            for (ds, m) in per.iter() {
                // Counter keys are already bucketed at recording time; keep scrapes
                // strictly read-only and defensively fold any `$`-prefixed key into `$other`.
                let label = if ds.starts_with('$') {
                    crate::obs::OTHER.to_string()
                } else {
                    ds.clone()
                };
                let agg = counters_by_label.entry(label).or_default();
                agg.commits_applied += m.commits_applied.load(Ordering::Relaxed);
                agg.bytes_received += m.bytes_received.load(Ordering::Relaxed);
                agg.bytes_sent += m.bytes_sent.load(Ordering::Relaxed);
                agg.errors_network += m.errors_network.load(Ordering::Relaxed);
                agg.errors_auth += m.errors_auth.load(Ordering::Relaxed);
                agg.errors_diverged += m.errors_diverged.load(Ordering::Relaxed);
                agg.errors_storage += m.errors_storage.load(Ordering::Relaxed);
                agg.errors_other += m.errors_other.load(Ordering::Relaxed);
                agg.reseeds += m.reseeds.load(Ordering::Relaxed);
                let waits = m.min_commit_waits.load(Ordering::Relaxed);
                let timeouts = m.min_commit_timeouts.load(Ordering::Relaxed);
                agg.min_commit_ok += waits.saturating_sub(timeouts);
                agg.min_commit_timeouts += timeouts;
            }
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_commits_applied_total Total commits applied by replication."
        );
        let _ = writeln!(
            out,
            "# TYPE sparkles_replication_commits_applied_total counter"
        );
        for (ds, agg) in &counters_by_label {
            let _ = writeln!(
                out,
                "sparkles_replication_commits_applied_total{{dataset=\"{}\"}} {}",
                escape_label(ds),
                agg.commits_applied
            );
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_bytes_total Bytes transferred for replication."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_bytes_total counter");
        for (ds, agg) in &counters_by_label {
            let ds = escape_label(ds);
            let _ = writeln!(
                out,
                "sparkles_replication_bytes_total{{dataset=\"{ds}\",direction=\"in\"}} {}",
                agg.bytes_received
            );
            let _ = writeln!(
                out,
                "sparkles_replication_bytes_total{{dataset=\"{ds}\",direction=\"out\"}} {}",
                agg.bytes_sent
            );
        }

        let _ = writeln!(
            out,
            "# HELP sparkles_replication_errors_total Replication errors by kind."
        );
        let _ = writeln!(out, "# TYPE sparkles_replication_errors_total counter");
        for (ds, agg) in &counters_by_label {
            let ds = escape_label(ds);
            for (kind, val) in [
                ("network", agg.errors_network),
                ("auth", agg.errors_auth),
                ("diverged", agg.errors_diverged),
                ("storage", agg.errors_storage),
                ("other", agg.errors_other),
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
        for (ds, agg) in &counters_by_label {
            let _ = writeln!(
                out,
                "sparkles_replication_reseeds_total{{dataset=\"{}\"}} {}",
                escape_label(ds),
                agg.reseeds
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
        for (ds, agg) in &counters_by_label {
            let ds = escape_label(ds);
            let _ = writeln!(
                out,
                "sparkles_replication_min_commit_waits_total{{dataset=\"{ds}\",outcome=\"ok\"}} {}",
                agg.min_commit_ok
            );
            let _ = writeln!(
                out,
                "sparkles_replication_min_commit_waits_total{{dataset=\"{ds}\",outcome=\"timeout\"}} {}",
                agg.min_commit_timeouts
            );
        }
    }
}

/// Mount all replication HTTP and health routes.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/datasets/{ds}/replication", get(primary::status))
        .route(
            "/api/v1/datasets/{ds}/replication/commits",
            get(primary::commits),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/captures",
            post(primary::create_capture),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/captures/{id}",
            get(primary::get_capture).delete(primary::delete_capture),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}",
            get(primary::download_piece),
        )
        .route(
            "/api/v1/datasets/{ds}/settings/replication",
            get(primary::settings),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/promote",
            post(admin::promote),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/demote",
            post(admin::demote),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/follow",
            post(admin::follow),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/pause",
            post(admin::pause),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/resume",
            post(admin::resume),
        )
        .route(
            "/api/v1/datasets/{ds}/replication/reseed",
            post(admin::reseed),
        )
        .route("/api/v1/server/health/primary", get(admin::health_primary))
        .route("/api/v1/server/health/replica", get(admin::health_replica))
        .route("/api/v1/server/health/read", get(admin::health_read))
}

#[cfg(test)]
mod freshness_tests {
    use super::*;

    #[test]
    fn concurrent_observations_cannot_erase_lag_or_bypass_freshness_limits() {
        let mut spec = ReplicaSpec::from_primary_url("d".into(), "http://127.0.0.1".into());
        spec.max_lag_seconds = Some(u64::MAX);
        assert!(spec.validate().is_err());
        spec.max_lag_seconds = Some(2);
        spec.max_contact_age_seconds = Some(u64::MAX);
        assert!(spec.validate().is_err());
        spec.max_contact_age_seconds = Some(60);
        spec.max_lag_commits = Some(4);
        spec.validate().unwrap();
        let fh = FollowerHandle::new("d".into(), spec, FollowerState::CatchingUp);
        let id = uuid::Uuid::new_v4();
        assert!(!fh.is_ready(Some(id), 10).0);
        std::thread::scope(|scope| {
            for head in 11..=15 {
                let follower = &fh;
                scope.spawn(move || follower.note_contact(id, 10, head));
            }
        });
        let snap = fh.snapshot(Some(id), 10, None);
        assert_eq!(snap.lag_commits, Some(5));
        assert!(!FollowerHandle::ready_from_snapshot(&snap).0);
        let mut at_limit = fh.snapshot(Some(id), 11, None);
        assert_eq!(at_limit.lag_commits, Some(4));
        for (lag, expected) in [(Some(2000), true), (Some(2001), false), (None, false)] {
            at_limit.lag_ms = lag;
            assert_eq!(FollowerHandle::ready_from_snapshot(&at_limit).0, expected);
        }
        fh.note_contact(id, 15, 15);
        assert!(fh.is_ready(Some(id), 15).0);
        assert!(!fh.is_ready(Some(uuid::Uuid::new_v4()), 15).0);
    }
}
