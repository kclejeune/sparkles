//! Transfers of `partitioned` ranges to the server's segment tier (`serve
//! --segment-tier-config`, spec X17): the scheduler that starts a transfer task when a
//! dataset has a new generation, the status at `/api/v1/datasets/{ds}/tiering`, and the metrics.
//!
//! Authorization (the route table in `auth/routes.rs`): `GET /api/v1/datasets/{ds}/tiering` needs `read`
//! on `{ds}`. The state of the shared cache is in the answer to a server admin only.

use crate::auth::{Principal, ServerPerm};
use crate::http::{ApiResult, blocking, dataset};
use crate::state::{AppState, Dataset};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use parking_lot::Mutex;
use serde_json::{Value as J, json};
use sparkles::store::AutoCompactionOptions;
use sparkles::store::tier::{Moved, SegmentTier};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

type St = State<Arc<AppState>>;

/// The task kind of transfers.
pub const TASK: &str = "tier";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/datasets/{ds}/tiering", get(get_status))
}

/// The server's segment tier, and what it knows of each dataset's transfers.
#[derive(Default)]
pub struct Tiering {
    tier: Option<Arc<SegmentTier>>,
    max_running: usize,
    states: Mutex<HashMap<Key, DsState>>,
}

/// The ids of a dataset and of the branch. A rename changes neither, also not while a pass
/// or a transfer is running.
type Key = (uuid::Uuid, uuid::Uuid);

fn key_of(ds: &Dataset) -> Key {
    (ds.store.owner_dataset_id(), ds.store.branch_id())
}

