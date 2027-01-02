//! Tests of the policy routes, runs and scheduler, with a fake engine (no repository)
//! and a clock the tests move.

#[allow(unused_imports)]
mod parent_imports {
    pub use anyhow::Context as _;
    pub use axum::Json;
    pub use axum::Router;
    pub use axum::body::Bytes;
    pub use axum::extract::{Path, Query, State};
    pub use axum::http::{HeaderValue, StatusCode, header};
    pub use axum::response::{IntoResponse, Response};
    pub use axum::routing::{get, post};
    pub use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
    pub use parking_lot::{Mutex, RwLock};
    pub use serde::{Deserialize, Serialize};
    #[cfg(test)]
    pub use sparkles_backup::policy::{self, NameCtx, Schedule, Tz};
    pub use sparkles_backup::{
        BackupError, BackupSummary, Code, ConfigSource, CreateOptions, DatasetRunResult, GcOptions,
        ListFilter, Policy, PolicyConfig, PolicyList, PolicyRun, PolicyRunList, PolicyState,
        PreviewRequest, PreviewResponse, RetentionResponse, RunGc, RunResult, RunTrigger,
    };
    pub use sparkles_runtime::backup::BackupState;
    pub use sparkles_runtime::backup::http::error_response;
    pub use sparkles_runtime::backup::registry::{PolicyEntry, Registry};
    pub use sparkles_runtime::backup::scheduler::{Clock, SystemClock};
    pub use sparkles_runtime::state::{AppState, Task, TaskHandle, write_file_atomic};
    pub use std::collections::{BTreeMap, HashSet, VecDeque};
    pub use std::path::{Path as FsPath, PathBuf};
    pub use std::sync::Arc;
    pub use uuid::Uuid;
}
#[allow(unused_imports)]
use parent_imports::*;
use sparkles_backup::RunRetention;

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value as J, json};
use sparkles::store::StoreOptions;
use sparkles_backup::{CommitRef, DatasetRef, RepoConfig};
use sparkles_runtime::backup::policies::*;
use sparkles_runtime::backup::registry::RepoEntry;
use sparkles_runtime::backup::scheduler::{self, Scheduler};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;
use tower::ServiceExt;

fn t(s: &str) -> DateTime<Utc> {
    parse_time(s).unwrap()
}

/// A clock that only moves when the test says so. `sleep` blocks until the test
/// advances the time past it ([`FakeClock::wait_sleep`], [`FakeClock::advance`]).
struct FakeClock {
    now: Mutex<DateTime<Utc>>,
    pending: Mutex<Option<Duration>>,
    cv: parking_lot::Condvar,
}

impl FakeClock {
    fn at(s: &str) -> Arc<FakeClock> {
        Arc::new(FakeClock {
            now: Mutex::new(t(s)),
            pending: Mutex::new(None),
            cv: parking_lot::Condvar::new(),
        })
    }

    fn set(&self, s: &str) {
        *self.now.lock() = t(s);
    }

    /// The duration the scheduler thread sleeps for, once it does.
    fn wait_sleep(&self) -> Duration {
        let mut p = self.pending.lock();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(d) = *p {
                return d;
            }
            assert!(
                !self.cv.wait_until(&mut p, deadline).timed_out(),
                "the scheduler never slept"
            );
        }
    }

    /// Move the time forward by `d` and wake the sleeper.
    fn advance(&self, d: Duration) {
        *self.now.lock() += TimeDelta::from_std(d).unwrap();
        *self.pending.lock() = None;
        self.cv.notify_all();
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock()
    }

    fn sleep(&self, d: Duration, stop: &Receiver<()>) -> bool {
        let mut p = self.pending.lock();
        *p = Some(d);
        self.cv.notify_all();
        while p.is_some() {
            if stop.try_recv() == Err(TryRecvError::Disconnected) {
                return false;
            }
            self.cv.wait_for(&mut p, Duration::from_millis(5));
        }
        true
    }
}

/// One repository in memory, and two datasets (`ds` persistent, `mem1` in memory, which
/// policies back up like any other).
struct Fake {
    clock: Arc<FakeClock>,
    datasets: Mutex<Vec<DatasetInfo>>,
    backups: Mutex<Vec<BackupSummary>>,
    /// datasets whose backups fail
    failing: Mutex<HashSet<String>>,
    busy: Mutex<HashSet<String>>,
    gcs: Mutex<Vec<String>>,
    /// whether a GC cannot start
    gc_fails: Mutex<bool>,
    /// whether deletions fail
    delete_fails: Mutex<bool>,
    /// while true, backups wait
    hold: Mutex<bool>,
    released: parking_lot::Condvar,
    /// backups started
    entered: Mutex<usize>,
}

const DS_ID: u128 = 0x3f1c_9a2e_0000_4000_8000_0000_0000_0003;

impl Fake {
    fn new(clock: Arc<FakeClock>) -> Arc<Fake> {
        Arc::new(Fake {
            clock,
            datasets: Mutex::new(vec![
                DatasetInfo {
                    name: "ds".into(),
                    id: Uuid::from_u128(DS_ID),
                    head: 7,
                },
                DatasetInfo {
                    name: "mem1".into(),
                    id: Uuid::from_u128(9),
                    head: 1,
                },
            ]),
            backups: Mutex::default(),
            failing: Mutex::default(),
            busy: Mutex::default(),
            gcs: Mutex::default(),
            gc_fails: Mutex::new(false),
            delete_fails: Mutex::new(false),
            hold: Mutex::new(false),
            released: parking_lot::Condvar::new(),
            entered: Mutex::new(0),
        })
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.backups.lock().iter().map(|b| b.name.clone()).collect();
        v.sort();
        v
    }

