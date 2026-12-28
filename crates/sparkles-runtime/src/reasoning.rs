//! The reasoning status as the server shows it, the reasoning task, automatic
//! re-materialization and inconsistency diagnostics.
//!
//! The library's [`sparkles::handles::Reasoning`] materializes, keeps the record and
//! computes the freshness of the inferences (see [`sparkles::reasoning::freshness`]).
//! This module renders the status, runs a materialization as a task, and schedules the
//! automatic re-runs.

use crate::state::{AppState, Dataset, ReasoningInfo};
use axum::http::HeaderValue;
use parking_lot::Mutex;
use serde_json::{Value as J, json};
pub use sparkles::reasoning::{ReasoningStatus, freshness};
#[cfg(feature = "reasoning")]
pub use sparkles::reasoning::{
    incremental_since, record_inputs, recorded, recorded_request, run_text,
};
use sparkles::store::Store;
use std::collections::HashMap;
#[cfg(feature = "reasoning")]
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Response header on reads that include stale (or unknown-freshness) inferences.
pub const SPARKLES_INFERENCES: &str = "sparkles-inferences";

/// `DatasetInfo.reasoning`: the recorded summary plus freshness at the head.
pub fn info_json(ds: &Dataset) -> J {
    let Some(s) = ds.dataset.reasoning().status() else {
        return J::Null;
    };
    let (info, f) = (&s.record, &s.freshness);
    let mut j = json!({
        "profile": info.profile,
        "storage": info.storage.as_deref().unwrap_or("graph"),
        "equality":info.equality.as_deref().unwrap_or(if info.storage.is_some() {"representatives"} else {"rules"}),
        "inferred": info.inferred,
        "at": info.at,
        "commit": info.commit,
        "stale": f.stale,
        "commitsSince": f.commits_since,
    });
    if let Some(req) = &info.requested_profile {
        j["requestedProfile"] = req.clone().into();
    }
    if let Some(res) = &info.resolved_profile {
        j["resolvedProfile"] = res.clone().into();
    }
    j
}

/// The full `ReasoningStatus`, or `null`.
pub fn status_json(st: &AppState, ds: &Dataset) -> J {
    let Some(s) = ds.dataset.reasoning().status() else {
        return J::Null;
    };
    let auto = auto_json(st, &ds.name, &s.record);
    let mut result = status_render(&s, auto);
    let snap = ds.store.snapshot();
    if Some(snap.commit) == s.record.commit
        && let Some(layer) = snap.derived_layer()
    {
        result["layer"] = json!({"quads":layer.len(),"canonicalRows":layer.canonical_len()});
        result["sameAs"] = json!({"classes":layer.class_sizes().count(),"members":layer.class_sizes().sum::<usize>(),"largest":layer.class_sizes().max().unwrap_or(0)});
    }
    result
}

/// `ReasoningStatus.auto`: the effective setting, where it comes from, and the next
/// planned run.
pub fn auto_json(st: &AppState, name: &str, info: &ReasoningInfo) -> J {
    let source = if info.auto.is_some() {
        "dataset"
    } else {
        "server"
    };
    let Some(t) = auto_timing(st, info) else {
        return json!({ "enabled": false, "source": source });
    };
    let mut auto = json!({
        "enabled": true,
        "source": source,
        "debounceSeconds": t.debounce.as_secs_f64(),
        "maxDelaySeconds": t.max_delay.as_secs_f64(),
    });
    if let Some(ceiling) = info
        .auto
        .as_ref()
        .and_then(|a| a.promotion_ceiling.as_ref())
    {
        auto["promotionCeiling"] = ceiling.clone().into();
    }
    if let Some(at) = st.auto_reason.as_ref().and_then(|a| a.scheduled(name, t)) {
        auto["scheduledAt"] = at.into();
    }
    auto
}

/// `ReasoningStatus` of a recorded status at the store's head.
#[cfg_attr(not(feature = "reasoning"), allow(dead_code))]
pub fn status_value(info: &ReasoningInfo, store: &Store, auto: J) -> J {
    status_render(&ReasoningStatus::of(info.clone(), store), auto)
}

