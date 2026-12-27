//! Server state: dataset registry (persisted like Fuseki's `configuration/`), async tasks.

use anyhow::Result;
use parking_lot::{Condvar, Mutex, RwLock};
use serde::Serialize;
use sparkles::store::StoreOptions;
use sparkles::task::{OperationProgress, OperationTracker};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Instant;

pub use sparkles::catalog::{DatasetKind as DbType, Reservation, valid_name};

#[cfg(feature = "reasoning")]
pub use sparkles::reasoning::write_record as write_reasoning_file;
pub use sparkles::reasoning::{
    AutoSetting, ReasoningRecord as ReasoningInfo, read_record as read_reasoning_file,
};

mod load_task;
mod residency;
pub mod running;
pub use load_task::{LOAD_TASK, LoadTask};
pub use residency::{Lease as ResidencyLease, Residency};

/// What [`AppState::lookup`] finds.
pub enum Lookup {
    Open(Arc<Dataset>),
    Unavailable(Unavailable),
    Missing,
}

/// Why a declared dataset does not serve (spec C01 §4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// Registered for demand opening.
    Idle,
    /// still opening at startup; a retry can pass
    Opening,
    /// failed to open, or closed for recovery, with the reason
    Failed(sparkles::catalog::Refusal),
}

impl Unavailable {
    pub fn state(&self) -> &'static str {
        match self {
            Unavailable::Idle => "idle",
            Unavailable::Opening => "opening",
            Unavailable::Failed(_) => "failed",
        }
    }
}

/// What a caller that is not a server administrator reads as the reason a dataset is
/// refused, since the full message names the data directory.
pub fn redacted_refusal(kind: &str) -> &'static str {
    match kind {
        "unsupported-format" => {
            "this release does not read the dataset's files; a server administrator can see why in the server log or in GET /$/server"
        }
        _ => {
            "the dataset could not be opened; a server administrator can see why in the server log or in GET /$/server"
        }
    }
}

/// What Fuseki's direct Graph Store naming allows on a dataset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectMode {
    /// reads only (`fuseki:gsp-direct-r`): a write is a `405`
    Read,
    /// reads and writes (`fuseki:gsp-direct-rw`)
    ReadWrite,
}

/// The datasets that serve direct Graph Store naming (`serve --gsp-direct-naming`), and
/// whether they take writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GspDirectNaming {
    /// the mode of the datasets that name none
    all: Option<DirectMode>,
    datasets: BTreeMap<String, DirectMode>,
}

impl GspDirectNaming {
    /// The values of `--gsp-direct-naming`. An empty value turns direct naming on for
    /// every dataset, `NAME` for one dataset, and `NAME=read` or `NAME=read-write` sets
    /// what the dataset allows. Without a mode a dataset is read-write.
    pub fn parse(values: &[String]) -> Result<GspDirectNaming, String> {
        let mut out = GspDirectNaming::default();
        for v in values {
            if v.is_empty() {
                out.all = Some(DirectMode::ReadWrite);
                continue;
            }
            let (name, mode) = match v.split_once('=') {
                None => (v.as_str(), DirectMode::ReadWrite),
                Some((n, "read")) => (n, DirectMode::Read),
                Some((n, "read-write")) => (n, DirectMode::ReadWrite),
                Some((_, m)) => {
                    return Err(format!(
                        "--gsp-direct-naming: the mode of a dataset is read or read-write, not '{m}'"
                    ));
                }
            };
            if name.is_empty() {
                return Err("--gsp-direct-naming: a dataset name is empty".into());
            }
            out.datasets.insert(name.to_string(), mode);
        }
        Ok(out)
    }

    /// No dataset serves direct naming.
    #[cfg(any(test, feature = "failpoints"))]
    pub const OFF: GspDirectNaming = GspDirectNaming {
        all: None,
        datasets: BTreeMap::new(),
    };

    /// The values of a Fuseki configuration, then those of the command line, which win
    /// for the datasets both name.
    pub fn layered(config: &[String], cli: &[String]) -> Result<GspDirectNaming, String> {
        let all: Vec<String> = config.iter().chain(cli).cloned().collect();
        GspDirectNaming::parse(&all)
    }

    /// Direct naming on every dataset that no entry names, with read and write.
    #[doc(hidden)]
    pub fn everywhere() -> GspDirectNaming {
        GspDirectNaming {
            all: Some(DirectMode::ReadWrite),
            datasets: BTreeMap::new(),
        }
    }

    /// What dataset `name` allows, if it serves direct naming.
    pub fn mode(&self, name: &str) -> Option<DirectMode> {
        self.datasets.get(name).copied().or(self.all)
    }

    /// Whether any dataset serves direct naming.
    #[cfg(test)]
    pub fn is_on(&self) -> bool {
        self.all.is_some() || !self.datasets.is_empty()
    }
}

/// A dataset of the server: the library's [`sparkles::Dataset`], which holds the store
/// and the state its directory configures (the write guard, RDFS on read, the stored
/// queries, the GraphQL configuration, the reasoning record, the closure cache, the
/// schema cache and the clone origin), and what only the server keeps. Its fields read
/// through to the library's state, so `ds.store` and `ds.reasoning` are the library's.
pub struct Dataset {
    pub name: String,
    pub kind: DbType,
    /// the branch this dataset object serves (`None`: `main`, the dataset itself)
    pub branch: Option<BranchOf>,
    /// the dataset objects of the branches other than `main`, opened on first use
    pub branches: Mutex<BTreeMap<String, Arc<Dataset>>>,
    /// not part of the persisted registry (e.g. `--loc` on the command line)
    pub ephemeral: bool,
    /// write-time validation counters (the store's guard observer)
    pub validation_metrics: Arc<crate::obs::ValidationMetrics>,
    /// taken offline by `POST /$/datasets/{ds}?state=offline` (Fuseki): its services
    /// answer `503` until `?state=active`; not persisted
    pub offline: AtomicBool,
    /// the library's dataset
    pub dataset: sparkles::Dataset,
}

impl std::ops::Deref for Dataset {
    type Target = sparkles::dataset::DatasetState;

    fn deref(&self) -> &Self::Target {
        self.dataset.state()
    }
}

/// Which branch a branch's dataset object serves.
pub struct BranchOf {
    /// the branch's name, which a rename changes
    pub name: RwLock<String>,
    /// the dataset (its `main`)
    pub main: std::sync::Weak<Dataset>,
}

impl Dataset {
    /// The branch this object serves (`main` for the dataset itself).
    pub fn branch_name(&self) -> String {
        self.branch
            .as_ref()
            .map_or(sparkles::branch::MAIN.to_string(), |b| {
                b.name.read().clone()
            })
    }

    /// The dataset's own object (`main`), for a branch's.
    pub fn main(&self) -> Option<Arc<Dataset>> {
        self.branch.as_ref().and_then(|b| b.main.upgrade())
    }

    /// The name the server's per-dataset state (compaction, tasks) keeps it under:
    /// the dataset's name, and `name@branch` for a branch other than `main`.
    pub fn key(&self) -> String {
        match &self.branch {
            Some(b) => format!("{}@{}", self.name, b.name.read()),
            None => self.name.clone(),
        }
    }
}

// the guard type of the validators; builds without one do not name it
#[allow(unused_imports)]
pub use crate::write_validation::Validation;

/// Default of `serve --reason-cache-triples`.
pub const DEFAULT_REASON_CACHE_TRIPLES: usize = sparkles::reasoning::DEFAULT_CLOSURE_CACHE_TRIPLES;

/// Default of `serve --reason-max-inferred`, the reasoner's own default of 50 million
/// derived triples (`sparkles_reasoner::DEFAULT_MAX_INFERRED`).
pub const DEFAULT_REASON_MAX_INFERRED: usize = 50_000_000;
/// The facts one query may derive with query-time reasoning by default (spec F17 §8).
pub const DEFAULT_REASON_MAX_DERIVED: usize = 1_000_000;

/// A background task. Its JSON form also carries Fuseki's names for its fields
/// (`taskId`, `task`, `started`, `finished`, `success`; see [`Task::serialize`]).
#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub kind: String,
    pub dataset: String,
    /// the dataset a task creates (clone)
    pub target: Option<String>,
    pub state: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub message: Option<String>,
    pub progress: Option<f32>,
    /// what the running task does now, such as `indexing`
    pub phase: Option<String>,
    /// the predicted time until the running task ends, once there is an estimate
    pub estimated_remaining_ms: Option<u64>,
    /// `DELETE /$/tasks/{id}` may cancel it (now)
    pub cancellable: bool,
    /// the task's typed result (a backup summary, a verify or GC report, a policy run)
    pub detail: Option<serde_json::Value>,
    /// set by a cancel request; the work checks it
    pub cancel: Arc<AtomicBool>,
    /// The branches of `dataset` whose contents the task's detail can show, such as both
    /// sides of a merge, each with the id of the incarnation the task runs on. Only
    /// callers who may read each of them whole see the task, and once a name lists
    /// another incarnation, only server admins do. Not serialized.
    pub branches: Vec<(String, uuid::Uuid)>,
    /// The id of the dataset `branches` belong to. Not serialized.
    pub dataset_id: Option<uuid::Uuid>,
    /// The rename epoch of the one branch in `branches` when the task started. Once the
    /// branch is renamed, also away and back, only server admins see the task. `None` for
    /// a task that compares the names and ids alone. Not serialized.
    pub branch_epoch: Option<u64>,
    /// The caller that started the task, when it may follow the task without reading
    /// `branches` whole. Not serialized.
    pub starter: Option<TaskStarter>,
}

/// The caller that started a task, with the access it had then. A caller whose access
/// changed since is no longer the starter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskStarter {
    /// [`Principal::identity`](crate::auth::Principal::identity) of the caller
    pub identity: String,
    /// a key of what the caller could read and write
    pub access: String,
}

/// What a task on branches of one dataset acts on, and who may follow it.
pub struct BranchScope {
    /// the id of the dataset that holds `branches`
    pub dataset_id: uuid::Uuid,
    /// see [`Task::branches`]
    pub branches: Vec<(String, uuid::Uuid)>,
    /// see [`Task::branch_epoch`]
    pub branch_epoch: Option<u64>,
    /// see [`Task::starter`]
    pub starter: Option<TaskStarter>,
}

impl BranchScope {
    /// The scope of a task that works on `ds` alone. `None` for `main`, whose tasks a
    /// grant on the dataset's name covers.
    pub fn of(ds: &Dataset) -> Option<BranchScope> {
        ds.branch.as_ref()?;
        let (name, branch_epoch) = match ds.store.branch_identity() {
            Some((name, epoch)) => (name, Some(epoch)),
            // The branch is no longer listed, so only server admins see its task.
            None => (ds.branch_name(), None),
        };
        Some(BranchScope {
            dataset_id: ds.store.owner_dataset_id(),
            branches: vec![(name, ds.store.branch_id())],
            branch_epoch,
            starter: None,
        })
    }
}

impl Serialize for Task {
    /// The Sparkles fields, then Fuseki's: `taskId` (the id), `task` (Fuseki's name for
    /// a compaction or a backup, else the kind), `started`, and once the task has ended
    /// `finished` and `success`. Fuseki clients poll `/$/tasks/{taskId}` until
    /// `finished` appears.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            id: &'a str,
            kind: &'a str,
            dataset: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            target: Option<&'a str>,
            state: &'a str,
            started_at: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            finished_at: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            message: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            progress: Option<f32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            phase: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            estimated_remaining_ms: Option<u64>,
            cancellable: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            detail: Option<&'a serde_json::Value>,
            task_id: &'a str,
            task: &'a str,
            started: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            finished: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            success: Option<bool>,
        }
        let ended = !self.active();
        Wire {
            id: &self.id,
            kind: &self.kind,
            dataset: &self.dataset,
            target: self.target.as_deref(),
            state: &self.state,
            started_at: &self.started_at,
            finished_at: self.finished_at.as_deref(),
            message: self.message.as_deref(),
            progress: self.progress,
            phase: self.phase.as_deref(),
            estimated_remaining_ms: self.estimated_remaining_ms,
            cancellable: self.cancellable,
            detail: self.detail.as_ref(),
            task_id: &self.id,
            task: match self.kind.as_str() {
                "compact" => "Compact",
                "backup" => "Backup",
                k => k,
            },
            started: &self.started_at,
            finished: if ended {
                Some(self.finished_at.as_deref().unwrap_or(&self.started_at))
            } else {
                None
            },
            success: ended.then(|| self.state == task_state::DONE),
        }
        .serialize(s)
    }
}

/// Task states (`Task::state`).
pub mod task_state {
    /// waiting for a task slot
    pub const QUEUED: &str = "queued";
    pub const RUNNING: &str = "running";
    pub const DONE: &str = "done";
    pub const FAILED: &str = "failed";
    /// ended by a cancel request
    pub const CANCELLED: &str = "cancelled";
}

impl Task {
    fn running(
        id: String,
        kind: &str,
        dataset: &str,
        target: Option<&str>,
        cancellable: bool,
    ) -> Task {
        Task {
            id,
            kind: kind.to_string(),
            dataset: dataset.to_string(),
            target: target.map(str::to_string),
            state: task_state::RUNNING.into(),
            started_at: now(),
            finished_at: None,
            message: None,
            progress: Some(0.0),
            phase: None,
            estimated_remaining_ms: None,
            cancellable,
            detail: None,
            cancel: Arc::new(AtomicBool::new(false)),
            branches: Vec::new(),
            dataset_id: None,
            branch_epoch: None,
            starter: None,
        }
    }

    /// Still queued or running.
    pub fn active(&self) -> bool {
        matches!(
            self.state.as_str(),
            task_state::QUEUED | task_state::RUNNING
        )
    }
}

/// Whether a task's error comes from a cancellation (`sparkles::Error::Cancelled`, or
/// a backup operation's `cancelled`) anywhere in its chain.
fn rooted_in_cancel(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        if matches!(
            c.downcast_ref::<sparkles::Error>(),
            Some(sparkles::Error::Cancelled)
        ) {
            return true;
        }
        #[cfg(feature = "backup")]
        if c.downcast_ref::<sparkles_backup::BackupError>()
            .is_some_and(|b| b.is_cancelled())
        {
            return true;
        }
        false
    })
}

/// Removes a dataset name from [`AppState`]'s leaving set when dropped.
struct Leaving<'a> {
    st: &'a AppState,
    name: String,
    target: Option<String>,
    open_id: Option<u64>,
    pending: Option<(u64, u64)>,
    closed: bool,
}

impl Leaving<'_> {
    fn observe_close(&mut self, id: u64, store: &sparkles::store::Store) {
        if self.open_id == Some(id) {
            self.st
                .metrics
                .refresh_leaving(&self.name, id, crate::obs::StoreCounters::read(store));
        } else {
            // A restore may have published a successor before the catalog granted
            // this mutation. Only the opening we actually closed belongs to us.
            if let Some((old_id, token)) = self.pending.take() {
                self.st.metrics.cancel_leaving(old_id, token);
            }
            self.open_id = Some(id);
            self.pending = self.st.record_leaving(&self.name, id, store);
        }
        self.closed = true;
    }

    /// Disarm automatic pending-metrics cancellation once the caller has committed or
    /// retired the leaving store's `$other` accounting.
    fn disarm_metrics(&mut self) {
        self.pending = None;
    }
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        let mut l = self.st.leaving.lock();
        if let Some((id, token)) = self.pending.take() {
            if self.closed {
                self.st.metrics.retire_reopened(id);
            } else {
                self.st.metrics.cancel_leaving(id, token);
            }
        }
        l.sources.remove(&self.name);
        if let Some(target) = &self.target {
            l.rename_targets.remove(target);
        }
        self.st.lifecycle.fetch_add(1, Ordering::SeqCst);
        self.st.leaving_changed.notify_all();
    }
}

#[derive(Default)]
struct LeavingNames {
    sources: BTreeSet<String>,
    rename_targets: BTreeSet<String>,
    creating: BTreeSet<String>,
}

/// Excludes server mutations while creating or reserving an alias.
struct Creating<'a> {
    st: &'a AppState,
    name: &'a str,
}

impl Drop for Creating<'_> {
    fn drop(&mut self) {
        self.st.leaving.lock().creating.remove(self.name);
    }
}

/// Counts a store swap in progress on [`AppState`] until dropped, and reconciles
/// the replaced store's `$other` metrics ledger when used by an in-place restore.
pub struct Swapping<'a> {
    st: &'a AppState,
    pending: Option<(u64, u64)>,
}

impl Swapping<'_> {
    pub fn observe_close(&mut self, name: &str, id: u64, store: &sparkles::store::Store) {
        if self.pending.is_some_and(|(old, _)| old == id) {
            self.st
                .metrics
                .refresh_leaving(name, id, crate::obs::StoreCounters::read(store));
            self.st.metrics.retire_reopened(id);
            self.pending = None;
        }
    }
}

impl Drop for Swapping<'_> {
    fn drop(&mut self) {
        if let Some((old_id, token)) = self.pending.take() {
            self.st.metrics.cancel_leaving(old_id, token);
        }
        self.st.swapping.fetch_sub(1, Ordering::SeqCst);
        self.st.lifecycle.fetch_add(1, Ordering::SeqCst);
    }
}

