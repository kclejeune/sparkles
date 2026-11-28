//! Durable and automatic OWL classification (spec F24, roadmap item 589).
//!
//! The server's built-in worker claims the runs of `classify` definitions, which no other
//! worker may claim, and runs each one through [`sparkles::jobs::Jobs::run_classify`] with
//! the server's query options and no request deadline. One run of a dataset runs at a time.
//! At a drain the worker stops its runs, which record a transient failure that the next
//! start takes up at once.
//!
//! `GET`, `PUT` and `DELETE /$/ontology/{ds}/auto` read and change the dataset's automatic
//! classification, which the main dataset's `ontology-classify.json` keeps. While it is on,
//! the worker submits a run of the named definition once the head has not changed for the
//! debounce, or the maximum delay after the classified commit went stale while writes
//! continue. A run classifies the head it reads when it starts, so commits that arrive
//! while a run waits are classified together, and a head that a finished run classified
//! is not classified again. A failed run is not repeated until the head changes.

use super::*;
use crate::state::Dataset;
use serde::Serialize;
use sparkles::jobs::{
    BUILTIN_WORKER, ClassifyCheckpoint, ClassifyPayload, ClassifyRun, KIND_CLASSIFY, Settings,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// The file in the main dataset's directory that keeps the automatic classification.
pub(crate) const FILE: &str = "ontology-classify.json";

/// The debounce of an automatic classification that names none.
pub(crate) const DEFAULT_DEBOUNCE_SECONDS: f64 = 5.0;

/// The longest debounce or maximum delay, one year.
const MAX_SECONDS: f64 = 86_400.0 * 365.0;

/// What `ontology-classify.json` holds and `PUT /$/ontology/{ds}/auto` takes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AutoSetting {
    /// The `classify` definition whose runs the worker submits.
    pub definition: String,
    /// The payload of each run, as a submission names it.
    #[serde(default)]
    pub payload: J,
    /// Seconds without a commit before a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_seconds: Option<f64>,
    /// Seconds after the classified commit went stale before a run starts even while
    /// writes continue, 12 times the debounce when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delay_seconds: Option<f64>,
}

impl AutoSetting {
    fn debounce(&self) -> Duration {
        Duration::from_secs_f64(self.debounce_seconds.unwrap_or(DEFAULT_DEBOUNCE_SECONDS))
    }

    fn max_delay(&self) -> Duration {
        match self.max_delay_seconds {
            Some(s) => Duration::from_secs_f64(s),
            None => self.debounce() * 12,
        }
    }

