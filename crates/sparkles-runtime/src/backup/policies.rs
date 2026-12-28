//! Lifecycle policies on the server: `policies.json` (API policies), `policy-state.json`
//! (`lastScheduledFor`, `lastSuccess`, `consecutiveFailures`, and when each repository
//! was last collected after retention), `runs.json` (a ring of the last 1000
//! `PolicyRun`s), all written with `state::write_file_atomic` under `<data>/backup/`;
//! the `backup-policy` task (back up the selected datasets one after another, apply
//! retention, optionally start GC); and the `/api/v1/server/backups/policies` routes (all
//! `server-admin`). A policy may not be named `preview` (that path is the preview
//! route).
//!
//! The policies themselves live in the registry (`Registry::policies`, shared with the
//! config file's). What a run does to repositories and datasets goes through an
//! [`Engine`], so tests drive the scheduler and the routes without a repository.

use super::BackupState;
use super::http::error_response;
use super::registry::{PolicyEntry, Registry};
use super::scheduler::{Clock, SystemClock};
use crate::state::{AppState, Task, TaskHandle, write_file_atomic};
use anyhow::Context as _;
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use parking_lot::{Mutex, MutexGuard, RwLock};
use serde::{Deserialize, Serialize};
use sparkles_backup::policy::{self, NameCtx, Schedule, Tz};
use sparkles_backup::{
    BackupError, BackupSummary, Code, ConfigSource, CreateOptions, DatasetRunResult, GcOptions,
    ListFilter, Policy, PolicyConfig, PolicyList, PolicyRun, PolicyRunList, PolicyState,
    PreviewRequest, PreviewResponse, RetentionResponse, RunGc, RunResult, RunTrigger,
};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// `runs.json` keeps this many runs (all policies together).
pub const MAX_RUNS: usize = 1000;
/// `gcAfterRetention` collects a repository at most this often.
const GC_INTERVAL: TimeDelta = TimeDelta::hours(24);

#[doc(hidden)]
pub fn fmt_time(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[doc(hidden)]
pub fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.to_utc())
}

// ------------------------------------------------------------------------ engine ------

/// A dataset a policy may back up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatasetInfo {
    pub name: String,
    pub id: Uuid,
    /// the head commit
    pub head: u64,
}

/// What policy runs and retention do outside the policy module: list datasets, create,
/// list and delete backups, start GC. [`ServerEngine`] is the real one; tests use
/// fakes.
pub trait Engine: Send + Sync {
    fn datasets(&self, st: &Arc<AppState>) -> Vec<DatasetInfo>;
    /// The backups of `policy` in repository `repo`.
    fn list(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        policy: &str,
    ) -> Result<Vec<BackupSummary>, BackupError>;
    /// Task-aware provider/cache wait; legacy fake engines keep their implementation.
    fn list_with_ctl(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        policy: &str,
        ctl: &sparkles_backup::Ctl,
    ) -> Result<Vec<BackupSummary>, BackupError> {
        ctl.check()?;
        self.list(st, repo, policy)
    }
    fn delete_with_ctl(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        name: &str,
        ctl: &sparkles_backup::Ctl,
    ) -> Result<bool, BackupError> {
        ctl.check()?;
        self.delete(st, repo, name)
    }
    /// Back up `dataset` to `repo` (`409 backup-exists` when the name is taken).
    fn create(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        dataset: &str,
        o: CreateOptions,
    ) -> Result<BackupSummary, BackupError>;
    fn delete(&self, st: &Arc<AppState>, repo: &str, name: &str) -> Result<bool, BackupError>;
    /// Backups of `repo` a restore or verify on this server uses (retention keeps them).
    fn busy(&self, st: &Arc<AppState>, repo: &str) -> HashSet<String>;
    /// Start a `backup-gc` task on `repo`; its id.
    fn start_gc(&self, st: &Arc<AppState>, repo: &str) -> Result<String, BackupError>;
}

/// The engine of a running server: the registry's repositories and the server's
/// datasets.
pub struct ServerEngine;

fn backup_state(st: &AppState) -> Result<&Arc<BackupState>, BackupError> {
    st.backup.as_ref().ok_or_else(disabled)
}

/// Drive an engine future from a std thread: on the server's runtime, or on a
/// throwaway one before `backup::start` (tests, tools).
pub fn block_on<F: std::future::Future>(b: &BackupState, f: F) -> F::Output {
    match b.handle() {
        Some(h) => h.block_on(f),
        None => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a tokio runtime")
            .block_on(f),
    }
}

impl Engine for ServerEngine {
    fn datasets(&self, st: &Arc<AppState>) -> Vec<DatasetInfo> {
        st.datasets()
            .values()
            .map(|d| DatasetInfo {
                name: d.name.clone(),
                id: d.store.dataset_id(),
                head: d.store.snapshot().commit,
            })
            .collect()
    }

    fn list(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        policy: &str,
    ) -> Result<Vec<BackupSummary>, BackupError> {
        self.list_with_ctl(st, repo, policy, &sparkles_backup::Ctl::default())
    }

    fn list_with_ctl(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        policy: &str,
        ctl: &sparkles_backup::Ctl,
    ) -> Result<Vec<BackupSummary>, BackupError> {
        let b = backup_state(st)?;
        let r = b.repo_with_ctl(repo, ctl)?;
        let filter = ListFilter {
            policy: Some(policy.to_string()),
            ..Default::default()
        };
        block_on(b, r.list(&filter))
    }

    /// Through the server's backup path: the one-backup-per-(dataset, repository)
    /// rule and a task slot per dataset.
    fn create(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        dataset: &str,
        o: CreateOptions,
    ) -> Result<BackupSummary, BackupError> {
        super::ops::create_for_policy(st, dataset, repo, o)
    }

    fn delete(&self, st: &Arc<AppState>, repo: &str, name: &str) -> Result<bool, BackupError> {
        self.delete_with_ctl(st, repo, name, &sparkles_backup::Ctl::default())
    }