/// `ReasoningStatus` of the library's status, with the server's `auto`.
fn status_render(s: &ReasoningStatus, auto: J) -> J {
    let (info, f, head) = (&s.record, s.freshness.clone(), s.head);
    let mut j = json!({
        "profile": info.profile,
        "storage": info.storage.as_deref().unwrap_or("graph"),
        "equality":info.equality.as_deref().unwrap_or(if info.storage.is_some() {"representatives"} else {"rules"}),
        "inferred": info.inferred,
        "at": info.at,
        "commit": info.commit,
        "head": head,
        "stale": f.stale,
        "commitsSince": f.commits_since,
        "auto": auto,
        "warnings": info.warnings,
    });
    if let Some(req) = &info.requested_profile {
        j["requestedProfile"] = req.clone().into();
    }
    if let Some(res) = &info.resolved_profile {
        j["resolvedProfile"] = res.clone().into();
    }
    if let Some(ver) = info.router_version {
        j["routerVersion"] = ver.into();
    }
    if !info.route_reasons.is_empty() {
        j["routeReasons"] = info.route_reasons.clone().into();
    }
    if let Some(sc) = info.source_commit {
        j["sourceCommit"] = sc.into();
    }
    if let Some(d) = &info.program_digest {
        j["programDigest"] = d.clone().into();
    }
    if let Some(n) = info.outside_rl_axioms {
        j["outsideRlAxioms"] = n.into();
    }
    if let Some(c) = &info.promotion_ceiling {
        j["promotionCeiling"] = c.clone().into();
    }
    if let Some(r) = f.reason {
        j["staleReason"] = r.into();
    }
    if let Some(run) = &info.run {
        j["run"] = serde_json::to_value(run).unwrap_or(J::Null);
    }
    if !info.vocabularies.is_empty() {
        j["vocabularies"] = info.vocabularies.clone().into();
    }
    if info.geo_default_geometry {
        j["geoDefaultGeometry"] = true.into();
    }
    if let Some(i) = &info.inputs {
        j["inputs"] = i.clone();
    }
    if let Some(g) = &info.input_graphs {
        j["inputGraphs"] = g.clone().into();
    }
    if let Some(g) = &info.watched_graphs {
        j["watchedGraphs"] = g.clone().into();
    }
    if !info.imports.is_empty() {
        j["imports"] = info.imports.clone().into();
    }
    if !info.fetched_imports.is_empty() {
        j["fetchedImports"] = info.fetched_imports.clone().into();
    }
    j
}

/// The profile with its extras: `rdfs + geosparql + default geometries`.
fn profile_text(info: &ReasoningInfo) -> String {
    let mut s = info.profile.clone();
    for v in &info.vocabularies {
        s.push_str(" + ");
        s.push_str(v);
    }
    if info.geo_default_geometry {
        s.push_str(" + default geometries");
    }
    s
}

/// "up to date", noting the later commits that left the input graphs unchanged.
pub fn up_to_date(commits_since: Option<u64>) -> String {
    match commits_since {
        Some(n) if n > 0 => format!(
            "up to date; {n} later commit{} left the input graphs unchanged",
            if n == 1 { "" } else { "s" }
        ),
        _ => "up to date".to_string(),
    }
}

/// One line for the CLI: `owl-rl, 1234 inferred at commit 40 (STALE: 3 commits since)`.
pub fn status_line(info: &ReasoningInfo, store: &Store) -> String {
    let f = freshness(info, store, store.head_commit().seq);
    let at = match info.commit {
        Some(c) => format!("at commit {c}"),
        None => format!("at {}", info.at),
    };
    let state = match (f.stale, f.commits_since) {
        (Some(false), n) => up_to_date(n),
        (Some(true), Some(n)) => {
            format!("STALE: {n} commit{} since", if n == 1 { "" } else { "s" })
        }
        (Some(true), None) => format!("STALE: {}", f.reason.unwrap_or_default()),
        (None, _) => format!("freshness unknown: {}", f.reason.unwrap_or_default()),
    };
    format!(
        "{}, {} inferred {at} ({state})",
        profile_text(info),
        info.inferred
    )
}

/// The `Sparkles-Inferences` header for a read of commit `seq` that included the
/// inferred graph; `None` when the inferences are fresh.
pub fn inferences_header(ds: &Dataset, seq: u64) -> Option<HeaderValue> {
    let f = ds.dataset.reasoning().freshness_at(seq)?;
    let v = match (f.stale, f.commits_since) {
        (Some(false), _) => return None,
        (Some(true), Some(n)) => format!("stale; commits-since={n}"),
        (Some(true), None) => "stale".to_string(),
        (None, _) => "unknown".to_string(),
    };
    HeaderValue::from_str(&v).ok()
}

/// `serve --query-reasoning NAME=PROFILE` (spec F17 §2.2): the dataset's query-time
/// profile, `rdfs`, `rdfs-simple`, `owl-rl` or `rules:FILE` with a Jena rules file. A
/// setting the dataset already has keeps its other members.
pub fn configure_query(st: &AppState, spec: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let (name, profile) = spec
        .split_once('=')
        .with_context(|| format!("--query-reasoning {spec}: expected NAME=PROFILE"))?;
    let ds = st
        .datasets()
        .get(name)
        .cloned()
        .with_context(|| format!("--query-reasoning {spec}: no dataset /{name}"))?;
    let mut setting = ds.dataset.query_reasoning().unwrap_or_default();
    match profile.strip_prefix("rules:") {
        Some(file) => {
            setting.profile = Some("rules".to_string());
            setting.rules = Some(
                std::fs::read_to_string(file)
                    .with_context(|| format!("--query-reasoning {spec}: reading {file}"))?,
            );
        }
        None => {
            setting.profile = Some(profile.to_string());
            setting.rules = None;
        }
    }
    setting
        .validate()
        .with_context(|| format!("--query-reasoning {spec}"))?;
    anyhow::ensure!(
        st.settings
            .write_query_reasoning(st, &ds, Some(setting), "serve --query-reasoning")?,
        "--query-reasoning: the settings file locks queryReasoning for /{name}"
    );
    Ok(())
}

