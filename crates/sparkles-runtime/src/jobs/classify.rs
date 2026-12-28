//! Durable and automatic OWL classification (spec F24, roadmap item 589).
//!
//! The server's built-in worker claims the runs of `classify` definitions, which no other
//! worker may claim, and runs each one through [`sparkles::jobs::Jobs::run_classify`] with
//! the server's query options and no request deadline. One run of a dataset runs at a time.
//! When the server starts to drain, the worker stops its runs, which record a transient
//! failure that another attempt takes up after the retry policy's backoff.
//!
//! `GET`, `PUT` and `DELETE /api/v1/datasets/{ds}/settings/ontology-auto` read and change the dataset's automatic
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
pub const FILE: &str = "ontology-classify.json";

/// The debounce of an automatic classification that names none.
pub const DEFAULT_DEBOUNCE_SECONDS: f64 = 5.0;

/// The longest debounce or maximum delay, one year.
const MAX_SECONDS: f64 = 86_400.0 * 365.0;

/// What `ontology-classify.json` holds and `PUT /api/v1/datasets/{ds}/settings/ontology-auto` takes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutoSetting {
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
    /// The activation of the setting, which `PUT` renews whenever the definition or the
    /// payload changes and keeps otherwise, so a run follows each change even when two
    /// changes come between the worker's passes. A request body does not give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<String>,
}