/// What the scheduler knows of one dataset or branch.
#[derive(Default)]
struct DsState {
    /// the name when the scheduler last looked, for the metrics
    name: String,
    /// the running transfer
    task: Option<String>,
    /// the opening and the generation that have nothing left to move, so that a pass
    /// does not look at the files again
    settled: Option<(u64, String)>,
    failures: u32,
    backoff_until: Option<Instant>,
    deferred: Option<(&'static str, String)>,
    last: Option<J>,
    outcomes: BTreeMap<&'static str, u64>,
    ranges: u64,
    bytes: u64,
}

impl Tiering {
    /// Serve the persistent datasets over `tier`, with at most `max_running` transfers at
    /// once. Compactions leave their transfer to the scheduler from here on.
    pub fn new(tier: Arc<SegmentTier>, max_running: usize) -> Self {
        tier.defer_transfers();
        Tiering {
            tier: Some(tier),
            max_running: max_running.max(1),
            states: Default::default(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.tier.is_some()
    }

    /// Show the state of a renamed dataset and its branches under the new name.
    pub fn rename(&self, from: &str, to: &str) {
        for s in self.states.lock().values_mut() {
            if let Some(rest) = s.name.strip_prefix(from)
                && (rest.is_empty() || rest.starts_with('@'))
            {
                s.name = format!("{to}{rest}");
            }
        }
    }
}

/// Why a dataset with something to move does not move it now.
fn deferral(
    st: &AppState,
    ds: &Dataset,
    name: &str,
    running: usize,
) -> Option<(&'static str, String)> {
    let main = ds.branch.as_ref().and_then(|b| b.main.upgrade());
    let writable = |ds: &Dataset| ds.store.check_writable_role().is_ok();
    if !writable(ds) || main.is_some_and(|main| !writable(&main)) {
        return Some((
            "replica",
            "a replica keeps its ranges local until it is promoted".into(),
        ));
    }
    if let Some(t) = st.catalog.restoring_by(&ds.name) {
        return Some(("restore", format!("task {t} is restoring the dataset")));
    }
    // each of these is about to replace the generation the transfer would read
    for (kind, reason) in [
        (crate::compaction::TASK, "compaction"),
        ("load", "bulk-load"),
        ("backup-restore", "restore"),
    ] {
        if let Some(id) = st.active_task(kind, name) {
            return Some((reason, format!("a {kind} task ({id}) is running")));
        }
    }
    if running >= st.tiering.max_running {
        return Some((
            "running-limit",
            format!("{running} transfers are running (max_transfers)"),
        ));
    }
    if !st.task_queue.has_free_slot() {
        return Some(no_slot());
    }
    None
}

fn no_slot() -> (&'static str, String) {
    (
        "slots",
        "no task slot is free (--max-tasks); transfers do not queue".into(),
    )
}

/// One pass of the scheduler: start the transfers that have something to move and may run.
pub fn tick(st: &Arc<AppState>, now: Instant) {
    if !st.tiering.enabled() || st.read_only {
        return;
    }
    let datasets = st.datasets_and_branches();
    {
        let mut states = st.tiering.states.lock();
        let active: HashSet<String> = {
            let tasks = st.tasks.lock();
            let transfers = tasks.iter().filter(|t| t.kind == TASK && t.active());
            transfers.map(|t| t.id.clone()).collect()
        };
        for s in states.values_mut() {
            s.task = s.task.take().filter(|id| active.contains(id));
        }
        let known: HashSet<Key> = datasets.iter().map(|ds| key_of(ds)).collect();
        // a dataset that left the catalog counts for as long as its transfer runs
        states.retain(|key, s| s.task.is_some() || known.contains(key));
        let mut running = states.values().filter(|s| s.task.is_some()).count();
        for ds in &datasets {
            let key = key_of(ds);
            let name = ds.key();
            #[cfg(any(test, feature = "failpoints"))]
            st.lifecycle_hooks
                .run(crate::state::tests::HookPoint::TieringPass, &name);
            let s = states.entry(key).or_default();
            s.name.clone_from(&name);
            if s.task.is_some() {
                continue;
            }
            let generation = ds.store.snapshot().generation.name.clone();
            let current = (ds.open_id, generation);
            if s.settled.as_ref() == Some(&current) {
                s.deferred = None;
                continue;
            }
            if let Some(until) = s.backoff_until
                && until > now
            {
                s.deferred = Some((
                    "backoff",
                    format!(
                        "the last try did not finish; the next is in {} s",
                        (until - now).as_secs()
                    ),
                ));
                continue;
            }
            match ds.store.tier_status() {
                // A blocked generation stays blocked, and its successor is looked at anew.
                Ok(status) if status.pending_ranges == 0 => {
                    s.deferred = None;
                    if status.generation == current.1 {
                        s.settled = Some(current);
                        s.failures = 0;
                        s.backoff_until = None;
                    }
                    continue;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(target: "sparkles::tiering", "/{name}: {e}");
                    s.failures += 1;
                    s.backoff_until = Some(now + AutoCompactionOptions::retry_delay(s.failures));
                    continue;
                }
            }
            s.deferred = deferral(st, ds, &name, running);
            if s.deferred.is_none() {
                #[cfg(any(test, feature = "failpoints"))]
                st.lifecycle_hooks
                    .run(crate::state::tests::HookPoint::TieringAdmission, &name);
                // The task is listed before the lock is released. A restore reserves the
                // dataset first and then takes the lock in `cancel`, so it finds the task
                // unless the check above saw the reservation.
                let id = st.next_task_id();
                if start_transfer(st, &name, id.clone(), ds.clone()) {
                    running += 1;
                    s.task = Some(id);
                } else {
                    s.deferred = Some(no_slot());
                }
            }
        }
    }
}

/// Run [`tick`] once per second in a background thread.
pub fn spawn(st: Arc<AppState>) {
    if !st.tiering.enabled() {
        return;
    }
    if let Err(e) = crate::lifecycle::supervise(st, "segment-tier", |st| tick(st, Instant::now())) {
        tracing::error!("cannot start segment-tier: {e}");
    }
}

/// Start the transfer as task `id`, unless another task took the last slot since the pass
/// looked. The caller holds the states, which the end of the transfer waits for.
fn start_transfer(st: &Arc<AppState>, name: &str, id: String, ds: Arc<Dataset>) -> bool {
    let state = st.clone();
    let task = id.clone();
    let started = st.try_start_task(id, TASK, name, move |h| {
        let started = SystemTime::now();
        let t0 = Instant::now();
        let generation = ds.store.snapshot().generation.name.clone();
        // the ranges that moved before a failure stay moved
        let mut moved = Moved::default();
        let result = ds.store.tier_current_with(&h.control(), &mut moved);
        if let Err(e) = &result {
            tracing::warn!(target: "sparkles::tiering", "/{}: {e}", ds.key());
        }
        record(&state, &task, started, t0.elapsed(), &moved, &result);
        match result {
            Err(sparkles::Error::Conflict(_)) => Ok(format!(
                "superseded by a newer generation after {} ranges ({} bytes)",
                moved.ranges, moved.bytes
            )),
            Err(sparkles::Error::ReadReplica { .. } | sparkles::Error::Demoted) => Ok(format!(
                "stopped after {} ranges ({} bytes), since the dataset is no longer a primary",
                moved.ranges, moved.bytes
            )),
            result => {
                result?;
                Ok(format!(
                    "moved {} ranges ({} bytes) of {} in {:.2} s",
                    moved.ranges,
                    moved.bytes,
                    generation,
                    t0.elapsed().as_secs_f64()
                ))
            }
        }
    });
    started.is_some()
}

/// Keep what the transfer of `task` did, for the status and the metrics.
fn record(
    st: &AppState,
    task: &str,
    started: SystemTime,
    took: Duration,
    moved: &Moved,
    result: &sparkles::Result<()>,
) {
    let mut states = st.tiering.states.lock();
    let Some(s) = states
        .values_mut()
        .find(|s| s.task.as_deref() == Some(task))
    else {
        return;
    };
    s.task = None;
    s.ranges += moved.ranges;
    s.bytes += moved.bytes;
    let outcome = match result {
        Ok(_) => "done",
        Err(sparkles::Error::Cancelled) => "cancelled",
        // The scheduler looks at the new generation, or at the new role, on its next pass.
        Err(
            sparkles::Error::Conflict(_)
            | sparkles::Error::ReadReplica { .. }
            | sparkles::Error::Demoted,
        ) => "superseded",
        Err(_) => "failed",
    };
    *s.outcomes.entry(outcome).or_default() += 1;
    // A cancelled transfer waits like a failed one, or the next pass would start it again.
    if matches!(outcome, "failed" | "cancelled") {
        s.failures += u32::from(outcome == "failed");
        s.backoff_until =
            Some(Instant::now() + AutoCompactionOptions::retry_delay(s.failures.max(1)));
    } else {
        s.failures = 0;
        s.backoff_until = None;
    }
    let ms = |t: SystemTime| {
        t.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    };
    let mut last = json!({
        "startedAt": sparkles::commit::rfc3339_ms(ms(started)),
        "finishedAt": sparkles::commit::rfc3339_ms(ms(SystemTime::now())),
        "seconds": took.as_secs_f64(),
        "outcome": outcome,
        "ranges": moved.ranges,
        "bytes": moved.bytes,
    });
    if let Err(e) = result {
        last["error"] = e.public_message().into();
    }
    s.last = Some(last);
}

/// Cancel the running transfers of dataset `name` and its branches (an in-place restore
/// needs the dataset to itself). A caller that has reserved the dataset gets no transfer
/// after this.
#[cfg_attr(not(any(test, feature = "backup")), allow(dead_code))]
pub fn cancel(st: &AppState, name: &str) {
    let running: Vec<String> = {
        let states = st.tiering.states.lock();
        let of_name = states
            .values()
            .filter(|s| s.name.split('@').next() == Some(name));
        of_name.filter_map(|s| s.task.clone()).collect()
    };
    for id in running {
        let _ = st.cancel_task(&id);
    }
}

/// `TieringStatus` of a dataset. It reads local files and never contacts the backend.
pub fn status_json(st: &AppState, ds: &Dataset, admin: bool) -> sparkles::Result<J> {
    let Some(tier) = &st.tiering.tier else {
        return Ok(json!({
            "dataset": ds.name,
            "configured": false,
            "state": "off",
            "tieredRanges": 0,
            "tieredBytes": 0,
            "pendingRanges": 0,
            "pendingBytes": 0,
            "oversizedRanges": 0,
            "oversizedBytes": 0,
            "failures": 0,
        }));
    };
    let status = ds.store.tier_status()?;
    let mut j = {
        let states = st.tiering.states.lock();
        let s = states.get(&key_of(ds));
        let running = s.is_some_and(|s| s.task.is_some());
        let deferred = s.and_then(|s| s.deferred.clone()).or_else(|| {
            st.read_only.then(|| {
                (
                    "read-only",
                    "a read-only server moves no ranges".to_string(),
                )
            })
        });
        let state = if status.blocker.is_some() {
            "blocked"
        } else if running {
            "running"
        } else if status.pending_ranges == 0 {
            "idle"
        } else if deferred.is_some() {
            "deferred"
        } else {
            "pending"
        };
        let mut j = json!({
            "dataset": ds.name,
            "configured": true,
            "state": state,
            "generation": status.generation,
            "tieredRanges": status.tiered_ranges,
            "tieredBytes": status.tiered_bytes,
            "pendingRanges": status.pending_ranges,
            "pendingBytes": status.pending_bytes,
            "oversizedRanges": status.oversized_ranges,
            "oversizedBytes": status.oversized_bytes,
            "failures": s.map_or(0, |s| s.failures),
        });
        if let Some(blocker) = status.blocker {
            j["blocker"] = blocker.as_str().into();
        }
        if state == "deferred"
            && let Some((reason, detail)) = deferred
        {
            j["deferred"] = reason.into();
            j["deferredDetail"] = detail.into();
        }
        if let Some(id) = s.and_then(|s| s.task.as_ref()) {
            j["task"] = id.clone().into();
        }
        if let Some(last) = s.and_then(|s| s.last.clone()) {
            j["last"] = last;
        }
        j
    };
    if admin {
        let c = tier.status()?;
        j["cache"] = json!({
            "backend": c.backend.to_string(),
            "capacityBytes": c.capacity_bytes,
            "usedBytes": c.used_bytes,
            "reservedBytes": c.reserved_bytes,
            "files": c.files,
            "fills": c.fills,
            "cancelled": c.cancelled,
            "failed": c.failed,
        });
    }
    Ok(j)
}

async fn get_status(
    State(st): St,
    Path(name): Path<String>,
    p: Option<Extension<Principal>>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let admin = p.is_none_or(|Extension(p)| p.has(ServerPerm::ServerAdmin));
    blocking(move || Ok(Json(status_json(&st, &ds, admin)?))).await
}

/// The tiering metrics (Prometheus text), absent on a server without a segment tier.
pub fn metrics(st: &AppState, out: &mut String) {
    let Some(tier) = &st.tiering.tier else {
        return;
    };
    let label = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    let family = |o: &mut String, name: &str, kind: &str, help: &str| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
    };
    #[derive(Default)]
    struct Agg {
        outcomes: BTreeMap<&'static str, u64>,
        bytes: u64,
    }
    let mut all: BTreeMap<String, Agg> = BTreeMap::new();
    for s in st.tiering.states.lock().values() {
        let ds_name = s.name.split_once('@').map_or(s.name.as_str(), |(ds, _)| ds);
        let a = all
            .entry(st.metrics.existing_dataset_label(ds_name))
            .or_default();
        for (k, n) in &s.outcomes {
            *a.outcomes.entry(k).or_default() += n;
        }
        a.bytes += s.bytes;
    }
    family(
        out,
        "sparkles_segment_transfers_total",
        "counter",
        "Transfers of index ranges to the segment tier by outcome (done, superseded, cancelled, failed).",
    );
    for (ds, a) in &all {
        for (outcome, n) in &a.outcomes {
            let _ = writeln!(
                out,
                "sparkles_segment_transfers_total{{dataset=\"{}\",outcome=\"{outcome}\"}} {n}",
                label(ds)
            );
        }
    }
    family(
        out,
        "sparkles_segment_transferred_bytes_total",
        "counter",
        "Bytes of index ranges moved to the segment tier.",
    );
    for (ds, a) in &all {
        let _ = writeln!(
            out,
            "sparkles_segment_transferred_bytes_total{{dataset=\"{}\"}} {}",
            label(ds),
            a.bytes
        );
    }
    let Ok(c) = tier.status() else {
        return;
    };
    for (name, help, value) in [
        (
            "sparkles_segment_cache_capacity_bytes",
            "The most the segment cache may hold.",
            c.capacity_bytes,
        ),
        (
            "sparkles_segment_cache_bytes",
            "Bytes of the ranges in the segment cache.",
            c.used_bytes,
        ),
    ] {
        family(out, name, "gauge", help);
        let _ = writeln!(out, "{name} {value}");
    }
    family(
        out,
        "sparkles_segment_cache_fills_total",
        "counter",
        "Downloads of cold ranges into the segment cache, begun or finished.",
    );
    let _ = writeln!(out, "sparkles_segment_cache_fills_total {}", c.fills);
    family(
        out,
        "sparkles_segment_cache_fill_errors_total",
        "counter",
        "Downloads of cold ranges that did not finish, by reason (cancelled, failed).",
    );
    for (reason, n) in [("cancelled", c.cancelled), ("failed", c.failed)] {
        let _ = writeln!(
            out,
            "sparkles_segment_cache_fill_errors_total{{reason=\"{reason}\"}} {n}"
        );
    }
}