/// The stop flags of the built-in worker's running work, which a shutdown sets as its
/// drain starts, so that work records how it ended before the runtime stops.
#[derive(Debug, Default)]
pub struct BuiltinStops {
    stopping: AtomicBool,
    flags: Mutex<Vec<std::sync::Weak<AtomicBool>>>,
}

impl BuiltinStops {
    /// A stop flag that [`stop_all`](Self::stop_all) sets, already set once a shutdown
    /// started.
    pub fn register(&self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        let mut flags = self.flags.lock();
        flags.retain(|f| f.strong_count() > 0);
        flags.push(Arc::downgrade(&flag));
        // under the lock that `stop_all` holds, so no flag escapes a stop
        if self.stopping.load(Ordering::Acquire) {
            flag.store(true, Ordering::Release);
        }
        flag
    }

    /// Set every registered flag and each one registered later.
    pub fn stop_all(&self) {
        let flags = self.flags.lock();
        self.stopping.store(true, Ordering::Release);
        for flag in flags.iter().filter_map(std::sync::Weak::upgrade) {
            flag.store(true, Ordering::Release);
        }
    }
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub catalog: sparkles::Catalog,
    pub residency: Residency,
    /// the stops of the built-in worker's runs (spec F24, item 589)
    pub builtin_stops: BuiltinStops,
    /// the disclosure guard of reports graphs (spec C22 §6), which only authenticated
    /// principals carry
    pub graphrag_guard: Arc<crate::graphrag::guard::Guard>,
    /// the vector index projections the server keeps (spec U11 §3.3)
    pub projections: crate::projection::Projections,
    /// HTTP routing state and observers, keyed by dataset name. Only map lookups and
    /// changes happen under this lock, never catalog work or file system work.
    routing: Mutex<BTreeMap<String, Arc<Dataset>>>,
    /// Datasets being deleted or renamed. Lookups do not find them, so no request can
    /// take a handle that would make the delete or rename fail.
    leaving: Mutex<LeavingNames>,
    leaving_changed: Condvar,
    #[cfg(any(test, feature = "failpoints"))]
    pub lifecycle_hooks: tests::LifecycleHooks,
    /// Counts the starts and ends of deletions, renames and store swaps, so a reader of
    /// the catalog can tell that one came while it read.
    lifecycle: AtomicU64,
    /// Store swaps in progress, such as in-place restores.
    swapping: std::sync::atomic::AtomicUsize,
    /// Kept independently so completed workers release server ownership before
    /// publishing their terminal task status.
    pub tasks: Arc<Mutex<Vec<Task>>>,
    pub running: Arc<running::RunningQueries>,
    task_counter: AtomicU64,
    pub started: Instant,
    pub started_at: String,
    pub store_opts: StoreOptions,
    /// the memory profile and the admission wait of the query memory pool
    pub admission: crate::server_memory::Admission,
    pub default_timeout: std::time::Duration,
    pub read_only: bool,
    /// Permit validated write previews on a read-only server.
    pub allow_dry_runs: bool,
    /// Largest estimated bulk candidate a preview may build.
    pub max_bulk_preview_quads: u64,
    /// honor `validate=false` on writes (skips write-time validation)
    pub allow_unvalidated_writes: bool,
    /// Maximum downstream response-body idle time, independently of query computation.
    pub stream_idle_timeout: std::time::Duration,
    /// Optional absolute deadline from publication of a streamed response.
    pub stream_transfer_timeout: Option<std::time::Duration>,
    /// response compression
    pub http_compression: crate::compress::HttpCompression,
    pub allow_service: bool,
    /// where SERVICE and `LOAD <http…>` may connect (`serve --outbound-*`)
    pub outbound: sparkles::outbound::OutboundPolicy,
    /// where cursor queries write their spill files (`serve --spill`; none when off)
    pub spill: Option<Arc<sparkles::spill::Spill>>,
    /// which files `LOAD <file:…>` may read (`serve --load-dir`; none without it)
    pub file_loads: sparkles::sparql::FileLoads,
    /// cap on the classes, and separately the predicates, of one schema report
    pub schema_max_entries: usize,
    /// the store size above which the schema reports of the tools come from the index
    /// statistics (`--schema-statistics-above`; `None`: always scan)
    pub schema_statistics_above: Option<u64>,
    /// what the imports of one ShEx schema may read (`--shex-max-imports` and the like)
    #[cfg(feature = "shex")]
    pub shex_import_limits: sparkles_shex::resolve::ImportLimits,
    /// the ceilings of GraphQL requests (`--graphql-max-depth` and the like)
    #[cfg(feature = "graphql")]
    pub graphql_limits: sparkles_graphql::plan::Limits,
    /// writes the metrics of the Bolt listener, once it runs
    pub bolt_metrics: std::sync::OnceLock<MetricsWriter>,
    /// the greatest upper bound of a variable-length Cypher pattern
    /// (`--cypher-max-path-length`)
    #[cfg(feature = "cypher")]
    pub cypher_max_path_length: u32,
    /// Per-request budgets.
    pub limits: Limits,
    /// Optional test-only override for ontology pattern evaluation limits and response
    /// byte ceiling (`(Limits, max_response_bytes)`).
    #[cfg(all(any(test, feature = "failpoints"), feature = "ontology"))]
    pub pattern_test_limits: Mutex<Option<(sparkles::owl::patterns::Limits, usize)>>,
    /// Emit one `sparkles::access` event per request.
    pub access_log: bool,
    pub metrics: crate::obs::Metrics,
    /// rate and concurrency limits (`None`: no limits, the default)
    pub rate_limit: Option<Arc<crate::ratelimit::RateLimiter>>,
    pub(crate) generation: arc_swap::ArcSwap<crate::reload::Generation>,
    pub(crate) workers: Arc<crate::lifecycle::Workers>,
    phase: AtomicU8,
    /// whether a server with a dataset that failed to open still reports ready
    /// (`serve --ready-ignore-failed`; spec C01 §4.1)
    pub ready_ignore_failed: bool,
    /// the resource catalog of spec C30 (`<dataDir>/resources.json`)
    pub resources: crate::resources::Resources,
    /// what the licence gate does with data that may not be redistributed
    /// (`serve --license-policy`)
    pub license_policy: crate::resources::license::Policy,
    pub source_store: crate::resources::load::SourceConfig,
    /// the datasets whose startup has not finished: those of `serve --mem`, `--loc` and
    /// `--fuseki-config` until they are attached, and those that startup configures
    /// (`--text`, `--geo`, `--validate`, `--rdfs`, data files) until it has; requests
    /// find them opening meanwhile (see [`crate::startup`])
    pub startup_pending: Mutex<BTreeMap<String, DbType>>,
    /// whether `startup_pending` may hold names, so that lookups skip its lock after
    /// startup
    holding: AtomicBool,
    /// authentication and authorization (`serve --auth-config`); `None`: open
    pub auth: Option<Arc<crate::auth::Auth>>,
    /// browser origins that may call the API cross-origin, without credentials
    /// (`serve --cors-origin`; with auth, besides the configuration's `cors.origins`)
    pub cors_origins: Vec<String>,
    /// the `Host` names answered without auth (`serve --public-host`)
    pub hosts: crate::exposure::Hosts,
    /// the TCP listener `serve` bound, once it has, for recognising SERVICE calls to
    /// this server (see [`crate::http::self_service`])
    pub listener: std::sync::OnceLock<crate::http::self_service::Listener>,
    /// the connections of the main listener, once `serve` runs one (see
    /// [`crate::transport`])
    pub transport: std::sync::OnceLock<Arc<crate::transport::Stats>>,
    /// the MapLibre style of the UI's maps (`serve --map-style-url`); `None`: the
    /// bundled basemap
    pub map_style_url: Option<String>,
    /// the JSON-LD contexts and frames that a request may name by IRI
    /// (`serve --jsonld-context`); no other is loaded
    pub jsonld_contexts: Arc<sparkles::jsonld::MapLoader>,
    /// Fuseki's Graph Store direct naming (`serve --gsp-direct-naming`): `/{ds}/{path}`
    /// names the graph whose IRI is the request URL
    pub gsp_direct_naming: GspDirectNaming,
    /// automatic re-materialization of stale inferences (`serve --auto-reason`)
    pub auto_reason: Option<crate::reasoning::AutoReason>,
    /// the largest closure a dataset keeps in memory for incremental reasoning, in
    /// derived triples (`serve --reason-cache-triples`)
    pub reason_cache_triples: usize,
    /// the settings of incremental views and live queries (`serve --max-live-queries`,
    /// `--view-pass-timeout`, …)
    pub views_options: sparkles::incr::RuntimeOptions,
    /// the derived triples a materialization may produce before it fails
    /// (`serve --reason-max-inferred`, 0 on the command line for no limit, which is
    /// `usize::MAX` here); a request may ask for less with `maxInferred`
    pub reason_max_inferred: usize,
    /// the facts a query's query-time reasoning may derive (`serve --reason-max-derived`,
    /// 0 on the command line for no limit); a request may ask for less with `maxDerived`
    pub reason_max_derived: usize,
    /// automatic compaction (`serve --auto-compact-*`) and what is known of each
    /// dataset's compactions
    pub compaction: crate::compaction::AutoCompact,
    /// the segment tier (`serve --segment-tier-config`) and what is known of each
    /// dataset's transfers
    pub tiering: crate::tiering::Tiering,
    /// F10 Phase 2a replication manager (followers, captures, peer roster, metrics)
    pub replication: Arc<crate::replication::ReplicationManager>,
    /// backup repositories and policies (`serve`; `None` for embedded use)
    #[cfg(feature = "backup")]
    pub backup: Option<Arc<crate::backup::BackupState>>,
    /// background task slots (`serve --max-tasks`)
    pub task_queue: TaskQueue,
    /// the admission of archive exports, apart from the task slots
    pub exports: ExportSlots,
    /// `POST /$/format` (`serve --format-*`)
    #[cfg(feature = "fmt")]
    pub format: FormatConf,
    /// the MCP endpoint `/$/mcp` (`serve --mcp`); private type-checked slot bound once per instance
    #[cfg(feature = "mcp")]
    mcp_slot: parking_lot::RwLock<McpSlot>,
    /// instance-owned function-pointer hooks injected by `sparkles-mcp` and `sparkles-assist`
    /// on this [`AppState`] (via [`AppStateBuilder::with_mcp_hooks`])
    mcp_hooks: parking_lot::RwLock<McpHooks>,
    /// the C18 files of in-memory datasets (`assist`)
    pub volatile: crate::assist::Volatile,
    /// the model providers and role lists (`serve --model-config`, spec C18 §3.4),
    /// replaced on SIGHUP (spec C19 §7); read them with [`models`](Self::models)
    pub models: arc_swap::ArcSwapOption<crate::models::Models>,
    /// the model store and the local embedding models (`serve --models-dir`, spec F12)
    pub local_models: Option<Arc<crate::model_store::LocalModels>>,
    /// the declared settings file (`serve --settings`, spec C19 §5)
    pub settings: crate::settings::Settings,
    /// recent asks, usage counts and daily token counts (spec C18 §5.5)
    pub asks: Arc<crate::assistant::Runtime>,
    /// the queue, the conditions and the delivery status of outbound notifications
    /// (spec C21)
    pub notifier: crate::notify::Notifier,
    /// git ref sync configuration fallback and coalesced durable-job drainers (F25 Phase 3)
    pub git_sync: crate::git_sync::GitSyncState,
    /// watches on entities and the follower's record of their matches (spec U12)
    pub watches: crate::watches::Watches,
    /// governed vocabularies and their change requests (spec U12, item 627,
    /// `<dataDir>/governance.json`)
    pub governance: crate::governance::Governance,
    /// active Ontology Workbench co-editing presence rooms and live SSE streams (spec U12, item 629)
    #[cfg(feature = "ontology")]
    pub coedit: Arc<crate::http::coedit::CoeditHub>,
    /// private type-safe per-`TypeId` extension map (e.g. `sparkles_assist::ingest::Runtime`,
    /// `sparkles_assist::graphrag::runtime::Runtime`, `sparkles_mcp::AssistHooks`)
    #[cfg(feature = "mcp")]
    extensions: parking_lot::RwLock<
        std::collections::HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>,
    >,
    /// serializes in-place restore reservations with automatic GraphRAG task admission
    /// and private-check preparation entry
    pub restore_admission: Mutex<()>,
}

/// Private per-instance MCP endpoint configuration slot. Once bound (by [`AppState::bind_mcp_conf`]
/// or sealed when a router mounts `/$/mcp` via [`AppState::seal_mcp_conf`]), replacements are
/// refused so an endpoint's captured shutdown token stays consistent for the router's lifetime.
#[cfg(feature = "mcp")]
#[derive(Default)]
struct McpSlot {
    conf: Option<(std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>)>,
    bound: bool,
}

/// Appends metrics in the Prometheus text format.
pub type MetricsWriter = Box<dyn Fn(&mut String) + Send + Sync>;

/// Callback type for notifying about expiring scratch branches.
pub type ScratchExpiringHook =
    fn(&Arc<AppState>, &str, chrono::DateTime<chrono::Utc>) -> Option<crate::notify::Raised>;

/// Callback type for GraphRAG review-inbox entries attached to `GET /$/memory/{ds}/inbox`.
pub type GraphragInboxHook =
    fn(&AppState, &Dataset, &crate::auth::Principal) -> Option<serde_json::Value>;

/// Plain function-pointer hooks injected per [`AppState`] instance (via
/// [`AppStateBuilder::with_mcp_hooks`]) by `sparkles-mcp` and `sparkles-assist` so
/// core runtime observability, branch handlers, dataset lifecycle, and notifications can
/// invoke MCP/GraphRAG/Ingest callbacks without creating a cyclic dependency or global state.
#[derive(Clone, Copy, Default)]
pub struct McpHooks {
    pub render_metrics: Option<fn(&AppState, &mut String)>,
    pub memory_review_json: Option<fn(&AppState) -> serde_json::Value>,
    pub on_branch_change: Option<fn(&Arc<AppState>, &str)>,
    pub scratch_expiring: Option<ScratchExpiringHook>,
    pub graphrag_inbox_member: Option<GraphragInboxHook>,
    pub on_dataset_delete: Option<fn(&AppState, &str, Option<uuid::Uuid>)>,
    pub on_dataset_rename: Option<fn(&AppState, &str, uuid::Uuid)>,
    pub on_reserve_restore: Option<fn(&AppState, &str)>,
    pub on_restore_cancel: Option<fn(&AppState, &str)>,
    pub on_restore_detach: Option<fn(&AppState, &str)>,
}

impl McpHooks {
    /// Merge `other` into `self`: any non-`None` handler in `other` overrides the
    /// corresponding slot in `self`.
    pub fn merge(mut self, other: McpHooks) -> McpHooks {
        if other.render_metrics.is_some() {
            self.render_metrics = other.render_metrics;
        }
        if other.memory_review_json.is_some() {
            self.memory_review_json = other.memory_review_json;
        }
        if other.on_branch_change.is_some() {
            self.on_branch_change = other.on_branch_change;
        }
        if other.scratch_expiring.is_some() {
            self.scratch_expiring = other.scratch_expiring;
        }
        if other.graphrag_inbox_member.is_some() {
            self.graphrag_inbox_member = other.graphrag_inbox_member;
        }
        if other.on_dataset_delete.is_some() {
            self.on_dataset_delete = other.on_dataset_delete;
        }
        if other.on_dataset_rename.is_some() {
            self.on_dataset_rename = other.on_dataset_rename;
        }
        if other.on_reserve_restore.is_some() {
            self.on_reserve_restore = other.on_reserve_restore;
        }
        if other.on_restore_cancel.is_some() {
            self.on_restore_cancel = other.on_restore_cancel;
        }
        if other.on_restore_detach.is_some() {
            self.on_restore_detach = other.on_restore_detach;
        }
        self
    }

    /// Populate any `None` slots of `self` from `defaults` without overwriting slots that
    /// are already set.
    pub fn fill_missing(mut self, defaults: McpHooks) -> McpHooks {
        if self.render_metrics.is_none() {
            self.render_metrics = defaults.render_metrics;
        }
        if self.memory_review_json.is_none() {
            self.memory_review_json = defaults.memory_review_json;
        }
        if self.on_branch_change.is_none() {
            self.on_branch_change = defaults.on_branch_change;
        }
        if self.scratch_expiring.is_none() {
            self.scratch_expiring = defaults.scratch_expiring;
        }
        if self.graphrag_inbox_member.is_none() {
            self.graphrag_inbox_member = defaults.graphrag_inbox_member;
        }
        if self.on_dataset_delete.is_none() {
            self.on_dataset_delete = defaults.on_dataset_delete;
        }
        if self.on_dataset_rename.is_none() {
            self.on_dataset_rename = defaults.on_dataset_rename;
        }
        if self.on_reserve_restore.is_none() {
            self.on_reserve_restore = defaults.on_reserve_restore;
        }
        if self.on_restore_cancel.is_none() {
            self.on_restore_cancel = defaults.on_restore_cancel;
        }
        if self.on_restore_detach.is_none() {
            self.on_restore_detach = defaults.on_restore_detach;
        }
        self
    }