    fn delete_with_ctl(
        &self,
        st: &Arc<AppState>,
        repo: &str,
        name: &str,
        ctl: &sparkles_backup::Ctl,
    ) -> Result<bool, BackupError> {
        let b = backup_state(st)?;
        match block_on(
            b,
            super::ops::delete_with_ctl(st, b, repo, name, "policy retention", ctl),
        ) {
            Ok(()) => Ok(true),
            Err(e) if e.code() == Code::NoSuchBackup => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn busy(&self, st: &Arc<AppState>, repo: &str) -> HashSet<String> {
        backup_state(st).map_or_else(
            |_| HashSet::new(),
            |b| b.busy_backups(repo).into_iter().collect(),
        )
    }

    /// The GC task of `POST /api/v1/server/backups/repositories/{repo}/gc`, with the default grace period,
    /// admitted like it (`503 too-many-tasks` beyond the queue).
    fn start_gc(&self, st: &Arc<AppState>, repo: &str) -> Result<String, BackupError> {
        let b = backup_state(st)?;
        let grace = GcOptions::default().grace;
        let admission = b.admit()?;
        let (task, _) = super::ops::start_gc(
            st,
            repo,
            false,
            grace,
            "policy retention".into(),
            Some(admission),
        )?;
        Ok(task.id)
    }
}

// ------------------------------------------------------------------------- state ------

/// The persisted scheduler state of one policy.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[doc(hidden)]
pub struct Persisted {
    #[serde(default)]
    #[doc(hidden)]
    pub last_scheduled_for: Option<String>,
    #[serde(default)]
    #[doc(hidden)]
    pub last_success: Option<String>,
    #[serde(default)]
    #[doc(hidden)]
    pub consecutive_failures: u32,
    /// while the policy is enabled: since when, on which schedule
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[doc(hidden)]
    pub enabled: Option<Enabled>,
}

/// Since when a policy has been enabled on its present schedule. `backup.overdue` counts
/// the instants of a policy without a success from there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[doc(hidden)]
pub struct Enabled {
    #[doc(hidden)]
    pub since: String,
    schedule: String,
    timezone: String,
}

impl Persisted {
    /// Bring `enabled` in line with the settings `p`: it starts when the policy is first
    /// seen enabled, starts again on another schedule, and ends when the policy is
    /// disabled. Returns whether it changed. `now` is read only for a start, and must not
    /// be earlier than the publication of `p`, since the first time recorded stays.
    fn track_enabled(&mut self, p: &PolicyConfig, now: impl FnOnce() -> DateTime<Utc>) -> bool {
        let same = self
            .enabled
            .as_ref()
            .is_some_and(|e| e.schedule == p.schedule && e.timezone == p.timezone);
        if same && p.enabled || self.enabled.is_none() && !p.enabled {
            return false;
        }
        self.enabled = p.enabled.then(|| Enabled {
            since: fmt_time(now()),
            schedule: p.schedule.clone(),
            timezone: p.timezone.clone(),
        });
        true
    }
}

/// `policy-state.json`
#[derive(Debug, Default, Serialize, Deserialize)]
#[doc(hidden)]
pub struct StateFile {
    #[serde(default)]
    #[doc(hidden)]
    pub policies: BTreeMap<String, Persisted>,
    /// repository → the last `gcAfterRetention` start
    #[serde(default)]
    #[doc(hidden)]
    pub gc: BTreeMap<String, String>,
}

/// `policies.json`
#[derive(Debug, Default, Serialize, Deserialize)]
struct PoliciesFile {
    #[serde(default)]
    policies: Vec<PolicyConfig>,
}

#[doc(hidden)]
pub struct Inner {
    #[doc(hidden)]
    pub state: StateFile,
    /// newest first
    #[doc(hidden)]
    pub runs: VecDeque<PolicyRun>,
    /// policy → its running `backup-policy` task
    running: BTreeMap<String, String>,
    /// `sparkles_backup_policy_runs_total` by (policy, result)
    counts: BTreeMap<(String, &'static str), u64>,
}

/// Policy scheduler state, run history, and the running policy tasks
/// (`BackupState::policies`).
pub struct Policies {
    dir: PathBuf,
    inner: Mutex<Inner>,
    clock: RwLock<Arc<dyn Clock>>,
    engine: RwLock<Arc<dyn Engine>>,
    /// the scheduler said once that a read-only server runs no policies
    read_only_logged: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "failpoints"))]
impl Policies {
    #[doc(hidden)]
    pub fn test_inner(&self) -> &Mutex<Inner> {
        &self.inner
    }
}

/// Read a JSON file (the default when it does not exist). A file registered in
/// `formats::SETTINGS` is checked for a version that this build does not read. None of
/// the types read here deny unknown members, so the member stays in the value.
#[doc(hidden)]
pub fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &FsPath) -> anyhow::Result<T> {
    match std::fs::read(path) {
        Ok(b) => {
            let v: serde_json::Value = serde_json::from_slice(&b)
                .with_context(|| format!("reading {}", path.display()))?;
            if let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| sparkles::formats::settings_file(n).is_some())
            {
                sparkles::formats::check_settings(name, &v)
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
                    .with_context(|| format!("reading {}", path.display()))?;
            }
            serde_json::from_value(v).with_context(|| format!("reading {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Write a JSON file. A file registered in `formats::SETTINGS` gets its version member.
#[doc(hidden)]
pub fn write_json<T: Serialize>(dir: &FsPath, file: &str, v: &T) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(file);
    let bytes = if sparkles::formats::settings_file(file).is_some() {
        let mut v = serde_json::to_value(v)?;
        sparkles::formats::stamp_settings(file, &mut v);
        serde_json::to_vec_pretty(&v)?
    } else {
        serde_json::to_vec_pretty(v)?
    };
    write_file_atomic(&path, &bytes).with_context(|| format!("writing {}", path.display()))
}

/// The API policies of `<dir>/policies.json` (none when it does not exist).
pub fn read_api_policies(dir: &FsPath) -> anyhow::Result<Vec<PolicyConfig>> {
    Ok(read_json::<PoliciesFile>(&dir.join("policies.json"))?.policies)
}

/// Write the registry's API policies to `<dir>/policies.json`.
pub fn write_api_policies(dir: &FsPath, registry: &Registry) -> anyhow::Result<()> {
    let policies = registry
        .policies
        .read()
        .values()
        .filter(|e| e.source == ConfigSource::Api)
        .map(|e| e.config.clone())
        .collect();
    write_json(dir, "policies.json", &PoliciesFile { policies })
}

impl Policies {
    /// Read `policy-state.json` and `runs.json` under `dir` (`<data>/backup`), add the
    /// API policies of `policies.json` the registry does not have yet, and check every
    /// policy (a config-file policy that does not validate stops the server).
    pub fn load(dir: &FsPath, registry: &Registry) -> anyhow::Result<Policies> {
        {
            let _mutation = registry.policy_mutation();
            let saved = read_api_policies(dir)?;
            let mut map = registry.policies.write();
            for p in saved {
                map.entry(p.name.clone()).or_insert(PolicyEntry {
                    config: p,
                    source: ConfigSource::Api,
                });
            }
            for (name, e) in map.iter() {
                policy::check_policy(&e.config)
                    .map_err(|err| anyhow::anyhow!("backup policy {name}: {}", err.message()))?;
            }
        }
        let state: StateFile = read_json(&dir.join("policy-state.json"))?;
        let runs: PolicyRunList = read_json(&dir.join("runs.json"))?;
        Ok(Policies {
            dir: dir.to_path_buf(),
            inner: Mutex::new(Inner {
                state,
                runs: runs.runs.into_iter().take(MAX_RUNS).collect(),
                running: BTreeMap::new(),
                counts: BTreeMap::new(),
            }),
            clock: RwLock::new(Arc::new(SystemClock)),
            engine: RwLock::new(Arc::new(ServerEngine)),
            read_only_logged: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// The time source of schedules, run times and `nextRun` (the scheduler's).
    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        *self.clock.write() = clock;
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.clock.read().now()
    }

    /// Replace the engine (tests).
    #[cfg(any(test, feature = "failpoints"))]
    pub fn set_engine(&self, engine: Arc<dyn Engine>) {
        *self.engine.write() = engine;
    }

    fn engine(&self) -> Arc<dyn Engine> {
        self.engine.read().clone()
    }

    fn save_state(&self, inner: &Inner) {
        if let Err(e) = write_json(&self.dir, "policy-state.json", &inner.state) {
            tracing::error!(target: "sparkles::backup", "{e:#}");
        }
    }

    fn save_runs(&self, inner: &Inner) {
        let list = PolicyRunList {
            runs: inner.runs.iter().cloned().collect(),
        };
        if let Err(e) = write_json(&self.dir, "runs.json", &list) {
            tracing::error!(target: "sparkles::backup", "{e:#}");
        }
    }

    /// Add a finished (or skipped) run to the history and count it.
    #[doc(hidden)]
    pub fn record(&self, inner: &mut Inner, run: PolicyRun) {
        *inner
            .counts
            .entry((run.policy.clone(), result_str(run.result)))
            .or_default() += 1;
        inner.runs.push_front(run);
        inner.runs.truncate(MAX_RUNS);
        self.save_runs(inner);
    }

    /// The task running policy `name`, if any.
    pub fn running_task(&self, name: &str) -> Option<String> {
        self.inner.lock().running.get(name).cloned()
    }

    /// The runs of `name`, newest first.
    pub fn runs(&self, name: &str, limit: usize) -> Vec<PolicyRun> {
        self.inner
            .lock()
            .runs
            .iter()
            .filter(|r| r.policy == name)
            .take(limit)
            .cloned()
            .collect()
    }

    /// The API view of a policy: its settings with the scheduler state.
    pub fn view(&self, e: &PolicyEntry) -> Policy {
        let now = self.now();
        let inner = self.inner.lock();
        let p = inner
            .state
            .policies
            .get(&e.config.name)
            .cloned()
            .unwrap_or_default();
        let next_run = e
            .config
            .enabled
            .then(|| policy::check_policy(&e.config).ok())
            .flatten()
            .and_then(|(s, tz)| policy::next_runs(&s, tz, now, 1).pop())
            .map(fmt_time);
        let last_run = inner
            .runs
            .iter()
            .find(|r| r.policy == e.config.name)
            .cloned()
            .map(Box::new);
        Policy {
            config: e.config.clone(),
            source: e.source,
            state: PolicyState {
                next_run,
                last_scheduled_for: p.last_scheduled_for,
                last_run,
                last_success: p.last_success,
                consecutive_failures: p.consecutive_failures,
                running_task: inner.running.get(&e.config.name).cloned(),
            },
        }
    }

    /// A new or rescheduled policy starts from its latest instant at or before now, so
    /// it waits for its next one (no catch-up run for instants before it existed).
    fn reset_schedule(&self, name: &str, s: &Schedule, tz: Tz) {
        let last = policy::latest_due(s, tz, self.now(), None).map(fmt_time);
        let mut inner = self.inner.lock();
        inner
            .state
            .policies
            .entry(name.to_string())
            .or_default()
            .last_scheduled_for = last;
        self.save_state(&inner);
    }

    /// The scheduler state, locked, with what `read` takes from the published policies.
    /// The state is locked before the policies are released, so a change of them that is
    /// published later also records its enabled times later. What a caller read earlier
    /// may be out of date and must not be recorded.
    fn lock_with<R>(
        &self,
        registry: &Registry,
        read: impl FnOnce(&BTreeMap<String, PolicyEntry>) -> R,
    ) -> (MutexGuard<'_, Inner>, R) {
        // in this order everywhere: a view locks the state under the policies
        let policies = registry.policies.read();
        let inner = self.inner.lock();
        let r = read(&policies);
        (inner, r)
    }

    /// Record the created or edited policy `name` as enabled or disabled from now on.
    fn track_enabled(&self, registry: &Registry, name: &str) {
        let now = self.now();
        let (mut inner, p) =
            self.lock_with(registry, |all| all.get(name).map(|e| e.config.clone()));
        let Some(p) = p else { return };
        let state = inner.state.policies.entry(p.name.clone()).or_default();
        if state.track_enabled(&p, || now) {
            self.save_state(&inner);
        }
    }

    /// Bring the enabled times in line with the config-file policies that a reload has
    /// published. A policy that one reload disables and the next enables starts over, even
    /// when the scheduler does not step between them. The caller serializes reloads.
    pub(crate) fn reconcile(&self, registry: &Registry) {
        let now = self.now();
        let (mut inner, (names, configured)) = self.lock_with(registry, |all| {
            let names: Vec<String> = all.keys().cloned().collect();
            // an edit through the API records its own change
            let configured: Vec<PolicyConfig> = all
                .values()
                .filter(|e| e.source == ConfigSource::Config)
                .map(|e| e.config.clone())
                .collect();
            (names, configured)
        });
        let mut changed = untrack_absent(&mut inner, &names);
        for p in &configured {
            let state = inner.state.policies.entry(p.name.clone()).or_default();
            changed |= state.track_enabled(p, || now);
        }
        if changed {
            self.save_state(&inner);
        }
    }

    fn forget(&self, name: &str) {
        let mut inner = self.inner.lock();
        if inner.state.policies.remove(name).is_some() {
            self.save_state(&inner);
        }
    }

    /// Scheduler step: start (or record as skipped) a run of every due policy at `now`
    /// and return the earliest next instant of the enabled policies.
    pub fn evaluate_all(&self, st: &Arc<AppState>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let Some(b) = &st.backup else { return None };
        if st.read_only {
            // a read-only server does not run policies (their instants pass)
            if !self
                .read_only_logged
                .swap(true, std::sync::atomic::Ordering::Relaxed)
                && !b.registry.policies.read().is_empty()
            {
                tracing::info!(target: "sparkles::backup",
                    "the server is read-only: backup policies do not run");
            }
            return None;
        }
        let names = {
            let (mut inner, names) = self.lock_with(&b.registry, |all| {
                all.keys().cloned().collect::<Vec<String>>()
            });
            if untrack_absent(&mut inner, &names) {
                self.save_state(&inner);
            }
            names
        };
        let next = names
            .iter()
            .filter_map(|name| self.evaluate(st, &b.registry, name, now))
            .min();
        // the policies may have changed since the step began
        let policies: Vec<PolicyConfig> = b
            .registry
            .policies
            .read()
            .values()
            .map(|e| e.config.clone())
            .collect();
        self.check_overdue(st, &policies, now);
        next
    }

    /// Scheduler step of the policy `name`, with the settings it has now (see
    /// [`evaluate_all`](Self::evaluate_all)).
    fn evaluate(
        &self,
        st: &Arc<AppState>,
        registry: &Registry,
        name: &str,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let (mut inner, p) =
            self.lock_with(registry, |all| all.get(name).map(|e| e.config.clone()));
        let p = &p?;
        let (s, tz) = policy::check_policy(p).ok()?;
        let since = inner
            .state
            .policies
            .get(&p.name)
            .and_then(|x| x.last_scheduled_for.as_deref())
            .and_then(parse_time);
        let due = policy::latest_due(&s, tz, now, since);
        let state = inner.state.policies.entry(p.name.clone()).or_default();
        // the step may have begun before a reload or an edit published `p`, which has not
        // recorded its time when the step comes first
        let mut changed = state.track_enabled(p, || self.now());
        if let Some(due) = due {
            // persisted before anything runs, and only ever forward
            state.last_scheduled_for = Some(fmt_time(due));
            changed = true;
        }
        if changed {
            self.save_state(&inner);
        }
        let next = policy::next_runs(&s, tz, now, 1).pop();
        // a policy seen for the first time waits for its next instant; a disabled one
        // lets its instants pass
        let (Some(since), Some(due), true) = (since, due, p.enabled) else {
            return next.filter(|_| p.enabled);
        };
        let missed = policy::missed_before(&s, tz, since, due);
        let trigger = if missed {
            RunTrigger::CatchUp
        } else {
            RunTrigger::Schedule
        };
        let skipped = |why: &str| {
            tracing::info!(target: "sparkles::backup", policy = p.name.as_str(),
                scheduled_for = %fmt_time(due), "policy run skipped: {why}");
            PolicyRun {
                id: Uuid::new_v4().to_string(),
                policy: p.name.clone(),
                trigger,
                scheduled_for: Some(fmt_time(due)),
                started: fmt_time(now),
                finished: Some(fmt_time(now)),
                result: RunResult::Skipped,
                reason: Some(why.to_string()),
                datasets: Vec::new(),
                retention: None,
                gc: None,
            }
        };
        if missed && p.catch_up == sparkles_backup::CatchUp::None {
            let run = skipped("missed while the server was down (catchUp: none)");
            self.record(&mut inner, run);
        } else if inner.running.contains_key(&p.name) {
            let run = skipped("the previous run is still running");
            self.record(&mut inner, run);
        } else {
            drop(inner);
            match start_run(st, p.name.clone(), trigger, Some(due)) {
                Ok(_) => {}
                // the backup task queue is full: this instant is skipped, not retried
                Err(StartError::Other(e)) if e.code() == Code::TooManyTasks => {
                    let run = skipped(&format!("too many backup tasks: {}", e.message()));
                    self.record(&mut self.inner.lock(), run);
                }
                Err(e) => {
                    tracing::warn!(target: "sparkles::backup", policy = p.name.as_str(),
                        "policy run not started: {}", e.message());
                    crate::notify::events::backup_policy_error(
                        st,
                        &p.name,
                        &p.repository,
                        "start",
                        &e.message(),
                        now,
                    );
                }
            }
        }
        next
    }

    /// `backup.overdue` for each policy (spec C21): an enabled policy that has missed
    /// two scheduled instants since its last success, or since it was enabled when it
    /// has no success, while no run of it goes on. The conditions of policies that are
    /// gone are cleared.
    #[doc(hidden)]
    pub fn check_overdue(&self, st: &Arc<AppState>, policies: &[PolicyConfig], now: DateTime<Utc>) {
        use crate::notify::events::OverdueSince;
        for p in policies {
            let (since, running) = {
                let inner = self.inner.lock();
                let state = inner.state.policies.get(&p.name);
                let success = state
                    .and_then(|x| x.last_success.as_deref())
                    .and_then(parse_time);
                let enabled = state
                    .and_then(|x| x.enabled.as_ref())
                    .and_then(|e| parse_time(&e.since));
                let since = success
                    .map(OverdueSince::Success)
                    .or(enabled.map(OverdueSince::Enabled));
                (since, inner.running.contains_key(&p.name))
            };
            let missed = since.filter(|_| p.enabled).and_then(|since| {
                let (s, tz) = policy::check_policy(p).ok()?;
                let second = policy::next_runs(&s, tz, since.at(), 2).get(1).copied()?;
                Some((since, second))
            });
            crate::notify::events::backup_overdue(st, &p.name, &p.repository, missed, running, now);
        }
        let names: Vec<&str> = policies.iter().map(|p| p.name.as_str()).collect();
        crate::notify::events::backup_policies_present(st, &names);
    }
}

/// A policy that is not in `names` (one taken out of the config file) is not enabled, so it
/// starts over when it comes back. Returns whether the state changed.
fn untrack_absent(inner: &mut Inner, names: &[String]) -> bool {
    let mut changed = false;
    for (name, state) in &mut inner.state.policies {
        if state.enabled.is_some() && !names.contains(name) {
            state.enabled = None;
            changed = true;
        }
    }
    changed
}

fn result_str(r: RunResult) -> &'static str {
    match r {
        RunResult::Ok => "ok",
        RunResult::Partial => "partial",
        RunResult::Failed => "failed",
        RunResult::Skipped => "skipped",
    }
}

// -------------------------------------------------------------------------- runs ------

/// Why a run could not start.
pub enum StartError {
    /// `409 policy-running`, with the running task
    Running(String),
    Other(BackupError),
}

impl StartError {
    fn message(&self) -> String {
        match self {
            StartError::Running(t) => format!("the policy is running (task {t})"),
            StartError::Other(e) => e.public().message().to_string(),
        }
    }

    fn response(&self, name: &str) -> Response {
        match self {
            StartError::Running(task) => (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!("policy {name} is running (task {task})"),
                    "code": "policy-running",
                    "task": task,
                })),
            )
                .into_response(),
            StartError::Other(e) => error_response(e),
        }
    }
}

impl From<BackupError> for StartError {
    fn from(e: BackupError) -> StartError {
        StartError::Other(e)
    }
}

/// Start a `backup-policy` task for policy `name` (server-scoped: `dataset: ""`,
/// `target` the policy). `scheduled_for` is the instant a scheduled or catch-up run is
/// for (`{time}` of the names; the start time for a manual run). The run is admitted
/// like any backup task (`503 too-many-tasks` beyond the queue) and holds the admission
/// until it ends; a `--read-only` server runs no policies (`409 server-read-only`).
pub fn start_run(
    st: &Arc<AppState>,
    name: String,
    trigger: RunTrigger,
    scheduled_for: Option<DateTime<Utc>>,
) -> Result<Task, StartError> {
    let b = backup_state(st)?.clone();
    if st.read_only {
        return Err(BackupError::new(Code::ServerReadOnly, "server is read-only").into());
    }
    let config = b
        .registry
        .policies
        .read()
        .get(&name)
        .map(|e| e.config.clone())
        .ok_or_else(|| no_such_policy(&name))?;
    policy::check_policy(&config)?;
    let admission = b.admit()?;
    let id = st.next_task_id();
    {
        let mut inner = b.policies.inner.lock();
        if let Some(t) = inner.running.get(&name) {
            return Err(StartError::Running(t.clone()));
        }
        inner.running.insert(name.clone(), id.clone());
    }
    let started = b.policies.now();
    let st2 = st.clone();
    let (task_id, target) = (id.clone(), name.clone());
    let task = st.start_task_opts(id, "backup-policy", "", Some(&target), true, move |h| {
        let _admission = admission;
        let run = Run {
            st: &st2,
            b: &b,
            h,
            config,
            trigger,
            scheduled_for,
            started,
        };
        let r = run.run();
        let mut inner = b.policies.inner.lock();
        if inner.running.get(&name) == Some(&task_id) {
            inner.running.remove(&name);
        }
        drop(inner);
        r
    });
    Ok(task)
}

/// One `backup-policy` task.
struct Run<'a> {
    st: &'a Arc<AppState>,
    b: &'a Arc<BackupState>,
    h: &'a TaskHandle,
    config: PolicyConfig,
    trigger: RunTrigger,
    scheduled_for: Option<DateTime<Utc>>,
    started: DateTime<Utc>,
}