impl AutoSetting {
    /// Refuse a debounce or maximum delay that is not a number of seconds up to one year.
    fn check_timing(&self) -> Result<(), String> {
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
        Ok(())
    }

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
        self.check_timing()?;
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
pub fn read_setting(st: &AppState, ds: &Dataset) -> anyhow::Result<Option<AutoSetting>> {
    let Some(mut v) = crate::assist::read_file(st, ds, FILE)? else {
        return Ok(None);
    };
    if let (Some(f), Some(m)) = (sparkles::formats::settings_file(FILE), v.as_object_mut()) {
        m.remove(f.member);
    }
    let s: AutoSetting =
        serde_json::from_value(v).map_err(|e| anyhow::anyhow!("{FILE} of {}: {e}", ds.name))?;
    // a file edited by hand may hold a timing that `PUT` refuses
    s.check_timing()
        .map_err(|e| anyhow::anyhow!("{FILE} of {}: {e}", ds.name))?;
    Ok(Some(s))
}

fn setting_json(st: &AppState, ds: &Dataset, s: Option<&AutoSetting>) -> J {
    let Some(s) = s else {
        return json!({ "enabled": false });
    };
    let mut v = json!({
        "enabled": true,
        "definition": s.definition,
        "payload": payload_json(&s.payload),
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

/// The payload as the status reports it: an object whose null members, which a payload
/// may give for a default, are left out.
fn payload_json(payload: &J) -> J {
    match payload {
        J::Object(o) => J::Object(
            o.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        _ => json!({}),
    }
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

/// `GET /api/v1/datasets/{ds}/settings/ontology-auto`: the automatic classification and the commit the latest
/// successful run classified.
/// A caller who reads only some graphs sees the setting's timing and definition, but not
/// the payload's graphs or the counts of the whole ontology.
pub async fn get_auto(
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

/// `PUT /api/v1/datasets/{ds}/settings/ontology-auto`: `{"enabled": bool, "definition"?: name, "payload"?: object,
/// "debounceSeconds"?: number, "maxDelaySeconds"?: number}`. The definition, `classify` by
/// default, must be an enabled `classify` definition of the dataset's jobs settings.
pub async fn put_auto(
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
    if o.contains_key("activation") {
        return Err(bad("the server sets the activation".into()));
    }
    o.entry("definition")
        .or_insert_with(|| J::String(KIND_CLASSIFY.into()));
    let mut s: AutoSetting =
        serde_json::from_value(J::Object(o)).map_err(|e| bad(e.to_string()))?;
    blocking(move || {
        let settings = ds.dataset.jobs().settings()?.settings;
        s.check(&settings)
            .map_err(|m| err_code(StatusCode::CONFLICT, "auto-unavailable", m))?;
        // the same definition and payload keep their activation, and a change starts one
        let kept = read_setting(&st, &ds).ok().flatten().filter(|prev| {
            prev.definition == s.definition
                && sparkles::jobs::canonical_json(&prev.payload)
                    == sparkles::jobs::canonical_json(&s.payload)
        });
        s.activation = match kept {
            Some(prev) => prev.activation,
            None => Some(uuid::Uuid::new_v4().simple().to_string()),
        };
        let value = serde_json::to_value(&s).map_err(|e| bad(e.to_string()))?;
        crate::assist::write_file(&st, &ds, FILE, &value)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        Ok(Json(setting_json(&st, &ds, Some(&s))))
    })
    .await
}

/// `DELETE /api/v1/datasets/{ds}/settings/ontology-auto`: turn the automatic classification off.
pub async fn delete_auto(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    blocking(move || {
        crate::assist::remove_file(&st, &ds, FILE)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        Ok(Json(setting_json(&st, &ds, None)))
    })
    .await
}

/// Whether `p` may have the server classify `name` on its behalf and publish into the
/// definition's `graphs`: it reads every graph, since the run reads the whole dataset,
/// and it writes each of `graphs` under an update view that protects no triple, since the
/// worker publishes with the server's authority.
pub fn may_classify(p: &Principal, name: &str, graphs: &[String]) -> bool {
    p.can_at(name, Endpoint::Update, Level::Write)
        && p.view(name, Endpoint::Update).is_none_or(|view| {
            view.triples.is_none() && graphs.iter().all(|g| view.writable_iri(g))
        })
        && p.can_at(name, Endpoint::Query, Level::Read)
        && p.view(name, Endpoint::Query).is_none()
}

/// Refuse the submission of a `classify` run by `p` that the worker could not authorize
/// once the request is gone: one whose identity is not durable, or who does not read every
/// graph.
pub fn check_submission(
    st: &AppState,
    ds: &Dataset,
    name: &str,
    definition: &str,
    p: &Principal,
) -> ApiResult<()> {
    let Ok(status) = ds.dataset.jobs().settings() else {
        return Ok(());
    };
    let Some(def) = status
        .settings
        .definitions
        .get(definition)
        .filter(|d| d.kind == KIND_CLASSIFY)
    else {
        return Ok(());
    };
    let _ = st;
    if !super::has_durable_identity(p) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "not-permitted",
            "a classify run is authorized again when the worker starts it, so it needs a durable identity such as a user or a configured token",
        ));
    }
    if !may_classify(p, name, &def.graphs) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "not-permitted",
            "a classify run reads the whole dataset and publishes into the definition's graph, so its submitter reads every graph and writes that graph under a view that protects no triple",
        ));
    }
    Ok(())
}

/// Whether a claim of the built-in worker could take a run of `ds` at `now_ms`: a run is
/// queued, a retry is due or past its horizon, or a lease that this process granted
/// expired, for an enabled built-in definition of the run's revision.
#[doc(hidden)]
pub fn waiting(ds: &Dataset, now_ms: i64) -> bool {
    ds.dataset.jobs().builtin_waiting(now_ms).unwrap_or(false)
}

/// The options of a read of the kept classification for a background reader without a
/// request: the classification's memory allowance and the shared pool, until `deadline`
/// or the server drains.
pub(crate) fn background_read_options(
    st: &Arc<AppState>,
    ds: &Dataset,
    deadline: Instant,
) -> sparkles::sparql::QueryOptions {
    let mut opts = worker_options(st, ds);
    let server = Arc::downgrade(st);
    opts.deadline = Some(deadline);
    opts.cancellation = Some(sparkles::task::Cancellation::from_check(move || {
        server
            .upgrade()
            .is_none_or(|st| st.phase() == crate::obs::Phase::Draining)
    }));
    opts
}

/// The worker uses its own memory allowance and draws from the shared pool
/// without inheriting an HTTP request's grant or deadline.
fn worker_options(st: &AppState, ds: &Dataset) -> sparkles::sparql::QueryOptions {
    let mut opts = crate::http::caller::request_options(st, ds, &crate::http::Params(Vec::new()));
    opts.timeout = None;
    opts.deadline = None;
    opts.grant = None;
    opts.pool = ds.dataset.pool().cloned().or(opts.pool);
    opts.max_memory_bytes = st
        .limits
        .classify_memory_bytes
        .or(st.limits.query_memory_bytes);
    opts.graphs = None;
    opts
}

/// Claim and run one `classify` run of `ds`, if one is eligible.
pub fn run_once(st: &AppState, ds: &Dataset, stop: &Arc<AtomicBool>) {
    // a worker that is already stopping claims nothing, so no attempt is spent
    if stop.load(Ordering::Acquire) {
        return;
    }
    let jobs = ds.dataset.jobs();
    let worker = Caller::builtin();
    let authorize = |id: &oxrdf::NamedNode, graphs: &[String]| {
        let hold = super::authority_hold(st);
        if stop.load(Ordering::Acquire) || st.phase() == crate::obs::Phase::Draining {
            return Err(sparkles::Error::Cancelled);
        }
        let permitted = id.as_str() == BUILTIN_WORKER
            || super::durable_principal(st, id.as_str())
                .is_some_and(|p| may_classify(&p, &ds.name, graphs));
        Ok(permitted.then_some(hold))
    };
    let claimed = match jobs.claim_with_fence(&[], &worker, true, authorize) {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(target: "sparkles::jobs::classify", dataset = %ds.name, %error, "classification claim failed");
            return;
        }
    };
    let started = Instant::now();
    match jobs.run_classify_with_fence(
        &claimed,
        &worker,
        worker_options(st, ds),
        stop,
        |id, graphs| {
            authorize(id, graphs)?.ok_or_else(|| {
                sparkles::Error::NotPermitted(
                    "the submitter no longer has the classification grants".into(),
                )
            })
        },
    ) {
        Ok(ClassifyRun::Published { checkpoint, .. }) => tracing::info!(
            target: "sparkles::jobs::classify",
            dataset = %ds.name,
            run = %claimed.run,
            commit = checkpoint.commit,
            classes = checkpoint.classes,
            millis = started.elapsed().as_millis() as u64,
            "classification published"
        ),
        Ok(ClassifyRun::Failed { transient, reason }) => tracing::warn!(
            target: "sparkles::jobs::classify",
            dataset = %ds.name, run = %claimed.run, transient, %reason, "classification failed"
        ),
        Ok(ClassifyRun::Stopped) => {
            tracing::info!(target: "sparkles::jobs::classify", dataset = %ds.name, run = %claimed.run, "classification stopped")
        }
        Ok(ClassifyRun::LeaseLost) => tracing::info!(
            target: "sparkles::jobs::classify",
            dataset = %ds.name, run = %claimed.run, "classification cancelled or its lease lost"
        ),
        Err(error) => {
            tracing::warn!(target: "sparkles::jobs::classify", dataset = %ds.name, run = %claimed.run, %error, "classification run failed")
        }
    }
}