    /// Whether `defaults` would populate at least one currently-`None` slot in `self`.
    pub fn has_missing_from(&self, defaults: &McpHooks) -> bool {
        (self.render_metrics.is_none() && defaults.render_metrics.is_some())
            || (self.memory_review_json.is_none() && defaults.memory_review_json.is_some())
            || (self.on_branch_change.is_none() && defaults.on_branch_change.is_some())
            || (self.scratch_expiring.is_none() && defaults.scratch_expiring.is_some())
            || (self.graphrag_inbox_member.is_none() && defaults.graphrag_inbox_member.is_some())
            || (self.on_dataset_delete.is_none() && defaults.on_dataset_delete.is_some())
            || (self.on_dataset_rename.is_none() && defaults.on_dataset_rename.is_some())
            || (self.on_reserve_restore.is_none() && defaults.on_reserve_restore.is_some())
            || (self.on_restore_cancel.is_none() && defaults.on_restore_cancel.is_some())
            || (self.on_restore_detach.is_none() && defaults.on_restore_detach.is_some())
    }
}

/// Explicit builder for [`AppState`] with dependency-injected [`McpHooks`] and
/// per-instance typed extensions (A9: no process-global `OnceLock` hook state).
pub struct AppStateBuilder {
    data_dir: Option<PathBuf>,
    store_opts: StoreOptions,
    default_timeout: std::time::Duration,
    pool_bytes: Option<u64>,
    mcp_hooks: McpHooks,
    #[cfg(feature = "mcp")]
    extensions: std::collections::HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>,
}

// One retained allowance across the catalog covers cache tiers and one
// generation of each configured index type. Pinned generations share it.
fn catalog_options(store: &StoreOptions, work: Option<u64>) -> Result<sparkles::CatalogOptions> {
    let mut options: sparkles::CatalogOptions = store.clone().into();
    // `prepare_open`, or the first lookup, starts the views with the server's host
    options.dataset.defer_views = true;
    if let Some(work) = work {
        #[cfg(feature = "reasoning")]
        let derived_tables = sparkles_reasoner::tables::capacity();
        #[cfg(not(feature = "reasoning"))]
        let derived_tables = 0;
        let retained = crate::server_memory::checked_retained_capacity(
            &sparkles::store::caches::CacheSizes {
                blocks: store.cache_bytes,
                results: store.result_cache_bytes,
                service: store.service_cache_bytes,
                history: store.history_cache_bytes,
            },
            derived_tables,
            sparkles::vector::budget(),
            store.geo_budget_bytes,
        )?;
        options.dataset.pool = Some(sparkles::sparql::pool::QueryPool::with_retained_capacity(
            work, retained,
        )?);
    }
    Ok(options)
}

#[cfg(all(test, feature = "geo"))]
#[test]
fn retained_warm_caches_leave_room_for_vector_search_and_spatial_build() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        cache_bytes: 1 << 20,
        result_cache_bytes: 1 << 20,
        history_cache_bytes: 1 << 20,
        service_cache_bytes: 1 << 20,
        geo_budget_bytes: 1 << 20,
        result_cache_min_ms: 0.,
        ..Default::default()
    };
    let state = AppState::with_memory(
        dir.path(),
        opts,
        std::time::Duration::from_secs(30),
        Some(128 << 20),
    )
    .unwrap();
    let ds = state.attach("warm", DbType::Mem, None).unwrap();
    ds.dataset.load_str(r#"<urn:s> <urn:emb> "[1,2]"^^<urn:x-sparkles:vector> .
<urn:s> <http://www.opengis.net/ont/geosparql#asWKT> "POINT(0 0)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> ."#, sparkles::io::RdfFormat::NTriples).unwrap();
    ds.store.compact().unwrap();
    for _ in 0..2 {
        ds.dataset
            .query("SELECT ?s ?p ?o WHERE { ?s ?p ?o }")
            .unwrap();
    }
    let pool = state.catalog.pool().unwrap();
    let cache_budget = 4u64 << 20;
    #[cfg(feature = "reasoning")]
    let cache_budget = cache_budget + sparkles_reasoner::tables::capacity();
    let stats = pool.domain_stats();
    assert_eq!(
        stats.retained_capacity,
        cache_budget + (1 << 20) + sparkles::vector::budget()
    );
    // Fill the rest deterministically, including cold cache tiers.
    let _warm = pool
        .retained_parent()
        .reserve(cache_budget - stats.retained_reserved)
        .unwrap();
    ds.dataset.query(r#"SELECT ?s { ?s <urn:x-sparkles:vectorSearch> (<urn:emb> "[1,2]"^^<urn:x-sparkles:vector> 1) }"#).unwrap();
    assert!(pool.domain_stats().retained_reserved > cache_budget);
    assert_eq!(
        ds.store
            .enable_geo(sparkles::geo::GeoConfig::default())
            .unwrap()
            .state,
        "ready"
    );
}

/// What an attach runs on the opened dataset before the catalog publishes it.
type PrepareAttached<'a> = &'a dyn Fn(&sparkles::Dataset) -> sparkles::Result<()>;

impl AppStateBuilder {
    /// Start building a catalog-backed [`AppState`] rooted at `data_dir`.
    pub fn new(
        data_dir: &Path,
        store_opts: StoreOptions,
        default_timeout: std::time::Duration,
    ) -> Self {
        Self {
            data_dir: Some(data_dir.to_path_buf()),
            store_opts,
            default_timeout,
            pool_bytes: None,
            mcp_hooks: McpHooks::default(),
            #[cfg(feature = "mcp")]
            extensions: std::collections::HashMap::new(),
        }
    }

    /// Start building a standalone [`AppState`] without a data directory or persisted
    /// registry (for embedded use such as `sparkles mcp`).
    pub fn standalone(store_opts: StoreOptions, default_timeout: std::time::Duration) -> Self {
        Self {
            data_dir: None,
            store_opts,
            default_timeout,
            pool_bytes: None,
            mcp_hooks: McpHooks::default(),
            #[cfg(feature = "mcp")]
            extensions: std::collections::HashMap::new(),
        }
    }

    /// Configure the query memory pool size in bytes (`None`: no pool).
    pub fn with_memory(mut self, pool_bytes: Option<u64>) -> Self {
        self.pool_bytes = pool_bytes;
        self
    }

    /// Inject [`McpHooks`] into this [`AppState`] instance, merging any non-`None` handlers
    /// onto previously configured hooks on this builder.
    pub fn with_mcp_hooks(mut self, hooks: McpHooks) -> Self {
        self.mcp_hooks = self.mcp_hooks.merge(hooks);
        self
    }

    /// Transform the staged [`McpHooks`] table on this builder before [`AppState`] is built.
    pub fn map_mcp_hooks(mut self, f: impl FnOnce(McpHooks) -> McpHooks) -> Self {
        self.mcp_hooks = f(self.mcp_hooks);
        self
    }

    /// Inspect a per-instance typed extension previously staged on this builder.
    #[cfg(feature = "mcp")]
    pub fn get_extension<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.extensions
            .get(&std::any::TypeId::of::<T>())
            .cloned()
            .and_then(|v| v.downcast::<T>().ok())
    }

    /// Attach a per-instance typed extension (e.g. `AssistHooks`, `ingest::Runtime`) to the
    /// constructed [`AppState`].
    #[cfg(feature = "mcp")]
    pub fn with_extension<T: Send + Sync + 'static>(mut self, value: Arc<T>) -> Self {
        self.extensions.insert(
            std::any::TypeId::of::<T>(),
            value as Arc<dyn std::any::Any + Send + Sync>,
        );
        self
    }

    /// Build a catalog-backed [`AppState`] with all registered persistent datasets opened.
    pub fn build(self) -> Result<AppState> {
        let data_dir = self
            .data_dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("AppStateBuilder::build requires a data directory"))?;
        std::fs::create_dir_all(data_dir.join("databases"))?;
        let options = catalog_options(&self.store_opts, self.pool_bytes)?;
        let catalog = sparkles::Catalog::open(data_dir, options)?;
        let mut st =
            AppState::with_catalog(data_dir, catalog, self.store_opts, self.default_timeout);
        *st.mcp_hooks.get_mut() = self.mcp_hooks;
        #[cfg(feature = "mcp")]
        {
            *st.extensions.get_mut() = self.extensions;
        }
        Ok(st)
    }

    /// Build a catalog-backed [`AppState`] without opening registered persistent datasets,
    /// returning their names in registry order (deferred startup, spec C01 §4.1 Phase 2).
    pub fn build_deferred(self) -> Result<(AppState, Vec<String>)> {
        let data_dir = self.data_dir.as_deref().ok_or_else(|| {
            anyhow::anyhow!("AppStateBuilder::build_deferred requires a data directory")
        })?;
        let options = catalog_options(&self.store_opts, self.pool_bytes)?;
        let (catalog, pending) = sparkles::Catalog::open_deferred(data_dir, options)?;
        let mut st =
            AppState::with_catalog(data_dir, catalog, self.store_opts, self.default_timeout);
        *st.mcp_hooks.get_mut() = self.mcp_hooks;
        #[cfg(feature = "mcp")]
        {
            *st.extensions.get_mut() = self.extensions;
        }
        Ok((st, pending))
    }

    /// Build a standalone [`AppState`] without a data directory or persisted registry.
    pub fn build_standalone(self) -> AppState {
        let mut st = AppState::standalone(self.store_opts, self.default_timeout);
        *st.mcp_hooks.get_mut() = self.mcp_hooks;
        #[cfg(feature = "mcp")]
        {
            *st.extensions.get_mut() = self.extensions;
        }
        st
    }
}

impl AppState {
    /// Start building a catalog-backed [`AppState`] rooted at `data_dir`.
    pub fn builder(
        data_dir: &Path,
        store_opts: StoreOptions,
        default_timeout: std::time::Duration,
    ) -> AppStateBuilder {
        AppStateBuilder::new(data_dir, store_opts, default_timeout)
    }

    /// Populate any unset (`None`) slots of this [`AppState`]'s [`McpHooks`] from
    /// `defaults` without overwriting handlers that are already configured. Fast-paths
    /// under a shared read lock when every slot supplied by `defaults` is already set.
    pub fn install_mcp_hooks_if_missing(&self, defaults: McpHooks) {
        if !self.mcp_hooks.read().has_missing_from(&defaults) {
            return;
        }
        let mut slot = self.mcp_hooks.write();
        *slot = slot.fill_missing(defaults);
    }

    /// Atomically inspect and conditionally update this [`AppState`]'s [`McpHooks`].
    /// `update` returns `None` when no change is needed so already-configured instances
    /// avoid taking a write lock.
    pub fn update_mcp_hooks(&self, update: impl Fn(McpHooks) -> Option<McpHooks>) {
        if update(*self.mcp_hooks.read()).is_none() {
            return;
        }
        let mut slot = self.mcp_hooks.write();
        if let Some(next) = update(*slot) {
            *slot = next;
        }
    }

    /// Active [`McpHooks`] installed on this [`AppState`] instance.
    pub fn mcp_hooks(&self) -> McpHooks {
        *self.mcp_hooks.read()
    }

    /// Bind the MCP HTTP endpoint configuration once for this [`AppState`].
    /// Refuses replacement once bound or once a router has sealed the slot.
    #[cfg(feature = "mcp")]
    pub fn bind_mcp_conf<T: Send + Sync + 'static>(&self, conf: Option<Arc<T>>) -> Result<()> {
        let mut slot = self.mcp_slot.write();
        if slot.bound {
            anyhow::bail!("MCP endpoint configuration is already bound on this AppState");
        }
        slot.conf = conf.map(|c| {
            (
                std::any::TypeId::of::<T>(),
                c as Arc<dyn std::any::Any + Send + Sync>,
            )
        });
        slot.bound = true;
        Ok(())
    }

    /// Seal the MCP endpoint slot when mounting `/$/mcp` on a router and return the bound
    /// configuration if its concrete type matches `T`.
    #[cfg(feature = "mcp")]
    pub fn seal_mcp_conf<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let mut slot = self.mcp_slot.write();
        slot.bound = true;
        slot.conf
            .as_ref()
            .filter(|(tid, _)| *tid == std::any::TypeId::of::<T>())
            .and_then(|(_, v)| v.clone().downcast::<T>().ok())
    }

    /// Read the bound MCP endpoint configuration if its concrete type matches `T`.
    #[cfg(feature = "mcp")]
    pub fn mcp_conf<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let slot = self.mcp_slot.read();
        slot.conf
            .as_ref()
            .filter(|(tid, _)| *tid == std::any::TypeId::of::<T>())
            .and_then(|(_, v)| v.clone().downcast::<T>().ok())
    }

    /// Read the per-instance extension of concrete type `T`, if present.
    #[cfg(feature = "mcp")]
    pub fn get_extension<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let tid = std::any::TypeId::of::<T>();
        self.extensions
            .read()
            .get(&tid)
            .cloned()
            .and_then(|existing| existing.downcast::<T>().ok())
    }

    /// Return the per-instance extension of concrete type `T`, lazily initializing it
    /// with `init` on first access. Keyed by `TypeId::of::<T>()`, so unrelated types
    /// stored on the same [`AppState`] cannot collide or panic on downcast.
    #[cfg(feature = "mcp")]
    pub fn get_or_init_extension<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Arc<T>,
    ) -> Arc<T> {
        let tid = std::any::TypeId::of::<T>();
        if let Some(existing) = self.extensions.read().get(&tid).cloned()
            && let Ok(typed) = existing.downcast::<T>()
        {
            return typed;
        }
        let mut map = self.extensions.write();
        if let Some(existing) = map.get(&tid).cloned()
            && let Ok(typed) = existing.downcast::<T>()
        {
            return typed;
        }
        let val = init();
        map.insert(tid, val.clone() as Arc<dyn std::any::Any + Send + Sync>);
        val
    }

    /// Install a per-instance extension of concrete type `T` during unshared startup.
    #[cfg(feature = "mcp")]
    pub fn set_extension_mut<T: Send + Sync + 'static>(&mut self, value: Arc<T>) {
        self.extensions.get_mut().insert(
            std::any::TypeId::of::<T>(),
            value as Arc<dyn std::any::Any + Send + Sync>,
        );
    }

    /// Install a per-instance extension of concrete type `T` if not already present.
    #[cfg(feature = "mcp")]
    pub fn set_extension_once<T: Send + Sync + 'static>(
        &self,
        value: Arc<T>,
    ) -> std::result::Result<(), Arc<T>> {
        let tid = std::any::TypeId::of::<T>();
        let mut map = self.extensions.write();
        if map.contains_key(&tid) {
            return Err(value);
        }
        map.insert(tid, value as Arc<dyn std::any::Any + Send + Sync>);
        Ok(())
    }
}

/// Who may use `POST /$/format` (`serve --format-endpoint`).
#[cfg(feature = "fmt")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum FormatEndpoint {
    /// every caller the server admits, anonymous ones included
    #[default]
    On,
    /// every caller but the anonymous principal (401)
    Authenticated,
    /// nobody (404)
    Off,
}

/// The format endpoint's settings and its slots.
#[cfg(feature = "fmt")]
#[derive(Clone, Debug)]
pub struct FormatConf {
    pub endpoint: FormatEndpoint,
    /// the largest request body (`--format-max-mb`; `None`: unlimited)
    pub max_bytes: Option<u64>,
    /// Estimated workspace and response bytes, independent of the input syntax limit.
    pub memory_bytes: Option<u64>,
    /// how long a request may take, waiting for a slot included (`--format-timeout`)
    pub timeout: std::time::Duration,
    /// requests formatting at once (one per core); more wait until their deadline
    pub permits: Arc<tokio::sync::Semaphore>,
}

#[cfg(feature = "fmt")]
impl Default for FormatConf {
    fn default() -> FormatConf {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        FormatConf {
            endpoint: FormatEndpoint::On,
            max_bytes: Some(16 << 20),
            memory_bytes: Some(crate::server_memory::default_format_memory_mb() << 20),
            timeout: std::time::Duration::from_secs(10),
            permits: Arc::new(tokio::sync::Semaphore::new(cores)),
        }
    }
}

/// Replace `path` durably (temporary file, sync, rename, directory sync).
#[cfg(feature = "backup")]
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    Ok(sparkles::fsutil::write_atomic_via(
        path,
        &PathBuf::from(tmp),
        bytes,
    )?)
}

/// Flush a directory's entries to stable storage (a no-op where directories cannot be
/// opened for syncing).
#[cfg(any(feature = "backup", feature = "auth"))]
pub fn sync_dir(dir: &Path) -> Result<()> {
    Ok(sparkles::fsutil::sync_dir(dir)?)
}

pub fn now() -> String {
    sparkles::builder::now_rfc3339()
}