    /// Check the timing, the payload, and that `settings` registers an enabled `classify`
    /// definition of that name whose submitters admit the built-in worker.
    fn check(&self, settings: &Settings) -> Result<(), String> {
        for (k, v) in [
            ("debounceSeconds", self.debounce_seconds),
            ("maxDelaySeconds", self.max_delay_seconds),
        ] {
            if let Some(s) = v
                && !(s.is_finite() && (0.0..=MAX_SECONDS).contains(&s))
            {
                return Err(format!("{k} must be a number of seconds up to one year"));
            }
        }
        let def = settings
            .definitions
            .get(&self.definition)
            .filter(|d| d.kind == KIND_CLASSIFY)
            .ok_or_else(|| {
                format!(
                    "no classify definition {:?} is registered in the dataset's jobs settings",
                    self.definition
                )
            })?;
        if !settings.enabled || !def.enabled {
            return Err(format!(
                "the definition {:?} or the dataset's jobs are disabled",
                self.definition
            ));
        }
        if !def.submitters.is_empty() && !def.submitters.iter().any(|s| s == BUILTIN_WORKER) {
            return Err(format!(
                "the definition {:?} does not admit {BUILTIN_WORKER} as a submitter",
                self.definition
            ));
        }
        ClassifyPayload::parse(&self.payload)
            .and_then(|p| p.check_graphs(def))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// The dataset's automatic classification, if it has one that reads.
pub(crate) fn read_setting(st: &AppState, ds: &Dataset) -> anyhow::Result<Option<AutoSetting>> {
    let Some(mut v) = crate::assist::read_file(st, ds, FILE)? else {
        return Ok(None);
    };
    if let (Some(f), Some(m)) = (sparkles::formats::settings_file(FILE), v.as_object_mut()) {
        m.remove(f.member);
    }
    Ok(Some(serde_json::from_value(v).map_err(|e| {
        anyhow::anyhow!("{FILE} of {}: {e}", ds.name)
    })?))
}

fn setting_json(st: &AppState, ds: &Dataset, s: Option<&AutoSetting>) -> J {
    let Some(s) = s else {
        return json!({ "enabled": false });
    };
    let mut v = json!({
        "enabled": true,
        "definition": s.definition,
        "payload": s.payload,
        "debounceSeconds": s.debounce().as_secs_f64(),
        "maxDelaySeconds": s.max_delay().as_secs_f64(),
        "active": !st.read_only,
    });
    if let Ok(Some(c)) = last_checkpoint(ds, &s.definition) {
        v["classified"] = json!(c);
        v["stale"] = json!(c.commit != ds.store.head_commit().seq);
    }
    v
}

/// The checkpoint of the latest successful run of `definition`.
fn last_checkpoint(ds: &Dataset, definition: &str) -> sparkles::Result<Option<ClassifyCheckpoint>> {
    let runs = ds.dataset.jobs().list(
        &ListFilter {
            state: Some(RunState::Succeeded),
            definition: Some(definition.to_string()),
            limit: Some(1000),
        },
        &Caller::builtin(),
    )?;
    Ok(runs
        .iter()
        .filter_map(|r| r.checkpoint.as_deref())
        .filter_map(|c| serde_json::from_str::<ClassifyCheckpoint>(c).ok())
        .max_by_key(|c| c.commit))
}

/// `GET /$/ontology/{ds}/auto`: the automatic classification and the commit the latest
/// successful run classified.
/// A caller who reads only some graphs sees the setting's timing and definition, but not
/// the payload's graphs or the counts of the whole ontology.
pub(crate) async fn get_auto(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = main_dataset(&st, &name)?;
    let whole =
        p.can_at(&name, Endpoint::Query, Level::Read) && p.view(&name, Endpoint::Query).is_none();
    blocking(move || {
        let s = read_setting(&st, &ds)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        let mut v = setting_json(&st, &ds, s.as_ref());
        if !whole && let Some(o) = v.as_object_mut() {
            o.remove("payload");
            o.remove("classified");
        }
        Ok(Json(v))
    })
    .await
}

/// `PUT /$/ontology/{ds}/auto`: `{"enabled": bool, "definition"?: name, "payload"?: object,
/// "debounceSeconds"?: number, "maxDelaySeconds"?: number}`. The definition, `classify` by
/// default, must be an enabled `classify` definition of the dataset's jobs settings.
pub(crate) async fn put_auto(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let v: J = parse(&bytes, "automatic classification")?;
    let bad = |m: String| err_code(StatusCode::BAD_REQUEST, "invalid-request", m);
    let J::Object(mut o) = v else {
        return Err(bad("the body is a JSON object".into()));
    };
    o.remove("format");
    let enabled = match o.remove("enabled") {
        Some(J::Bool(b)) => b,
        _ => return Err(bad("enabled must be true or false".into())),
    };
    let ds = main_dataset(&st, &name)?;
    if !enabled {
        if !o.is_empty() {
            return Err(bad(
                "a disabled automatic classification takes no other member".into(),
            ));
        }
        return blocking(move || {
            crate::assist::remove_file(&st, &ds, FILE)
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
            Ok(Json(setting_json(&st, &ds, None)))
        })
        .await;
    }
    o.entry("definition")
        .or_insert_with(|| J::String(KIND_CLASSIFY.into()));
    let s: AutoSetting = serde_json::from_value(J::Object(o)).map_err(|e| bad(e.to_string()))?;
    blocking(move || {
        let settings = ds.dataset.jobs().settings()?.settings;
        s.check(&settings)
            .map_err(|m| err_code(StatusCode::CONFLICT, "auto-unavailable", m))?;
        let value = serde_json::to_value(&s).map_err(|e| bad(e.to_string()))?;
        crate::assist::write_file(&st, &ds, FILE, &value)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        Ok(Json(setting_json(&st, &ds, Some(&s))))
    })
    .await
}

/// `DELETE /$/ontology/{ds}/auto`: turn the automatic classification off.
pub(crate) async fn delete_auto(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    blocking(move || {
        crate::assist::remove_file(&st, &ds, FILE)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        Ok(Json(setting_json(&st, &ds, None)))
    })
    .await
}

/// Whether `p` may have the server classify `name` on its behalf: it writes the dataset
/// and reads every graph, since the run reads the whole dataset.
pub(crate) fn may_classify(p: &Principal, name: &str) -> bool {
    p.can_at(name, Endpoint::Update, Level::Write)
        && p.can_at(name, Endpoint::Query, Level::Read)
        && p.view(name, Endpoint::Query).is_none()
}

/// Refuse the submission of a `classify` run by `p` that the worker could not authorize
/// once the request is gone: one whose identity is not durable, or who does not read every
/// graph.
pub(crate) fn check_submission(
    st: &AppState,
    ds: &Dataset,
    name: &str,
    definition: &str,
    p: &Principal,
) -> ApiResult<()> {
    let Ok(status) = ds.dataset.jobs().settings() else {
        return Ok(());
    };
    if status
        .settings
        .definitions
        .get(definition)
        .is_none_or(|d| d.kind != KIND_CLASSIFY)
    {
        return Ok(());
    }
    let _ = st;
    if !super::has_durable_identity(p) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "not-permitted",
            "a classify run is authorized again when the worker starts it, so it needs a durable identity such as a user or a configured token",
        ));
    }
    if !may_classify(p, name) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "not-permitted",
            "a classify run reads the whole dataset, so its submitter reads every graph",
        ));
    }
    Ok(())
}