impl Run<'_> {
    /// Whether the policy is still there and enabled (a manual run of a disabled
    /// policy runs anyway).
    fn still_enabled(&self) -> bool {
        self.b
            .registry
            .policies
            .read()
            .get(&self.config.name)
            .is_some_and(|e| e.config.enabled || self.trigger == RunTrigger::Manual)
    }

    fn run(&self) -> anyhow::Result<String> {
        let p = &self.config;
        let pols = &self.b.policies;
        let engine = pols.engine();
        let adapter = PolicyEngine {
            st: self.st,
            engine: &*engine,
            run: Some(self),
        };
        let mut run = match sparkles::backup::policy::run(
            &adapter,
            p,
            self.trigger,
            self.scheduled_for,
            self.started,
            &self.h.control(),
            || self.still_enabled(),
        ) {
            Ok(run) => run,
            Err(e) => {
                // a run that stops before it records a result tells the operator's
                // channels too, unless it was cancelled (spec C21)
                if !e.is_cancelled()
                    && !self
                        .h
                        .cancel_flag()
                        .load(std::sync::atomic::Ordering::Relaxed)
                {
                    crate::notify::events::backup_policy_error(
                        self.st,
                        &p.name,
                        &p.repository,
                        "run",
                        e.message(),
                        pols.now(),
                    );
                }
                return Err(e.into());
            }
        };
        let cancelled = run.reason.as_deref() == Some("cancelled");
        let ok = run
            .datasets
            .iter()
            .filter(|d| d.result == DatasetRunResult::Ok)
            .count();
        let failed = run
            .datasets
            .iter()
            .filter(|d| d.result == DatasetRunResult::Failed)
            .count();
        let finished = pols.now();
        run.finished = Some(fmt_time(finished));
        if matches!(run.result, RunResult::Failed | RunResult::Partial) {
            tracing::warn!(target: "sparkles::backup", policy = p.name.as_str(), run = %run.id,
                result = result_str(run.result), failed, ok, "policy run failed");
        } else {
            tracing::info!(target: "sparkles::backup", policy = p.name.as_str(), run = %run.id,
                result = result_str(run.result), ok, "policy run finished");
        }
        let failures = {
            let mut inner = pols.inner.lock();
            let s = inner.state.policies.entry(p.name.clone()).or_default();
            match run.result {
                RunResult::Ok => {
                    s.last_success = Some(fmt_time(finished));
                    s.consecutive_failures = 0;
                }
                RunResult::Partial | RunResult::Failed => s.consecutive_failures += 1,
                RunResult::Skipped => {}
            }
            let failures = s.consecutive_failures;
            pols.save_state(&inner);
            pols.record(&mut inner, run.clone());
            failures
        };
        // tell the operator's channels (spec C21 §3.1)
        crate::notify::events::backup_run(
            self.st,
            &p.name,
            &p.repository,
            result_str(run.result),
            &serde_json::to_value(&run).unwrap_or_default(),
            u64::from(failures),
            finished,
        );
        self.h.set_detail(serde_json::to_value(&run)?);
        if cancelled {
            return Err(BackupError::cancelled().into());
        }
        Ok(format!(
            "{ok}/{} datasets backed up{}",
            run.datasets.len(),
            match &run.retention {
                Some(r) if !r.deleted.is_empty() => format!(", {} expired", r.deleted.len()),
                _ => String::new(),
            }
        ))
    }

    /// Start GC unless this repository was collected after retention in the last 24 h.
    fn gc(&self, engine: &dyn Engine) -> Option<RunGc> {
        let pols = &self.b.policies;
        let repo = &self.config.repository;
        let now = pols.now();
        {
            let inner = pols.inner.lock();
            let recent = inner
                .state
                .gc
                .get(repo)
                .and_then(|t| parse_time(t))
                .is_some_and(|t| now - t < GC_INTERVAL && t <= now);
            if recent {
                return None;
            }
        }
        match engine.start_gc(self.st, repo) {
            Ok(task) => {
                let mut inner = pols.inner.lock();
                inner.state.gc.insert(repo.clone(), fmt_time(now));
                pols.save_state(&inner);
                Some(RunGc { task })
            }
            Err(e) => {
                tracing::warn!(target: "sparkles::backup", repository = repo.as_str(),
                    "gc after retention not started: {}", e.message());
                crate::notify::events::backup_gc(
                    self.st,
                    repo,
                    "start",
                    false,
                    Some(e.message()),
                    now,
                );
                None
            }
        }
    }
}