/// Per-request budgets of the server (`None`: unlimited).
#[derive(Clone, Debug)]
pub struct Limits {
    /// estimated memory of a query's (or update WHERE clause's) intermediate results
    pub query_memory_bytes: Option<u64>,
    /// Memory for a durable classification. An absent override uses the query limit.
    pub classify_memory_bytes: Option<u64>,
    /// Maximum triples selected by one ontology terminology read.
    pub max_ontology_triples: usize,
    /// serialized body of a query response
    pub max_result_bytes: Option<u64>,
    /// serialized body of a Graph Store GET (a graph or whole-dataset export)
    pub max_export_bytes: Option<u64>,
    /// rows of any intermediate result
    pub max_rows: usize,
    /// rows produced by all the operators of one query, summed
    pub max_rows_produced: Option<u64>,
    /// the default storage quota of a persistent dataset (`--max-dataset-mb`; the
    /// stores enforce it, this copy is for display)
    pub max_dataset_bytes: Option<u64>,
    /// SPARQL updates without a `timeout` parameter (`None`: no limit, the default)
    pub update_timeout: Option<std::time::Duration>,
    /// decompressed size of a compressed request body or uploaded file
    pub max_decompressed_bytes: Option<u64>,
    /// request body of a SPARQL query (also `/{ds}/explain` and `/{ds}/shacl`)
    pub max_query_body_bytes: Option<u64>,
    /// request body of a SPARQL update
    pub max_update_body_bytes: Option<u64>,
    /// request body of an admin (`/$/…`) or prefix change
    pub max_admin_body_bytes: Option<u64>,
    /// streamed request body of a Graph Store write or upload (decompressed)
    pub max_upload_bytes: Option<u64>,
    /// free space a spooled request body must leave in the temporary directory
    pub min_free_disk_bytes: Option<u64>,
    /// the disk one query's spill files may reserve (`--query-spill-mb`)
    pub query_spill_bytes: Option<u64>,
    /// the largest `timeout` a request may ask for (never below the server's default)
    pub max_timeout: Option<std::time::Duration>,
    /// commits one request of `GET /$/commits/{ds}/timeline` reads
    pub max_timeline_commits: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            query_memory_bytes: crate::server_memory::query_memory_bytes(
                None,
                crate::server_memory::Profile::Default,
                None,
            ),
            classify_memory_bytes: None,
            max_ontology_triples: 5_000_000,
            max_result_bytes: Some(1 << 30),
            max_export_bytes: None,
            max_rows: 200_000_000,
            max_rows_produced: None,
            max_dataset_bytes: None,
            update_timeout: None,
            max_decompressed_bytes: Some(64 << 30),
            max_query_body_bytes: Some(16 << 20),
            max_update_body_bytes: Some(256 << 20),
            max_admin_body_bytes: Some(16 << 20),
            max_upload_bytes: Some(4 << 30),
            min_free_disk_bytes: Some(1 << 30),
            query_spill_bytes: Some(16 << 30),
            max_timeout: Some(std::time::Duration::from_secs(1800)),
            max_timeline_commits: 10_000_000,
        }
    }
}

impl Limits {
    /// `{timeoutSeconds, updateTimeoutSeconds, maxTimeoutSeconds, queryMemoryBytes,
    /// maxResultBytes, maxExportBytes, maxRows, maxRowsProduced, maxDatasetBytes,
    /// max…BodyBytes, maxUploadBytes}`; 0 means unlimited.
    pub fn json(&self, timeout: std::time::Duration) -> serde_json::Value {
        let secs = |t: Option<std::time::Duration>| t.map_or(0.0, |t| t.as_secs_f64());
        serde_json::json!({
            "timeoutSeconds": timeout.as_secs_f64(),
            "updateTimeoutSeconds": secs(self.update_timeout),
            "maxTimeoutSeconds": secs(self.max_timeout.map(|m| m.max(timeout))),
            "queryMemoryBytes": self.query_memory_bytes.unwrap_or(0),
            "classifyMemoryBytes": self.classify_memory_bytes.or(self.query_memory_bytes).unwrap_or(0),
            "maxOntologyTriples": self.max_ontology_triples,
            "maxResultBytes": self.max_result_bytes.unwrap_or(0),
            "maxExportBytes": self.max_export_bytes.unwrap_or(0),
            "maxRows": self.max_rows,
            "maxRowsProduced": self.max_rows_produced.unwrap_or(0),
            "maxDatasetBytes": self.max_dataset_bytes.unwrap_or(0),
            "maxQueryBodyBytes": self.max_query_body_bytes.unwrap_or(0),
            "maxUpdateBodyBytes": self.max_update_body_bytes.unwrap_or(0),
            "maxAdminBodyBytes": self.max_admin_body_bytes.unwrap_or(0),
            "maxUploadBytes": self.max_upload_bytes.unwrap_or(0),
        })
    }

    /// A requested timeout, capped at `max_timeout` but never below `floor` (the
    /// server's own default, which a client may always ask for).
    pub fn cap_timeout(
        &self,
        requested: std::time::Duration,
        floor: Option<std::time::Duration>,
    ) -> std::time::Duration {
        match self.max_timeout {
            Some(max) => requested.min(floor.map_or(max, |f| max.max(f))),
            None => requested,
        }
    }
}

impl AppState {
    /// Moves whenever the access policy is reloaded or another change can alter the
    /// rights of more than one credential (spec C22 §6.3). Issuing a credential and
    /// revoking one credential leave it unchanged.
    pub fn access_epoch(&self) -> u64 {
        #[cfg(feature = "auth")]
        return self.auth.as_ref().map_or(0, |a| a.epoch());
        #[cfg(not(feature = "auth"))]
        0
    }

    /// Whether the authority a principal's views were decided under still holds:
    /// the global generation is unchanged, and the session or token it was
    /// authenticated with has neither expired nor been revoked. Long-lived reads
    /// check it before they send more data. The expiry is the instant recorded when
    /// the principal was authenticated, including a session's idle timeout, so the
    /// check reads the clock rather than a store.
    pub fn access_current(&self, p: &crate::auth::Principal) -> bool {
        let Some(epoch) = p.access_epoch() else {
            return true;
        };
        if epoch != self.access_epoch() {
            return false;
        }
        #[cfg(feature = "auth")]
        if let Some(a) = &self.auth {
            return !a.credential_expired(p) && a.credential_live(p);
        }
        true
    }

    pub fn new(
        data_dir: &Path,
        store_opts: StoreOptions,
        default_timeout: std::time::Duration,
    ) -> Result<AppState> {
        AppState::with_memory(data_dir, store_opts, default_timeout, None)
    }

    /// [`new`](Self::new) with a query memory pool of `pool_bytes` for the datasets'
    /// queries (`None`: no pool).
    pub fn with_memory(
        data_dir: &Path,
        store_opts: StoreOptions,
        default_timeout: std::time::Duration,
        pool_bytes: Option<u64>,
    ) -> Result<AppState> {
        std::fs::create_dir_all(data_dir.join("databases"))?;
        let options = catalog_options(&store_opts, pool_bytes)?;
        let catalog = sparkles::Catalog::open(data_dir, options)?;
        Ok(AppState::with_catalog(
            data_dir,
            catalog,
            store_opts,
            default_timeout,
        ))
    }

    /// [`with_memory`](Self::with_memory) without opening the registered persistent
    /// datasets, which are returned in registry order. The catalog lists them as
    /// opening until [`crate::startup`] opens them (spec C01 §4.1, Phase 2).
    pub fn deferred(
        data_dir: &Path,
        store_opts: StoreOptions,
        default_timeout: std::time::Duration,
        pool_bytes: Option<u64>,
    ) -> Result<(AppState, Vec<String>)> {
        let options = catalog_options(&store_opts, pool_bytes)?;
        let (catalog, pending) = sparkles::Catalog::open_deferred(data_dir, options)?;
        Ok((
            AppState::with_catalog(data_dir, catalog, store_opts, default_timeout),
            pending,
        ))
    }

    fn with_catalog(
        data_dir: &Path,
        catalog: sparkles::Catalog,
        store_opts: StoreOptions,
        default_timeout: std::time::Duration,
    ) -> AppState {
        if let Err(error) = crate::http::tasks_ctx::recover_backups(data_dir) {
            tracing::warn!(%error, "could not clean up interrupted N-Quads backups");
        }
        let settings = crate::settings::Settings::in_dir(data_dir);
        settings.configure_index_settings(&catalog, &store_opts.build);
        AppState {
            data_dir: data_dir.to_path_buf(),
            graphrag_guard: Arc::new(crate::graphrag::guard::Guard::new()),
            builtin_stops: Default::default(),
            projections: Default::default(),
            catalog,
            admission: Default::default(),
            residency: Default::default(),
            routing: Mutex::new(BTreeMap::new()),
            leaving: Mutex::default(),
            leaving_changed: Condvar::new(),
            #[cfg(any(test, feature = "failpoints"))]
            lifecycle_hooks: Default::default(),
            lifecycle: AtomicU64::new(0),
            swapping: Default::default(),
            tasks: Arc::new(Mutex::new(Vec::new())),
            running: Default::default(),
            task_counter: AtomicU64::new(1),
            started: Instant::now(),
            started_at: now(),
            store_opts,
            default_timeout,
            stream_idle_timeout: std::time::Duration::from_secs(60),
            stream_transfer_timeout: None,
            read_only: false,
            allow_dry_runs: false,
            max_bulk_preview_quads: 10_000_000,
            allow_service: true,
            outbound: Default::default(),
            spill: None,
            file_loads: sparkles::sparql::FileLoads::Disabled,
            schema_max_entries: sparkles::schema::DEFAULT_MAX_ENTRIES,
            schema_statistics_above: Some(sparkles::schema::DEFAULT_STATISTICS_ABOVE),
            #[cfg(feature = "shex")]
            shex_import_limits: Default::default(),
            #[cfg(feature = "graphql")]
            graphql_limits: Default::default(),
            bolt_metrics: Default::default(),
            #[cfg(feature = "cypher")]
            cypher_max_path_length: sparkles_cypher::DEFAULT_MAX_PATH_LENGTH,
            limits: Limits::default(),
            access_log: true,
            metrics: crate::obs::Metrics::new(true, 100),
            rate_limit: None,
            generation: Default::default(),
            workers: Default::default(),
            phase: AtomicU8::new(crate::obs::Phase::Starting as u8),
            ready_ignore_failed: false,
            resources: crate::resources::Resources::in_dir(data_dir),
            governance: crate::governance::Governance::in_dir(data_dir),
            license_policy: Default::default(),
            source_store: Default::default(),
            startup_pending: Default::default(),
            holding: AtomicBool::new(false),
            auth: None,
            cors_origins: Vec::new(),
            hosts: crate::exposure::Hosts::default(),
            listener: Default::default(),
            transport: Default::default(),
            map_style_url: None,
            jsonld_contexts: Default::default(),
            gsp_direct_naming: GspDirectNaming::default(),
            allow_unvalidated_writes: false,
            http_compression: Default::default(),
            auto_reason: None,
            reason_cache_triples: DEFAULT_REASON_CACHE_TRIPLES,
            views_options: Default::default(),
            reason_max_inferred: DEFAULT_REASON_MAX_INFERRED,
            reason_max_derived: DEFAULT_REASON_MAX_DERIVED,
            compaction: Default::default(),
            tiering: Default::default(),
            replication: crate::replication::ReplicationManager::disabled(),
            #[cfg(feature = "backup")]
            backup: None,
            task_queue: TaskQueue::new(default_max_tasks()),
            exports: Default::default(),
            #[cfg(feature = "fmt")]
            format: FormatConf::default(),
            #[cfg(feature = "mcp")]
            mcp_slot: parking_lot::RwLock::new(McpSlot::default()),
            mcp_hooks: parking_lot::RwLock::new(McpHooks::default()),
            volatile: Default::default(),
            models: Default::default(),
            local_models: None,
            settings,
            asks: Default::default(),
            notifier: Default::default(),
            git_sync: Default::default(),
            watches: Default::default(),
            #[cfg(feature = "ontology")]
            coedit: Arc::new(crate::http::coedit::CoeditHub::default()),
            #[cfg(feature = "mcp")]
            extensions: parking_lot::RwLock::new(std::collections::HashMap::new()),
            #[cfg(all(any(test, feature = "failpoints"), feature = "ontology"))]
            pattern_test_limits: Mutex::new(None),
            restore_admission: Mutex::new(()),
        }
    }

    /// State without a data directory or registry, for embedded use (`sparkles mcp`):
    /// datasets are only [`attach`](Self::attach)ed, and nothing is ever written besides
    /// the datasets themselves.
    pub fn standalone(store_opts: StoreOptions, default_timeout: std::time::Duration) -> AppState {
        let mut options: sparkles::CatalogOptions = store_opts.clone().into();
        options.dataset.defer_views = true;
        let catalog = sparkles::Catalog::memory(options);
        AppState {
            data_dir: PathBuf::new(),
            graphrag_guard: Arc::new(crate::graphrag::guard::Guard::new()),
            builtin_stops: Default::default(),
            projections: Default::default(),
            catalog,
            admission: Default::default(),
            residency: Default::default(),
            routing: Mutex::new(BTreeMap::new()),
            leaving: Mutex::default(),
            leaving_changed: Condvar::new(),
            #[cfg(any(test, feature = "failpoints"))]
            lifecycle_hooks: Default::default(),
            lifecycle: AtomicU64::new(0),
            swapping: Default::default(),
            tasks: Arc::new(Mutex::new(Vec::new())),
            running: Default::default(),
            task_counter: AtomicU64::new(1),
            started: Instant::now(),
            started_at: now(),
            store_opts,
            default_timeout,
            stream_idle_timeout: std::time::Duration::from_secs(60),
            stream_transfer_timeout: None,
            read_only: false,
            allow_dry_runs: false,
            max_bulk_preview_quads: 10_000_000,
            allow_service: false,
            outbound: Default::default(),
            spill: None,
            file_loads: sparkles::sparql::FileLoads::Disabled,
            schema_max_entries: sparkles::schema::DEFAULT_MAX_ENTRIES,
            schema_statistics_above: Some(sparkles::schema::DEFAULT_STATISTICS_ABOVE),
            #[cfg(feature = "shex")]
            shex_import_limits: Default::default(),
            #[cfg(feature = "graphql")]
            graphql_limits: Default::default(),
            bolt_metrics: Default::default(),
            #[cfg(feature = "cypher")]
            cypher_max_path_length: sparkles_cypher::DEFAULT_MAX_PATH_LENGTH,
            limits: Limits::default(),
            access_log: false,
            metrics: crate::obs::Metrics::new(false, 100),
            generation: Default::default(),
            workers: Default::default(),
            phase: AtomicU8::new(crate::obs::Phase::Ready as u8),
            ready_ignore_failed: false,
            resources: crate::resources::Resources::in_dir(std::path::Path::new("")),
            governance: Default::default(),
            license_policy: Default::default(),
            source_store: Default::default(),
            startup_pending: Default::default(),
            holding: AtomicBool::new(false),
            auto_reason: None,
            reason_cache_triples: DEFAULT_REASON_CACHE_TRIPLES,
            views_options: Default::default(),
            reason_max_inferred: DEFAULT_REASON_MAX_INFERRED,
            reason_max_derived: DEFAULT_REASON_MAX_DERIVED,
            compaction: Default::default(),
            tiering: Default::default(),
            replication: crate::replication::ReplicationManager::disabled(),
            #[cfg(feature = "backup")]
            backup: None,
            task_queue: TaskQueue::new(default_max_tasks()),
            exports: Default::default(),
            #[cfg(feature = "fmt")]
            format: FormatConf::default(),
            #[cfg(feature = "mcp")]
            mcp_slot: parking_lot::RwLock::new(McpSlot::default()),
            mcp_hooks: parking_lot::RwLock::new(McpHooks::default()),
            volatile: Default::default(),
            models: Default::default(),
            local_models: None,
            settings: Default::default(),
            asks: Default::default(),
            notifier: Default::default(),
            git_sync: Default::default(),
            watches: Default::default(),
            #[cfg(feature = "ontology")]
            coedit: Arc::new(crate::http::coedit::CoeditHub::default()),
            #[cfg(feature = "mcp")]
            extensions: parking_lot::RwLock::new(std::collections::HashMap::new()),
            restore_admission: Mutex::new(()),
            rate_limit: None,
            auth: None,
            cors_origins: Vec::new(),
            hosts: crate::exposure::Hosts::default(),
            listener: Default::default(),
            transport: Default::default(),
            map_style_url: None,
            jsonld_contexts: Default::default(),
            gsp_direct_naming: GspDirectNaming::default(),
            allow_unvalidated_writes: false,
            http_compression: Default::default(),
            #[cfg(all(any(test, feature = "failpoints"), feature = "ontology"))]
            pattern_test_limits: Mutex::new(None),
        }
    }

    /// The model providers of this moment. A request keeps the ones it started with
    /// when a reload replaces them.
    pub fn models(&self) -> Option<Arc<crate::models::Models>> {
        crate::reload::request_models(self).unwrap_or_else(|| self.models.load_full())
    }

    pub fn set_models(&self, m: Option<Arc<crate::models::Models>>) {
        self.models.store(m);
    }

    /// The object of branch `branch` of dataset `main` (`main` itself for `main`),
    /// opened on first use and kept.
    pub fn branch_dataset(
        &self,
        main: &Arc<Dataset>,
        branch: &str,
    ) -> sparkles::Result<Arc<Dataset>> {
        if branch == sparkles::branch::MAIN {
            return Ok(main.clone());
        }
        let id = main.store.branch_id_of(branch)?;
        self.branch_dataset_by_id(main, branch, id)
    }