    /// Wait until a backup has started (and waits, while held).
    fn wait_entered(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while *self.entered.lock() == 0 {
            assert!(std::time::Instant::now() < deadline, "no backup started");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn release(&self) {
        *self.hold.lock() = false;
        self.released.notify_all();
    }
}

fn summary(
    name: &str,
    dataset: &str,
    id: Uuid,
    seq: u64,
    policy: Option<&str>,
    completed: DateTime<Utc>,
) -> BackupSummary {
    BackupSummary {
        name: name.into(),
        repository: "local".into(),
        dataset: DatasetRef {
            branch: None,
            name: dataset.into(),
            id,
            kind: "persistent".into(),
        },
        commit: CommitRef {
            seq,
            timestamp: fmt_time(completed),
            quads: 3,
            reference: format!("commit:{seq}"),
        },
        created: fmt_time(completed),
        completed: fmt_time(completed),
        millis: 5,
        logical_bytes: 300,
        added_bytes: 70,
        policy: policy.map(str::to_string),
        run: None,
        note: None,
        same_lineage: None,
        verified: None,
    }
}

impl Engine for Fake {
    fn datasets(&self, _: &Arc<AppState>) -> Vec<DatasetInfo> {
        self.datasets.lock().clone()
    }

    fn list(
        &self,
        _: &Arc<AppState>,
        repo: &str,
        policy: &str,
    ) -> Result<Vec<BackupSummary>, BackupError> {
        assert_eq!(repo, "local");
        Ok(self
            .backups
            .lock()
            .iter()
            .filter(|b| b.policy.as_deref() == Some(policy))
            .cloned()
            .collect())
    }

    fn create(
        &self,
        _: &Arc<AppState>,
        repo: &str,
        dataset: &str,
        o: CreateOptions,
    ) -> Result<BackupSummary, BackupError> {
        assert_eq!(repo, "local");
        *self.entered.lock() += 1;
        {
            let mut h = self.hold.lock();
            while *h {
                self.released.wait(&mut h);
            }
        }
        if self.failing.lock().contains(dataset) {
            return Err(BackupError::new(
                Code::RepositoryUnavailable,
                "the bucket is on fire",
            ));
        }
        let mut backups = self.backups.lock();
        if backups.iter().any(|b| b.name == o.name) {
            return Err(BackupError::new(Code::BackupExists, "exists"));
        }
        let ds = self
            .datasets
            .lock()
            .iter()
            .find(|d| d.name == dataset)
            .cloned()
            .unwrap();
        let mut s = summary(
            &o.name,
            dataset,
            ds.id,
            ds.head,
            o.policy.as_ref().map(|p| p.0.as_str()),
            self.clock.now(),
        );
        s.run = o.policy.map(|p| p.1);
        backups.push(s.clone());
        Ok(s)
    }

    fn delete(&self, _: &Arc<AppState>, _: &str, name: &str) -> Result<bool, BackupError> {
        if *self.delete_fails.lock() {
            return Err(BackupError::new(
                Code::RepositoryUnavailable,
                "the bucket refuses deletions",
            ));
        }
        let mut b = self.backups.lock();
        let n = b.len();
        b.retain(|x| x.name != name);
        Ok(b.len() < n)
    }

    fn busy(&self, _: &Arc<AppState>, _: &str) -> HashSet<String> {
        self.busy.lock().clone()
    }

    fn start_gc(&self, _: &Arc<AppState>, repo: &str) -> Result<String, BackupError> {
        if *self.gc_fails.lock() {
            return Err(BackupError::new(
                Code::RepositoryUnavailable,
                "the GC lock is held elsewhere",
            ));
        }
        let mut g = self.gcs.lock();
        g.push(repo.to_string());
        Ok(format!("gc-{}", g.len()))
    }
}

struct T {
    dir: tempfile::TempDir,
    st: Arc<AppState>,
    app: Router,
    clock: Arc<FakeClock>,
    fake: Arc<Fake>,
}

impl T {
    fn b(&self) -> &Arc<BackupState> {
        self.st.backup.as_ref().unwrap()
    }

    fn backup_dir(&self) -> PathBuf {
        self.dir.path().join("backup")
    }

    async fn call(&self, method: &str, uri: &str, body: Option<J>) -> (StatusCode, J) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(match body {
                Some(b) => Body::from(b.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let j = if bytes.is_empty() {
            J::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, j)
    }

    /// Wait for task `id` to end; its state.
    fn wait(&self, id: &str) -> Task {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let task = self
                .st
                .tasks
                .lock()
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .unwrap();
            let target = task.target.clone().unwrap_or_default();
            if !task.active() && self.b().policies.running_task(&target).as_deref() != Some(id) {
                return task;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "task {id} hangs: {task:?} running {:?}",
                self.b().policies.running_task(&target)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait for the latest task of policy `p` to end.
    fn wait_policy(&self, p: &str) -> Task {
        let id = self
            .st
            .tasks
            .lock()
            .iter()
            .rev()
            .find(|t| t.kind == "backup-policy" && t.target.as_deref() == Some(p))
            .map(|t| t.id.clone())
            .expect("a policy task");
        self.wait(&id)
    }

    fn runs(&self, p: &str) -> Vec<PolicyRun> {
        self.b().policies.runs(p, 100)
    }
}

/// A server with the backup state (repositories `local`, and `archive` read-only), a
/// fake engine and a fake clock at `now`. Files under `<dir>/backup` written before
/// (`files`) are loaded as at a restart.
fn setup_with(now: &str, dir: tempfile::TempDir, read_only: bool) -> T {
    setup_full(now, dir, read_only, false)
}

fn setup_full(now: &str, dir: tempfile::TempDir, read_only: bool, notify: bool) -> T {
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.read_only = read_only;
    if notify {
        sparkles_runtime::notify::enable_for_tests(&mut state, dir.path());
    }
    let b = BackupState::new(dir.path(), None, 2).unwrap();
    for (name, readonly) in [("local", false), ("archive", true)] {
        b.registry.repos.write().insert(
            name.into(),
            RepoEntry::new(
                RepoConfig {
                    name: name.into(),
                    path: Some(format!("/srv/{name}")),
                    readonly,
                    ..Default::default()
                },
                ConfigSource::Api,
            ),
        );
    }
    let clock = FakeClock::at(now);
    let fake = Fake::new(clock.clone());
    b.policies.set_clock(clock.clone());
    b.policies.set_engine(fake.clone());
    state.backup = Some(Arc::new(b));
    let st = Arc::new(state);
    let app = crate::router(st.clone());
    T {
        dir,
        st,
        app,
        clock,
        fake,
    }
}

fn setup(now: &str) -> T {
    setup_with(now, tempfile::tempdir().unwrap(), false)
}

fn nightly() -> J {
    json!({
        "name": "nightly", "repository": "local", "schedule": "30 2 * * *",
        "timezone": "Europe/Berlin", "nameTemplate": "{policy}-{dataset}-{date:%Y%m%d}",
        "retention": {"expireAfter": "30d", "minCount": 7, "maxCount": 60},
        "gcAfterRetention": true
    })
}

#[tokio::test]
async fn policies_are_created_shown_changed_and_removed() {
    let s = setup("2026-09-30T12:05:00Z");
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies", Some(nightly()))
        .await;
    assert_eq!(st, StatusCode::CREATED, "{j}");
    assert_eq!(j["name"], "nightly");
    assert_eq!(j["source"], "api");
    assert_eq!(j["datasets"], json!(["*"]));
    assert_eq!(j["catchUp"], "one");
    // 02:30 CEST on 2026-10-01
    assert_eq!(j["state"]["nextRun"], "2026-10-01T00:30:00.000Z");
    assert_eq!(j["state"]["lastScheduledFor"], "2026-09-30T00:30:00.000Z");
    assert!(j["state"]["lastRun"].is_null() && j["state"]["runningTask"].is_null());
    // persisted
    let saved = read_api_policies(&s.backup_dir()).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].retention.min_count, 7);
    assert!(s.backup_dir().join("policy-state.json").exists());

    let (st, j) = s.call("GET", "/api/v1/server/backups/policies", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(j["policies"][0]["name"], "nightly");
    let (st, j) = s
        .call("GET", "/api/v1/server/backups/policies/nightly", None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(j["retention"]["maxCount"], 60);

    // PUT takes the whole policy; the name may be left out but cannot change
    let mut changed = nightly();
    changed.as_object_mut().unwrap().remove("name");
    changed["schedule"] = "every 6h".into();
    changed["enabled"] = false.into();
    let (st, j) = s
        .call(
            "PUT",
            "/api/v1/server/backups/policies/nightly",
            Some(changed.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{j}");
    assert_eq!(j["schedule"], "every 6h");
    assert!(j["state"]["nextRun"].is_null(), "disabled: {j}");
    assert_eq!(j["state"]["lastScheduledFor"], "2026-09-30T12:00:00.000Z");
    changed["name"] = "other".into();
    let (st, j) = s
        .call(
            "PUT",
            "/api/v1/server/backups/policies/nightly",
            Some(changed),
        )
        .await;
    assert_eq!(
        (st, j["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid-name"))
    );
    assert_eq!(
        read_api_policies(&s.backup_dir()).unwrap()[0].schedule,
        "every 6h"
    );

    let (st, _) = s
        .call("DELETE", "/api/v1/server/backups/policies/nightly", None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, j) = s
        .call("GET", "/api/v1/server/backups/policies/nightly", None)
        .await;
    assert_eq!(
        (st, j["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("no-such-policy"))
    );
    assert!(read_api_policies(&s.backup_dir()).unwrap().is_empty());
    for (m, path) in [
        ("PUT", "/api/v1/server/backups/policies/nope"),
        ("DELETE", "/api/v1/server/backups/policies/nope"),
        ("POST", "/api/v1/server/backups/policies/nope/run"),
        ("POST", "/api/v1/server/backups/policies/nope/retention"),
        ("GET", "/api/v1/server/backups/policies/nope/runs"),
    ] {
        let (st, j) = s.call(m, path, Some(nightly())).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{m} {path}");
        assert_eq!(j["code"], "no-such-policy", "{m} {path}");
    }
}

#[tokio::test]
async fn bad_policies_are_refused() {
    let s = setup("2026-09-30T12:05:00Z");
    let cases: Vec<(J, StatusCode, &str)> = vec![
        (
            json!({"name": "preview"}),
            StatusCode::BAD_REQUEST,
            "invalid-name",
        ),
        (
            json!({"name": "Nightly"}),
            StatusCode::BAD_REQUEST,
            "invalid-name",
        ),
        (
            json!({"schedule": "tonight"}),
            StatusCode::BAD_REQUEST,
            "invalid-schedule",
        ),
        (
            json!({"schedule": "every 10s"}),
            StatusCode::BAD_REQUEST,
            "invalid-schedule",
        ),
        (
            json!({"timezone": "Mars/Base"}),
            StatusCode::BAD_REQUEST,
            "invalid-schedule",
        ),
        (
            json!({"nameTemplate": "{policy}/{dataset}"}),
            StatusCode::BAD_REQUEST,
            "invalid-config",
        ),
        (
            json!({"nameTemplate": "{when}"}),
            StatusCode::BAD_REQUEST,
            "invalid-config",
        ),
        (
            json!({"retention": {"expireAfter": "a while"}}),
            StatusCode::BAD_REQUEST,
            "invalid-config",
        ),
        (
            json!({"retention": {"maxCount": 0}}),
            StatusCode::BAD_REQUEST,
            "invalid-config",
        ),
        (
            json!({"repository": "nowhere"}),
            StatusCode::NOT_FOUND,
            "no-such-repository",
        ),
        (
            json!({"repository": "archive"}),
            StatusCode::CONFLICT,
            "repository-read-only",
        ),
        (
            json!({"name": "local"}),
            StatusCode::CONFLICT,
            "policy-exists",
        ),
        (
            json!({"retention": "forever"}),
            StatusCode::BAD_REQUEST,
            "invalid-request",
        ),
    ];
    for (patch, status, code) in cases {
        let mut p = nightly();
        for (k, v) in patch.as_object().unwrap() {
            p[k] = v.clone();
        }
        let (st, j) = s
            .call("POST", "/api/v1/server/backups/policies", Some(p.clone()))
            .await;
        assert_eq!((st, j["code"].as_str()), (status, Some(code)), "{p}: {j}");
    }
    let (st, _) = s
        .call("POST", "/api/v1/server/backups/policies", Some(nightly()))
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies", Some(nightly()))
        .await;
    assert_eq!(
        (st, j["code"].as_str()),
        (StatusCode::CONFLICT, Some("policy-exists"))
    );
}

#[tokio::test]
async fn a_dataset_rename_rewrites_exact_policy_names_and_respects_the_config_file() {
    let s = setup("2026-09-30T12:05:00Z");
    drop(
        s.st.create("wiki", sparkles_runtime::state::DbType::Persistent)
            .unwrap(),
    );
    let mut exact = nightly();
    exact["datasets"] = json!(["wiki", "other"]);
    let mut glob = nightly();
    glob["name"] = "globbed".into();
    glob["datasets"] = json!(["wi*"]);
    for p in [exact, glob] {
        let (st, j) = s
            .call("POST", "/api/v1/server/backups/policies", Some(p))
            .await;
        assert_eq!(st, StatusCode::CREATED, "{j}");
    }
    let (st, j) = s
        .call(
            "PATCH",
            "/api/v1/datasets/wiki",
            Some(json!({"name": "docs"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{j}");
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/nightly", None)
        .await;
    assert_eq!(j["datasets"], json!(["docs", "other"]));
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/globbed", None)
        .await;
    assert_eq!(j["datasets"], json!(["wi*"]));
    let saved = read_api_policies(&s.backup_dir()).unwrap();
    assert_eq!(saved[1].datasets, ["docs", "other"]);
    // the server cannot rewrite the config file, so a policy there blocks the rename
    let mut pinned: PolicyConfig = serde_json::from_value(nightly()).unwrap();
    pinned.name = "pinned".into();
    pinned.datasets = vec!["docs".into()];
    s.b().registry.policies.write().insert(
        "pinned".into(),
        PolicyEntry {
            config: pinned,
            source: ConfigSource::Config,
        },
    );
    let (st, j) = s
        .call(
            "PATCH",
            "/api/v1/datasets/docs",
            Some(json!({"name": "wiki"})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{j}");
    assert!(j.to_string().contains("pinned"), "{j}");
    assert!(s.st.get("docs").is_some());
}

#[tokio::test]
async fn config_file_policies_are_read_only() {
    let s = setup("2026-09-30T12:05:00Z");
    let config: PolicyConfig = serde_json::from_value(nightly()).unwrap();
    s.b().registry.policies.write().insert(
        "nightly".into(),
        PolicyEntry {
            config,
            source: ConfigSource::Config,
        },
    );
    let (st, j) = s
        .call("GET", "/api/v1/server/backups/policies/nightly", None)
        .await;
    assert_eq!((st, j["source"].as_str()), (StatusCode::OK, Some("config")));
    for m in ["PUT", "DELETE"] {
        let (st, j) = s
            .call(
                m,
                "/api/v1/server/backups/policies/nightly",
                Some(nightly()),
            )
            .await;
        assert_eq!(
            (st, j["code"].as_str()),
            (StatusCode::CONFLICT, Some("locked-by-config")),
            "{m}"
        );
    }
    // and never written to policies.json
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "hourly", "repository": "local", "schedule": "0 * * * *"})),
    )
    .await;
    let saved = read_api_policies(&s.backup_dir()).unwrap();
    assert_eq!(
        saved.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["hourly"]
    );
}

#[tokio::test]
async fn read_only_servers_refuse_policy_changes() {
    let s = setup_with("2026-09-30T12:05:00Z", tempfile::tempdir().unwrap(), true);
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies", Some(nightly()))
        .await;
    assert_eq!(
        (st, j["code"].as_str()),
        (StatusCode::CONFLICT, Some("server-read-only"))
    );
    // previews still work
    let (st, _) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies/preview",
            Some(json!({"schedule": "every 6h"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
}

// Time zones and DST in the preview over HTTP, and the preview's sample and errors
#[tokio::test]
async fn preview() {
    let s = setup("2026-10-24T00:00:00Z");
    let (st, j) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies/preview",
            Some(json!({"schedule": "30 2 * * *", "timezone": "Europe/Berlin", "count": 3,
                        "nameTemplate": "{policy}-{dataset}-{date:%Y%m%d-%H%M}", "dataset": "foaf"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{j}");
    assert_eq!(
        j["next"],
        json!([
            "2026-10-24T00:30:00.000Z",
            "2026-10-25T00:30:00.000Z",
            "2026-10-26T01:30:00.000Z"
        ])
    );
    assert_eq!(j["description"], "Every day at 02:30 (Europe/Berlin)");
    assert_eq!(j["sample"], "policy-foaf-20261024-0230");
    s.clock.set("2027-03-27T12:00:00Z");
    let (_, j) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies/preview",
            Some(json!({"schedule": "30 2 * * *", "timezone": "Europe/Berlin", "count": 2})),
        )
        .await;
    assert_eq!(
        j["next"],
        json!(["2027-03-28T01:00:00.000Z", "2027-03-29T00:30:00.000Z"])
    );
    assert!(j.get("sample").is_none());
    s.clock.set("2026-10-24T13:47:12Z");
    let (_, j) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies/preview",
            Some(json!({"schedule": "every 6h", "timezone": "America/New_York"})),
        )
        .await;
    assert_eq!(j["next"].as_array().unwrap().len(), 5);
    assert_eq!(j["next"][0], "2026-10-24T18:00:00.000Z");
    assert_eq!(j["next"][1], "2026-10-25T00:00:00.000Z");
    assert_eq!(j["description"], "Every 6 hours, counted from 00:00 UTC");
    for (body, code) in [
        (json!({"schedule": "30 2 * *"}), "invalid-schedule"),
        (
            json!({"schedule": "30 2 * * *", "timezone": "Europe/Atlantis"}),
            "invalid-schedule",
        ),
        (
            json!({"schedule": "30 2 * * *", "nameTemplate": "{nope}"}),
            "invalid-config",
        ),
        (
            json!({"schedule": "30 2 * * *", "nameTemplate": "a b"}),
            "invalid-config",
        ),
        (json!({"timezone": "UTC"}), "invalid-request"),
    ] {
        let (st, j) = s
            .call(
                "POST",
                "/api/v1/server/backups/policies/preview",
                Some(body.clone()),
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(j["code"], code, "{body}: {j}");
    }
}

// `*/10` in UTC; at 12:05 nextRun is 12:10; at 12:10 a scheduled run; a manual run
// at 12:12 does not move the schedule
#[tokio::test]
async fn scheduled_and_manual_runs() {
    let s = setup("2026-09-30T12:05:00Z");
    let (st, j) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies",
            Some(json!({"name": "p", "repository": "local", "schedule": "*/10 * * * *"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{j}");
    assert_eq!(j["state"]["nextRun"], "2026-09-30T12:10:00.000Z");
    let mut sched = Scheduler::default();
    // nothing is due at 12:05: sleep until 12:10 (capped at 60 s)
    assert_eq!(sched.step(&s.st, s.clock.now()), scheduler::MAX_SLEEP);
    s.clock.set("2026-09-30T12:09:30Z");
    assert_eq!(sched.step(&s.st, s.clock.now()), Duration::from_secs(30));
    assert!(s.runs("p").is_empty());

    s.clock.set("2026-09-30T12:10:00Z");
    sched.step(&s.st, s.clock.now());
    let task = s.wait_policy("p");
    assert_eq!(task.kind, "backup-policy");
    assert_eq!(task.dataset, "");
    assert_eq!(task.target.as_deref(), Some("p"));
    assert_eq!(task.state, "done", "{:?}", task.message);
    assert_eq!(task.message.as_deref(), Some("2/2 datasets backed up"));
    let detail = task.detail.unwrap();
    assert_eq!(detail["trigger"], "schedule");
    assert_eq!(detail["scheduledFor"], "2026-09-30T12:10:00.000Z");
    // in-memory datasets are backed up like the others
    assert_eq!(
        s.fake.names(),
        ["p-ds-20260930t121000z", "p-mem1-20260930t121000z"]
    );
    let runs = s.runs("p");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger, RunTrigger::Schedule);
    assert_eq!(runs[0].result, RunResult::Ok);
    assert_eq!(
        runs[0].datasets[0].backup.as_deref(),
        Some("p-ds-20260930t121000z")
    );
    assert_eq!(runs[0].datasets[0].added_bytes, Some(70));
    assert_eq!(runs[0].datasets[1].result, DatasetRunResult::Ok);
    assert_eq!(
        runs[0].datasets[1].backup.as_deref(),
        Some("p-mem1-20260930t121000z")
    );
    assert_eq!(runs[0].retention, Some(RunRetention::default()));
    // the backup names this policy and run
    let b = s.fake.backups.lock()[0].clone();
    assert_eq!(b.policy.as_deref(), Some("p"));
    assert_eq!(b.run.as_deref(), Some(runs[0].id.as_str()));

    // a later step in the same window does not run it again
    sched.step(&s.st, t("2026-09-30T12:10:40Z"));
    assert!(s.b().policies.running_task("p").is_none());

    s.clock.set("2026-09-30T12:12:00Z");
    let (st, task) = s
        .call("POST", "/api/v1/server/backups/policies/p/run", None)
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{task}");
    assert_eq!(task["kind"], "backup-policy");
    assert_eq!(task["cancellable"], true);
    let task = s.wait(task["id"].as_str().unwrap());
    let detail = task.detail.unwrap();
    assert_eq!(detail["trigger"], "manual");
    assert!(detail["scheduledFor"].is_null());
    // `{time}` of a manual run is its start
    assert!(
        s.fake
            .names()
            .contains(&"p-ds-20260930t121200z".to_string())
    );
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/p", None)
        .await;
    assert_eq!(j["state"]["nextRun"], "2026-09-30T12:20:00.000Z");
    assert_eq!(j["state"]["lastScheduledFor"], "2026-09-30T12:10:00.000Z");
    assert_eq!(j["state"]["lastRun"]["trigger"], "manual");
    assert_eq!(j["state"]["lastSuccess"], "2026-09-30T12:12:00.000Z");
    let (_, j) = s
        .call(
            "GET",
            "/api/v1/server/backups/policies/p/runs?limit=1",
            None,
        )
        .await;
    assert_eq!(j["runs"].as_array().unwrap().len(), 1);
    assert_eq!(j["runs"][0]["trigger"], "manual");
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/p/runs", None)
        .await;
    assert_eq!(j["runs"][1]["trigger"], "schedule");
}

fn write_state(dir: &FsPath, policy: J, last_scheduled_for: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("policies.json"),
        json!({"policies": [policy]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("policy-state.json"),
        json!({"policies": {"hourly": {"lastScheduledFor": last_scheduled_for}}}).to_string(),
    )
    .unwrap();
}

// An hourly policy that last ran at 09:00, back at 12:40: 60 s later one catch-up
// run for 12:00, then the 13:00 run (the scheduler thread with a fake clock)
#[tokio::test]
async fn one_catch_up_run_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    write_state(
        &dir.path().join("backup"),
        json!({"name": "hourly", "repository": "local", "schedule": "0 * * * *"}),
        "2026-09-30T09:00:00.000Z",
    );
    let s = setup_with("2026-09-30T12:40:00Z", dir, false);
    scheduler::spawn(s.st.clone(), s.clock.clone());
    assert_eq!(s.clock.wait_sleep(), scheduler::STARTUP_DELAY);
    assert!(s.runs("hourly").is_empty());
    s.clock.advance(scheduler::STARTUP_DELAY);
    // 12:41: catch-up
    let d = s.clock.wait_sleep();
    assert_eq!(d, scheduler::MAX_SLEEP);
    s.wait_policy("hourly");
    let runs = s.runs("hourly");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger, RunTrigger::CatchUp);
    assert_eq!(
        runs[0].scheduled_for.as_deref(),
        Some("2026-09-30T12:00:00.000Z")
    );
    assert_eq!(runs[0].started, "2026-09-30T12:41:00.000Z");
    assert_eq!(
        s.fake.names(),
        ["hourly-ds-20260930t120000z", "hourly-mem1-20260930t120000z"]
    );
    // on to 13:00, a minute at a time
    let mut d = d;
    while s.clock.now() < t("2026-09-30T13:00:00Z") {
        s.clock.advance(d);
        d = s.clock.wait_sleep();
    }
    assert_eq!(s.clock.now(), t("2026-09-30T13:00:00Z"));
    s.wait_policy("hourly");
    let runs = s.runs("hourly");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].trigger, RunTrigger::Schedule);
    assert_eq!(
        runs[0].scheduled_for.as_deref(),
        Some("2026-09-30T13:00:00.000Z")
    );
    // the state survives a restart
    let again = Policies::load(&s.backup_dir(), &Registry::default()).unwrap();
    assert_eq!(again.runs("hourly", 10).len(), 2);
    assert_eq!(
        again.test_inner().lock().state.policies["hourly"]
            .last_scheduled_for
            .as_deref(),
        Some("2026-09-30T13:00:00.000Z")
    );
}

// Stopping the scheduler wakes its thread from a sleep of a minute and joins it, and
// starting it again replaces the thread.
#[tokio::test]
async fn a_stopped_scheduler_leaves_no_thread() {
    let s = setup_with("2026-09-30T12:40:00Z", tempfile::tempdir().unwrap(), false);
    let b = s.st.backup.as_ref().unwrap();
    assert!(!b.scheduler_running());
    let started = std::time::Instant::now();
    let clock = Arc::new(scheduler::SystemClock);
    for _ in 0..3 {
        scheduler::spawn(s.st.clone(), clock.clone());
        assert!(b.scheduler_running());
    }
    // here, in the policies and in the one thread
    assert_eq!(Arc::strong_count(&clock), 3);
    b.stop_scheduler();
    assert!(!b.scheduler_running());
    assert_eq!(Arc::strong_count(&clock), 2);
    b.stop_scheduler();
    assert!(started.elapsed() < scheduler::STARTUP_DELAY / 2);
}

// Missed runs with `catchUp: "none"`: the missed 12:00 is recorded skipped; the next run is 13:00
#[tokio::test]
async fn missed_runs_skipped_without_catch_up() {
    let dir = tempfile::tempdir().unwrap();
    write_state(
        &dir.path().join("backup"),
        json!({"name": "hourly", "repository": "local", "schedule": "0 * * * *",
               "catchUp": "none"}),
        "2026-09-30T09:00:00.000Z",
    );
    let s = setup_with("2026-09-30T12:41:00Z", dir, false);
    let mut sched = Scheduler::default();
    sched.step(&s.st, s.clock.now());
    assert!(s.b().policies.running_task("hourly").is_none());
    let runs = s.runs("hourly");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].result, RunResult::Skipped);
    assert_eq!(runs[0].trigger, RunTrigger::CatchUp);
    assert_eq!(
        runs[0].scheduled_for.as_deref(),
        Some("2026-09-30T12:00:00.000Z")
    );
    sched.step(&s.st, t("2026-09-30T12:59:59Z"));
    assert_eq!(s.runs("hourly").len(), 1);
    s.clock.set("2026-09-30T13:00:00Z");
    sched.step(&s.st, s.clock.now());
    s.wait_policy("hourly");
    let runs = s.runs("hourly");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].trigger, RunTrigger::Schedule);
    assert_eq!(runs[0].result, RunResult::Ok);
    // a clock that goes back re-runs nothing
    sched.step(&s.st, t("2026-09-30T11:00:00Z"));
    sched.step(&s.st, t("2026-09-30T13:00:30Z"));
    assert_eq!(s.runs("hourly").len(), 2);
    assert!(s.b().policies.running_task("hourly").is_none());
}

#[tokio::test]
async fn overlapping_runs_are_skipped() {
    let s = setup("2026-09-30T12:05:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "p", "repository": "local", "schedule": "*/10 * * * *"})),
    )
    .await;
    *s.fake.hold.lock() = true;
    let (st, task) = s
        .call("POST", "/api/v1/server/backups/policies/p/run", None)
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let id = task["id"].as_str().unwrap().to_string();
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies/p/run", None)
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(j["code"], "policy-running");
    assert_eq!(j["task"], id.as_str());
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/p", None)
        .await;
    assert_eq!(j["state"]["runningTask"], id.as_str());
    // the 12:10 instant comes while it runs
    s.clock.set("2026-09-30T12:10:00Z");
    Scheduler::default().step(&s.st, s.clock.now());
    let runs = s.runs("p");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].result, RunResult::Skipped);
    assert_eq!(runs[0].trigger, RunTrigger::Schedule);
    assert_eq!(
        runs[0].reason.as_deref(),
        Some("the previous run is still running")
    );
    s.fake.release();
    let task = s.wait(&id);
    assert_eq!(task.state, "done");
    assert_eq!(s.runs("p").len(), 2);
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/p", None)
        .await;
    assert!(j["state"]["runningTask"].is_null());
    // skipped runs do not count as failures
    assert_eq!(j["state"]["consecutiveFailures"], 0);
}

/// Policy runs are admitted like other backup tasks: a manual run beyond the queue is
/// `503 too-many-tasks`, a scheduled one is recorded skipped, and the GC after
/// retention is not started.
#[tokio::test]
async fn runs_beyond_the_task_queue_are_refused_or_skipped() {
    let s = setup("2026-09-30T12:05:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "p", "repository": "local", "schedule": "*/10 * * * *"})),
    )
    .await;
    let b = s.b();
    let held: Vec<_> = (0..b.max_tasks * (1 + sparkles_runtime::backup::QUEUE_PER_SLOT))
        .map(|_| b.admit().unwrap())
        .collect();
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies/p/run", None)
        .await;
    assert_eq!(
        (st, j["code"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("too-many-tasks")),
        "{j}"
    );
    s.clock.set("2026-09-30T12:10:00Z");
    Scheduler::default().step(&s.st, s.clock.now());
    let runs = s.runs("p");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].result, RunResult::Skipped);
    assert!(
        runs[0]
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with("too many backup tasks")),
        "{:?}",
        runs[0].reason
    );
    assert!(s.b().policies.running_task("p").is_none());
    let e = ServerEngine.start_gc(&s.st, "local").unwrap_err();
    assert_eq!(e.code(), Code::TooManyTasks);
    // with room again, the next instant runs
    drop(held);
    s.clock.set("2026-09-30T12:20:00Z");
    Scheduler::default().step(&s.st, s.clock.now());
    let task = s.wait_policy("p");
    assert_eq!(task.state, "done", "{:?}", task.message);
}

/// A read-only server runs no policies: manual runs are `409 server-read-only` and the
/// scheduler lets their instants pass.
#[tokio::test]
async fn read_only_servers_run_no_policies() {
    let s = setup_with("2026-09-30T12:05:00Z", tempfile::tempdir().unwrap(), true);
    let mut p: PolicyConfig = serde_json::from_value(
        json!({"name": "p", "repository": "local", "schedule": "*/10 * * * *"}),
    )
    .unwrap();
    p.datasets = vec!["*".into()];
    s.b().registry.policies.write().insert(
        "p".into(),
        PolicyEntry {
            config: p,
            source: ConfigSource::Config,
        },
    );
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies/p/run", None)
        .await;
    assert_eq!(
        (st, j["code"].as_str()),
        (StatusCode::CONFLICT, Some("server-read-only")),
        "{j}"
    );
    let mut sched = Scheduler::default();
    for now in ["2026-09-30T12:10:00Z", "2026-09-30T12:20:00Z"] {
        s.clock.set(now);
        assert_eq!(sched.step(&s.st, s.clock.now()), scheduler::MAX_SLEEP);
    }
    assert!(s.runs("p").is_empty());
    assert!(s.st.tasks.lock().is_empty());
}

// Retention through the route, with a dry run first
#[tokio::test]
async fn retention_route() {
    let s = setup("2026-09-30T12:00:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(
            json!({"name": "p", "repository": "local", "schedule": "0 3 * * *",
                    "retention": {"minCount": 2, "maxCount": 3, "expireAfter": "2d"}}),
        ),
    )
    .await;
    let now = s.clock.now();
    let id = Uuid::from_u128(DS_ID);
    for (name, hours, policy) in [
        ("d0.5", 12, Some("p")),
        ("d1", 24, Some("p")),
        ("d3", 72, Some("p")),
        ("d4", 96, Some("p")),
        ("d5", 120, Some("p")),
        ("manual", 240, None),
    ] {
        s.fake.backups.lock().push(summary(
            name,
            "ds",
            id,
            1,
            policy,
            now - TimeDelta::hours(hours),
        ));
    }
    let names = |j: &J| -> Vec<String> {
        j.as_array()
            .unwrap()
            .iter()
            .map(|b| b["name"].as_str().unwrap().to_string())
            .collect()
    };
    let (st, j) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies/p/retention?dryRun=true",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{j}");
    assert_eq!(j["dryRun"], true);
    assert_eq!(names(&j["delete"]), ["d3", "d4", "d5"]);
    assert_eq!(names(&j["keep"]), ["d0.5", "d1"]);
    assert!(j.get("errors").is_none());
    assert_eq!(s.fake.names().len(), 6);
    // a backup a restore uses is kept this time
    s.fake.busy.lock().insert("d5".into());
    let (st, j) = s
        .call("POST", "/api/v1/server/backups/policies/p/retention", None)
        .await;
    assert_eq!(st, StatusCode::OK, "{j}");
    assert_eq!(j["dryRun"], false);
    assert_eq!(names(&j["delete"]), ["d3", "d4"]);
    assert_eq!(s.fake.names(), ["d0.5", "d1", "d5", "manual"]);
    s.fake.busy.lock().clear();
    let (_, j) = s
        .call("POST", "/api/v1/server/backups/policies/p/retention", None)
        .await;
    assert_eq!(names(&j["delete"]), ["d5"]);
    assert_eq!(s.fake.names(), ["d0.5", "d1", "manual"]);
}

#[tokio::test]
async fn runs_apply_retention_and_collect_once_a_day() {
    let s = setup("2026-09-30T12:00:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(
            json!({"name": "p", "repository": "local", "schedule": "0 3 * * *",
                    "datasets": ["d*"], "retention": {"minCount": 1, "maxCount": 1},
                    "gcAfterRetention": true}),
        ),
    )
    .await;
    let run = |s: &T| {
        let st = s.st.clone();
        let task = start_run(&st, "p".into(), RunTrigger::Manual, None)
            .ok()
            .unwrap();
        s.wait(&task.id);
        s.runs("p").remove(0)
    };
    let first = run(&s);
    assert_eq!(first.datasets.len(), 1, "mem1 does not match d*");
    assert_eq!(first.gc, None, "retention deleted nothing: no GC");
    s.clock.set("2026-09-30T13:00:00Z");
    let second = run(&s);
    assert_eq!(second.retention.unwrap().deleted, ["p-ds-20260930t120000z"]);
    assert_eq!(
        second.gc,
        Some(RunGc {
            task: "gc-1".into()
        })
    );
    s.clock.set("2026-09-30T14:00:00Z");
    let third = run(&s);
    assert_eq!(third.retention.unwrap().deleted, ["p-ds-20260930t130000z"]);
    assert_eq!(third.gc, None, "one GC per repository per 24 h");
    s.clock.set("2026-10-01T13:00:01Z");
    let fourth = run(&s);
    assert_eq!(
        fourth.gc,
        Some(RunGc {
            task: "gc-2".into()
        })
    );
    assert_eq!(s.fake.names(), ["p-ds-20261001t130001z"]);
}

#[tokio::test]
async fn failures_names_and_unchanged_datasets() {
    let s = setup("2026-09-30T12:00:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(
            json!({"name": "p", "repository": "local", "schedule": "0 3 * * *",
                    "nameTemplate": "{policy}-{dataset}", "skipUnchanged": true}),
        ),
    )
    .await;
    s.fake.datasets.lock().push(DatasetInfo {
        name: "ds2".into(),
        id: Uuid::from_u128(2),
        head: 3,
    });
    // a name already taken gets `-2`; a failing dataset makes the run partial
    s.fake.backups.lock().push(summary(
        "p-ds",
        "ds",
        Uuid::from_u128(DS_ID),
        6,
        None,
        s.clock.now(),
    ));
    s.fake.failing.lock().insert("ds2".into());
    let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
        .ok()
        .unwrap();
    let task = s.wait(&task.id);
    assert_eq!(task.state, "done");
    let run = &s.runs("p")[0];
    assert_eq!(run.result, RunResult::Partial);
    let by = |n: &str| {
        run.datasets
            .iter()
            .find(|d| d.dataset == n)
            .unwrap()
            .clone()
    };
    assert_eq!(by("ds").backup.as_deref(), Some("p-ds-2"));
    assert_eq!(by("ds2").result, DatasetRunResult::Failed);
    assert_eq!(by("ds2").reason.as_deref(), Some("the bucket is on fire"));
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/p", None)
        .await;
    assert_eq!(j["state"]["consecutiveFailures"], 1);
    assert!(j["state"]["lastSuccess"].is_null());

    let mut metrics = String::new();
    render_metrics(&s.st, &mut metrics);
    assert!(
        metrics.contains("sparkles_backup_policy_runs_total{policy=\"p\",result=\"partial\"} 1"),
        "{metrics}"
    );
    assert!(metrics.contains("sparkles_backup_policy_consecutive_failures{policy=\"p\"} 1"));
    assert!(metrics.contains("sparkles_backup_policy_next_run_timestamp_seconds{policy=\"p\"} "));
    assert!(!metrics.contains("sparkles_backup_policy_last_success_timestamp_seconds{"));

    // ds is unchanged since p-ds-2 (head 7): skipped; ds2 works now
    s.fake.failing.lock().clear();
    s.clock.set("2026-09-30T12:30:00Z");
    let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
        .ok()
        .unwrap();
    s.wait(&task.id);
    let run = &s.runs("p")[0];
    assert_eq!(run.result, RunResult::Ok);
    let ds = run.datasets.iter().find(|d| d.dataset == "ds").unwrap();
    assert_eq!(ds.reason.as_deref(), Some("unchanged"));
    let (_, j) = s
        .call("GET", "/api/v1/server/backups/policies/p", None)
        .await;
    assert_eq!(j["state"]["consecutiveFailures"], 0);
    assert_eq!(j["state"]["lastSuccess"], "2026-09-30T12:30:00.000Z");
    let mut metrics = String::new();
    render_metrics(&s.st, &mut metrics);
    let ts = t("2026-09-30T12:30:00Z").timestamp();
    assert!(metrics.contains(&format!(
        "sparkles_backup_policy_last_success_timestamp_seconds{{policy=\"p\"}} {ts}"
    )));
}

#[tokio::test]
async fn cancelling_a_run() {
    let s = setup("2026-09-30T12:00:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "p", "repository": "local", "schedule": "0 3 * * *"})),
    )
    .await;
    s.fake.datasets.lock().insert(
        0,
        DatasetInfo {
            name: "a".into(),
            id: Uuid::from_u128(5),
            head: 1,
        },
    );
    *s.fake.hold.lock() = true;
    let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
        .ok()
        .unwrap();
    s.fake.wait_entered();
    assert!(s.st.cancel_task(&task.id).unwrap().is_ok());
    s.fake.release();
    let task = s.wait(&task.id);
    assert_eq!(task.state, "cancelled");
    let run = &s.runs("p")[0];
    // the backup in flight finished (the fake ignores the flag); the rest were skipped
    assert_eq!(run.datasets[0].result, DatasetRunResult::Ok);
    assert_eq!(run.datasets[1].reason.as_deref(), Some("cancelled"));
    assert_eq!(run.result, RunResult::Partial);
    assert!(run.retention.is_none());
}

#[tokio::test]
async fn a_policy_disabled_mid_run_stops() {
    let s = setup("2026-09-30T12:00:00Z");
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "p", "repository": "local", "schedule": "0 3 * * *"})),
    )
    .await;
    s.fake.datasets.lock().insert(
        0,
        DatasetInfo {
            name: "a".into(),
            id: Uuid::from_u128(5),
            head: 1,
        },
    );
    *s.fake.hold.lock() = true;
    let task = start_run(&s.st, "p".into(), RunTrigger::Schedule, Some(s.clock.now()))
        .ok()
        .unwrap();
    s.fake.wait_entered();
    s.b()
        .registry
        .policies
        .write()
        .get_mut("p")
        .unwrap()
        .config
        .enabled = false;
    s.fake.release();
    s.wait(&task.id);
    let run = &s.runs("p")[0];
    assert_eq!(run.result, RunResult::Skipped);
    assert_eq!(run.datasets[1].reason.as_deref(), Some("policy disabled"));
}

