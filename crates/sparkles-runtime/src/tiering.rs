//! Transfers of `partitioned` ranges to the server's segment tier (`serve
//! --segment-tier-config`, spec X17): the scheduler that starts a transfer task when a
//! dataset has a new generation, the status at `/$/tiering/{ds}`, and the metrics.
//!
//! Authorization (the route table in `auth/routes.rs`): `GET /$/tiering/{ds}` needs `read`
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
use sparkles::store::tier::{SegmentTier, TierStatus};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

type St = State<Arc<AppState>>;

/// The task kind of transfers.
pub const TASK: &str = "tier";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/$/tiering/{ds}", get(get_status))
}

/// The server's segment tier, and what it knows of each dataset's transfers.
#[derive(Default)]
pub struct Tiering {
    tier: Option<Arc<SegmentTier>>,
    max_running: usize,
    states: Mutex<HashMap<String, DsState>>,
}

/// What the scheduler knows of one dataset or branch.
#[derive(Default)]
struct DsState {
    /// the running transfer, with an empty id until its task exists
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

    /// Carry the state of a renamed dataset and its branches over to the new name.
    pub fn rename(&self, from: &str, to: &str) {
        let mut states = self.states.lock();
        let keys: Vec<String> = states
            .keys()
            .filter(|k| {
                k.strip_prefix(from)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('@'))
            })
            .cloned()
            .collect();
        for k in keys {
            let s = states.remove(&k).expect("listed");
            states.insert(format!("{to}{}", &k[from.len()..]), s);
        }
    }
}

/// Why a dataset with something to move does not move it now.
fn deferral(st: &AppState, ds: &Dataset, running: usize) -> Option<(&'static str, String)> {
    if ds.store.check_writable_role().is_err() {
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
        if let Some(id) = st.active_task(kind, &ds.key()) {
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
        return Some((
            "slots",
            "no task slot is free (--max-tasks); transfers do not queue".into(),
        ));
    }
    None
}

/// One pass of the scheduler: start the transfers that have something to move and may run.
pub fn tick(st: &Arc<AppState>, now: Instant) {
    if !st.tiering.enabled() || st.read_only {
        return;
    }
    let datasets = st.datasets_and_branches();
    let mut start = Vec::new();
    {
        let mut states = st.tiering.states.lock();
        states.retain(|n, _| datasets.iter().any(|d| &d.key() == n));
        let mut running = 0;
        for ds in &datasets {
            let s = states.entry(ds.key()).or_default();
            if let Some(id) = &s.task
                && !st.tasks.lock().iter().any(|t| &t.id == id && t.active())
            {
                s.task = None;
            }
            running += usize::from(s.task.is_some());
        }
        for ds in &datasets {
            let s = states.get_mut(&ds.key()).expect("added above");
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
                    tracing::warn!(target: "sparkles::tiering", "/{}: {e}", ds.key());
                    s.failures += 1;
                    s.backoff_until = Some(now + AutoCompactionOptions::retry_delay(s.failures));
                    continue;
                }
            }
            s.deferred = deferral(st, ds, running);
            if s.deferred.is_none() {
                running += 1;
                // listed before the task starts, so the next pass sees it
                s.task = Some(String::new());
                start.push(ds.clone());
            }
        }
    }
    for ds in start {
        start_transfer(st, ds);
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

fn start_transfer(st: &Arc<AppState>, ds: Arc<Dataset>) {
    let name = ds.key();
    let id = st.next_task_id();
    st.tiering
        .states
        .lock()
        .entry(name.clone())
        .or_default()
        .task = Some(id.clone());
    let state = st.clone();
    st.start_task_opts(id, TASK, &name, None, true, move |h| {
        let started = SystemTime::now();
        let t0 = Instant::now();
        let before = ds.store.tier_status()?;
        let result = ds.store.tier_current_with(&h.control());
        // the ranges that moved before a failure stay moved
        let after = ds.store.tier_status().unwrap_or_else(|_| before.clone());
        let moved = Moved::between(&before, &after, result.as_ref().ok().copied());
        if let Err(e) = &result {
            tracing::warn!(target: "sparkles::tiering", "/{}: {e}", ds.key());
        }
        record(&state, &ds.key(), started, t0.elapsed(), &moved, &result);
        match result {
            Err(sparkles::Error::Conflict(_)) => Ok(format!(
                "superseded by a newer generation after {} ranges",
                moved.ranges
            )),
            result => {
                result?;
                Ok(format!(
                    "moved {} ranges ({} bytes) of {} in {:.2} s",
                    moved.ranges,
                    moved.bytes,
                    before.generation,
                    t0.elapsed().as_secs_f64()
                ))
            }
        }
    });
}

/// What one transfer moved.
#[derive(Default)]
struct Moved {
    ranges: u64,
    bytes: u64,
}

impl Moved {
    fn between(before: &TierStatus, after: &TierStatus, count: Option<usize>) -> Self {
        if before.generation == after.generation {
            return Moved {
                ranges: before.pending_ranges.saturating_sub(after.pending_ranges),
                bytes: before.pending_bytes.saturating_sub(after.pending_bytes),
            };
        }
        // the old generation is gone, and a complete transfer moved all it had
        match count {
            Some(n) => Moved {
                ranges: n as u64,
                bytes: before.pending_bytes,
            },
            None => Moved::default(),
        }
    }
}

/// Keep what a transfer did, for the status and the metrics.
fn record(
    st: &AppState,
    name: &str,
    started: SystemTime,
    took: Duration,
    moved: &Moved,
    result: &sparkles::Result<usize>,
) {
    let mut states = st.tiering.states.lock();
    let s = states.entry(name.to_string()).or_default();
    s.task = None;
    s.ranges += moved.ranges;
    s.bytes += moved.bytes;
    let outcome = match result {
        Ok(_) => "done",
        Err(sparkles::Error::Cancelled) => "cancelled",
        Err(sparkles::Error::Conflict(_)) => "superseded",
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

/// Cancel the running transfer of `name`, if there is one (an in-place restore needs the
/// dataset to itself).
#[cfg_attr(not(any(test, feature = "backup")), allow(dead_code))]
pub fn cancel(st: &AppState, name: &str) {
    if let Some(id) = st.active_task(TASK, name) {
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
            "failures": 0,
        }));
    };
    let status = ds.store.tier_status()?;
    let mut j = {
        let states = st.tiering.states.lock();
        let s = states.get(&ds.key());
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
        if let Some(id) = s.and_then(|s| s.task.as_ref())
            && !id.is_empty()
        {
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
    for (name, s) in st.tiering.states.lock().iter() {
        let ds_name = name.split_once('@').map_or(name.as_str(), |(ds, _)| ds);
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