// ---------------------------------------------------------------- running ------

/// What started a reasoning run.
#[cfg(feature = "reasoning")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// `POST /api/v1/datasets/{ds}/reasoning`
    Request,
    /// the automatic run loop; a superseded run stops as soon as a write transaction
    /// waits for the writer lock it holds
    Auto { superseded_by_writes: bool },
}

/// Start a `reason` task: the library's materialization
/// ([`sparkles::handles::Reasoning::run_with`]) with the task's cancellation and
/// progress, then the registry saved. The task can be cancelled.
///
/// With `incremental`, the run updates the recorded materialization when it can, with
/// the closure the dataset keeps in memory or, after a restart, the one saved with it.
/// The run reads the graphs of `inputs`. With imports fetched, it first loads the
/// missing ones under the server's `LOAD` rules, and with `refresh` loads again those
/// that earlier runs fetched. `max_inferred` is a request's limit of inferred triples,
/// which the server's (`serve --reason-max-inferred`) bounds.
#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
pub fn start_reason(
    st: &Arc<AppState>,
    ds: Arc<Dataset>,
    profile: sparkles_reasoner::Profile,
    extras: sparkles_reasoner::Extras,
    inputs: sparkles_reasoner::Inputs,
    trigger: Trigger,
    incremental: bool,
    refresh: bool,
    threads: Option<usize>,
    max_inferred: Option<usize>,
) -> crate::state::Task {
    start_reason_request(
        st,
        ds,
        sparkles_reasoner::ProfileRequest::Explicit(profile),
        None,
        extras,
        inputs,
        trigger,
        incremental,
        refresh,
        threads,
        max_inferred,
    )
}

/// [`start_reason`] for a [`ProfileRequest`] (`Auto` or explicit [`Profile`]) and optional
/// promotion ceiling.
#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
pub fn start_reason_request(
    st: &Arc<AppState>,
    ds: Arc<Dataset>,
    profile_request: sparkles_reasoner::ProfileRequest,
    promotion_ceiling: Option<sparkles_reasoner::Profile>,
    extras: sparkles_reasoner::Extras,
    inputs: sparkles_reasoner::Inputs,
    trigger: Trigger,
    incremental: bool,
    refresh: bool,
    threads: Option<usize>,
    max_inferred: Option<usize>,
) -> crate::state::Task {
    let revision = ds.dataset.query_config_revision();
    start_checked(
        st,
        ds,
        profile_request,
        promotion_ceiling,
        extras,
        inputs,
        trigger,
        incremental,
        refresh,
        threads,
        max_inferred,
        Default::default(),
        revision,
        None,
    )
}