#[test]
fn the_run_history_is_a_ring() {
    let dir = tempfile::tempdir().unwrap();
    let p = Policies::load(dir.path(), &Registry::default()).unwrap();
    {
        let mut inner = p.test_inner().lock();
        let run = |i: usize| PolicyRun {
            id: i.to_string(),
            policy: "p".into(),
            trigger: RunTrigger::Schedule,
            scheduled_for: None,
            started: "2026-09-30T12:00:00.000Z".into(),
            finished: None,
            result: RunResult::Ok,
            reason: None,
            datasets: vec![],
            retention: None,
            gc: None,
        };
        for i in 0..MAX_RUNS + 4 {
            inner.runs.push_front(run(i));
        }
        p.record(&mut inner, run(MAX_RUNS + 4));
    }
    let again = Policies::load(dir.path(), &Registry::default()).unwrap();
    let runs = again.runs("p", usize::MAX);
    assert_eq!(runs.len(), MAX_RUNS);
    assert_eq!(runs[0].id, (MAX_RUNS + 4).to_string());
}

#[test]
fn invalid_config_file_policies_stop_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::default();
    let mut config: PolicyConfig = serde_json::from_value(nightly()).unwrap();
    config.schedule = "sometimes".into();
    registry.policies.write().insert(
        "nightly".into(),
        PolicyEntry {
            config,
            source: ConfigSource::Config,
        },
    );
    let e = Policies::load(dir.path(), &registry).err().unwrap();
    assert!(format!("{e:#}").contains("backup policy nightly"), "{e:#}");
}