/// The automatic state of one dataset.
#[derive(Debug)]
pub struct Pending {
    head: u64,
    /// when `head` last changed
    changed: Instant,
    /// when the current stale period, or the last automatic run, started
    since: Instant,
    /// the run the worker submitted, and the head it was submitted at
    #[doc(hidden)]
    pub run: Option<(uuid::Uuid, u64)>,
    /// a head that a run classified, or at which a run failed
    done: Option<u64>,
    /// the digest of the setting's definition and payload that `done` and `run` follow
    config: String,
    /// this activation of the setting, which the submission key names, so a setting
    /// that returns to an earlier value submits a run of its own instead of replaying the
    /// earlier activation's
    activation: uuid::Uuid,
    /// when a refused submission is tried again, and the delay before the next one
    retry_at: Option<Instant>,
    backoff: Duration,
}

/// The shortest and the longest delay before a refused automatic submission is tried
/// again, the delay doubling from the debounce between the two.
const MIN_RETRY: Duration = Duration::from_secs(1);

const MAX_RETRY: Duration = Duration::from_secs(600);

/// One pass of the automatic classification over the server's datasets at `now`.
pub fn auto_tick(st: &AppState, pending: &mut HashMap<String, Pending>, now: Instant) {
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
                tracing::warn!(target: "sparkles::jobs::classify", dataset = %name, "automatic classification: {error:#}");
                pending.remove(&name);
                continue;
            }
        };
        auto_dataset(st, &ds, &setting, pending, now);
    }
}