#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn start_checked(
    st: &Arc<AppState>,
    ds: Arc<Dataset>,
    profile_request: sparkles_reasoner::ProfileRequest,
    promotion_ceiling: Option<sparkles_reasoner::Profile>,
    extras: sparkles_reasoner::Extras,
    inputs: sparkles_reasoner::Inputs,
    trigger: Trigger,
    incremental: bool,
    refresh: bool,
    threads: Option<usize>,
    max_inferred: Option<usize>,
    storage: sparkles_reasoner::Storage,
    revision: u64,
    principal: Option<crate::auth::Principal>,
) -> crate::state::Task {
    let st2 = st.clone();
    let name = ds.name.clone();
    let epoch = st.access_epoch();
    let auto = matches!(trigger, Trigger::Auto { .. });
    let yields = trigger
        == Trigger::Auto {
            superseded_by_writes: true,
        };
    let prefix = if auto { "auto: " } else { "" };
    let fallback_profile = profile_request
        .explicit()
        .cloned()
        .unwrap_or(sparkles_reasoner::Profile::Rdfs);
    let scope = crate::state::BranchScope::of(&ds);
    st.start_task_on(
        st.next_task_id(),
        "reason",
        &name,
        scope,
        None,
        true,
        move |h| {
            let task = h.control();
            let progress = task.progress.clone();
            let ctl = sparkles::task::Control {
                progress: sparkles::task::Progress::new(move |p, msg: &str| {
                    progress.report(p, &format!("{prefix}{msg}"))
                }),
                ..task.clone()
            };
            let req = sparkles::reasoning::ReasonRequest {
                storage,
                profile: fallback_profile,
                profile_request: Some(profile_request),
                promotion_ceiling,
                persist_promotion_ceiling: !auto,
                extras,
                inputs,
                incremental,
                refresh_imports: refresh,
                yield_to_writers: yields,
                // the rules of the server's LOAD
                load: sparkles::sparql::QueryOptions {
                    outbound: st2.outbound.clone(),
                    file_loads: st2.file_loads.clone(),
                    ..Default::default()
                },
                threads,
                max_memory: None,
                max_inferred: Some(
                    max_inferred
                        .map_or(st2.reason_max_inferred, |n| n.min(st2.reason_max_inferred)),
                ),
            };
            ds.closure.set_max_triples(st2.reason_cache_triples);
            let current = {
                let st2 = st2.clone();
                let ds = ds.clone();
                move || {
                    st2.access_epoch() == epoch
                        && principal.as_ref().is_none_or(|p| st2.access_current(p))
                        && !ds.offline.load(std::sync::atomic::Ordering::Acquire)
                        && ds.dataset.query_config_revision() == revision
                        && st2.opening_current(&ds)
                }
            };
            #[cfg(not(feature = "auth"))]
            let supported = false;
            #[cfg(feature = "auth")]
            let supported = st2
                .auth
                .as_ref()
                .is_some_and(|auth| auth.policy().requires_witnesses(&ds.name));
            let outcome = match sparkles::reasoning::run::run_guarded_with_support(
                &ds.dataset,
                &req,
                &ctl,
                current,
                supported,
            ) {
                Ok(o) => o,
                Err(sparkles::Error::Component(c))
                    if c.code == sparkles::reasoning::run::SUPERSEDED =>
                {
                    return Err(anyhow::Error::new(sparkles::Error::Cancelled)
                        .context("auto: superseded by a write"));
                }
                Err(sparkles::Error::Cancelled) => {
                    return Err(anyhow::Error::new(sparkles::Error::Cancelled)
                        .context("reasoning cancelled"));
                }
                Err(e) => {
                    // the limit's code and value, for clients that read the task
                    if let sparkles::Error::Component(c) = &e
                        && c.code == sparkles::reasoning::run::INFERRED_LIMIT
                    {
                        h.set_detail(serde_json::json!({
                            "code": c.code,
                            "maxInferred": req.max_inferred,
                        }));
                    }
                    let e = match rejection_text(&e) {
                        Some(text) => crate::state::TaskFailure::error(format!("{prefix}{text}")),
                        None if auto && !e.is_internal() => {
                            crate::state::TaskFailure::error(format!("auto: reasoning failed: {e}"))
                        }
                        None if auto => anyhow::Error::new(e).context("auto: reasoning failed"),
                        None => e.into(),
                    };
                    return Err(e);
                }
            };
            st2.save_registry()?;
            let report = &outcome.report;
            let mut detail =
                serde_json::to_value(sparkles::reasoning::run_info(report)).unwrap_or(J::Null);
            detail["writerHoldNanos"] = outcome.writer_hold_ns.into();
            detail["inferred"] = report.inferred.into();
            detail["millis"] = report.millis.into();
            detail["iterations"] = report.iterations.into();
            h.set_detail(detail);
            Ok(format!(
                "{prefix}{} inferred triples in {} ms ({}){}",
                report.inferred,
                report.millis,
                run_text(report),
                if report.warnings.is_empty() {
                    String::new()
                } else {
                    format!("; warnings: {}", report.warnings.join("; "))
                }
            ))
        },
    )
}

/// The task error of a materialization rejected by write-time validation:
/// `inferences rejected by SHACL validation: 2 blocking results (first: <shape> at <node>)`
/// (ShEx: `… 2 nonconformant associations …`).
#[cfg(feature = "reasoning")]
pub fn rejection_text(e: &sparkles::Error) -> Option<String> {
    let sparkles::Error::Rejected(r) = e else {
        return None;
    };
    let s = &r.summary;
    let (lang, what) = match s.language {
        sparkles::guard::GuardLanguage::Shacl => ("SHACL", "blocking result"),
        sparkles::guard::GuardLanguage::Shex => ("ShEx", "nonconformant association"),
        sparkles::guard::GuardLanguage::Combined => ("SHACL and ShEx", "blocking result"),
    };
    Some(match &s.shapes_error {
        Some(err) => {
            format!(
                "inferences rejected by {lang} validation: the {} cannot be read ({err})",
                if lang == "ShEx" {
                    "schema"
                } else {
                    "shapes graph"
                }
            )
        }
        None => format!(
            "inferences rejected by {lang} validation: {} {what}{}{}",
            s.blocking,
            if s.blocking == 1 { "" } else { "s" },
            crate::obs::first_result(s)
                .map(|(shape, node)| format!(" (first: {shape} at {node})"))
                .unwrap_or_default()
        ),
    })
}

#[cfg(feature = "reasoning")]
fn reason_running(st: &AppState, name: &str) -> bool {
    st.tasks
        .lock()
        .iter()
        .any(|t| t.kind == "reason" && t.dataset == name && t.active())
}