/// A real policy run against an `fs` repository registered over HTTP.
#[tokio::test]
async fn end_to_end_policy_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    state.backup = Some(Arc::new(BackupState::new(dir.path(), None, 2).unwrap()));
    let st = Arc::new(state);
    st.create("ds", sparkles_runtime::state::DbType::Persistent)
        .unwrap();
    let app = crate::router(st.clone());
    let call = |method: &str, uri: &str, body: J| {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let app = app.clone();
        async move {
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let b = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice::<J>(&b).unwrap_or(J::Null))
        }
    };
    let repo = tempfile::tempdir().unwrap();
    let (st_, j) = call(
        "POST",
        "/api/v1/server/backups/repositories",
        json!({"name": "mem", "type": "fs", "path": repo.path()}),
    )
    .await;
    assert_eq!(st_, StatusCode::CREATED, "{j}");
    let (st_, j) = call(
        "POST",
        "/api/v1/server/backups/policies",
        json!({"name": "p", "repository": "mem", "schedule": "every 1h",
               "retention": {"maxCount": 1}}),
    )
    .await;
    assert_eq!(st_, StatusCode::CREATED, "{j}");
    for _ in 0..2 {
        let (st_, task) = call("POST", "/api/v1/server/backups/policies/p/run", J::Null).await;
        assert_eq!(st_, StatusCode::ACCEPTED, "{task}");
        let id = task["id"].as_str().unwrap().to_string();
        loop {
            let t = st
                .tasks
                .lock()
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .unwrap();
            if !t.active() {
                assert_eq!(t.state, "done", "{:?}", t.message);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1100));
    }
    let (_, j) = call(
        "GET",
        "/api/v1/server/backups/repositories/mem/backups?policy=p",
        J::Null,
    )
    .await;
    assert_eq!(j["backups"].as_array().unwrap().len(), 1, "{j}");
}