/// Retention of policy `p` now: the plan, and (unless `dry_run`) its deletions. A
/// deletion that fails keeps the backup in `delete` and adds to `errors`.
fn apply_retention(
    st: &Arc<AppState>,
    engine: &dyn Engine,
    p: &PolicyConfig,
    dry_run: bool,
) -> Result<RetentionResponse, BackupError> {
    let b = backup_state(st)?;
    sparkles::backup::policy::apply_retention(
        &PolicyEngine {
            st,
            engine,
            run: None,
        },
        p,
        dry_run,
        b.policies.now(),
    )
}

struct PolicyEngine<'a> {
    st: &'a Arc<AppState>,
    engine: &'a dyn Engine,
    run: Option<&'a Run<'a>>,
}
impl sparkles::backup::policy::Engine for PolicyEngine<'_> {
    fn datasets(&self) -> Vec<sparkles::backup::policy::DatasetInfo> {
        self.engine
            .datasets(self.st)
            .into_iter()
            .map(|d| sparkles::backup::policy::DatasetInfo {
                name: d.name,
                id: d.id,
                head: d.head,
            })
            .collect()
    }
    fn list(&self, repo: &str, policy: &str) -> Result<Vec<BackupSummary>, BackupError> {
        match self.run {
            Some(run) => self.engine.list_with_ctl(
                self.st,
                repo,
                policy,
                &sparkles_backup::Ctl::with_cancel(run.h.cancel_flag()),
            ),
            None => self.engine.list(self.st, repo, policy),
        }
    }
    fn create(
        &self,
        repo: &str,
        dataset: &str,
        o: CreateOptions,
    ) -> Result<BackupSummary, BackupError> {
        self.engine.create(self.st, repo, dataset, o)
    }
    fn delete(&self, repo: &str, backup: &str) -> Result<bool, BackupError> {
        match self.run {
            Some(run) => self.engine.delete_with_ctl(
                self.st,
                repo,
                backup,
                &sparkles_backup::Ctl::with_cancel(run.h.cancel_flag()),
            ),
            None => self.engine.delete(self.st, repo, backup),
        }
    }
    fn busy(&self, repo: &str) -> HashSet<String> {
        self.engine.busy(self.st, repo)
    }
    fn start_gc(&self, repo: &str) -> Result<String, BackupError> {
        match self.run {
            Some(run) => run
                .gc(self.engine)
                .map(|g| g.task)
                .ok_or_else(|| BackupError::internal("GC deferred")),
            None => self.engine.start_gc(self.st, repo),
        }
    }
    fn now(&self) -> DateTime<Utc> {
        self.st
            .backup
            .as_ref()
            .expect("backup enabled")
            .policies
            .now()
    }
}