/// The datasets whose `classify` runs wait for the worker: a run is queued, a retry is
/// due, or a run is leased by no attempt of this process.
fn waiting(ds: &Dataset, now_ms: i64) -> bool {
    let jobs = ds.dataset.jobs();
    let Ok(status) = jobs.settings() else {
        return false;
    };
    if !status.settings.enabled {
        return false;
    }
    let caller = Caller::builtin();
    status
        .settings
        .definitions
        .iter()
        .filter(|(_, d)| d.kind == KIND_CLASSIFY && d.enabled)
        .any(|(name, _)| {
            [RunState::Queued, RunState::RetryWait, RunState::Leased]
                .into_iter()
                .any(|state| {
                    let filter = ListFilter {
                        state: Some(state),
                        definition: Some(name.clone()),
                        limit: Some(16),
                    };
                    jobs.list(&filter, &caller).is_ok_and(|runs| {
                        runs.iter().any(|r| match state {
                            RunState::RetryWait => r.next_eligible_ms.is_none_or(|n| n <= now_ms),
                            _ => true,
                        })
                    })
                })
        })
}

/// The query options of a worker's classification: the server's budgets and settings,
/// with no deadline and no grant of the memory pool.
fn worker_options(st: &AppState, ds: &Dataset) -> sparkles::sparql::QueryOptions {
    let mut opts = crate::http::caller::request_options(st, ds, &crate::http::Params(Vec::new()));
    opts.timeout = None;
    opts.deadline = None;
    opts.grant = None;
    opts.graphs = None;
    opts
}