#[test]
fn real_policy_discovery_reads_published_state_without_waiting_for_writer() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(
            directory.path(),
            StoreOptions::default(),
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let dataset = state
        .create("ds", sparkles_runtime::state::DbType::Mem)
        .unwrap();
    let writer = dataset.store.write();
    let result = std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::channel();
        let state = &state;
        let worker = scope.spawn(move || send.send(ServerEngine.datasets(state)).unwrap());
        let result = receive.recv_timeout(Duration::from_secs(2));
        drop(writer);
        worker.join().unwrap();
        result
    });
    let rows = result.expect("scheduled policy metadata waited for the retained writer");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].head, 0);
}

#[test]
fn a_newer_policy_file_is_refused_and_written_files_carry_the_member() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["policies.json", "policy-state.json", "runs.json"] {
        let writes = sparkles::formats::settings_file(name).unwrap().writes;
        std::fs::write(
            dir.path().join(name),
            format!(r#"{{"format": {}}}"#, writes + 1),
        )
        .unwrap();
    }
    let err = format!("{:#}", read_api_policies(dir.path()).unwrap_err());
    assert!(err.contains("newer release"), "{err}");
    assert!(read_json::<StateFile>(&dir.path().join("policy-state.json")).is_err());
    assert!(read_json::<PolicyRunList>(&dir.path().join("runs.json")).is_err());
    write_json(dir.path(), "runs.json", &PolicyRunList::default()).unwrap();
    let list: J =
        serde_json::from_slice(&std::fs::read(dir.path().join("runs.json")).unwrap()).unwrap();
    assert_eq!(list["format"], 1);
    assert!(read_json::<PolicyRunList>(&dir.path().join("runs.json")).is_ok());
    std::fs::write(dir.path().join("policies.json"), r#"{"policies": []}"#).unwrap();
    assert!(read_api_policies(dir.path()).unwrap().is_empty());
}

/// A GC that a policy run cannot start raises `backup.gc.failed` for the repository
/// (spec C21).
#[tokio::test]
async fn a_gc_that_cannot_start_notifies() {
    let s = setup_full(
        "2026-09-30T12:00:00Z",
        tempfile::tempdir().unwrap(),
        false,
        true,
    );
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(
            json!({"name": "p", "repository": "local", "schedule": "0 3 * * *",
                    "datasets": ["d*"], "retention": {"minCount": 1, "maxCount": 1},
                    "gcAfterRetention": true}),
        ),
    )
    .await;
    *s.fake.gc_fails.lock() = true;
    for at in ["2026-09-30T12:00:00Z", "2026-09-30T13:00:00Z"] {
        s.clock.set(at);
        let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
            .ok()
            .unwrap();
        s.wait(&task.id);
    }
    let run = s.runs("p").remove(0);
    assert!(
        run.retention
            .clone()
            .unwrap()
            .error
            .unwrap()
            .contains("gc after retention failed"),
        "{run:?}"
    );
    assert!(sparkles_runtime::notify::is_active(
        &s.st,
        "backup.gc.failed/local"
    ));
    // the delivery is recorded once the channel's thread has tried it
    let mut gc = 0;
    for _ in 0..200 {
        gc = sparkles_runtime::notify::status_json(&s.st)["recent"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["event"] == "backup.gc.failed")
            .count();
        if gc > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(gc, 1);
}

/// A policy that has missed two scheduled instants since its last success raises
/// `backup.overdue`, which a success clears, and so does removing the policy (spec
/// C21).
#[tokio::test]
async fn an_overdue_policy_notifies_until_it_succeeds() {
    let s = setup_full(
        "2026-09-30T12:05:00Z",
        tempfile::tempdir().unwrap(),
        false,
        true,
    );
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "p", "repository": "local", "schedule": "*/10 * * * *"})),
    )
    .await;
    let key = "backup.overdue/p";
    let active = |s: &T, k: &str| sparkles_runtime::notify::is_active(&s.st, k);
    let manual = |s: &T| {
        let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
            .ok()
            .unwrap();
        s.wait(&task.id);
    };
    let mut sched = Scheduler::default();
    // no success yet, and no instant has passed since it was enabled
    sched.step(&s.st, s.clock.now());
    assert!(!active(&s, key));
    manual(&s);
    assert_eq!(s.runs("p")[0].result, RunResult::Ok);
    // from now on every backup fails
    s.fake
        .failing
        .lock()
        .extend(["ds".to_string(), "mem1".to_string()]);
    s.clock.set("2026-09-30T12:10:00Z");
    sched.step(&s.st, s.clock.now());
    s.wait_policy("p");
    assert!(active(&s, "backup.failed/p"));
    s.clock.set("2026-09-30T12:15:00Z");
    sched.step(&s.st, s.clock.now());
    assert!(!active(&s, key), "one instant missed");
    s.clock.set("2026-09-30T12:20:00Z");
    sched.step(&s.st, s.clock.now());
    s.wait_policy("p");
    s.clock.set("2026-09-30T12:21:00Z");
    sched.step(&s.st, s.clock.now());
    assert!(
        active(&s, key),
        "{:?}",
        sparkles_runtime::notify::active_keys(&s.st)
    );
    s.fake.failing.lock().clear();
    s.clock.set("2026-09-30T12:22:00Z");
    manual(&s);
    assert!(!active(&s, key));
    assert!(!active(&s, "backup.failed/p"));
    sched.step(&s.st, s.clock.now());
    assert!(!active(&s, key));
    // a removed policy's conditions go with it
    s.fake.failing.lock().insert("ds".to_string());
    manual(&s);
    assert!(active(&s, "backup.failed/p"));
    let (st, _) = s
        .call("DELETE", "/api/v1/server/backups/policies/p", None)
        .await;
    assert!(st.is_success(), "{st}");
    sched.step(&s.st, s.clock.now());
    assert!(
        !active(&s, "backup.failed/p"),
        "{:?}",
        sparkles_runtime::notify::active_keys(&s.st)
    );
}