// ----------------------------------------------------------------------- metrics ------

/// The policy metric families (`sparkles_backup_policy_*`), appended by
/// `backup::metrics::render`.
pub fn render_metrics(st: &AppState, out: &mut String) {
    use std::fmt::Write as _;
    let Some(b) = &st.backup else { return };
    let views: Vec<Policy> = b
        .registry
        .policies
        .read()
        .values()
        .map(|e| b.policies.view(e))
        .collect();
    let counts = b.policies.inner.lock().counts.clone();
    if views.is_empty() && counts.is_empty() {
        return;
    }
    let esc = |v: &str| {
        v.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    let secs = |t: &Option<String>| t.as_deref().and_then(parse_time).map(|t| t.timestamp());
    let family = |o: &mut String, name: &str, kind: &str, help: &str| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
    };
    family(
        out,
        "sparkles_backup_policy_runs_total",
        "counter",
        "Backup policy runs since the server started, by result.",
    );
    for ((p, r), n) in &counts {
        let _ = writeln!(
            out,
            "sparkles_backup_policy_runs_total{{policy=\"{}\",result=\"{r}\"}} {n}",
            esc(p)
        );
    }
    family(
        out,
        "sparkles_backup_policy_last_success_timestamp_seconds",
        "gauge",
        "When the policy's last successful run finished (Unix seconds).",
    );
    for v in &views {
        if let Some(t) = secs(&v.state.last_success) {
            let _ = writeln!(
                out,
                "sparkles_backup_policy_last_success_timestamp_seconds{{policy=\"{}\"}} {t}",
                esc(&v.config.name)
            );
        }
    }
    family(
        out,
        "sparkles_backup_policy_next_run_timestamp_seconds",
        "gauge",
        "The policy's next scheduled run (Unix seconds).",
    );
    for v in &views {
        if let Some(t) = secs(&v.state.next_run) {
            let _ = writeln!(
                out,
                "sparkles_backup_policy_next_run_timestamp_seconds{{policy=\"{}\"}} {t}",
                esc(&v.config.name)
            );
        }
    }
    family(
        out,
        "sparkles_backup_policy_consecutive_failures",
        "gauge",
        "Failed or partial runs of the policy since its last successful one.",
    );
    for v in &views {
        let _ = writeln!(
            out,
            "sparkles_backup_policy_consecutive_failures{{policy=\"{}\"}} {}",
            esc(&v.config.name),
            v.state.consecutive_failures
        );
    }
}