// -------------------------------------------------------------- auto mode ------

/// Automatic re-materialization: stale inferences are re-materialized once the head has
/// not changed for the debounce, or the maximum delay after they became stale when
/// writes never pause that long. `serve --auto-reason SECS [--auto-reason-max-delay
/// SECS]` sets the server-wide timing; a dataset's own setting (`PUT
/// /api/v1/datasets/{ds}/settings/reason-auto`) takes precedence over it.
pub struct AutoReason {
    /// the server-wide setting; `None` runs only datasets that enable it themselves
    pub server: Option<AutoTiming>,
    pending: Mutex<HashMap<String, Pending>>,
    #[cfg(feature = "reasoning")]
    work: Work,
}

/// When automatic runs start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoTiming {
    pub debounce: Duration,
    pub max_delay: Duration,
}

/// The debounce of a dataset that enables automatic runs without one, on a server
/// without `--auto-reason`.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_secs(5);

/// The automatic run timing that applies to a dataset, if automatic runs are on for it:
/// its own setting, else the server's. Never on a read-only server, or without the
/// automatic run loop.
pub fn auto_timing(st: &AppState, info: &ReasoningInfo) -> Option<AutoTiming> {
    if st.read_only {
        return None;
    }
    let auto = st.auto_reason.as_ref()?;
    let Some(own) = &info.auto else {
        return auto.server;
    };
    if !own.enabled {
        return None;
    }
    let secs = |s: Option<f64>| s.map(Duration::from_secs_f64);
    let debounce = secs(own.debounce_seconds)
        .or(auto.server.map(|t| t.debounce))
        .unwrap_or(DEFAULT_DEBOUNCE);
    let max_delay = match (secs(own.max_delay_seconds), auto.server) {
        (Some(m), _) => m,
        // the server's maximum delay goes with the server's debounce
        (None, Some(s)) if own.debounce_seconds.is_none() => s.max_delay,
        (None, _) => debounce * 12,
    };
    Some(AutoTiming {
        debounce,
        max_delay,
    })
}

#[cfg(feature = "reasoning")]
#[derive(Default)]
struct Work {
    dirty: Mutex<std::collections::HashSet<String>>,
    ready: tokio::sync::Notify,
    scans: std::sync::atomic::AtomicU64,
    checks: std::sync::atomic::AtomicU64,
}

struct Pending {
    open_id: u64,
    #[cfg(feature = "reasoning")]
    conflicts: u8,
    head: u64,
    /// when `head` last changed
    changed: Instant,
    /// when the current stale period (or the last automatic run) started
    since: Instant,
    /// the automatic run started, and the head it started at
    task: Option<(String, u64)>,
    /// an automatic run failed at this head: wait for the next change
    failed: Option<u64>,
}

impl AutoReason {
    #[cfg(feature = "reasoning")]
    pub fn wake(&self, name: &str) {
        if self.work.dirty.lock().insert(name.to_owned()) {
            self.work.ready.notify_one();
        }
    }

    /// Full catalog passes and individual dataset freshness checks.
    #[cfg(feature = "reasoning")]
    pub fn work_counts(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.work.scans.load(Relaxed),
            self.work.checks.load(Relaxed),
        )
    }

    /// The server-wide setting of `--auto-reason`.
    pub fn new(debounce: Duration, max_delay: Option<Duration>) -> AutoReason {
        AutoReason {
            server: Some(AutoTiming {
                debounce,
                max_delay: max_delay.unwrap_or(debounce * 12),
            }),
            pending: Mutex::new(HashMap::new()),
            #[cfg(feature = "reasoning")]
            work: Work::default(),
        }
    }

    /// No server-wide setting: only datasets that enable automatic runs get them.
    pub fn per_dataset() -> AutoReason {
        AutoReason {
            server: None,
            pending: Mutex::new(HashMap::new()),
            #[cfg(feature = "reasoning")]
            work: Work::default(),
        }
    }

    /// Keep a renamed dataset's stale period, so its planned run is not put off.
    pub fn rename(&self, from: &str, to: &str) {
        let mut p = self.pending.lock();
        #[cfg(feature = "reasoning")]
        self.wake(to);
        if let Some(mut pending) = p.remove(from) {
            pending.open_id = 0;
            p.insert(to.to_string(), pending);
        }
    }

    /// RFC 3339 time of the next planned run of a dataset, if one is planned.
    fn scheduled(&self, name: &str, t: AutoTiming) -> Option<String> {
        let p = self.pending.lock();
        let p = p.get(name)?;
        if p.task.is_some() || p.failed == Some(p.head) {
            return None;
        }
        let due = (p.changed + t.debounce).min(p.since + t.max_delay);
        let wait = due.saturating_duration_since(Instant::now());
        let at = std::time::SystemTime::now() + wait;
        let ms = at
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        Some(sparkles::commit::rfc3339_ms(ms))
    }
}