/// A policy without a success counts its instants from when it was enabled, so one whose
/// runs never start raises `backup.overdue` (spec C21).
#[tokio::test]
async fn a_policy_whose_runs_never_start_is_overdue() {
    let s = setup_full(
        "2026-09-30T12:05:00Z",
        tempfile::tempdir().unwrap(),
        false,
        true,
    );
    let policy = |schedule: &str, enabled: bool| {
        Some(
            json!({"name": "p", "repository": "local", "schedule": schedule,
                    "enabled": enabled}),
        )
    };
    let key = "backup.overdue/p";
    let active = |s: &T| sparkles_runtime::notify::is_active(&s.st, key);
    let mut sched = Scheduler::default();
    let mut step = |s: &T, at: &str| {
        s.clock.set(at);
        sched.step(&s.st, s.clock.now());
        active(s)
    };
    let since = |s: &T| {
        s.b().policies.test_inner().lock().state.policies["p"]
            .enabled
            .as_ref()
            .map(|e| e.since.clone())
    };
    let (st, j) = s
        .call(
            "POST",
            "/api/v1/server/backups/policies",
            policy("*/10 * * * *", true),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{j}");
    assert_eq!(since(&s).as_deref(), Some("2026-09-30T12:05:00.000Z"));
    // the queue is full, so every run is skipped and none fails
    let mut held = Vec::new();
    while let Ok(a) = s.b().admit() {
        held.push(a);
    }
    assert!(!step(&s, "2026-09-30T12:10:00Z"));
    assert!(!step(&s, "2026-09-30T12:20:00Z"), "not past the second");
    // the count survives a restart
    let again = Policies::load(&s.backup_dir(), &Registry::default()).unwrap();
    assert_eq!(
        again.test_inner().lock().state.policies["p"].enabled,
        s.b().policies.test_inner().lock().state.policies["p"].enabled
    );
    assert!(step(&s, "2026-09-30T12:21:00Z"));
    assert!(
        s.runs("p").iter().all(|r| r.result == RunResult::Skipped),
        "{:?}",
        s.runs("p")
    );
    assert!(!sparkles_runtime::notify::is_active(
        &s.st,
        "backup.failed/p"
    ));
    // an edit that keeps the schedule keeps the count
    s.call(
        "PUT",
        "/api/v1/server/backups/policies/p",
        Some(json!({"repository": "local", "schedule": "*/10 * * * *", "skipUnchanged": true})),
    )
    .await;
    assert_eq!(since(&s).as_deref(), Some("2026-09-30T12:05:00.000Z"));
    assert!(step(&s, "2026-09-30T12:22:00Z"));
    // a disabled policy is not overdue, and starts over once it is enabled
    s.call(
        "PUT",
        "/api/v1/server/backups/policies/p",
        policy("*/10 * * * *", false),
    )
    .await;
    assert_eq!(since(&s), None);
    assert!(!step(&s, "2026-09-30T13:00:00Z"));
    s.call(
        "PUT",
        "/api/v1/server/backups/policies/p",
        policy("*/10 * * * *", true),
    )
    .await;
    assert_eq!(since(&s).as_deref(), Some("2026-09-30T13:00:00.000Z"));
    assert!(!step(&s, "2026-09-30T13:20:00Z"));
    assert!(step(&s, "2026-09-30T13:21:00Z"));
    // another schedule starts the count again
    s.call(
        "PUT",
        "/api/v1/server/backups/policies/p",
        policy("0 * * * *", true),
    )
    .await;
    assert_eq!(since(&s).as_deref(), Some("2026-09-30T13:21:00.000Z"));
    assert!(!step(&s, "2026-09-30T15:00:00Z"));
    assert!(step(&s, "2026-09-30T15:01:00Z"));
    // a run that gets a slot and succeeds clears the condition
    held.clear();
    let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
        .ok()
        .unwrap();
    s.wait(&task.id);
    assert!(!active(&s));
    assert!(!step(&s, "2026-09-30T15:02:00Z"));
}

/// A policy of the config file, which no request creates, counts from when the scheduler
/// first sees it, and starts over when it leaves the file and comes back (spec C21).
#[tokio::test]
async fn a_config_file_policy_counts_from_when_it_is_first_seen() {
    let s = setup_full(
        "2026-09-30T12:05:00Z",
        tempfile::tempdir().unwrap(),
        false,
        true,
    );
    let config: PolicyConfig = serde_json::from_value(
        json!({"name": "c", "repository": "local", "schedule": "*/10 * * * *"}),
    )
    .unwrap();
    let add = || {
        s.b().registry.policies.write().insert(
            "c".into(),
            PolicyEntry {
                config: config.clone(),
                source: ConfigSource::Config,
            },
        )
    };
    let mut held = Vec::new();
    while let Ok(a) = s.b().admit() {
        held.push(a);
    }
    let mut sched = Scheduler::default();
    let mut step = |at: &str| {
        s.clock.set(at);
        sched.step(&s.st, s.clock.now());
        sparkles_runtime::notify::is_active(&s.st, "backup.overdue/c")
    };
    add();
    assert!(!step("2026-09-30T12:05:00Z"));
    assert!(!step("2026-09-30T12:20:00Z"));
    assert!(step("2026-09-30T12:21:00Z"));
    s.b().registry.policies.write().remove("c");
    assert!(!step("2026-09-30T12:22:00Z"));
    add();
    assert!(!step("2026-09-30T14:00:00Z"), "counts from 14:00");
    assert!(!step("2026-09-30T14:20:00Z"));
    assert!(step("2026-09-30T14:21:00Z"));
}

/// Two reloads of the backup config that disable a policy and enable it again start its
/// count again, although the scheduler does not step between them (spec C21).
#[test]
fn reloads_between_scheduler_steps_restart_the_overdue_count() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("etc/backup.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let write = |schedule: &str, enabled: bool| {
        std::fs::write(
            &path,
            format!(
                "version = 1\n[repositories.local]\ntype = \"fs\"\npath = {:?}\n\
                 [policies.c]\nrepository = \"local\"\nschedule = {schedule:?}\nenabled = {enabled}\n",
                root.path().join("repo")
            ),
        )
        .unwrap();
    };
    write("0 * * * *", true);
    let b = BackupState::new(&root.path().join("data"), Some(path.clone()), 2).unwrap();
    let clock = FakeClock::at("2026-09-30T12:00:00Z");
    b.policies.set_clock(clock.clone());
    let reload = |at: &str| {
        clock.set(at);
        b.reload().unwrap();
        let inner = b.policies.test_inner().lock();
        let enabled = &inner.state.policies["c"].enabled;
        enabled.as_ref().map(|e| e.since.clone())
    };
    let first = Some("2026-09-30T12:00:00.000Z".to_string());
    assert_eq!(reload("2026-09-30T12:00:00Z"), first);
    assert_eq!(reload("2026-09-30T13:00:00Z"), first, "nothing changed");
    write("0 * * * *", false);
    assert_eq!(reload("2026-09-30T14:00:00Z"), None);
    write("0 * * * *", true);
    let second = Some("2026-09-30T14:00:01.000Z".to_string());
    assert_eq!(reload("2026-09-30T14:00:01Z"), second);
    // the time of the last reload is the one that a restart reads
    let again = Policies::load(&root.path().join("data/backup"), &Registry::default()).unwrap();
    let inner = again.test_inner().lock();
    let saved = inner.state.policies["c"].enabled.as_ref();
    assert_eq!(saved.map(|e| e.since.clone()), second);
}