// ------------------------------------------------------------------------ routes ------

/// The routes, merged by `backup::http::routes`.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/server/backups/policies",
            get(list_policies).post(create_policy),
        )
        .route("/api/v1/server/backups/policies/preview", post(preview))
        .route(
            "/api/v1/server/backups/policies/{policy}",
            get(get_policy).put(put_policy).delete(remove_policy),
        )
        .route(
            "/api/v1/server/backups/policies/{policy}/run",
            post(run_policy),
        )
        .route(
            "/api/v1/server/backups/policies/{policy}/retention",
            post(retention),
        )
        .route(
            "/api/v1/server/backups/policies/{policy}/runs",
            get(list_runs),
        )
}

type St = State<Arc<AppState>>;
type Res = Result<Response, ApiErr>;

/// An error response (boxed: responses are large).
struct ApiErr(Box<Response>);

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        *self.0
    }
}

fn disabled() -> BackupError {
    BackupError::new(
        Code::NotImplemented,
        "backup repositories are not enabled on this server",
    )
}

fn no_such_policy(name: &str) -> BackupError {
    BackupError::new(Code::NoSuchPolicy, format!("no such policy: {name}"))
}

fn fail(e: BackupError) -> ApiErr {
    ApiErr(Box::new(error_response(&e)))
}