/// Prefix for the write-once submission checkpoint tagging which durable
/// [`AutoSetting::activation`] submitted an automatic classification run.
const AUTO_ACTIVATION_PREFIX: &str = "auto-activation:";

/// Whether `head` is already covered on startup by a succeeded run of the current
/// durable setting activation, definition revision and payload whose persisted kept
/// classification reloaded cleanly.
fn already_classified_on_startup(
    st: &AppState,
    ds: &Dataset,
    s: &AutoSetting,
    revision: Option<&str>,
    payload_digest: &str,
    head: u64,
) -> bool {
    let Some(revision) = revision else {
        return false;
    };
    let Some(activation) = s.activation.as_deref() else {
        return false;
    };
    let expected_checkpoint = format!("{AUTO_ACTIVATION_PREFIX}{activation}");
    let Ok(payload) = ClassifyPayload::parse(&s.payload) else {
        return false;
    };
    let jobs = ds.dataset.jobs();
    let worker = Caller::builtin();
    let Ok(runs) = jobs.list(
        &ListFilter {
            state: Some(RunState::Succeeded),
            definition: Some(s.definition.clone()),
            limit: Some(1000),
        },
        &worker,
    ) else {
        return false;
    };
    let Some(classified_commit) = runs.iter().find_map(|r| {
        if r.revision != revision || r.payload_digest != payload_digest {
            return None;
        }
        let cp: ClassifyCheckpoint = serde_json::from_str(r.checkpoint.as_deref()?).ok()?;
        if cp.el_only != payload.el_only
            || cp.assertions != Some(payload.assertions)
            || !cp.retained
        {
            return None;
        }
        let covers_head = cp.commit == head
            || r.publication.as_ref().is_some_and(|pub_| {
                pub_.committed && pub_.commit == cp.commit + 1 && pub_.commit == head
            });
        if !covers_head {
            return None;
        }
        let run_activation = jobs.run_input_checkpoint(r.id, &worker).ok().flatten();
        (run_activation.as_deref() == Some(expected_checkpoint.as_str())).then_some(cp.commit)
    }) else {
        return false;
    };
    ds.dataset
        .ontology()
        .kept_covers_durable(
            &payload.request,
            classified_commit,
            payload.assertions,
            payload.el_only,
            &worker_options(st, ds),
        )
        .unwrap_or(false)
}