    /// Like [`branch_dataset`](Self::branch_dataset), refusing with `branch-changed`
    /// unless `branch` still resolves to `expected_id`.
    pub fn branch_dataset_by_id(
        &self,
        main: &Arc<Dataset>,
        branch: &str,
        expected_id: uuid::Uuid,
    ) -> sparkles::Result<Arc<Dataset>> {
        if branch == sparkles::branch::MAIN {
            if main.store.dataset_id() != expected_id {
                return Err(sparkles::Error::Conflict(format!(
                    "branch {branch} changed before execution; retry"
                )));
            }
            return Ok(main.clone());
        }
        let id = main.store.branch_id_of(branch)?;
        if id != expected_id {
            return Err(sparkles::Error::Conflict(format!(
                "branch {branch} changed before execution; retry"
            )));
        }
        if let Some(d) = main.branches.lock().get(branch)
            && d.store.branch_id() == expected_id
        {
            return Ok(d.clone());
        }
        let dataset = main.dataset.branch_with_id(branch, expected_id)?;
        crate::http::prepare_views(self, &main.name, &dataset);
        let mut cache = main.branches.lock();
        if main.store.branch_id_of(branch)? != expected_id {
            return Err(sparkles::Error::Conflict(format!(
                "branch {branch} changed during open"
            )));
        }
        if let Some(ds) = cache.get(branch)
            && ds.store.branch_id() == expected_id
        {
            return Ok(ds.clone());
        }
        let mut ds = self.wrap_dataset(&main.name, main.kind, dataset, main.ephemeral);
        Arc::get_mut(&mut ds).expect("just made").branch = Some(BranchOf {
            name: RwLock::new(branch.to_string()),
            main: Arc::downgrade(main),
        });
        cache.insert(branch.to_string(), ds.clone());
        Ok(ds)
    }

    /// After branch `old` of `main` was renamed `new`: its dataset object, if one is
    /// open, serves the new name, and the old one names nothing.
    pub fn renamed_branch(&self, main: &Arc<Dataset>, old: &str, new: &str) {
        let mut m = main.branches.lock();
        if let Some(d) = m.remove(old) {
            if let Some(b) = &d.branch {
                *b.name.write() = new.to_string();
            }
            m.insert(new.to_string(), d);
        }
    }

    fn wrap_dataset(
        &self,
        name: &str,
        kind: DbType,
        dataset: sparkles::Dataset,
        ephemeral: bool,
    ) -> Arc<Dataset> {
        let validation_metrics = Arc::new(crate::obs::ValidationMetrics::new(name));
        dataset
            .store()
            .set_guard_observer(Some(validation_metrics.clone()));
        // loaded data does not bind the prefixes the settings file keeps (spec C20 §3.4)
        dataset
            .store()
            .set_prefix_filter(Some(self.settings.prefix_filter(name)));
        crate::http::start_views(self, name, &dataset);
        Arc::new(Dataset {
            name: name.to_string(),
            kind,
            branch: None,
            branches: Mutex::new(BTreeMap::new()),
            ephemeral,
            validation_metrics,
            offline: AtomicBool::new(false),
            dataset,
        })
    }

    /// The routing objects of the datasets open now, without opening any.
    pub fn open_datasets(&self) -> Vec<(String, Arc<Dataset>)> {
        self.routing
            .lock()
            .iter()
            .map(|(n, ds)| (n.clone(), ds.clone()))
            .collect()
    }

    /// A snapshot of the server's routing objects for the catalog's datasets.
    pub fn datasets(&self) -> BTreeMap<String, Arc<Dataset>> {
        self.catalog
            .list()
            .into_iter()
            .filter_map(|d| self.get(&d.name).map(|ds| (d.name, ds)))
            .collect()
    }

    #[cfg(feature = "reasoning")]
    pub fn save_registry(&self) -> Result<()> {
        Ok(self.catalog.save()?)
    }

    pub fn phase(&self) -> crate::obs::Phase {
        crate::obs::Phase::from_u8(self.phase.load(Ordering::SeqCst))
    }

    pub fn set_phase(&self, p: crate::obs::Phase) {
        self.phase.store(p as u8, Ordering::SeqCst);
    }

    /// Move from `Starting` to `Ready`, unless the server began to drain meanwhile.
    pub fn mark_ready(&self) -> bool {
        self.phase
            .compare_exchange(
                crate::obs::Phase::Starting as u8,
                crate::obs::Phase::Ready as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    /// Why the dataset `name`, which [`get`](Self::get) does not find, cannot serve:
    /// it is still opening, or it failed to open. `None` for a name nothing declares.
    /// The catalog records a dataset's final state before it stops listing it as
    /// opening, so the checks run in that order.
    pub fn unavailable(&self, name: &str) -> Option<Unavailable> {
        if self.catalog.is_opening(name) {
            return Some(Unavailable::Opening);
        }
        if let Some(r) = self.catalog.refusal(name) {
            return Some(Unavailable::Failed(r));
        }
        if self.catalog.idle_epoch(name).is_some() {
            return Some(Unavailable::Idle);
        }
        if self.catalog.is_expected(name) || self.held(name) {
            return Some(Unavailable::Opening);
        }
        None
    }

    /// The dataset `name` for a request: open, unavailable, or missing. A dataset that
    /// is published between the two lookups is found by a second one, so a request
    /// that straddles its opening never gets a missing dataset.
    pub fn lookup(&self, name: &str) -> Lookup {
        if let Some(ds) = self.get(name) {
            return Lookup::Open(ds);
        }
        #[cfg(any(test, feature = "failpoints"))]
        crate::startup::lookup_hook(name);
        if let Some(u) = self.unavailable(name) {
            return Lookup::Unavailable(u);
        }
        match self.get(name) {
            Some(ds) => Lookup::Open(ds),
            None => Lookup::Missing,
        }
    }

    /// Whether `name` is a dataset of this server, open or not.
    pub fn declared(&self, name: &str) -> bool {
        !matches!(self.lookup(name), Lookup::Missing)
    }

    /// Whether startup still holds `name` back from requests.
    fn held(&self, name: &str) -> bool {
        self.holding.load(Ordering::SeqCst) && self.startup_pending.lock().contains_key(name)
    }

    /// Hold `name` back from requests until [`release_startup`](Self::release_startup):
    /// it answers as opening.
    pub fn hold_for_startup(&self, name: &str, kind: DbType) {
        self.startup_pending.lock().insert(name.to_string(), kind);
        self.holding.store(true, Ordering::SeqCst);
    }

    /// Serve every dataset that startup held back.
    pub fn release_startup(&self) {
        self.startup_pending.lock().clear();
        self.holding.store(false, Ordering::SeqCst);
    }

    /// The datasets that do not serve yet, by name: the registered ones that wait to
    /// open, with those startup has not attached, and the ones that failed to open.
    pub fn unavailable_datasets(&self) -> Vec<(String, DbType, Unavailable)> {
        let mut out: Vec<(String, DbType, Unavailable)> = self
            .catalog
            .opening()
            .into_iter()
            .map(|n| (n, DbType::Persistent, Unavailable::Opening))
            .collect();
        let refusals = self.catalog.refusals();
        out.extend(
            self.startup_pending
                .lock()
                .iter()
                .filter(|(n, _)| {
                    !refusals.iter().any(|(r, _)| r == *n) && !self.catalog.is_opening(n)
                })
                .map(|(n, k)| (n.clone(), *k, Unavailable::Opening)),
        );
        out.extend(
            refusals
                .into_iter()
                .map(|(n, r)| (n, DbType::Persistent, Unavailable::Failed(r))),
        );
        if self.residency.enabled() {
            for name in self.catalog.closed() {
                if self.catalog.idle_epoch(&name).is_some()
                    && !out.iter().any(|(n, _, _)| n == &name)
                {
                    out.push((name, DbType::Persistent, Unavailable::Idle));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Publication runs under the store writer. Avoid catalog locks there:
    /// a leaving or replaced opening has already lost its routing entry.
    pub fn opening_current(&self, ds: &Dataset) -> bool {
        let Some(current) = self.routing.lock().get(&ds.name).cloned() else {
            return false;
        };
        if current.offline.load(Ordering::Acquire) {
            return false;
        }
        match &ds.branch {
            None => current.open_id == ds.open_id,
            Some(branch) => {
                branch.main.ptr_eq(&Arc::downgrade(&current))
                    && current
                        .store
                        .branch_id_of(&ds.branch_name())
                        .is_ok_and(|id| id == ds.store.branch_id())
            }
        }
    }

    /// Whether `(name, open_id)` is still the live catalog opening and not currently
    /// leaving (being deleted or renamed).
    pub fn is_live_opening(&self, name: &str, open_id: u64) -> bool {
        if self.leaving.lock().sources.contains(name) {
            return false;
        }
        self.catalog
            .get(name)
            .is_some_and(|ds| ds.state().open_id == open_id)
    }

    pub fn get(&self, name: &str) -> Option<Arc<Dataset>> {
        if self.leaving.lock().sources.contains(name) {
            return None;
        }
        // startup's own steps see the datasets it holds back from requests
        if self.held(name) && !crate::startup::has_access() {
            return None;
        }
        let dataset = self.catalog.get(name)?;
        let info = self.catalog.info(name)?;
        if let Some(ds) = self.routed(name, &dataset) {
            return Some(ds);
        }
        // A catalog that opened with the state was opened without the server's host. The
        // first lookup of its datasets prepares their views, and a concurrent one waits for
        // that.
        crate::http::prepare_views(self, name, &dataset);
        let mut routing = self.routing.lock();
        if let Some(ds) = routing.get(name)
            && ds.open_id == dataset.state().open_id
        {
            return Some(ds.clone());
        }
        // A delete or rename may have started since the check above. Its wrapper is
        // not cached, and the catalog refuses the delete or rename while it lives.
        if self.leaving.lock().sources.contains(name) {
            return None;
        }
        Some(self.wrap_and_cache(&mut routing, name, info.kind, dataset, info.attached))
    }

    /// The routing object of this opening of `name`, once one is published.
    fn routed(&self, name: &str, dataset: &sparkles::Dataset) -> Option<Arc<Dataset>> {
        self.routing
            .lock()
            .get(name)
            .filter(|ds| ds.open_id == dataset.state().open_id)
            .cloned()
    }

    fn wrap_and_cache(
        &self,
        routing: &mut BTreeMap<String, Arc<Dataset>>,
        name: &str,
        kind: DbType,
        dataset: sparkles::Dataset,
        ephemeral: bool,
    ) -> Arc<Dataset> {
        let ds = self.wrap_dataset(name, kind, dataset, ephemeral);
        // A request that passed the restore guard can reach this lookup after the
        // routing cache was drained. Its temporary wrapper must not keep the old
        // library dataset alive after that request finishes.
        if self.catalog.restoring_by(name).is_none() {
            routing.insert(name.to_string(), ds.clone());
            #[cfg(feature = "reasoning")]
            if let Some(auto) = &self.auto_reason {
                auto.wake(name);
            }
        }
        ds
    }

    #[cfg(all(
        any(test, feature = "failpoints"),
        any(feature = "backup", feature = "otel")
    ))]
    pub fn forget_routing(&self, name: &str) {
        self.routing.lock().remove(name);
    }

    /// Every dataset, and the open branches of each (for the background upkeep:
    /// compaction and history ticks).
    pub fn datasets_and_branches(&self) -> Vec<Arc<Dataset>> {
        let mains: Vec<Arc<Dataset>> = self.datasets().values().cloned().collect();
        let mut out = Vec::with_capacity(mains.len());
        for m in mains {
            let names: Vec<String> = m
                .store
                .branch_set()
                .map(|s| {
                    s.open_stores()
                        .iter()
                        .map(|b| b.branch_name().to_string())
                        .collect()
                })
                .unwrap_or_default();
            out.push(m.clone());
            for n in names {
                if let Ok(b) = self.branch_dataset(&m, &n) {
                    out.push(b);
                }
            }
        }
        out
    }

    fn begin_create<'a>(&'a self, name: &'a str) -> sparkles::Result<Creating<'a>> {
        let mut names = self.leaving.lock();
        if names.sources.contains(name)
            || names.rename_targets.contains(name)
            || !names.creating.insert(name.to_string())
        {
            return Err(sparkles::Error::Conflict(format!(
                "dataset /{name} is being created, reserved, deleted or renamed"
            )));
        }
        Ok(Creating { st: self, name })
    }

    pub fn create(&self, name: &str, kind: DbType) -> Result<Arc<Dataset>> {
        let _creating = self.begin_create(name)?;
        self.catalog.set_defaults(sparkles::DatasetOptions {
            store: self.store_opts.clone(),
            closure_cache_triples: self.reason_cache_triples,
            defer_views: true,
            ..Default::default()
        });
        let dataset = self.catalog.create(
            name,
            &sparkles::catalog::CreateDataset {
                kind,
                ..Default::default()
            },
        )?;
        Ok(self.cache_published(name, kind, dataset))
    }

    pub fn cache_published(
        &self,
        name: &str,
        kind: DbType,
        dataset: sparkles::Dataset,
    ) -> Arc<Dataset> {
        if let Some(ds) = self.routed(name, &dataset) {
            return ds;
        }
        crate::http::prepare_views(self, name, &dataset);
        let mut routing = self.routing.lock();
        if let Some(ds) = routing.get(name)
            && ds.open_id == dataset.state().open_id
        {
            return ds.clone();
        }
        if self.leaving.lock().sources.contains(name) {
            return self.wrap_dataset(name, kind, dataset, false);
        }
        self.wrap_and_cache(&mut routing, name, kind, dataset, false)
    }

    /// Attach an existing or in-memory dataset directly to this [`AppState`].
    pub fn attach(&self, name: &str, kind: DbType, loc: Option<&Path>) -> Result<Arc<Dataset>> {
        let source = match kind {
            DbType::Memory => sparkles::catalog::Attach::Memory,
            DbType::Persistent => sparkles::catalog::Attach::Directory(
                loc.map(Path::to_path_buf)
                    .unwrap_or_else(|| self.data_dir.join("databases").join(name)),
            ),
        };
        self.attach_with(name, |prepare| {
            self.catalog.attach_with(name, source, prepare)
        })
    }

    /// Attach a local database without permitting implicit creation at open time.
    pub fn attach_existing(&self, name: &str, root: &Path) -> Result<Arc<Dataset>> {
        self.attach_with(name, |prepare| {
            self.catalog.attach_existing_with(name, root, prepare)
        })
    }

    fn attach_with(
        &self,
        name: &str,
        open: impl FnOnce(PrepareAttached<'_>) -> sparkles::Result<sparkles::Dataset>,
    ) -> Result<Arc<Dataset>> {
        self.catalog.set_defaults(sparkles::DatasetOptions {
            store: self.store_opts.clone(),
            closure_cache_triples: self.reason_cache_triples,
            defer_views: true,
            ..Default::default()
        });
        self.route_attached(name, open, |dataset| {
            if self.data_dir.as_os_str().is_empty()
                && let Some(root) = dataset.store.root()
                && let Err(error) = crate::resources::load::clean_staging(root)
            {
                tracing::warn!(target: "sparkles::state", dataset = name, %error, "could not clear source load staging");
            }
        })
    }

    /// Run `open`, which attaches `name` to the catalog, and return the routing object of
    /// that very opening after `finish`. A delete or a rename beside the attach can take
    /// the opening out of the catalog before it is routed, which is a conflict.
    fn route_attached(
        &self,
        name: &str,
        open: impl FnOnce(PrepareAttached<'_>) -> sparkles::Result<sparkles::Dataset>,
        finish: impl FnOnce(&Dataset),
    ) -> Result<Arc<Dataset>> {
        // Memory that the open returns can call a waiter of the pool back on this thread.
        // The catalog is locked during the open, and a callback may delete the attachment,
        // so the callbacks run after the routing.
        sparkles::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            let opened = open(&|ds| self.prepare_attached(name, ds))?;
            #[cfg(any(test, feature = "failpoints"))]
            self.lifecycle_hooks
                .run(tests::HookPoint::AttachmentPublished, name);
            let dataset = self
                .get(name)
                .filter(|ds| ds.open_id == opened.state().open_id)
                .ok_or_else(|| {
                    sparkles::Error::Conflict(format!(
                        "dataset /{name} was removed or replaced while it was attached"
                    ))
                })?;
            finish(&dataset);
            Ok(dataset)
        })
    }

    /// [`attach`](Self::attach) under a name that startup took with
    /// [`sparkles::Catalog::expect`].
    pub fn attach_expected(
        &self,
        name: &str,
        kind: DbType,
        loc: Option<&Path>,
    ) -> Result<Arc<Dataset>> {
        let source = match kind {
            DbType::Memory => sparkles::catalog::Attach::Memory,
            DbType::Persistent => sparkles::catalog::Attach::Directory(
                loc.map(Path::to_path_buf)
                    .unwrap_or_else(|| self.data_dir.join("databases").join(name)),
            ),
        };
        self.catalog.set_defaults(sparkles::DatasetOptions {
            store: self.store_opts.clone(),
            closure_cache_triples: self.reason_cache_triples,
            defer_views: true,
            ..Default::default()
        });
        self.route_attached(
            name,
            |prepare| self.catalog.attach_expected_with(name, source, prepare),
            |_| {},
        )
    }

    /// Bring the views of a dataset to the head before the catalog publishes it as an
    /// attachment.
    fn prepare_attached(&self, name: &str, ds: &sparkles::Dataset) -> sparkles::Result<()> {
        crate::http::prepare_views(self, name, ds);
        Ok(())
    }

    /// Whether any dataset is being deleted or renamed now, or has its store swapped
    /// by an in-place restore, any of which can take it out of the catalog for a while.
    pub fn any_leaving(&self) -> bool {
        self.swapping.load(Ordering::SeqCst) > 0 || !self.leaving.lock().sources.is_empty()
    }

    /// How many deletions, renames and store swaps started or ended since the server
    /// started. A reader that sees the same count before and after reading the catalog
    /// read it with no dataset taken out of it meanwhile.
    pub fn lifecycle(&self) -> u64 {
        self.lifecycle.load(Ordering::SeqCst)
    }

    /// Count a swap of a dataset's store, such as an in-place restore, until the guard
    /// drops, so that [`Self::any_leaving`] and [`Self::lifecycle`] tell of it.
    pub fn swapping(&self) -> Swapping<'_> {
        self.swapping.fetch_add(1, Ordering::SeqCst);
        self.lifecycle.fetch_add(1, Ordering::SeqCst);
        Swapping {
            st: self,
            pending: None,
        }
    }

    /// Detach routing for an in-place store swap and hold the predecessor store's `$other`
    /// counters as pending until the catalog closes the opening or the swap refuses it.
    pub fn begin_swap(&self, name: &str) -> Swapping<'_> {
        let mut swapping = self.swapping();
        let cached = self.routing.lock().remove(name);
        swapping.pending = self.leaving_opening(name, cached.as_deref()).1;
        swapping
    }

    /// Hold `name` as leaving, as a deletion that is draining does (tests).
    #[cfg(all(any(test, feature = "failpoints"), feature = "auth"))]
    pub fn leave_for_tests(&self, name: &str) -> impl Drop + '_ {
        self.leave(name).unwrap()
    }