/// One pass of the automatic re-materialization loop.
#[cfg(feature = "reasoning")]
pub fn auto_reason_tick(st: &Arc<AppState>, now: Instant) {
    let Some(auto) = st.auto_reason.as_ref() else {
        return;
    };
    if st.read_only {
        return;
    }
    auto.work
        .scans
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let datasets = st.datasets();
    auto.pending.lock().retain(|n, _| datasets.contains_key(n));
    refresh(st, auto, now, datasets.into_values());
}

#[cfg(feature = "reasoning")]
fn refresh(
    st: &Arc<AppState>,
    auto: &AutoReason,
    now: Instant,
    datasets: impl Iterator<Item = Arc<Dataset>>,
) {
    for ds in datasets {
        auto.work
            .checks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let revision = ds.dataset.query_config_revision();
        let info = ds.read_reasoning().clone();
        let mut pending = auto.pending.lock();
        let Some(timing) = info.as_ref().and_then(|i| auto_timing(st, i)) else {
            pending.remove(&ds.name);
            continue;
        };
        let head = ds.store.snapshot().commit;
        let stale = info.as_ref().map(|i| freshness(i, &ds.store, head).stale);
        // never guess: only runs for inferences known to be stale
        if stale != Some(Some(true)) {
            pending.remove(&ds.name);
            continue;
        }
        if pending
            .get(&ds.name)
            .is_some_and(|p| p.open_id != 0 && p.open_id != ds.open_id)
        {
            pending.remove(&ds.name);
        }
        let p = pending.entry(ds.name.clone()).or_insert(Pending {
            open_id: ds.open_id,
            conflicts: 0,
            head,
            changed: now,
            since: now,
            task: None,
            failed: None,
        });
        p.open_id = ds.open_id;
        if p.head != head {
            p.head = head;
            p.changed = now;
        }
        if let Some((id, at)) = p.task.clone() {
            let state = st
                .tasks
                .lock()
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.state.clone());
            match state.as_deref() {
                Some("running" | "queued") => continue,
                Some("failed") => p.failed = Some(at),
                // superseded by a write (or cancelled): the stale period goes on
                Some("cancelled") => p.conflicts = p.conflicts.saturating_add(1),
                // stale again after a run: a new stale period
                _ => {
                    p.since = now;
                    p.conflicts = 0;
                }
            }
            p.task = None;
        }
        if p.failed == Some(head) || reason_running(st, &ds.name) {
            continue;
        }
        let quiet = now.duration_since(p.changed) >= timing.debounce;
        // a run forced by the maximum delay is not superseded, or it would never finish
        // while writes go on
        let forced = p.conflicts >= 3
            || ((!quiet || p.conflicts > 0) && now.duration_since(p.since) >= timing.max_delay);
        if !quiet && !forced {
            continue;
        }
        let run = info.as_ref().map(|i| {
            let req = i.profile_request()?;
            // Fable steer #9: automatic scheduled reruns bound upward promotion to the
            // configured ceiling, defaulting to the last resolved profile.
            let ceiling = if req.is_auto() {
                if let Some(s) = i.auto.as_ref().and_then(|a| a.promotion_ceiling.as_deref()) {
                    sparkles_reasoner::parse_promotion_ceiling(s)
                        .map_err(sparkles::Error::invalid)?
                } else if let Some(c) = i.parsed_promotion_ceiling()? {
                    Some(c)
                } else {
                    i.profile().ok()
                }
            } else {
                None
            };
            Ok::<_, sparkles::Error>((
                req,
                ceiling,
                i.extras()?,
                i.run_inputs()?,
                i.storage_mode()?,
            ))
        });
        let (profile_request, promotion_ceiling, extras, inputs, storage) = match run {
            Some(Ok(p)) => p,
            Some(Err(e)) => {
                tracing::warn!(target: "sparkles::reasoning", "auto-reason /{}: {e:#}", ds.name);
                p.failed = Some(head);
                continue;
            }
            None => continue,
        };
        tracing::info!(
            target: "sparkles::reasoning",
            "auto-reason /{}: re-running {}",
            ds.name,
            profile_request.name()
        );
        let trigger = Trigger::Auto {
            superseded_by_writes: !forced,
        };
        let task = start_checked(
            st,
            ds.clone(),
            profile_request,
            promotion_ceiling,
            extras,
            inputs,
            trigger,
            true,
            false,
            None,
            None,
            storage,
            revision,
            None,
        );
        p.task = Some((task.id, head));
    }
}