fn backups(st: &AppState) -> Result<Arc<BackupState>, ApiErr> {
    st.backup.clone().ok_or_else(|| fail(disabled()))
}

fn writable(st: &AppState) -> Result<(), ApiErr> {
    if st.read_only {
        return Err(fail(BackupError::new(
            Code::ServerReadOnly,
            "server is read-only",
        )));
    }
    Ok(())
}

fn body<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, ApiErr> {
    super::http::parse(bytes).map_err(fail)
}

fn entry(b: &BackupState, name: &str) -> Result<PolicyEntry, ApiErr> {
    b.registry
        .policies
        .read()
        .get(name)
        .map(|e| PolicyEntry {
            config: e.config.clone(),
            source: e.source,
        })
        .ok_or_else(|| fail(no_such_policy(name)))
}

fn audit(name: &str, action: &str) {
    tracing::info!(target: "sparkles::audit", event = "policy_changed", policy = name, action);
}

/// Check a policy body against the registry: `check_policy`, then its repository
/// (registered, writable). An empty `datasets` means all (`["*"]`).
fn validate(b: &BackupState, p: &mut PolicyConfig) -> Result<(Schedule, Tz), ApiErr> {
    if p.datasets.is_empty() {
        p.datasets = vec!["*".into()];
    }
    let checked = policy::check_policy(p).map_err(fail)?;
    match b.registry.repos.read().get(&p.repository) {
        None => Err(fail(BackupError::new(
            Code::NoSuchRepository,
            format!("no such repository: {}", p.repository),
        ))),
        Some(r) if r.config.readonly => Err(fail(BackupError::new(
            Code::RepositoryReadOnly,
            format!("repository {} is read-only", p.repository),
        ))),
        Some(_) => Ok(checked),
    }
}