    /// Mark `name` as leaving until the guard drops. A second delete or rename of the
    /// same dataset is refused meanwhile.
    #[cfg(all(any(test, feature = "failpoints"), feature = "auth"))]
    fn leave(&self, name: &str) -> Result<Leaving<'_>> {
        let mut l = self.leaving.lock();
        if !l.sources.insert(name.to_string()) {
            return Err(sparkles::Error::Conflict(format!(
                "dataset /{name} is already being deleted or renamed"
            ))
            .into());
        }
        self.lifecycle.fetch_add(1, Ordering::SeqCst);
        drop(l);
        Ok(Leaving {
            st: self,
            name: name.to_string(),
            target: None,
            open_id: None,
            pending: None,
            closed: false,
        })
    }

    fn record_leaving(
        &self,
        name: &str,
        id: u64,
        store: &sparkles::store::Store,
    ) -> Option<(u64, u64)> {
        self.metrics
            .begin_leaving(name, id, crate::obs::StoreCounters::read(store))
            .map(|token| (id, token))
    }

    fn leaving_opening(
        &self,
        name: &str,
        cached: Option<&Dataset>,
    ) -> (Option<u64>, Option<(u64, u64)>) {
        if let Some(ds) = cached {
            (
                Some(ds.open_id),
                self.record_leaving(name, ds.open_id, &ds.store),
            )
        } else if let Some(ds) = self.catalog.get(name) {
            let id = ds.state().open_id;
            (Some(id), self.record_leaving(name, id, ds.store()))
        } else {
            (None, None)
        }
    }

    /// Atomically mark `name` as leaving, detach its cached routing object, and register
    /// any `$other` live-store counters as pending under `routing -> leaving -> other_store`
    /// lock order so concurrent scrapes never observe a gap during deletion or rename.
    fn leave_and_take_cached(
        &self,
        name: &str,
        target: Option<&str>,
    ) -> Result<(Leaving<'_>, Option<Arc<Dataset>>)> {
        let (mut routing, mut leaving) = loop {
            let routing = self.routing.lock();
            let mut leaving = self.leaving.lock();
            if leaving.sources.contains(name) {
                return Err(sparkles::Error::Conflict(format!(
                    "dataset /{name} is already being deleted or renamed"
                ))
                .into());
            }
            if let Some(creating) = [Some(name), target]
                .into_iter()
                .flatten()
                .find(|n| leaving.creating.contains(*n))
            {
                return Err(sparkles::Error::Conflict(format!(
                    "dataset /{creating} is being created"
                ))
                .into());
            }
            if !leaving.rename_targets.contains(name)
                && !target.is_some_and(|to| {
                    leaving.sources.contains(to) || leaving.rename_targets.contains(to)
                })
            {
                break (routing, leaving);
            }
            // A rename can already expose its destination while server state is still
            // being moved. Wait before sampling or mutating that alias.
            drop(routing);
            #[cfg(all(any(test, feature = "failpoints"), feature = "otel"))]
            self.lifecycle_hooks
                .run(tests::HookPoint::WaitingForRename, name);
            self.leaving_changed.wait(&mut leaving);
        };
        leaving.sources.insert(name.to_string());
        if let Some(to) = target {
            leaving.rename_targets.insert(to.to_string());
        }
        self.lifecycle.fetch_add(1, Ordering::SeqCst);
        let cached = routing.remove(name);
        drop(routing);
        let (open_id, pending) = self.leaving_opening(name, cached.as_deref());
        drop(leaving);
        Ok((
            Leaving {
                st: self,
                name: name.to_string(),
                target: target.map(str::to_string),
                open_id,
                pending,
                closed: false,
            },
            cached,
        ))
    }

    /// Delete a dataset. Lookups stop finding it first, then its cached routing object
    /// is dropped and the catalog unregisters it and removes its files. The routing
    /// lock is held only for the map change, so other requests go on during a slow
    /// delete. Requests still holding the dataset make the delete fail with a conflict.
    pub fn delete(&self, name: &str) -> Result<bool> {
        self.delete_with_audit_identity(name)
            .map(|(deleted, _)| deleted)
    }

    /// Capture only scalar identity inside the existing leave boundary. An audit
    /// handle must neither keep the dataset in use nor sample racy deletion counts. The
    /// identity is the one the catalog's delete transaction removed, so it holds for a
    /// dataset that failed to open and is not sampled before the catalog's gate.
    pub fn delete_with_audit_identity(&self, name: &str) -> Result<(bool, Option<uuid::Uuid>)> {
        let _role_guard = self.replication.try_lock_role(name)?;
        if self.replication.follower(name).is_some() {
            return Err(sparkles::Error::Conflict(format!(
                "dataset /{name} has a registered replication follower; promote or demote it before deleting"
            ))
            .into());
        }
        let (mut leaving, cached) = self.leave_and_take_cached(name, None)?;
        let end = Instant::now() + LEAVE_DRAIN;
        // Only a managed persistent dataset has files that an old handle could write.
        let managed = match cached.as_ref() {
            Some(ds) => ds.kind == DbType::Persistent && !ds.ephemeral,
            None => self.catalog_persistent(name),
        };
        if managed && cached.as_ref().is_some_and(|ds| !drained(ds, end)) {
            self.routing
                .lock()
                .insert(name.to_string(), cached.expect("checked"));
            return Err(sparkles::Error::Conflict(format!(
                "dataset /{name} still has live requests"
            ))
            .into());
        }
        let offline = cached
            .as_ref()
            .is_some_and(|ds| ds.offline.load(Ordering::Relaxed));
        if let Some(ds) = cached.as_ref() {
            self.metrics.refresh_leaving(
                name,
                ds.open_id,
                crate::obs::StoreCounters::read(&ds.store),
            );
        }
        drop(cached);
        if managed {
            // Other holders of the dataset itself, not this server's wrapper, get the
            // same window. The catalog then refuses if one still does, except the
            // dataset's own views worker, which it pauses instead.
            wait_until(end, || !self.catalog.in_use(name));
            if let Some(old_id) = leaving.open_id
                && let Some(ds) = self.catalog.get(name)
                && ds.state().open_id == old_id
            {
                self.metrics.refresh_leaving(
                    name,
                    old_id,
                    crate::obs::StoreCounters::read(ds.store()),
                );
            }
        }
        #[cfg(any(test, feature = "failpoints"))]
        self.lifecycle_hooks
            .run(tests::HookPoint::BeforeMutation, name);
        let deleted = self.catalog.delete_observed(name, |id, store| {
            leaving.observe_close(id, store);
        });
        match deleted {
            Ok(deleted) => {
                let identity = deleted.and_then(|d| d.id);
                let deleted = deleted.is_some();
                if deleted {
                    self.replication.metrics.commit_delete_with(name, || {
                        self.metrics.commit_delete(name, leaving.open_id);
                    });
                    self.replication.clear_startup_fence(name);
                    leaving.disarm_metrics();
                    drop(leaving);
                    #[cfg(all(any(test, feature = "failpoints"), feature = "mcp"))]
                    test_hooks::fire_delete_after_leave_hook(name);
                    self.volatile.forget(identity);
                    if let Some(f) = self.mcp_hooks().on_dataset_delete {
                        f(self, name, identity);
                    }
                    if let Some(id) = identity
                        && let Err(e) = self.governance.forget(id)
                    {
                        tracing::warn!(target: "sparkles::state", dataset = %name, error = ?e, "the governance records of a deleted dataset were kept");
                    }
                }
                Ok((deleted, deleted.then_some(identity).flatten()))
            }
            Err(e) => {
                drop(leaving);
                if let Some(ds) = self.get(name) {
                    ds.offline.store(offline, Ordering::Relaxed);
                }
                Err(e.into())
            }
        }
    }

    /// Whether the catalog registers `name` as a persistent dataset.
    fn catalog_persistent(&self, name: &str) -> bool {
        self.catalog
            .info(name)
            .is_some_and(|info| info.kind == DbType::Persistent)
    }

    /// The configuration that a rename of `from` would leave pointing at nothing, and
    /// which the server cannot rewrite: backup policies of the config file that name
    /// the dataset exactly.
    pub fn rename_blockers(&self, from: &str) -> Vec<String> {
        #[cfg(feature = "backup")]
        if let Some(b) = &self.backup {
            return crate::backup::policies::config_policies_naming(b, from)
                .into_iter()
                .map(|p| format!("backup policy {p} of the config file names /{from}"))
                .collect();
        }
        let _ = from;
        Vec::new()
    }

    /// Rename a dataset and carry the server's state kept under its name over to the
    /// new name: the request metrics, the compaction scheduler's state, a pending
    /// automatic reasoning run and the backup policies made through the API that name
    /// it exactly. Policies that select it with a glob are left as they are.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let blockers = self.rename_blockers(from);
        if !blockers.is_empty() {
            return Err(sparkles::Error::Conflict(format!(
                "rename is blocked by {}; change it there first",
                blockers.join("; ")
            ))
            .into());
        }
        let role_guards = self.replication.try_lock_roles(from, to)?;
        if self.replication.follower(from).is_some() {
            return Err(sparkles::Error::Conflict(format!(
                "dataset /{from} has a registered replication follower; promote or demote it before renaming"
            ))
            .into());
        }
        if from != to && self.replication.follower(to).is_some() {
            return Err(sparkles::Error::Conflict(format!(
                "target dataset /{to} already has a registered replication follower"
            ))
            .into());
        }
        let (mut leaving, cached) = self.leave_and_take_cached(from, Some(to))?;
        let end = Instant::now() + LEAVE_DRAIN;
        if cached.as_ref().is_some_and(|ds| !drained(ds, end)) {
            self.routing
                .lock()
                .insert(from.to_string(), cached.expect("checked"));
            return Err(sparkles::Error::Conflict(format!(
                "dataset /{from} still has live requests"
            ))
            .into());
        }
        let offline = cached
            .as_ref()
            .is_some_and(|ds| ds.offline.load(Ordering::Relaxed));
        if let Some(ds) = cached.as_ref() {
            self.metrics.refresh_leaving(
                from,
                ds.open_id,
                crate::obs::StoreCounters::read(&ds.store),
            );
        }
        drop(cached);
        // As in delete, wait for the workers that hold the dataset itself. The catalog
        // refuses a rename for those handles only on a persistent dataset.
        if self.catalog_persistent(from) {
            wait_until(end, || !self.catalog.in_use(from));
            if let Some(old_id) = leaving.open_id
                && let Some(ds) = self.catalog.get(from)
                && ds.state().open_id == old_id
            {
                self.metrics.refresh_leaving(
                    from,
                    old_id,
                    crate::obs::StoreCounters::read(ds.store()),
                );
            }
        }
        #[cfg(any(test, feature = "failpoints"))]
        self.lifecycle_hooks
            .run(tests::HookPoint::BeforeMutation, from);
        use sparkles::catalog::RenameEvent;
        let mut published = None;
        let result = self.catalog.rename_observed(from, to, |event| match event {
            RenameEvent::Closed(id, store) => leaving.observe_close(id, store),
            RenameEvent::Publishing(id) => {
                self.replication.metrics.rename_with(from, to, || {
                    self.metrics
                        .move_rename_series(from, to, leaving.open_id, id);
                });
                self.replication.rename_startup_fence(from, to);
                published = Some(id);
            }
            RenameEvent::DestinationDetached => {
                // The source alias is reusable and the destination has no live opening.
                self.replication.metrics.commit_delete_with(from, || {
                    self.metrics.commit_delete(from, leaving.open_id);
                });
                self.replication.clear_startup_fence(from);
                leaving.disarm_metrics();
            }
        });
        let Some(open_id) = published else {
            drop(leaving);
            if let Some(ds) = self.get(from) {
                ds.offline.store(offline, Ordering::Relaxed);
            }
            drop(role_guards);
            return result.map(drop).map_err(Into::into);
        };
        drop(role_guards);
        #[cfg(all(any(test, feature = "failpoints"), feature = "otel"))]
        self.lifecycle_hooks
            .run(tests::HookPoint::RenamePublished, from);
        self.metrics.finish_rename(leaving.open_id, open_id);
        leaving.disarm_metrics();
        #[cfg(any(test, feature = "failpoints"))]
        self.lifecycle_hooks
            .run(tests::HookPoint::RenameCleanup, from);
        let dataset_id = result.as_ref().ok().map(sparkles::Dataset::dataset_id);
        let result = result.map(drop);
        // Volatile files are keyed by dataset UUID, which the catalog preserves.
        self.compaction.rename(from, to);
        self.tiering.rename(from, to);
        if let Some(auto) = &self.auto_reason {
            auto.rename(from, to);
        }
        #[cfg(feature = "backup")]
        if let Some(b) = &self.backup
            && let Err(e) = crate::backup::policies::rename_dataset(b, from, to)
        {
            tracing::warn!(target: "sparkles::state", "backup policies still name /{from}: {e:#}");
        }
        if let Some(ds) = self.get(to) {
            ds.offline.store(offline, Ordering::Relaxed);
        }
        drop(leaving);
        if let Some(dataset_id) = dataset_id {
            #[cfg(all(any(test, feature = "failpoints"), feature = "mcp"))]
            test_hooks::fire_rename_after_catalog_hook(from, to);
            if let Some(f) = self.mcp_hooks().on_dataset_rename {
                f(self, from, dataset_id);
            }
        }
        result.map_err(Into::into)
    }
    pub fn reserved_by(&self, name: &str) -> Option<String> {
        self.catalog.reserved_by(name)
    }
    pub fn reserve(&self, name: &str, task: &str) -> std::result::Result<Reservation, String> {
        let _creating = self.begin_create(name).map_err(|e| e.to_string())?;
        self.catalog
            .reserve(name, sparkles::catalog::ReservationKind::Clone, task)
            .map_err(|e| e.to_string())
    }

    /// Reserve `name` for an in-place restore, serialized against automatic GraphRAG
    /// task admission and private-check preparation entry.
    pub fn reserve_restore(
        &self,
        name: &str,
        task: &str,
    ) -> std::result::Result<Reservation, sparkles::Error> {
        let _guard = self.restore_admission.lock();
        #[cfg(all(any(test, feature = "failpoints"), feature = "mcp"))]
        test_hooks::fire_reserve_restore_hook(name);
        let r = self
            .catalog
            .reserve(name, sparkles::catalog::ReservationKind::Restore, task)?;
        if let Some(f) = self.mcp_hooks().on_reserve_restore {
            f(self, name);
        }
        Ok(r)
    }
    // ----------------------------------------------------------------- tasks ------

    /// A new task id (for a task started with [`start_task_as`](Self::start_task_as)).
    pub fn next_task_id(&self) -> String {
        self.task_counter
            .fetch_add(1, Ordering::Relaxed)
            .to_string()
    }

    pub fn start_task(
        self: &Arc<Self>,
        kind: &str,
        dataset: &str,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        self.start_task_as(self.next_task_id(), kind, dataset, None, work)
    }

    /// Start a task with an id from [`next_task_id`](Self::next_task_id); `target` is the
    /// dataset it creates, if any.
    pub fn start_task_as(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        dataset: &str,
        target: Option<&str>,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        self.start_task_opts(id, kind, dataset, target, false, work)
    }

    /// Start a task on its own thread. `dataset` is the dataset it works on (`""` for a
    /// server-scoped task, visible to `server-admin` only), `target` the dataset it
    /// creates, if any. A `cancellable` task accepts `DELETE /$/tasks/{id}`, which sets
    /// [`TaskHandle::cancel_flag`]; the work checks the flag and fails with
    /// `sparkles::Error::Cancelled` (or a backup `cancelled` error), which ends the task
    /// `cancelled` rather than `failed`.
    pub fn start_task_opts(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        dataset: &str,
        target: Option<&str>,
        cancellable: bool,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        self.start_task_on(id, kind, dataset, None, target, cancellable, work)
    }

    /// [`start_task_opts`](Self::start_task_opts) for a task that works on the branch of
    /// `dataset` a request selected. With `scope` ([`BranchScope::of`]), the grants on
    /// that branch decide who follows and cancels the task, and not those on `main`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_task_on(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        dataset: &str,
        scope: Option<BranchScope>,
        target: Option<&str>,
        cancellable: bool,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        let (branches, dataset_id, branch_epoch, starter) = match scope {
            Some(s) => (s.branches, Some(s.dataset_id), s.branch_epoch, s.starter),
            None => Default::default(),
        };
        let task = Task {
            branches,
            dataset_id,
            branch_epoch,
            starter,
            ..Task::running(id, kind, dataset, target, cancellable)
        };
        self.start_listed_task(task, None, work)
    }

    /// [`start_task_opts`](Self::start_task_opts) for a cancellable task on `dataset` that
    /// follows work which runs without it. `cancelled` runs instead of `work` when the
    /// task is cancelled before it starts or is not admitted, and before the task ends as
    /// `cancelled`. It can block, and so can this call when the task is not admitted.
    pub fn start_follower_task(
        self: &Arc<Self>,
        kind: &str,
        dataset: &str,
        cancelled: impl FnOnce() + Send + 'static,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        let task = Task::running(self.next_task_id(), kind, dataset, None, true);
        self.start_listed_task(task, Some(Box::new(cancelled)), work)
    }

    /// Start a cancellable task that never queues: `None`, and nothing is listed or run,
    /// when no slot is free now or the server is draining.
    pub fn try_start_task(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        dataset: &str,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Option<Task> {
        let task = Task::running(id, kind, dataset, None, true);
        self.admit_task(task, false, None, work)
    }

    /// [`start_task_opts`](Self::start_task_opts) for a cancellable task on `dataset`,
    /// whose id is `dataset_id`, and whose detail can show the contents of `branches`,
    /// each named with its incarnation's id. Only callers who may read each of them
    /// whole see it, while each name still lists that incarnation.
    pub fn start_task_branches(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        dataset: &str,
        dataset_id: uuid::Uuid,
        branches: Vec<(String, uuid::Uuid)>,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        let scope = BranchScope {
            dataset_id,
            branches,
            branch_epoch: None,
            starter: None,
        };
        self.start_task_scoped(id, kind, dataset, scope, work)
    }

    /// [`start_task_branches`](Self::start_task_branches) for a task that its starter
    /// may also follow.
    pub fn start_task_scoped(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        dataset: &str,
        scope: BranchScope,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        self.start_task_on(id, kind, dataset, Some(scope), None, true, work)
    }

    /// Start a cancellable task on `dataset` (`""` for none) whose kind lets its `starter`
    /// follow it by a rule of its own.
    pub fn start_task_by(
        self: &Arc<Self>,
        kind: &str,
        dataset: &str,
        starter: Option<TaskStarter>,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        let task = Task {
            starter,
            ..Task::running(self.next_task_id(), kind, dataset, None, true)
        };
        self.start_listed_task(task, None, work)
    }

    fn start_listed_task(
        self: &Arc<Self>,
        task: Task,
        cancelled: Option<Box<dyn FnOnce() + Send>>,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Task {
        self.admit_task(task, true, cancelled, work)
            .expect("a task that may queue is always listed")
    }

    /// Run `task` now, or list it as waiting for a slot. `None` when it may not `queue` and
    /// cannot run now, decided under the same lock that gives out the slots.
    fn admit_task(
        self: &Arc<Self>,
        mut task: Task,
        queue: bool,
        cancelled: Option<Box<dyn FnOnce() + Send>>,
        work: impl FnOnce(&TaskHandle) -> Result<String> + Send + 'static,
    ) -> Option<Task> {
        let (id, kind, dataset, cancellable) = (
            task.id.clone(),
            task.kind.clone(),
            task.dataset.clone(),
            task.cancellable,
        );
        let (kind, dataset) = (kind.as_str(), dataset.as_str());
        let mut q = self.task_queue.inner.lock();
        let counted = !kind.starts_with("backup-");
        let permit = self
            .workers
            .enter()
            .filter(|_| !counted || q.queued.len() < MAX_QUEUED_TASKS);
        let Some(permit) = permit else {
            drop(q);
            if let Some(f) = cancelled {
                f();
            }
            if !queue {
                return None;
            }
            task.cancellable = false;
            task.state = task_state::CANCELLED.into();
            task.finished_at = Some(now());
            task.message = Some("task admission closed".into());
            self.push_task(task.clone());
            return Some(task);
        };
        let cancel = task.cancel.clone();
        let unstarted = Unstarted {
            cancel: cancel.clone(),
            cancelled,
        };
        // backup tasks wait for their own slots (`--backup-max-tasks`)
        let state = self.clone();
        let span = crate::otel::task_span(kind, &id, dataset);
        let run = {
            let id = id.clone();
            let kind = kind.to_string();
            move |waited: bool| {
                std::thread::spawn(move || {
                    // a request's thread can start a task, which runs on every core
                    crate::cpus::thread_started();
                    #[cfg(any(test, feature = "failpoints"))]
                    tests::task_start_hook(&kind);
                    let handle = TaskHandle::new(state.clone(), id.clone(), cancel);
                    // a task that waited runs unless it was cancelled meanwhile (checked
                    // and switched to running under the list's lock, as cancels are)
                    let mut start = !waited;
                    if waited {
                        handle.update(|t| {
                            if !t.cancel.load(Ordering::Relaxed) {
                                t.state = task_state::RUNNING.into();
                                t.cancellable = cancellable;
                                t.message = None;
                                start = true;
                            }
                        });
                    }
                    let r = if start {
                        unstarted.started();
                        span.in_scope(|| work(&handle))
                    } else {
                        // A queued task cancelled as its worker starts never calls
                        // work, but its captures may still own the server or a name.
                        drop(work);
                        drop(unstarted);
                        Err(sparkles::Error::Cancelled.into())
                    };
                    // Terminal status must outlive the worker's server ownership.
                    // Otherwise a caller can observe completion, close its last
                    // handle and still race this thread for the catalog lock.
                    let tasks = state.tasks.clone();
                    drop(handle);
                    if counted {
                        state.task_queue.done(&kind);
                    }
                    drop(state);
                    finish(&tasks, &id, r);
                    drop(permit);
                    #[cfg(any(test, feature = "failpoints"))]
                    tests::task_retirement_hook(&kind);
                });
            }
        };
        if !counted {
            self.push_task(task.clone());
            drop(q);
            run(false);
            return Some(task);
        }
        // decided and listed under the queue's lock, so the task is listed before a
        // finishing task can start it
        let slot = q.running < self.task_queue.max();
        let kind_slot = self.task_queue.kind_free(&q, kind);
        if !queue && !(slot && kind_slot) {
            drop(q);
            return None;
        }
        if slot && kind_slot {
            q.start(kind);
        } else {
            // a task that has not started may always be cancelled
            task.state = task_state::QUEUED.into();
            task.cancellable = true;
            task.message = Some(if slot {
                format!("waiting for a free {kind} slot (--max-{kind}s)")
            } else {
                "waiting for a free task slot (--max-tasks)".into()
            });
        }
        self.push_task(task.clone());
        if slot && kind_slot {
            drop(q);
            run(false);
        } else {
            q.queued
                .push_back((id, kind.to_string(), Box::new(move || run(true))));
        }
        Some(task)
    }

    /// List an archive export of `branch` of `dataset`, given with their ids, as a running
    /// task of the request that serves it. It has no thread: the caller ends it with
    /// [`ExportTask::finish`]. It is counted against [`ExportSlots`] and not against
    /// `--max-tasks`, since two servers that clone from each other with every task slot
    /// in use would otherwise wait for each other. An export never waits for a slot.
    pub fn start_export(
        &self,
        dataset: &str,
        dataset_id: uuid::Uuid,
        branch: (String, uuid::Uuid),
    ) -> std::result::Result<ExportTask, ExportRefused> {
        // Under the queue's lock, as every start is, so that a shutdown either refuses
        // the export or finds it in the list and cancels it.
        let _q = self.task_queue.inner.lock();
        let permit = self.workers.enter().ok_or(ExportRefused::Draining)?;
        let slot = self.exports.enter().ok_or(ExportRefused::Busy)?;
        let id = self.next_task_id();
        let cancel = Arc::new(AtomicBool::new(false));
        self.push_task(Task {
            id: id.clone(),
            kind: EXPORT_TASK.into(),
            dataset: dataset.to_string(),
            target: None,
            state: task_state::RUNNING.into(),
            started_at: now(),
            finished_at: None,
            message: None,
            progress: Some(0.0),
            phase: None,
            estimated_remaining_ms: None,
            cancellable: true,
            detail: None,
            cancel: cancel.clone(),
            branches: vec![branch],
            dataset_id: Some(dataset_id),
            branch_epoch: None,
            starter: None,
        });
        Ok(ExportTask {
            tasks: self.tasks.clone(),
            id,
            cancel,
            done: Default::default(),
            ended: false,
            _slot: slot,
            _permit: permit,
        })
    }

    /// List a new task, dropping the oldest finished ones past [`FINISHED_TASKS_KEPT`]
    /// (queued and running tasks always stay listed).
    fn push_task(&self, task: Task) {
        let mut tasks = self.tasks.lock();
        tasks.push(task);
        let finished = tasks.iter().filter(|t| !t.active()).count();
        let mut excess = finished.saturating_sub(FINISHED_TASKS_KEPT);
        if excess > 0 {
            tasks.retain(|t| {
                if excess > 0 && !t.active() {
                    excess -= 1;
                    return false;
                }
                true
            });
        }
    }

    pub(crate) fn stop_tasks(&self) {
        let pending = {
            let mut q = self.task_queue.inner.lock();
            self.workers.stop();
            for t in self
                .tasks
                .lock()
                .iter()
                .filter(|t| t.active() && t.cancellable)
            {
                t.cancel.store(true, Ordering::Relaxed);
            }
            std::mem::take(&mut q.queued)
        };
        crate::replication::follower::stop_all(self);
        for (id, _, work) in pending {
            drop(work);
            finish(&self.tasks, &id, Err(sparkles::Error::Cancelled.into()));
        }
    }

    /// Whether another task may be queued: `Err` with the message for a `503` once
    /// [`MAX_QUEUED_TASKS`] wait.
    pub fn task_room(&self) -> std::result::Result<(), String> {
        if self.phase() == crate::obs::Phase::Draining {
            return Err("server draining".into());
        }
        let n = self.task_queue.inner.lock().queued.len();
        if n >= MAX_QUEUED_TASKS {
            return Err(format!(
                "{n} tasks are waiting for a task slot; try again later"
            ));
        }
        Ok(())
    }

    /// The queued or running task of `kind` on `dataset`, if there is one.
    pub fn active_task(&self, kind: &str, dataset: &str) -> Option<String> {
        self.tasks
            .lock()
            .iter()
            .find(|t| t.kind == kind && t.dataset == dataset && t.active())
            .map(|t| t.id.clone())
    }

    /// End task `id` with `error` if it still waits for a slot, and drop its work with
    /// what that holds, such as a name reservation. `false` when it is not queued: it has
    /// started, or has ended.
    pub fn fail_queued(&self, id: &str, error: sparkles::Error) -> bool {
        let queued = self.task_queue.remove(id);
        if queued {
            finish(&self.tasks, id, Err(error.into()));
        }
        queued
    }

    /// Ask task `id` to stop: `Ok` with the task when it accepted (the work stops at
    /// its next check), `Err` with it when it is finished or not cancellable, `None`
    /// when there is no such task. A queued task that follows other work
    /// ([`start_follower_task`](Self::start_follower_task)) stops it here, which can block.
    pub fn cancel_task(&self, id: &str) -> Option<Result<Task, Task>> {
        let mut tasks = self.tasks.lock();
        let t = tasks.iter_mut().find(|t| t.id == id)?;
        if !t.cancellable || !t.active() {
            return Some(Err(t.clone()));
        }
        t.cancel.store(true, Ordering::Relaxed);
        t.message = Some("cancelling".into());
        let t = t.clone();
        drop(tasks);
        // a task still waiting for its turn never starts
        if t.state == task_state::QUEUED && self.task_queue.remove(id) {
            finish(&self.tasks, id, Err(sparkles::Error::Cancelled.into()));
            let tasks = self.tasks.lock();
            return Some(Ok(tasks.iter().find(|t| t.id == id).cloned().unwrap_or(t)));
        }
        Some(Ok(t))
    }
}

/// A task's failure in words written for the people who read the task list. A task's
/// other errors are shown only when they are errors that a caller can act on, so work
/// that writes its own message returns it as this type.
#[derive(Debug)]
pub struct TaskFailure(pub String);

impl TaskFailure {
    /// The error of a task that ends with `message`.
    pub fn error(message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(TaskFailure(message.into()))
    }
}

impl std::fmt::Display for TaskFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TaskFailure {}

/// The message that the task list shows for a failed task. A [`TaskFailure`] and an
/// engine or backup error that a caller can act on keep their text. Any other error is
/// logged for the operator with the task's id, and the list shows a fixed message that
/// names the task. A backup error keeps its code and the id of a damaged blob.
fn failure_text(id: &str, e: &anyhow::Error) -> String {
    let log = || {
        tracing::error!(target: "sparkles::error", task_id = id, "task failed: {e:#}");
    };
    for cause in e.chain() {
        if let Some(f) = cause.downcast_ref::<TaskFailure>() {
            return f.0.clone();
        }
        if let Some(e) = cause.downcast_ref::<sparkles::Error>()
            && !e.is_internal()
        {
            return e.to_string();
        }
        #[cfg(feature = "backup")]
        if let Some(b) = cause.downcast_ref::<sparkles_backup::BackupError>() {
            return match b.redacted() {
                Some(public) => {
                    log();
                    format!("{}: {} (task {id})", b.code(), public.message())
                }
                None => format!("{}: {}", b.code(), b.message()),
            };
        }
    }
    log();
    format!(
        "{}: {} (task {id})",
        sparkles::error::INTERNAL_CODE,
        sparkles::error::INTERNAL_MESSAGE
    )
}

/// Record how task `id` ended.
fn finish(tasks: &Mutex<Vec<Task>>, id: &str, r: Result<String>) {
    // the log event of a failure is written before the list is locked
    let r = r.map_err(|e| (!rooted_in_cancel(&e)).then(|| failure_text(id, &e)));
    if let Some(t) = tasks.lock().iter_mut().find(|t| t.id == id) {
        end_task(t, r);
    }
}

/// Record the end of a task: its message, the text of its failure, or `Err(None)` when it
/// was cancelled.
fn end_task(t: &mut Task, r: std::result::Result<String, Option<String>>) {
    t.finished_at = Some(now());
    t.progress = Some(1.0);
    t.phase = None;
    t.estimated_remaining_ms = None;
    t.cancellable = false;
    match r {
        Ok(msg) => {
            t.state = task_state::DONE.into();
            t.message = Some(msg);
        }
        Err(None) => {
            t.state = task_state::CANCELLED.into();
            t.message = Some("cancelled".into());
        }
        Err(Some(message)) => {
            t.state = task_state::FAILED.into();
            t.message = Some(message);
        }
    }
}

/// The kind of the task that lists an archive export while its response is sent. It takes
/// one of the [`ExportSlots`] and no task slot.
pub const EXPORT_TASK: &str = "export";

/// Archive exports that one server sends at once.
pub const MAX_EXPORTS: usize = 8;

/// The admission of archive exports, which is apart from the task slots.
pub struct ExportSlots {
    max: std::sync::atomic::AtomicUsize,
    running: Arc<std::sync::atomic::AtomicUsize>,
}

impl Default for ExportSlots {
    fn default() -> Self {
        Self {
            max: MAX_EXPORTS.into(),
            running: Default::default(),
        }
    }
}

impl ExportSlots {
    /// Exports that may run at once. A lower limit does not end the running ones.
    pub fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Relaxed);
    }

    /// Exports running now.
    pub fn running(&self) -> usize {
        self.running.load(Ordering::Acquire)
    }

    fn enter(&self) -> Option<ExportSlot> {
        let max = self.max.load(Ordering::Relaxed);
        self.running
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| ExportSlot(self.running.clone()))
    }
}