/// A clock that calls `hook` once, on the next reading.
struct HookClock {
    clock: Arc<FakeClock>,
    hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Clock for HookClock {
    fn now(&self) -> DateTime<Utc> {
        let hook = self.hook.lock().take();
        if let Some(hook) = hook {
            hook();
        }
        self.clock.now()
    }
}

/// A server whose backup config file holds hourly policies, at 12:00.
struct Configured {
    dir: tempfile::TempDir,
    st: Arc<AppState>,
    b: Arc<BackupState>,
    clock: Arc<FakeClock>,
    hooked: Arc<HookClock>,
}

impl Configured {
    fn new(policies: &[(&str, bool)]) -> Configured {
        let dir = tempfile::tempdir().unwrap();
        write_policies(dir.path(), policies);
        let data = dir.path().join("data");
        let mut state =
            AppState::new(&data, StoreOptions::default(), Duration::from_secs(30)).unwrap();
        let file = dir.path().join("backup.toml");
        let b = Arc::new(BackupState::new(&data, Some(file), 2).unwrap());
        let clock = FakeClock::at("2026-09-30T12:00:00Z");
        let hooked = Arc::new(HookClock {
            clock: clock.clone(),
            hook: Mutex::new(None),
        });
        b.policies.set_clock(hooked.clone());
        b.policies.set_engine(Fake::new(clock.clone()));
        state.backup = Some(b.clone());
        Configured {
            dir,
            st: Arc::new(state),
            b,
            clock,
            hooked,
        }
    }