fn auto_dataset(
    st: &AppState,
    ds: &Dataset,
    s: &AutoSetting,
    pending: &mut HashMap<String, Pending>,
    now: Instant,
) {
    let head = ds.store.head_commit().seq;
    let jobs = ds.dataset.jobs();
    let worker = Caller::builtin();
    // settings that cannot be read change nothing until they can
    let Ok(status) = jobs.settings() else {
        return;
    };
    // The revision of the definition while it is an enabled `classify` one. A run
    // accepted under another revision is fenced: no claim takes it, so it neither
    // classifies the head nor holds the next submission back.
    let revision = status
        .settings
        .definitions
        .get(&s.definition)
        .filter(|d| d.enabled && d.kind == KIND_CLASSIFY)
        .map(|d| d.revision());
    let digest = sparkles::jobs::digest_hex(&sparkles::jobs::canonical_json(&s.payload));
    let config = sparkles::jobs::digest_hex(&sparkles::jobs::canonical_json(&json!([
        s.definition,
        digest,
        s.activation,
        revision
    ])));
    let p = pending.entry(ds.name.clone()).or_insert_with(|| {
        let done = already_classified_on_startup(st, ds, s, revision.as_deref(), &digest, head)
            .then_some(head);
        Pending {
            head,
            changed: now,
            since: now,
            run: None,
            done,
            config: config.clone(),
            activation: uuid::Uuid::new_v4(),
            retry_at: None,
            backoff: Duration::ZERO,
        }
    });
    // a changed setting, a new activation of it or an edited definition classifies the
    // head again
    if p.config != config {
        p.config = config;
        p.activation = uuid::Uuid::new_v4();
        p.run = None;
        p.done = None;
        p.since = now;
        p.retry_at = None;
        p.backoff = Duration::ZERO;
    }
    if p.head != head {
        p.head = head;
        p.changed = now;
    }
    let current = |r: &sparkles::jobs::RunView| revision.as_deref() == Some(r.revision.as_str());
    if let Some((run, at)) = p.run {
        let view = jobs.get(run, &worker).ok().flatten();
        match view.as_ref().map(|v| (v.state, current(v))) {
            Some((state, true)) if !state.terminal() => return,
            // Fenced, whatever its state: the stale period goes on, and the run stays for
            // inspection. Its outcome, a cancellation say, settles nothing for the
            // current revision.
            Some((_, false)) => {}
            Some((RunState::Succeeded, true)) => {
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
            // a failed or cancelled run is not repeated until the head changes
            Some((RunState::Failed | RunState::Cancelled, true)) => p.done = Some(at),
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
    // A definition that is no longer an enabled `classify` one, as one replaced by an
    // ordinary kind of the same name, takes no automatic submission.
    let Some(revision) = revision.as_deref() else {
        return;
    };
    let quiet = now.duration_since(p.changed) >= s.debounce();
    let forced = now.duration_since(p.since) >= s.max_delay();
    if !quiet && !forced {
        return;
    }
    if p.retry_at.is_some_and(|at| now < at) {
        return;
    }
    // another submitter's run of the definition's current revision classifies the head
    // as well, and a scan that fails counts as one
    if jobs
        .waiting_at_revision(&s.definition, revision)
        .unwrap_or(true)
    {
        return;
    }
    // The key names this process's epoch, so the first run after a restart classifies
    // again and restores the kept classification that the restart lost, and the setting's
    // activation, so a setting that returns to an earlier value runs again. A key that
    // this activation already used replays its run, whose state the next tick reads.
    let key = format!(
        "auto:{}:{}:{head}:{}",
        jobs.epoch().simple(),
        p.activation.simple(),
        &digest[digest.len().saturating_sub(16)..]
    );
    let submission = Submission {
        checkpoint: s
            .activation
            .as_deref()
            .map(|a| format!("{AUTO_ACTIVATION_PREFIX}{a}")),
        message: Some(format!(
            "jobs: automatic classification after commit {head}"
        )),
        ..Submission::new(&s.definition, s.payload.clone(), &key)
    };
    // The submission is admitted only under the revision read above, so a definition
    // replaced meanwhile by another kind cannot take the payload.
    match jobs.submit_at_revision(&submission, revision, &worker) {
        Ok(submitted) => {
            tracing::info!(target: "sparkles::jobs::classify", dataset = %ds.name, run = %submitted.run, head, replayed = submitted.replayed, "automatic classification submitted");
            p.run = Some((submitted.run, head));
            p.since = now;
            p.retry_at = None;
            p.backoff = Duration::ZERO;
        }
        // A refused submission, as when the dataset's queue is full, leaves the head
        // unclassified, so it is tried again after a delay that grows while it is refused.
        Err(error) => {
            p.backoff = if p.backoff.is_zero() {
                s.debounce().clamp(MIN_RETRY, MAX_RETRY)
            } else {
                (p.backoff * 2).min(MAX_RETRY)
            };
            p.retry_at = Some(now + p.backoff);
            tracing::warn!(target: "sparkles::jobs::classify", dataset = %ds.name, %error, retry_seconds = p.backoff.as_secs_f64(), "automatic classification submission failed");
        }
    }
}

/// Run the built-in worker and the automatic classification until the server drains.
pub fn spawn(st: &Arc<AppState>) {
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
                        tracing::warn!(target: "sparkles::jobs::classify", %error, "classification task failed");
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
            let Some(permit) = st.workers.enter() else {
                break;
            };
            let (auto_st, auto) = (st.clone(), pending.clone());
            if let Err(error) = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                auto_tick(&auto_st, &mut auto.lock(), Instant::now());
                drop(auto_st);
            })
            .await
            {
                tracing::warn!(target: "sparkles::jobs::classify", %error, "automatic classification tick failed");
            }
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            let busy: Vec<String> = active.values().map(|(n, _)| n.clone()).collect();
            let Some(permit) = st.workers.enter() else {
                break;
            };
            let scan = st.clone();
            let eligible = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                scan.datasets()
                    .into_iter()
                    .filter(|(name, ds)| !busy.contains(name) && waiting(ds, now_ms))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for (name, ds) in eligible {
                if tasks.len() >= DISPATCH_CONCURRENCY || !ready(&st) {
                    break;
                }
                let Some(permit) = st.workers.enter() else {
                    break;
                };
                let st2 = st.clone();
                // the shutdown sets it as the drain starts, before this loop's next tick
                let stop = st.builtin_stops.register();
                let stop2 = stop.clone();
                let task = tasks.spawn_blocking(move || {
                    let _permit = permit;
                    run_once(&st2, &ds, &stop2);
                    drop((ds, st2));
                });
                active.insert(task.id(), (name, stop));
            }
        }
        // the drain already stopped the runs, which record a transient failure for a
        // later attempt, and a supervisor that ends otherwise stops them here
        for (_, stop) in active.values() {
            stop.store(true, Ordering::Release);
        }
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                tracing::warn!(target: "sparkles::jobs::classify", %error, "classification task failed");
            }
        }
    });
}

#[test]
fn durable_memory_is_independent_of_queries_and_still_subject_to_the_pool() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = AppState::new(
        dir.path(),
        sparkles::store::StoreOptions::default(),
        Duration::from_secs(7),
    )
    .unwrap();
    let ds = st.attach("ds", crate::state::DbType::Mem, None).unwrap();
    ds.dataset
        .update("INSERT DATA { <urn:A> a <http://www.w3.org/2002/07/owl#Class> }")
        .unwrap();
    let run = |opts: &sparkles::sparql::QueryOptions| {
        ds.dataset
            .ontology()
            .classify(&Default::default(), &Default::default(), opts)
    };
    st.limits.query_memory_bytes = Some(1);
    assert!(run(&worker_options(&st, &ds)).is_err());
    st.limits.classify_memory_bytes = Some(64 << 20);
    let mut opts = worker_options(&st, &ds);
    assert!(opts.deadline.is_none() && opts.timeout.is_none());
    let pool = opts.pool.replace(sparkles::sparql::pool::QueryPool::new(1));
    assert!(run(&opts).is_err());
    opts.pool = pool;
    run(&opts).unwrap();
}