/// Subscribe before inspecting each new opening so a racing commit either
/// appears in that inspection or wakes the next one. Receivers keep no store
/// handle alive. Reconcile the catalog periodically for restored datasets.
#[cfg(feature = "reasoning")]
pub fn spawn_auto_reason(st: Arc<AppState>) {
    if st.read_only || st.auto_reason.is_none() {
        return;
    }
    let Some(permit) = st.workers.enter() else {
        return;
    };
    if let Err(e) = std::thread::Builder::new()
        .name("auto-reason".into())
        .spawn(move || {
            let _permit = permit;
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("auto-reason timer")
                .block_on(auto_worker(st))
        })
    {
        tracing::error!("cannot start auto-reason: {e}");
    }
}

#[cfg(feature = "reasoning")]
async fn auto_worker(st: Arc<AppState>) {
    use std::collections::HashMap;
    let auto = st
        .auto_reason
        .as_ref()
        .expect("automatic reasoning enabled");
    let mut watches: HashMap<String, (u64, tokio::task::JoinHandle<()>)> = HashMap::new();
    let mut reconcile = Instant::now();
    let mut tick = reconcile;
    while st.phase() != crate::obs::Phase::Draining {
        let now = Instant::now();
        let mut names = std::mem::take(&mut *auto.work.dirty.lock());
        // A busy dataset must not make us inspect every other pending
        // refresh on each write, or keep pushing back the timer.
        if now >= tick {
            names.extend(auto.pending.lock().keys().cloned());
            tick = now + Duration::from_secs(1);
        }
        if now >= reconcile {
            auto.work
                .scans
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            names.extend(st.catalog.list().into_iter().map(|d| d.name));
            names.extend(watches.keys().cloned());
            reconcile = now + Duration::from_secs(60);
        }
        for name in names {
            let Some(ds) = st.get(&name) else {
                if let Some((_, task)) = watches.remove(&name) {
                    task.abort();
                }
                auto.pending.lock().remove(&name);
                continue;
            };
            // The server starts a per-dataset scheduler even when no
            // automatic runs are configured. Its passive receiver must not
            // pin every idle store. Setting a schedule wakes this loop.
            if st.residency.idle.is_some() && auto.server.is_none() && ds.read_reasoning().is_none()
            {
                if let Some((_, task)) = watches.remove(&name) {
                    task.abort();
                }
                auto.pending.lock().remove(&name);
                continue;
            }
            if watches.get(&name).is_none_or(|(id, _)| *id != ds.open_id) {
                let mut commits = ds.store.subscribe_commits();
                let weak = Arc::downgrade(&st);
                let key = name.clone();
                let task = tokio::spawn(async move {
                    while commits.changed().await.is_ok() {
                        let Some(st) = weak.upgrade() else { break };
                        if let Some(auto) = &st.auto_reason {
                            auto.wake(&key);
                        }
                    }
                });
                if let Some((_, old)) = watches.insert(name, (ds.open_id, task)) {
                    old.abort();
                }
            }
            refresh(&st, auto, now, std::iter::once(ds));
        }
        let _ = tokio::time::timeout_at(tick.into(), auto.work.ready.notified()).await;
    }
    for (_, task) in watches.into_values() {
        task.abort();
    }
}

// ------------------------------------------------------------ diagnostics ------

/// The diagnostics report of a store's current snapshot as JSON, with the dataset name
/// and the inferences' freshness at that snapshot (see [`sparkles::reasoning::diagnose`]).
#[cfg(feature = "reasoning")]
pub fn diagnostics_json(
    name: &str,
    store: &Store,
    info: Option<&ReasoningInfo>,
    opts: &sparkles_reasoner::diagnostics::DiagnoseOptions,
) -> anyhow::Result<(sparkles_reasoner::diagnostics::DiagnosticsReport, J)> {
    let d = sparkles::reasoning::diagnose(store, info, opts)?;
    Ok(diagnostics_render(name, d))
}

/// The JSON of a diagnostics report, with the dataset name and the inferences' freshness.
#[cfg(feature = "reasoning")]
pub fn diagnostics_render(
    name: &str,
    d: sparkles::reasoning::Diagnostics,
) -> (sparkles_reasoner::diagnostics::DiagnosticsReport, J) {
    let mut j = d.report.to_json();
    j["dataset"] = name.into();
    if let Some((profile, f)) = &d.inferences {
        let inf = &mut j["scope"]["inferences"];
        inf["profile"] = profile.clone().into();
        inf["stale"] = f.stale.into();
        inf["commitsSince"] = f.commits_since.into();
    }
    (d.report, j)
}

#[cfg(test)]
mod rename_tests {
    use super::*;

    #[test]
    fn a_rename_keeps_the_stale_period() {
        let auto = AutoReason::new(Duration::from_secs(5), None);
        let since = Instant::now() - Duration::from_secs(50);
        auto.pending.lock().insert(
            "wiki".into(),
            Pending {
                open_id: 1,
                #[cfg(feature = "reasoning")]
                conflicts: 0,
                head: 3,
                changed: since,
                since,
                task: None,
                failed: None,
            },
        );
        auto.rename("wiki", "docs");
        let p = auto.pending.lock();
        assert!(!p.contains_key("wiki"));
        assert_eq!(p["docs"].since, since);
    }
}