    /// Since when policy `name` has been enabled, which a restart reads as well.
    fn since(&self, name: &str) -> Option<String> {
        let read = |p: &Policies| {
            let inner = p.test_inner().lock();
            let enabled = &inner.state.policies[name].enabled;
            enabled.as_ref().map(|e| e.since.clone())
        };
        let since = read(&self.b.policies);
        let saved = self.dir.path().join("data/backup");
        let again = Policies::load(&saved, &Registry::default()).unwrap();
        assert_eq!(read(&again), since, "{name} on disk");
        since
    }
}

/// Write `backup.toml` under `dir` with the hourly policies `(name, enabled)`.
fn write_policies(dir: &FsPath, policies: &[(&str, bool)]) {
    let repo = dir.join("repo");
    let mut f = format!("version = 1\n[repositories.local]\ntype = \"fs\"\npath = {repo:?}\n");
    for (name, enabled) in policies {
        f += &format!(
            "[policies.{name}]\nrepository = \"local\"\nschedule = \"0 * * * *\"\nenabled = {enabled}\n"
        );
    }
    std::fs::write(dir.join("backup.toml"), f).unwrap();
}

/// A reload in the middle of a scheduler step keeps the enabled times it records: the step
/// takes each later policy as it is then, not as it was when the step began (spec C21).
#[tokio::test]
async fn a_reload_during_a_scheduler_step_keeps_the_enabled_times() {
    let s = Configured::new(&[("a", true), ("c", false), ("d", true)]);
    let first = Some("2026-09-30T12:00:00.000Z".to_string());
    s.b.policies.evaluate_all(&s.st, t("2026-09-30T12:00:00Z"));
    assert_eq!(
        (s.since("a"), s.since("c"), s.since("d")),
        (first.clone(), None, first.clone())
    );

    // `a` is due, and starting its run reads the clock before the step comes to `c` and `d`
    s.clock.set("2026-09-30T13:00:00Z");
    let reloaded = Arc::new(Mutex::new(false));
    let (b, done, dir) = (s.b.clone(), reloaded.clone(), s.dir.path().to_path_buf());
    *s.hooked.hook.lock() = Some(Box::new(move || {
        write_policies(&dir, &[("a", true), ("c", true), ("d", false)]);
        b.reload().unwrap();
        *done.lock() = true;
    }));
    s.b.policies.evaluate_all(&s.st, t("2026-09-30T13:00:00Z"));
    assert!(*reloaded.lock(), "the run of `a` read the clock");
    assert_eq!(s.since("a"), first);
    let second = Some("2026-09-30T13:00:00.000Z".to_string());
    assert_eq!(s.since("c"), second, "enabled by the reload");
    assert_eq!(s.since("d"), None, "disabled by the reload");
}

/// A scheduler step that began before a reload, and comes to a policy after the reload has
/// published it and before it has recorded its time, does not date it back to the start of
/// the step. The policy would be overdue an hour early (spec C21).
#[tokio::test]
async fn a_scheduler_step_inside_a_reload_does_not_date_a_policy_back() {
    let s = Configured::new(&[("c", false), ("d", true)]);
    s.b.policies.evaluate_all(&s.st, t("2026-09-30T12:00:00Z"));
    assert_eq!(s.since("c"), None);

    write_policies(s.dir.path(), &[("c", true), ("d", false)]);
    s.clock.set("2026-09-30T13:00:01Z");
    // the reload reads the clock once it has published the policies, before it records them
    let seen = Arc::new(Mutex::new(None));
    let (b, st, published) = (s.b.clone(), s.st.clone(), seen.clone());
    *s.hooked.hook.lock() = Some(Box::new(move || {
        let enabled = b.registry.policies.read()["c"].config.enabled;
        let recorded = |b: &BackupState| {
            let inner = b.policies.test_inner().lock();
            inner.state.policies["c"].enabled.is_some()
        };
        let before = recorded(&b);
        b.policies.evaluate_all(&st, t("2026-09-30T12:59:59Z"));
        *published.lock() = Some((enabled, before, recorded(&b)));
    }));
    s.b.reload().unwrap();
    assert_eq!(
        *seen.lock(),
        Some((true, false, true)),
        "published, not recorded by the reload, then recorded by the step"
    );
    let since = Some("2026-09-30T13:00:01.000Z".to_string());
    assert_eq!(s.since("c"), since);
    assert_eq!(s.since("d"), None);
}

/// Overdue counts scheduled instants, so a weekday schedule is not overdue over the
/// weekend (spec C21).
#[tokio::test]
async fn a_weekday_policy_is_not_overdue_over_the_weekend() {
    let s = setup_full(
        "2026-10-02T23:00:00Z",
        tempfile::tempdir().unwrap(),
        false,
        true,
    );
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(json!({"name": "w", "repository": "local", "schedule": "0 * * * 1-5", "timezone": "UTC"})),
    )
    .await;
    // the last success was on Friday 2 October at 23:00
    s.b()
        .policies
        .test_inner()
        .lock()
        .state
        .policies
        .entry("w".into())
        .or_default()
        .last_success = Some("2026-10-02T23:00:00.000Z".into());
    let check = |at: &str| {
        let policies: Vec<PolicyConfig> = s
            .b()
            .registry
            .policies
            .read()
            .values()
            .map(|e| e.config.clone())
            .collect();
        s.b().policies.check_overdue(&s.st, &policies, t(at));
        sparkles_runtime::notify::is_active(&s.st, "backup.overdue/w")
    };
    assert!(!check("2026-10-03T02:01:00Z"), "Saturday");
    assert!(
        !check("2026-10-05T00:30:00Z"),
        "one instant missed on Monday"
    );
    assert!(check("2026-10-05T01:30:00Z"), "two instants missed");
}

/// A run whose backups succeed but whose retention fails still notifies, and does not
/// clear the policy's condition (spec C21).
#[tokio::test]
async fn a_failed_retention_notifies() {
    let s = setup_full(
        "2026-09-30T12:00:00Z",
        tempfile::tempdir().unwrap(),
        false,
        true,
    );
    s.call(
        "POST",
        "/api/v1/server/backups/policies",
        Some(
            json!({"name": "p", "repository": "local", "schedule": "0 3 * * *",
                    "datasets": ["d*"], "retention": {"minCount": 1, "maxCount": 1}}),
        ),
    )
    .await;
    let run = |s: &T, at: &str| {
        s.clock.set(at);
        let task = start_run(&s.st, "p".into(), RunTrigger::Manual, None)
            .ok()
            .unwrap();
        s.wait(&task.id);
        s.runs("p").remove(0)
    };
    run(&s, "2026-09-30T12:00:00Z");
    *s.fake.delete_fails.lock() = true;
    let r = run(&s, "2026-09-30T13:00:00Z");
    assert_eq!(r.result, RunResult::Ok);
    assert!(r.retention.unwrap().error.is_some());
    assert!(sparkles_runtime::notify::is_active(
        &s.st,
        "backup.failed/p"
    ));
    *s.fake.delete_fails.lock() = false;
    run(&s, "2026-09-30T14:00:00Z");
    assert!(!sparkles_runtime::notify::is_active(
        &s.st,
        "backup.failed/p"
    ));
}