struct ExportSlot(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for ExportSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Why an export did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportRefused {
    /// The server is shutting down.
    Draining,
    /// Every one of the [`ExportSlots`] is taken.
    Busy,
}

/// A running archive export, from [`AppState::start_export`]. Dropping it unfinished, as
/// when the response fails before its first byte, ends the task `cancelled`.
pub struct ExportTask {
    tasks: Arc<Mutex<Vec<Task>>>,
    id: String,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    ended: bool,
    _slot: ExportSlot,
    _permit: crate::lifecycle::Permit,
}

impl ExportTask {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Set by a cancel request or a shutdown.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Set once the export has ended as done, and never for one whose cancellation was
    /// accepted.
    pub fn done_flag(&self) -> Arc<AtomicBool> {
        self.done.clone()
    }

    /// Record how the export ended, with its `detail` when it succeeded. The lock of the
    /// task list orders this with cancel requests, so an export whose cancellation was
    /// accepted ends as cancelled.
    pub fn finish(mut self, result: sparkles::Result<(String, serde_json::Value)>) {
        self.end(result);
    }

    fn end(&mut self, result: sparkles::Result<(String, serde_json::Value)>) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        let (message, detail) = match result {
            Ok(sent) => sent,
            Err(e) => return finish(&self.tasks, &self.id, Err(e.into())),
        };
        if let Some(t) = self.tasks.lock().iter_mut().find(|t| t.id == self.id) {
            if self.cancel.load(Ordering::Relaxed) {
                end_task(t, Err(None));
            } else {
                t.detail = Some(detail);
                self.done.store(true, Ordering::Release);
                end_task(t, Ok(message));
            }
        }
    }
}