/// The config-file policies that select dataset `ds` by its exact name. The server
/// cannot rewrite them, so a rename of `ds` would silently stop its backups.
pub fn config_policies_naming(b: &BackupState, ds: &str) -> Vec<String> {
    b.registry
        .policies
        .read()
        .iter()
        .filter(|(_, e)| {
            e.source == ConfigSource::Config && e.config.datasets.iter().any(|d| d == ds)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// After dataset `from` was renamed `to`: the API policies that name `from` exactly
/// name `to` instead, and `policies.json` is written again. A glob such as `wiki-*`
/// is left as it is, so whether it still selects the dataset depends on the new name.
pub fn rename_dataset(b: &BackupState, from: &str, to: &str) -> anyhow::Result<()> {
    let mut changed = false;
    for e in b.registry.policies.write().values_mut() {
        if e.source != ConfigSource::Api {
            continue;
        }
        for d in e.config.datasets.iter_mut().filter(|d| d.as_str() == from) {
            *d = to.to_string();
            changed = true;
        }
    }
    if changed {
        write_api_policies(&b.dir, &b.registry)?;
        tracing::info!(target: "sparkles::backup", "backup policies now name /{to} instead of /{from}");
    }
    Ok(())
}

fn save(b: &BackupState) -> Result<(), ApiErr> {
    write_api_policies(&b.dir, &b.registry).map_err(|e| {
        fail(BackupError::internal(format!(
            "saving the backup policies: {e:#}"
        )))
    })
}

/// `GET /api/v1/server/backups/policies` → `PolicyList`
async fn list_policies(State(st): St) -> Res {
    let b = backups(&st)?;
    let policies = b
        .registry
        .policies
        .read()
        .values()
        .map(|e| b.policies.view(e))
        .collect();
    Ok(Json(PolicyList { policies }).into_response())
}

// Reload may be waiting for an authorized publication while it reserves
// names. Wait for that reservation and persist the edit off the executor.
async fn edit_policy(
    st: &AppState,
    edit: impl FnOnce(&BackupState) -> Res + Send + 'static,
) -> Res {
    let b = backups(st)?;
    writable(st)?;
    crate::http::blocking(move || {
        let _mutation = b.registry.policy_mutation();
        Ok(edit(&b))
    })
    .await
    .map_err(|e| ApiErr(Box::new(e.into_response())))?
}

/// `POST /api/v1/server/backups/policies` (body `PolicyConfig`) → `201` + `Policy`
async fn create_policy(State(st): St, bytes: Bytes) -> Res {
    edit_policy(&st, move |b| create_policy_entry(b, bytes)).await
}

fn create_policy_entry(b: &BackupState, bytes: Bytes) -> Res {
    let mut p: PolicyConfig = body(&bytes)?;
    let (s, tz) = validate(b, &mut p)?;
    let name = p.name.clone();
    {
        let repos = b.registry.repos.read();
        let mut map = b.registry.policies.write();
        if repos.contains_key(&name) || map.contains_key(&name) {
            return Err(fail(BackupError::new(
                Code::PolicyExists,
                format!("a policy or repository named {name} exists"),
            )));
        }
        map.insert(
            name.clone(),
            PolicyEntry {
                config: p,
                source: ConfigSource::Api,
            },
        );
    }
    if let Err(r) = save(b) {
        b.registry.policies.write().remove(&name);
        return Err(r);
    }
    b.policies.reset_schedule(&name, &s, tz);
    audit(&name, "created");
    let saved = entry(b, &name)?;
    b.policies.track_enabled(&b.registry, &name);
    let view = b.policies.view(&saved);
    let mut r = (StatusCode::CREATED, Json(view)).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("/api/v1/server/backups/policies/{name}")) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    Ok(r)
}

/// `POST /api/v1/server/backups/policies/preview` (body `PreviewRequest`) → `PreviewResponse`;
/// `400 invalid-schedule` (also for an unknown time zone)
async fn preview(State(st): St, bytes: Bytes) -> Res {
    let b = backups(&st)?;
    let req: PreviewRequest = body(&bytes)?;
    let tz = policy::parse_timezone(&req.timezone).map_err(fail)?;
    let s = policy::parse_schedule(&req.schedule).map_err(fail)?;
    let now = b.policies.now();
    let next = policy::next_runs(&s, tz, now, req.count.unwrap_or(5).clamp(1, 20));
    let sample = match &req.name_template {
        Some(t) if !t.is_empty() => Some(
            policy::render_name(
                t,
                &NameCtx {
                    policy: "policy",
                    dataset: req.dataset.as_deref().unwrap_or("dataset"),
                    seq: 42,
                    run: Uuid::new_v4(),
                    time: next.first().copied().unwrap_or(now),
                    tz,
                },
            )
            .map_err(fail)?,
        ),
        _ => None,
    };
    Ok(Json(PreviewResponse {
        next: next.into_iter().map(fmt_time).collect(),
        description: policy::describe(&s, tz),
        sample,
    })
    .into_response())
}

/// `GET /api/v1/server/backups/policies/{policy}` → `Policy`
async fn get_policy(State(st): St, Path(name): Path<String>) -> Res {
    let b = backups(&st)?;
    let e = entry(&b, &name)?;
    Ok(Json(b.policies.view(&e)).into_response())
}

/// `PUT /api/v1/server/backups/policies/{policy}` (body `PolicyConfig`, the name may be left out) →
/// `Policy`; `409 read-only-config` for a config-file policy
async fn put_policy(State(st): St, Path(name): Path<String>, bytes: Bytes) -> Res {
    edit_policy(&st, move |b| put_policy_entry(b, name, bytes)).await
}

fn put_policy_entry(b: &BackupState, name: String, bytes: Bytes) -> Res {
    let old = entry(b, &name)?;
    if old.source == ConfigSource::Config {
        return Err(fail(BackupError::new(
            Code::ReadOnlyConfig,
            format!("policy {name} comes from the config file; change it there"),
        )));
    }
    let mut v: serde_json::Value = body(&bytes)?;
    if let Some(o) = v.as_object_mut() {
        match o.get("name") {
            Some(n) if n.as_str() != Some(name.as_str()) => {
                return Err(fail(BackupError::new(
                    Code::InvalidName,
                    "a policy's name cannot change",
                )));
            }
            _ => {
                o.insert("name".into(), name.clone().into());
            }
        }
    }
    let mut p: PolicyConfig = serde_json::from_value(v).map_err(|e| {
        fail(BackupError::new(
            Code::InvalidRequest,
            format!("invalid request body: {e}"),
        ))
    })?;
    let (s, tz) = validate(b, &mut p)?;
    let rescheduled = p.schedule != old.config.schedule || p.timezone != old.config.timezone;
    {
        let mut map = b.registry.policies.write();
        match map.get_mut(&name) {
            Some(e) => e.config = p,
            None => return Err(fail(no_such_policy(&name))),
        }
    }
    if let Err(r) = save(b) {
        if let Some(e) = b.registry.policies.write().get_mut(&name) {
            e.config = old.config;
        }
        return Err(r);
    }
    if rescheduled {
        b.policies.reset_schedule(&name, &s, tz);
    }
    audit(&name, "changed");
    let saved = entry(b, &name)?;
    b.policies.track_enabled(&b.registry, &name);
    Ok(Json(b.policies.view(&saved)).into_response())
}

/// `DELETE /api/v1/server/backups/policies/{policy}` → `204` (a running run stops before its next
/// dataset)
async fn remove_policy(State(st): St, Path(name): Path<String>) -> Res {
    edit_policy(&st, move |b| remove_policy_entry(b, name)).await
}

fn remove_policy_entry(b: &BackupState, name: String) -> Res {
    let old = entry(b, &name)?;
    if old.source == ConfigSource::Config {
        return Err(fail(BackupError::new(
            Code::ReadOnlyConfig,
            format!("policy {name} comes from the config file; remove it there"),
        )));
    }
    b.registry.policies.write().remove(&name);
    if let Err(r) = save(b) {
        b.registry.policies.write().insert(name, old);
        return Err(r);
    }
    b.policies.forget(&name);
    audit(&name, "removed");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/v1/server/backups/policies/{policy}/run` → `202` task `backup-policy` (server-scoped),
/// `detail: PolicyRun`; the schedule does not move. `409 policy-running` (with `task`),
/// `503 too-many-tasks`, `409 server-read-only`
async fn run_policy(State(st): St, Path(name): Path<String>) -> Res {
    let b = backups(&st)?;
    writable(&st)?;
    let e = entry(&b, &name)?;
    match b.registry.repos.read().get(&e.config.repository) {
        None => {
            return Err(fail(BackupError::new(
                Code::NoSuchRepository,
                format!("no such repository: {}", e.config.repository),
            )));
        }
        Some(r) if r.config.readonly => {
            return Err(fail(BackupError::new(
                Code::RepositoryReadOnly,
                format!("repository {} is read-only", e.config.repository),
            )));
        }
        Some(_) => {}
    }
    let task = start_run(&st, name.clone(), RunTrigger::Manual, None)
        .map_err(|e| ApiErr(Box::new(e.response(&name))))?;
    let mut r = (StatusCode::ACCEPTED, Json(&task)).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("/api/v1/server/tasks/{}", task.id)) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    Ok(r)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetentionQuery {
    #[serde(default)]
    dry_run: Option<String>,
}

/// `POST /api/v1/server/backups/policies/{policy}/retention[?dryRun=true]` → `RetentionResponse`
async fn retention(
    State(st): St,
    Path(name): Path<String>,
    Query(q): Query<RetentionQuery>,
) -> Res {
    let b = backups(&st)?;
    let e = entry(&b, &name)?;
    let dry_run = matches!(q.dry_run.as_deref(), Some("true" | "1" | ""));
    if !dry_run
        && b.registry
            .repos
            .read()
            .get(&e.config.repository)
            .is_some_and(|r| r.config.readonly)
    {
        return Err(fail(BackupError::new(
            Code::RepositoryReadOnly,
            format!("repository {} is read-only", e.config.repository),
        )));
    }
    let engine = b.policies.engine();
    let r = tokio::task::spawn_blocking(move || apply_retention(&st, &*engine, &e.config, dry_run))
        .await
        .map_err(|e| fail(BackupError::internal(e.to_string())))?
        .map_err(fail)?;
    Ok(Json(r).into_response())
}

#[derive(Deserialize)]
struct RunsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/v1/server/backups/policies/{policy}/runs[?limit=]` → `PolicyRunList`, newest first
async fn list_runs(State(st): St, Path(name): Path<String>, Query(q): Query<RunsQuery>) -> Res {
    let b = backups(&st)?;
    entry(&b, &name)?;
    let runs = b
        .policies
        .runs(&name, q.limit.unwrap_or(50).clamp(1, MAX_RUNS));
    Ok(Json(PolicyRunList { runs }).into_response())
}