#[cfg(all(test, feature = "reasoning"))]
mod refresh_tests {
    use super::*;
    use crate::state::DbType;

    #[test]
    fn a_dataset_swap_after_admission_prevents_publication_to_the_old_opening() {
        use sparkles::task::{Control, Progress};
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap(),
        );
        let ds = st.attach("wiki", DbType::Mem, None).unwrap();
        ds.dataset.update("INSERT DATA { <urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> . <urn:a> a <urn:C> }").unwrap();
        let before = ds.store.snapshot().commit;
        let swapping = st.clone();
        let ctl = Control {
            progress: Progress::new(move |_, msg: &str| {
                if msg == "loading triples" {
                    drop(swapping.begin_swap("wiki"));
                }
            }),
            ..Control::none()
        };
        let opening = ds.clone();
        let result = sparkles::reasoning::run::run_guarded(
            &ds.dataset,
            &Default::default(),
            &ctl,
            move || st.opening_current(&opening),
        );
        assert!(
            matches!(result, Err(sparkles::Error::Component(c)) if c.code == sparkles::reasoning::run::SUPERSEDED)
        );
        assert_eq!(before, ds.store.snapshot().commit);
        assert!(ds.dataset.reasoning().record().is_none());
    }

    #[tokio::test]
    async fn passive_reasoning_watcher_does_not_pin_an_idle_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut st =
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
        st.auto_reason = Some(AutoReason::per_dataset());
        st.residency.idle = Some(Duration::from_secs(1));
        st.catalog.create("ds", &Default::default()).unwrap();
        st.set_phase(crate::obs::Phase::Ready);
        let st = Arc::new(st);
        let ds = st.get("ds").unwrap();
        ds.dataset.state().views.settle(Duration::from_secs(5));
        drop(ds);
        let mut worker = std::pin::pin!(auto_worker(st.clone()));
        // Drive reconciliation through its first wait on the timer.
        tokio::select! {
            biased;
            _ = &mut worker => panic!("worker stopped before draining"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(st.auto_reason.as_ref().unwrap().work_counts().0, 1);
        st.sweep_idle(Instant::now());
        st.sweep_idle(Instant::now() + Duration::from_secs(2));
        assert!(st.catalog.idle_epoch("ds").is_some());
    }

    #[tokio::test]
    async fn commit_wakes_one_dataset_and_a_restart_scans_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut st =
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
        st.auto_reason = Some(AutoReason::new(Duration::ZERO, None));
        let st = Arc::new(st);
        let auto = st.auto_reason.as_ref().unwrap();
        for name in ["a", "b", "c", "d"] {
            let ds = st.attach(name, DbType::Mem, None).unwrap();
            ds.dataset.update("INSERT DATA { <urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> }").unwrap();
            ds.dataset.reasoning().run(&Default::default()).unwrap();
        }
        let worker = tokio::spawn(auto_worker(st.clone()));
        tokio::time::timeout(Duration::from_secs(5), async {
            while auto.work_counts().1 < 4 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let baseline = auto.work_counts();
        assert_eq!(baseline.0, 1);
        let ds = st.get("a").unwrap();
        ds.dataset
            .update("INSERT DATA { <urn:a> a <urn:C> }")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while st.tasks.lock().iter().all(|t| t.state != "done") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let (scans, checked) = auto.work_counts();
        assert_eq!(scans, baseline.0);
        assert!((1..4).contains(&(checked - baseline.1)));
        assert_eq!(st.tasks.lock().len(), 1);
        assert!(
            st.tasks.lock()[0].detail.as_ref().unwrap()["writerHoldNanos"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(
            ds.dataset
                .reasoning()
                .freshness_at(ds.store.snapshot().commit)
                .unwrap()
                .stale,
            Some(false)
        );
        eprintln!(
            "catalog scans {scans}, refreshed checks {}, writer hold {} ns",
            checked - baseline.1,
            st.tasks.lock()[0].detail.as_ref().unwrap()["writerHoldNanos"]
        );
        st.set_phase(crate::obs::Phase::Draining);
        auto.wake("a");
        worker.await.unwrap();
        // The worker was absent for this commit. Startup reconciliation
        // must find it without any help from a previous watch or wake.
        ds.dataset
            .update("INSERT DATA { <urn:b> a <urn:C> }")
            .unwrap();
        auto.work.dirty.lock().clear();
        auto.pending.lock().clear();
        st.set_phase(crate::obs::Phase::Ready);
        let restarted = tokio::spawn(auto_worker(st.clone()));
        tokio::time::timeout(Duration::from_secs(10), async {
            while st.tasks.lock().iter().filter(|t| t.state == "done").count() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(auto.work_counts().0, 2);
        st.set_phase(crate::obs::Phase::Draining);
        auto.wake("a");
        restarted.await.unwrap();
    }
}