/// Claim and run one `classify` run of `ds`, if one is eligible.
pub(crate) fn run_once(st: &AppState, ds: &Dataset, stop: &AtomicBool) {
    let jobs = ds.dataset.jobs();
    let worker = Caller::builtin();
    let claimed = match jobs.claim_builtin(&[], &worker) {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(dataset = %ds.name, %error, "classification claim failed");
            return;
        }
    };
    // the submitter's grants now, since the run acts for it with the server's authority
    let submitter = jobs
        .get(claimed.run, &worker)
        .ok()
        .flatten()
        .map(|r| r.principal);
    let authorized = match submitter.as_deref() {
        Some(BUILTIN_WORKER) => true,
        Some(id) => super::durable_principal(st, id).is_some_and(|p| may_classify(&p, &ds.name)),
        None => false,
    };
    if !authorized {
        let f = sparkles::jobs::Failure {
            transient: false,
            reason: "the submitter no longer writes the dataset and reads every graph".into(),
            retry_after_ms: None,
        };
        if let Err(error) = jobs.fail(claimed.run, &claimed.token, &f, None, &worker) {
            tracing::warn!(dataset = %ds.name, %error, "recording a refused classification failed");
        }
        return;
    }
    let started = Instant::now();
    match jobs.run_classify(&claimed, &worker, worker_options(st, ds), stop) {
        Ok(ClassifyRun::Published { checkpoint, .. }) => tracing::info!(
            dataset = %ds.name,
            run = %claimed.run,
            commit = checkpoint.commit,
            classes = checkpoint.classes,
            millis = started.elapsed().as_millis() as u64,
            "classification published"
        ),
        Ok(ClassifyRun::Failed { transient, reason }) => tracing::warn!(
            dataset = %ds.name, run = %claimed.run, transient, %reason, "classification failed"
        ),
        Ok(ClassifyRun::Stopped) => {
            tracing::info!(dataset = %ds.name, run = %claimed.run, "classification stopped")
        }
        Ok(ClassifyRun::LeaseLost) => tracing::info!(
            dataset = %ds.name, run = %claimed.run, "classification cancelled or its lease lost"
        ),
        Err(error) => {
            tracing::warn!(dataset = %ds.name, run = %claimed.run, %error, "classification run failed")
        }
    }
}

/// The automatic state of one dataset.
#[derive(Debug)]
pub(crate) struct Pending {
    head: u64,
    /// when `head` last changed
    changed: Instant,
    /// when the current stale period, or the last automatic run, started
    since: Instant,
    /// the run the worker submitted, and the head it was submitted at
    run: Option<(uuid::Uuid, u64)>,
    /// a head that a run classified, or at which a run failed
    done: Option<u64>,
}

/// One pass of the automatic classification over the server's datasets at `now`.
pub(crate) fn auto_tick(st: &AppState, pending: &mut HashMap<String, Pending>, now: Instant) {
    if st.read_only {
        pending.clear();
        return;
    }
    let datasets = st.datasets();
    pending.retain(|n, _| datasets.contains_key(n));
    for (name, ds) in datasets {
        let setting = match read_setting(st, &ds) {
            Ok(Some(s)) => s,
            Ok(None) => {
                pending.remove(&name);
                continue;
            }
            Err(error) => {
                tracing::warn!(dataset = %name, "automatic classification: {error:#}");
                pending.remove(&name);
                continue;
            }
        };
        auto_dataset(&ds, &setting, pending, now);
    }
}