impl Drop for ExportTask {
    fn drop(&mut self) {
        self.end(Err(sparkles::Error::Cancelled));
    }
}

/// Finished tasks kept in the task list (`/$/tasks`); queued and running tasks are
/// never dropped from it.
pub const FINISHED_TASKS_KEPT: usize = 200;

/// Tasks that may wait for a slot at once; further starts are refused (`503`).
pub const MAX_QUEUED_TASKS: usize = 1000;

/// CPU-aware default for `--max-tasks`.
pub fn default_max_tasks_for(cores: usize) -> usize {
    cores.div_ceil(2).clamp(2, 8)
}

pub fn default_max_tasks() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
    default_max_tasks_for(cores)
}

/// CPU-aware default for `--max-clones`, bounded within `max_tasks`.
pub fn default_max_clones_for(max_tasks: usize) -> usize {
    (max_tasks / 2).max(1)
}

pub fn default_max_clones() -> usize {
    default_max_clones_for(default_max_tasks())
}

/// CPU-aware default for `--backup-max-tasks`.
pub fn default_backup_max_tasks_for(cores: usize) -> usize {
    (cores / 4).clamp(1, 4)
}

pub fn default_backup_max_tasks() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    default_backup_max_tasks_for(cores)
}

/// The background task slots: at most `max` tasks run at once (each on its own
/// thread), and at most the limit of their kind for the kinds that have one (clones:
/// `--max-clones`). The others wait, `queued`, in start order, and a freed slot goes
/// to the first waiting task that may run. Backup tasks are not counted here: they
/// wait for the slots of `--backup-max-tasks`.
pub struct TaskQueue {
    max: std::sync::atomic::AtomicUsize,
    /// tasks of a kind that may run at once, for the kinds that have a limit
    kind_max: Mutex<BTreeMap<String, usize>>,
    inner: Mutex<QueueState>,
}

/// What a task that has not started does when it is dropped after a cancel request,
/// whether it was still queued or its worker was about to start it.
struct Unstarted {
    cancel: Arc<AtomicBool>,
    cancelled: Option<Box<dyn FnOnce() + Send>>,
}

impl Unstarted {
    /// The task starts, and its work sees a cancel request itself.
    fn started(mut self) {
        self.cancelled = None;
    }
}

impl Drop for Unstarted {
    fn drop(&mut self) {
        if let Some(f) = self.cancelled.take()
            && self.cancel.load(Ordering::Relaxed)
        {
            f();
        }
    }
}

/// A queued task: its id, its kind and what starts it.
type Queued = (String, String, Box<dyn FnOnce() + Send>);

#[derive(Default)]
struct QueueState {
    running: usize,
    /// running tasks by kind
    kinds: BTreeMap<String, usize>,
    queued: std::collections::VecDeque<Queued>,
}

impl QueueState {
    /// A task of `kind` takes a slot.
    fn start(&mut self, kind: &str) {
        self.running += 1;
        *self.kinds.entry(kind.to_string()).or_default() += 1;
    }
}

impl TaskQueue {
    pub fn new(max: usize) -> TaskQueue {
        TaskQueue {
            max: std::sync::atomic::AtomicUsize::new(max),
            kind_max: Mutex::new(BTreeMap::from([(
                "clone".to_string(),
                default_max_clones_for(max),
            )])),
            inner: Mutex::new(QueueState::default()),
        }
    }

    /// Tasks that may run at once (0: no limit).
    pub fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Relaxed);
    }

    /// Tasks of `kind` that may run at once (0: only the overall limit applies).
    pub fn set_kind_max(&self, kind: &str, max: usize) {
        let mut m = self.kind_max.lock();
        if max == 0 {
            m.remove(kind);
        } else {
            m.insert(kind.to_string(), max);
        }
    }

    fn max(&self) -> usize {
        match self.max.load(Ordering::Relaxed) {
            0 => usize::MAX,
            n => n,
        }
    }

    /// Whether one more task of `kind` stays within its kind's limit.
    fn kind_free(&self, q: &QueueState, kind: &str) -> bool {
        match self.kind_max.lock().get(kind) {
            Some(&max) => q.kinds.get(kind).copied().unwrap_or(0) < max,
            None => true,
        }
    }

    /// Whether a task without a kind limit started now would run at once rather than
    /// wait. A waiting task that may run takes the first free slot, so the only tasks
    /// that wait next to a free slot are held back by their kind's limit.
    pub fn has_free_slot(&self) -> bool {
        let q = self.inner.lock();
        q.running < self.max()
    }

    /// Tasks running now and waiting.
    #[doc(hidden)]
    pub fn counts(&self) -> (usize, usize) {
        let q = self.inner.lock();
        (q.running, q.queued.len())
    }

    /// A counted task of `kind` ended: the first waiting task that may run now takes
    /// its slot.
    fn done(&self, kind: &str) {
        let mut q = self.inner.lock();
        if let Some(n) = q.kinds.get_mut(kind) {
            *n -= 1;
            if *n == 0 {
                q.kinds.remove(kind);
            }
        }
        q.running -= 1;
        let next = (0..q.queued.len()).find(|&i| self.kind_free(&q, &q.queued[i].1));
        if let Some(i) = next
            && q.running < self.max()
        {
            let (_, k, start) = q.queued.remove(i).expect("in range");
            q.start(&k);
            drop(q);
            start();
        }
    }

    /// Take a queued task out; whether it was queued.
    fn remove(&self, id: &str) -> bool {
        let mut q = self.inner.lock();
        let Some(i) = q.queued.iter().position(|(t, _, _)| t == id) else {
            return false;
        };
        let entry = q.queued.remove(i);
        drop(q);
        // its work (and whatever it holds, e.g. a name reservation) is dropped unrun
        drop(entry);
        true
    }
}

#[derive(Clone)]
pub struct TaskHandle {
    state: Arc<AppState>,
    id: String,
    cancel: Arc<AtomicBool>,
    /// times the reports of the task, shared by the clones of the handle
    tracker: Arc<Mutex<OperationTracker>>,
}

impl TaskHandle {
    fn new(state: Arc<AppState>, id: String, cancel: Arc<AtomicBool>) -> TaskHandle {
        TaskHandle {
            state,
            id,
            cancel,
            tracker: Default::default(),
        }
    }

    /// Report the fraction done and a message. The task's phase is read from the message,
    /// and a message that counts the work, such as one from
    /// [`counted`](sparkles::task::counted), gives an estimate of the time left.
    pub fn progress(&self, p: f32, msg: &str) {
        let mut tracker = self.tracker.lock();
        let p = tracker.report(p, msg);
        self.publish(p);
    }

    /// Like [`progress`](Self::progress) for a fraction that follows the work done
    /// within `counted`, so that the task gets an estimate without a count in the message.
    pub fn measured(&self, p: f32, counted: std::ops::Range<f32>, msg: &str) {
        let mut tracker = self.tracker.lock();
        let p = tracker.measured(p, counted, msg);
        self.publish(p);
    }

    // Called with the tracker locked, which keeps the reports in order.
    fn publish(&self, p: OperationProgress) {
        self.update(|t| {
            t.progress = Some(p.fraction);
            t.estimated_remaining_ms = p.estimated_remaining_ms();
            t.message = Some(p.message);
            t.phase = p.phase;
        });
    }

    /// Report the fraction done, a phase and the typed detail in one step.
    pub fn report(&self, fraction: f32, phase: &str, detail: serde_json::Value) {
        self.update(|t| {
            t.progress = Some(fraction);
            t.phase = Some(phase.to_owned());
            // a cancel request keeps its message
            if !t.cancel.load(Ordering::Relaxed) {
                t.message = Some(phase.to_owned());
            }
            t.detail = Some(detail);
        });
    }

    /// Report a load that is the part of the task between the fractions `from` and `to`.
    pub fn load_progress(&self, p: &sparkles::task::LoadProgress, from: f32, to: f32) {
        self.update(|t| {
            t.progress = Some(from + p.fraction.clamp(0.0, 1.0) * (to - from));
            t.message = Some(p.message());
            t.phase = (p.phase != sparkles::task::LoadPhase::Done).then(|| p.phase.to_string());
            t.estimated_remaining_ms = p.estimated_remaining_ms();
        });
    }

    /// The task as a library [`Control`](sparkles::task::Control): its cancel flag is
    /// the one `DELETE /$/tasks/{id}` sets, and its progress reports become the task's
    /// `progress` and `message`.
    pub fn control(&self) -> sparkles::task::Control {
        let h = self.clone();
        sparkles::task::Control {
            cancel: sparkles::task::Cancel::from_flag(self.cancel.clone()),
            progress: sparkles::task::Progress::new(move |p, m| h.progress(p, m)),
            deadline: None,
        }
    }

    /// Set by `DELETE /$/tasks/{id}` (for a cancellable task).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Whether a cancel request came in.
    #[doc(hidden)]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The task's typed result (`detail`), visible while it runs and after.
    pub fn set_detail(&self, detail: serde_json::Value) {
        self.update(|t| t.detail = Some(detail));
    }

    /// `queued` (waiting for a slot) or `running` (see [`task_state`]); the final
    /// state is set when the work returns.
    pub fn set_state(&self, state: &str) {
        self.update(|t| t.state = state.to_string());
    }

    /// Close cancellation before publishing a completed build. The same
    /// lock serializes this decision with cancel_task and server shutdown.
    pub fn begin_publication(&self) -> sparkles::Result<()> {
        let mut tasks = self.state.tasks.lock();
        let task = tasks
            .iter_mut()
            .find(|t| t.id == self.id && t.active())
            .ok_or(sparkles::Error::Cancelled)?;
        if task.cancel.load(Ordering::Relaxed) {
            return Err(sparkles::Error::Cancelled);
        }
        task.cancellable = false;
        Ok(())
    }

    /// Whether a cancel request is accepted from now on (e.g. no longer once a restore
    /// has started to swap directories).
    pub fn set_cancellable(&self, cancellable: bool) {
        self.update(|t| t.cancellable = cancellable);
    }

    fn update(&self, f: impl FnOnce(&mut Task)) {
        if let Some(t) = self.state.tasks.lock().iter_mut().find(|t| t.id == self.id) {
            f(t);
        }
    }
}

pub fn uptime_secs(state: &AppState) -> u64 {
    state.started.elapsed().as_secs()
}

/// How long a delete or rename waits for the requests and workers that still hold a
/// leaving dataset. The catalog separately waits for a views round in progress and
/// keeps new rounds from starting while it closes the dataset.
const LEAVE_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `ds` is held by its caller alone, waiting until `end` for other holders to
/// let go. Lookups no longer find a leaving dataset, so no new holder appears
/// meanwhile.
fn drained<T>(ds: &Arc<T>, end: Instant) -> bool {
    wait_until(end, || Arc::strong_count(ds) == 1)
}

/// Poll `done` until it holds or `end` passes, and return whether it held.
fn wait_until(end: Instant, mut done: impl FnMut() -> bool) -> bool {
    while !done() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    true
}

/// Internal failpoint thread-local hooks exposed to `sparkles-mcp` dev-dependencies.
#[cfg(all(any(test, feature = "failpoints"), feature = "mcp"))]
#[doc(hidden)]
pub mod test_hooks {
    type DeleteAfterLeaveHook = Box<dyn FnMut(&str)>;
    type RenameAfterCatalogHook = Box<dyn FnMut(&str, &str)>;
    type ReserveRestoreHook = Box<dyn FnMut(&str)>;

    thread_local! {
        static DELETE_AFTER_LEAVE_HOOK: std::cell::RefCell<Option<DeleteAfterLeaveHook>> =
            const { std::cell::RefCell::new(None) };
        static RENAME_AFTER_CATALOG_HOOK: std::cell::RefCell<Option<RenameAfterCatalogHook>> =
            const { std::cell::RefCell::new(None) };
        static RESERVE_RESTORE_HOOK: std::cell::RefCell<Option<ReserveRestoreHook>> =
            const { std::cell::RefCell::new(None) };
    }

    pub struct DeleteAfterLeaveHookGuard;

    impl Drop for DeleteAfterLeaveHookGuard {
        fn drop(&mut self) {
            DELETE_AFTER_LEAVE_HOOK.with(|h| *h.borrow_mut() = None);
        }
    }

    pub fn set_delete_after_leave_hook(f: impl FnMut(&str) + 'static) -> DeleteAfterLeaveHookGuard {
        DELETE_AFTER_LEAVE_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        DeleteAfterLeaveHookGuard
    }

    pub fn fire_delete_after_leave_hook(name: &str) {
        let f = DELETE_AFTER_LEAVE_HOOK.with(|h| h.borrow_mut().take());
        if let Some(mut f) = f {
            f(name);
            DELETE_AFTER_LEAVE_HOOK.with(|h| {
                if h.borrow().is_none() {
                    *h.borrow_mut() = Some(f);
                }
            });
        }
    }

    pub struct RenameAfterCatalogHookGuard;

    impl Drop for RenameAfterCatalogHookGuard {
        fn drop(&mut self) {
            RENAME_AFTER_CATALOG_HOOK.with(|h| *h.borrow_mut() = None);
        }
    }

    pub fn set_rename_after_catalog_hook(
        f: impl FnMut(&str, &str) + 'static,
    ) -> RenameAfterCatalogHookGuard {
        RENAME_AFTER_CATALOG_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        RenameAfterCatalogHookGuard
    }

    pub fn fire_rename_after_catalog_hook(from: &str, to: &str) {
        let f = RENAME_AFTER_CATALOG_HOOK.with(|h| h.borrow_mut().take());
        if let Some(mut f) = f {
            f(from, to);
            RENAME_AFTER_CATALOG_HOOK.with(|h| {
                if h.borrow().is_none() {
                    *h.borrow_mut() = Some(f);
                }
            });
        }
    }

    pub struct ReserveRestoreHookGuard;

    impl Drop for ReserveRestoreHookGuard {
        fn drop(&mut self) {
            RESERVE_RESTORE_HOOK.with(|h| *h.borrow_mut() = None);
        }
    }

    pub fn set_reserve_restore_hook(f: impl FnMut(&str) + 'static) -> ReserveRestoreHookGuard {
        RESERVE_RESTORE_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        ReserveRestoreHookGuard
    }

    pub fn fire_reserve_restore_hook(name: &str) {
        let f = RESERVE_RESTORE_HOOK.with(|h| h.borrow_mut().take());
        if let Some(mut f) = f {
            f(name);
            RESERVE_RESTORE_HOOK.with(|h| {
                if h.borrow().is_none() {
                    *h.borrow_mut() = Some(f);
                }
            });
        }
    }
}

#[cfg(any(test, feature = "failpoints"))]
#[path = "state_tests.rs"]
pub mod tests;

/// `--schema-statistics-above`: a number of quads, or `off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatisticsAbove(pub Option<u64>);

impl Default for StatisticsAbove {
    fn default() -> Self {
        StatisticsAbove(Some(sparkles::schema::DEFAULT_STATISTICS_ABOVE))
    }
}

impl std::str::FromStr for StatisticsAbove {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim() {
            "off" => Ok(StatisticsAbove(None)),
            n => n
                .replace('_', "")
                .parse()
                .map(|n| StatisticsAbove(Some(n)))
                .map_err(|_| format!("expected a number of quads or off, not {s:?}")),
        }
    }
}

impl std::fmt::Display for StatisticsAbove {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(n) => write!(f, "{n}"),
            None => f.write_str("off"),
        }
    }
}