fn auto_dataset(
    ds: &Dataset,
    s: &AutoSetting,
    pending: &mut HashMap<String, Pending>,
    now: Instant,
) {
    let head = ds.store.head_commit().seq;
    let p = pending.entry(ds.name.clone()).or_insert(Pending {
        head,
        changed: now,
        since: now,
        run: None,
        done: None,
    });
    if p.head != head {
        p.head = head;
        p.changed = now;
    }
    let jobs = ds.dataset.jobs();
    let worker = Caller::builtin();
    if let Some((run, at)) = p.run {
        let view = jobs.get(run, &worker).ok().flatten();
        match view.as_ref().map(|v| v.state) {
            Some(state) if !state.terminal() => return,
            Some(RunState::Succeeded) => {
                p.since = now;
                let view = view.expect("a run's state was read");
                let mut classified = view
                    .checkpoint
                    .as_deref()
                    .and_then(|c| serde_json::from_str::<ClassifyCheckpoint>(c).ok())
                    .map_or(at, |c| c.commit);
                // the commit of the taxonomy itself changes no axiom the run reads, so a
                // head that only it moved is classified too, and the worker does not
                // classify its own publications
                if let Some(published) = &view.publication
                    && published.committed
                    && published.commit == classified + 1
                {
                    classified = published.commit;
                }
                p.done = Some(classified);
            }
            // a failed run is not repeated until the head changes
            // a failed or cancelled run is not repeated until the head changes
            Some(RunState::Failed | RunState::Cancelled) => p.done = Some(at),
            // no longer listed: the stale period goes on
            _ => {}
        }
        p.run = None;
    }
    if p.done == Some(head) {
        // up to date: a stale period starts with the next commit
        p.since = now;
        return;
    }
    let quiet = now.duration_since(p.changed) >= s.debounce();
    let forced = now.duration_since(p.since) >= s.max_delay();
    if !quiet && !forced {
        return;
    }
    // another submitter's run of the definition classifies the head as well
    let busy = [RunState::Queued, RunState::Leased, RunState::RetryWait]
        .into_iter()
        .any(|state| {
            jobs.list(
                &ListFilter {
                    state: Some(state),
                    definition: Some(s.definition.clone()),
                    limit: Some(1),
                },
                &worker,
            )
            .map_or(true, |runs| !runs.is_empty())
        });
    if busy {
        return;
    }
    let digest = sparkles::jobs::digest_hex(&sparkles::jobs::canonical_json(&s.payload));
    // The key names this process's epoch, so the first run after a restart classifies
    // again and restores the kept classification that the restart lost, and a key that
    // this process already used replays its run, whose state the next tick reads.
    let key = format!(
        "auto:{}:{head}:{}",
        jobs.epoch().simple(),
        &digest[digest.len().saturating_sub(16)..]
    );
    let submission = Submission {
        message: Some(format!(
            "jobs: automatic classification after commit {head}"
        )),
        ..Submission::new(&s.definition, s.payload.clone(), &key)
    };
    match jobs.submit(&submission, &worker) {
        Ok(submitted) => {
            tracing::info!(dataset = %ds.name, run = %submitted.run, head, replayed = submitted.replayed, "automatic classification submitted");
            p.run = Some((submitted.run, head));
            p.since = now;
        }
        Err(error) => {
            tracing::warn!(dataset = %ds.name, %error, "automatic classification submission failed");
            p.done = Some(head);
        }
    }
}

/// Run the built-in worker and the automatic classification until the server drains.
pub(crate) fn spawn(st: &Arc<AppState>) {
    let weak = Arc::downgrade(st);
    tokio::spawn(async move {
        let mut ticker = ticker();
        let mut tasks = tokio::task::JoinSet::new();
        let mut active: HashMap<tokio::task::Id, (String, Arc<AtomicBool>)> = HashMap::new();
        let pending = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        loop {
            ticker.tick().await;
            while let Some(result) = tasks.try_join_next_with_id() {
                let id = match result {
                    Ok((id, ())) => id,
                    Err(error) => {
                        tracing::warn!(%error, "classification task failed");
                        error.id()
                    }
                };
                active.remove(&id);
            }
            let Some(st) = weak.upgrade() else { break };
            if st.phase() == crate::obs::Phase::Draining {
                break;
            }
            if !ready(&st) {
                continue;
            }
            let (auto_st, auto) = (st.clone(), pending.clone());
            if let Err(error) = tokio::task::spawn_blocking(move || {
                auto_tick(&auto_st, &mut auto.lock(), Instant::now());
            })
            .await
            {
                tracing::warn!(%error, "automatic classification tick failed");
            }
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            let busy: Vec<String> = active.values().map(|(n, _)| n.clone()).collect();
            let scan = st.clone();
            let eligible = tokio::task::spawn_blocking(move || {
                scan.datasets()
                    .into_iter()
                    .filter(|(name, ds)| !busy.contains(name) && waiting(ds, now_ms))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for (name, ds) in eligible {
                let st2 = st.clone();
                let stop = Arc::new(AtomicBool::new(false));
                let stop2 = stop.clone();
                let task = tasks.spawn_blocking(move || run_once(&st2, &ds, &stop2));
                active.insert(task.id(), (name, stop));
            }
        }
        // a drain stops the runs, which record a transient failure for the next start
        for (_, stop) in active.values() {
            stop.store(true, Ordering::Release);
        }
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                tracing::warn!(%error, "classification task failed");
            }
        }
    });
}

#[cfg(test)]
#[path = "classify_tests.rs"]
mod tests;
