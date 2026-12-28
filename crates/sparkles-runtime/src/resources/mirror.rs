//! Mirrors of catalog sources (spec C30, phase 3B).
//!
//! A mirror is a dataset whose graph holds one version of a resource and which only a
//! promotion writes ([`sparkles::mirror`]). A promotion is a run of the dataset's durable
//! jobs. It replaces the graph in one commit with a source manifest, under the run's lease,
//! and then ends the run. The newest manifest since the graph became the mirror is its current
//! version, so a run that is repeated after a crash finds its own commit and changes
//! nothing.

use super::export::{self, GraphSelection, Graphs};
use super::load;
use super::recipe::{self, DocumentKind, Format, Input, Plan, Recipe};
use super::task::{self, Progress};
use super::{Error, Pin};
use crate::auth::Principal;
use crate::http::{ApiResult, err_code};
use crate::jobs::durable_principal;
use crate::state::{AppState, Dataset};
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use oxrdf::NamedNode;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sparkles::guard::WriteOptions;
use sparkles::jobs::{
    Caller, Claimed, Definition, Failure, Jobs, KIND_SOURCE_MIRROR, ListFilter, Publication,
    RunView, SOURCE_MIRROR_SUBMITTER, SOURCE_MIRROR_WORKER, State as RunState, Submission,
};
use sparkles::managed::{OwnerEntry, OwnerKind};
use sparkles::mirror::{PROFILE, Settings};
use sparkles::store::Store;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The job definition of a mirror dataset, which has the name of its kind.
const DEFINITION: &str = KIND_SOURCE_MIRROR;
/// How often a promotion checks that it still holds its run.
const CHECK: Duration = Duration::from_secs(1);
/// The most runs that a scan reads at once.
const PAGE: usize = 1_000;
/// How often it renews the lease, which is several times longer.
const RENEW: Duration = Duration::from_secs(120);

/// The datasets whose promotions run in this process.
#[derive(Default)]
pub struct Running {
    datasets: Arc<Mutex<BTreeSet<Uuid>>>,
    /// Held while a request replaces the waiting runs with its own.
    submitting: Mutex<()>,
}

struct Turn {
    datasets: Arc<Mutex<BTreeSet<Uuid>>>,
    id: Uuid,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.datasets.lock().remove(&self.id);
    }
}

impl Running {
    fn turn(&self, ds: &Dataset) -> Option<Turn> {
        let id = ds.store.dataset_id();
        self.datasets.lock().insert(id).then(|| Turn {
            datasets: self.datasets.clone(),
            id,
        })
    }
}

/// Where a mirror goes.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    dataset: String,
    graph: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Payload {
    resource: String,
    version: String,
    graph: String,
    /// The [identity](recipe::identity) of the files that the version named when it was
    /// asked for, since its name alone can come back with others.
    files: String,
    /// The principal whose grants the run needs when it executes.
    requested_by: String,
}

impl Payload {
    fn pin(&self) -> Pin {
        Pin {
            resource: self.resource.clone(),
            version: self.version.clone(),
        }
    }

    /// Whether `settings` are those of the mirror that the run writes.
    fn writes(&self, settings: Option<&Settings>) -> bool {
        settings.is_some_and(|s| s.mirrors(&self.resource, &self.graph))
    }

    fn recipe(&self) -> Recipe {
        Recipe {
            format: Format,
            kind: DocumentKind::Recipe,
            inputs: vec![Input {
                source: self.pin(),
                graph: self.graph.clone(),
                files: None,
                rdf_format: None,
            }],
            prefixes: Default::default(),
            recommended_indexes: Default::default(),
        }
    }
}

/// The answer of a promotion.
#[derive(Serialize)]
struct Mirrored {
    resource: String,
    version: String,
    dataset: String,
    graph: String,
    /// The commit that holds the version.
    commit: u64,
    /// Whether the mirror got it after the request, and did not hold it already.
    changed: bool,
}

fn submitter() -> Caller {
    Caller::admin(NamedNode::new_unchecked(SOURCE_MIRROR_SUBMITTER))
}

fn worker() -> Caller {
    Caller::admin(NamedNode::new_unchecked(SOURCE_MIRROR_WORKER))
}

fn conflict(code: &'static str, message: impl Into<String>) -> crate::http::ApiError {
    err_code(StatusCode::CONFLICT, code, message.into())
}

/// What `store` mirrors.
pub(super) fn settings(store: &Store) -> sparkles::Result<Option<Settings>> {
    store
        .managed_settings(OwnerKind::Mirror)?
        .map(|bytes| Settings::from_slice(&bytes))
        .transpose()
}

fn holds(store: &Store, graph: &str) -> sparkles::Result<bool> {
    let snapshot = store.snapshot();
    let mut covered = export::snapshot_coverage(&snapshot, None, GraphSelection::All);
    covered(Graphs::Named(graph))
}

/// The commit and the plan of the promotion that wrote a mirror last. The graph itself does
/// not tell, since a version can be empty.
pub(super) fn current(
    st: &AppState,
    store: &Store,
    mirrored: &Settings,
    opts: &WriteOptions,
) -> ApiResult<Option<(u64, Plan)>> {
    promoted(st, store, mirrored, store.head_commit().seq, opts)
}

/// The last promotion up to the commit `through`. It takes no writer lock.
fn promoted(
    st: &AppState,
    store: &Store,
    mirrored: &Settings,
    mut through: u64,
    opts: &WriteOptions,
) -> ApiResult<Option<(u64, Plan)>> {
    loop {
        let commits = store.source_manifest_commits(through, 128);
        let Some(oldest) = commits.last().copied() else {
            return Ok(None);
        };
        for seq in commits {
            opts.check()?;
            if seq <= mirrored.since {
                return Ok(None);
            }
            let manifest = load::read_manifest_for_export(&st.resources, store, seq)?;
            if manifest.graphs.iter().any(|(g, _)| *g == mirrored.graph) {
                return Ok(Some((seq, load::read_manifest(store, seq)?.plan)));
            }
        }
        let Some(next) = oldest.checked_sub(1) else {
            return Ok(None);
        };
        through = next;
    }
}

/// The commit of the version that a run asks for, when the mirror already holds it.
fn held(
    st: &AppState,
    ds: &Dataset,
    wanted: &Payload,
    opts: &WriteOptions,
) -> ApiResult<Option<u64>> {
    let Some(mirrored) = settings(&ds.store)?.filter(|s| wanted.writes(Some(s))) else {
        return Ok(None);
    };
    Ok(current(st, &ds.store, &mirrored, opts)?
        .filter(|(_, plan)| recipe::identity(&plan.files) == wanted.files)
        .map(|(commit, _)| commit))
}

/// Refuse a promotion that `p` may not start or that the dataset cannot take, before a
/// task is listed. Returns the identity of the files that the version names now.
fn admit(
    st: &AppState,
    p: &Principal,
    name: &str,
    wanted: &Payload,
) -> ApiResult<(Arc<Dataset>, String)> {
    st.resources.grants.view(p).changes(&wanted.resource)?;
    // the refusal does not tell whether the dataset exists
    if !p.admin_everywhere(name) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "forbidden",
            format!("a mirror in the dataset {name} needs admin access to the whole dataset"),
        ));
    }
    let ds = crate::http::main_dataset(st, name)?;
    if requester(st, name, &wanted.requested_by).is_none() {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "forbidden",
            "a promotion outlives its request, so it needs a configured user or token",
        ));
    }
    let opts = WriteOptions::default();
    let (plan, _) = load::admitted(st, &ds, p, &wanted.recipe(), None, &opts)?;
    vacant(st, &ds.store, wanted, &opts)?;
    Ok((ds, recipe::identity(&plan.files)))
}

/// The requester with the grants that it has now, while it administers the dataset.
fn requester(st: &AppState, name: &str, id: &str) -> Option<Principal> {
    durable_principal(st, id).filter(|p| p.admin_everywhere(name))
}

/// Whether the mirror `old` got a version up to the commit `through`, which can be an empty
/// one, or holds other data.
fn occupied(
    st: &AppState,
    store: &Store,
    old: &Settings,
    through: u64,
    opts: &WriteOptions,
) -> ApiResult<bool> {
    Ok(holds(store, &old.graph)? || promoted(st, store, old, through, opts)?.is_some())
}

/// A dataset mirrors one resource in one graph. Neither changes once a version was
/// promoted, and a graph with other data never becomes a mirror.
fn vacant(st: &AppState, store: &Store, wanted: &Payload, opts: &WriteOptions) -> ApiResult<()> {
    let old = settings(store)?;
    if wanted.writes(old.as_ref()) {
        return Ok(());
    }
    if let Some(old) = old
        && occupied(st, store, &old, store.head_commit().seq, opts)?
    {
        return Err(conflict(
            "mirror-exists",
            format!(
                "the dataset mirrors {} in the graph <{}>",
                old.resource, old.graph
            ),
        ));
    }
    if holds(store, &wanted.graph)? {
        return Err(conflict(
            "mirror-graph-in-use",
            format!("the graph <{}> already holds data", wanted.graph),
        ));
    }
    Ok(())
}

/// Give the graph to the mirror owner and define its job.
fn enable(st: &AppState, ds: &Dataset, wanted: &Payload, opts: &WriteOptions) -> ApiResult<()> {
    let jobs = ds.dataset.jobs();
    let mut defined = jobs.settings()?.settings;
    let definition = Definition::source_mirror();
    match defined.definitions.get(DEFINITION) {
        Some(d) if d.kind != KIND_SOURCE_MIRROR => {
            return Err(conflict(
                "job-definition-conflict",
                format!("the job definition {DEFINITION} has the kind {}", d.kind),
            ));
        }
        Some(d) if *d == definition && defined.enabled => {}
        _ => {
            defined.enabled = true;
            defined.definitions.insert(DEFINITION.into(), definition);
            jobs.configure(&defined)?;
        }
    }

    let store = &ds.store;
    let revision = store.managed_revision()?;
    let old = settings(store)?;
    if wanted.writes(old.as_ref()) {
        return Ok(());
    }
    let since = store.head_commit().seq;
    let new = Settings::new(&wanted.resource, &wanted.graph, since);
    let bytes = new.to_vec();
    let entry = OwnerEntry::for_settings(PROFILE, vec![new.graph.clone()], &bytes);
    store.enable_managed_when(
        OwnerKind::Mirror,
        entry,
        &bytes,
        revision,
        Default::default(),
        || {
            // a promotion or a write since `vacant` can have filled one of them
            if let Some(old) = &old {
                // The writer lock is held, so no commit is pending. Asking for the head
                // would take that lock again.
                let taken = occupied(st, store, old, u64::MAX, opts).map_err(|e| {
                    let reason = e.1["error"].as_str();
                    sparkles::Error::Conflict(
                        reason.unwrap_or("the mirror cannot be read").to_owned(),
                    )
                })?;
                if taken {
                    return Err(sparkles::Error::Conflict(format!(
                        "the dataset mirrors {} in the graph <{}>",
                        old.resource, old.graph
                    )));
                }
            }
            if holds(store, &new.graph)? {
                return Err(sparkles::Error::Conflict(format!(
                    "the graph <{}> holds data",
                    new.graph
                )));
            }
            // an ordinary load meanwhile would pass for a promotion
            let newest = store.source_manifest_commits(u64::MAX, 1);
            if newest.first().is_some_and(|seq| *seq > since) {
                return Err(sparkles::Error::Conflict(
                    "a source was loaded into the dataset meanwhile".into(),
                ));
            }
            Ok(())
        },
    )?;
    Ok(())
}

/// What a request leads to.
enum Submitted {
    /// The mirror already holds the version since this commit.
    Held(u64),
    Run(Uuid),
}

/// Show `visit` every run of the definition that has not ended. The pages follow the order of
/// submission, which never changes, so a run whose state changes during the scan is still
/// seen. One scan for each state would miss a run that moves to a state already scanned.
fn unfinished(
    jobs: &Jobs,
    limit: usize,
    mut visit: impl FnMut(&RunView) -> ApiResult<()>,
) -> ApiResult<()> {
    let filter = ListFilter {
        definition: Some(DEFINITION.into()),
        limit: Some(limit),
        ..Default::default()
    };
    let mut cursor = None;
    loop {
        let page = jobs.list_page(&filter, &submitter(), cursor)?;
        for run in page.runs.iter().filter(|run| !run.state.terminal()) {
            visit(run)?;
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(());
        }
    }
}

/// Queue the run, or join the one that promotes the same files. The newest request
/// decides, so every other unfinished run is cancelled, also when the mirror already holds
/// what is asked for. That is known only while no promotion runs, which `idle` tells.
fn submit(
    st: &AppState,
    ds: &Dataset,
    wanted: &Payload,
    opts: &WriteOptions,
    idle: bool,
) -> ApiResult<Submitted> {
    let _one = st.resources.mirrors.submitting.lock();
    let jobs = ds.dataset.jobs();
    let caller = submitter();
    let mut same = None;
    let mut others = Vec::new();
    unfinished(&jobs, PAGE, |run| {
        let runs_now = matches!(run.state, RunState::Leased | RunState::Queued);
        let matches = runs_now
            && same.is_none()
            && jobs
                .payload(run.id, &caller)?
                .and_then(|v| serde_json::from_value::<Payload>(v).ok())
                .is_some_and(|p| {
                    p.pin() == wanted.pin() && p.graph == wanted.graph && p.files == wanted.files
                });
        if matches {
            same = Some(run.id);
        } else {
            others.push(run.id);
        }
        Ok(())
    })?;
    for run in others {
        cancel(ds, run)?;
    }
    if idle && let Some(commit) = held(st, ds, wanted, opts)? {
        return Ok(Submitted::Held(commit));
    }
    if let Some(run) = same {
        return Ok(Submitted::Run(run));
    }
    let payload = serde_json::to_value(wanted).map_err(|e| Error::Io(e.to_string()))?;
    let key = format!("source-mirror:{}", Uuid::new_v4());
    let mut submission = Submission::new(DEFINITION, payload, &key);
    submission.message = Some(format!("mirror {} {}", wanted.resource, wanted.version));
    Ok(Submitted::Run(jobs.submit(&submission, &caller)?.run))
}

/// Cancel `run` unless it has ended meanwhile.
fn cancel(ds: &Dataset, run: Uuid) -> ApiResult<()> {
    let jobs = ds.dataset.jobs();
    if let Err(e) = jobs.cancel(run, &submitter()) {
        let ended = jobs
            .get(run, &submitter())?
            .is_none_or(|v| v.state.terminal());
        if !ended {
            return Err(e.into());
        }
    }
    Ok(())
}

fn stopping(st: &AppState) -> bool {
    st.phase() == crate::obs::Phase::Draining || st.resources.stop.load(Ordering::Relaxed)
}

fn claim(ds: &Dataset) -> sparkles::Result<Option<Claimed>> {
    let definitions = [DEFINITION.to_owned()];
    ds.dataset
        .jobs()
        .claim_with_fence(&definitions, &worker(), false, |_, _| Ok(Some(())))
}

/// Promote a version for a request, which follows its run to the end.
fn promote(
    st: &Arc<AppState>,
    p: &Principal,
    name: &str,
    wanted: &Payload,
    opts: &WriteOptions,
    progress: &Progress,
) -> ApiResult<Mirrored> {
    let (ds, files) = admit(st, p, name, wanted)?;
    let wanted = &Payload {
        files,
        ..wanted.clone()
    };
    let answer = |commit, changed| Mirrored {
        resource: wanted.resource.clone(),
        version: wanted.version.clone(),
        dataset: name.to_owned(),
        graph: wanted.graph.clone(),
        commit,
        changed,
    };
    // With the turn first, the background worker leaves the run to this request.
    let mut turn = st.resources.mirrors.turn(&ds);
    enable(st, &ds, wanted, opts)?;
    // A run commits the version before it ends, so the mirror can already hold the version
    // while this request joins the run that wrote it.
    let before = ds.store.head_commit().seq;
    let run = match submit(st, &ds, wanted, opts, turn.is_some())? {
        Submitted::Held(commit) => return Ok(answer(commit, false)),
        Submitted::Run(run) => run,
    };
    tracing::info!(
        target: "sparkles::audit",
        event = "resource_mirror",
        resource = wanted.resource.as_str(),
        dataset = name,
        principal = p.id().as_str()
    );
    let jobs = ds.dataset.jobs();
    loop {
        if let Err(e) = opts.check() {
            // a server that stops leaves the run to its next start
            if !stopping(st) {
                cancel(&ds, run)?;
            }
            return Err(e.into());
        }
        let ended = || conflict("mirror-superseded", "another request ended this promotion");
        let view = jobs.get(run, &submitter())?.ok_or_else(ended)?;
        match view.state {
            RunState::Succeeded => {
                let commit = held(st, &ds, wanted, opts)?.ok_or_else(ended)?;
                return Ok(answer(commit, commit > before));
            }
            RunState::Failed => {
                let reason = view.reason.unwrap_or_else(|| "the promotion failed".into());
                return Err(conflict("mirror-failed", reason));
            }
            RunState::Cancelled => return Err(ended()),
            _ => {}
        }
        if turn.is_none() {
            turn = st.resources.mirrors.turn(&ds);
        }
        if turn.is_some()
            && let Some(job) = claim(&ds)?
        {
            if job.run == run {
                return execute(st, name, &ds, &job, opts, progress, true)
                    .map(|(commit, changed)| answer(commit, changed));
            }
            // an expired run of an earlier process
            let none = Progress::default();
            let _ = execute(st, name, &ds, &job, &WriteOptions::default(), &none, false);
            continue;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Run a claimed promotion and record its end. A failure is final for a request, which
/// reports it. Without one, a failure of the origin or the server is tried again.
fn execute(
    st: &Arc<AppState>,
    name: &str,
    ds: &Dataset,
    job: &Claimed,
    opts: &WriteOptions,
    progress: &Progress,
    requested: bool,
) -> ApiResult<(u64, bool)> {
    let lost = Arc::new(AtomicBool::new(false));
    let result = run(st, name, ds, job, opts, progress, &lost);
    let jobs = ds.dataset.jobs();
    let recorded = match &result {
        Ok((commit, _)) => {
            let mut p = Publication::new(Uuid::new_v4());
            p.checkpoint = job.payload["version"].as_str().map(str::to_owned);
            p.message = Some(format!("source-mirror in commit {commit}"));
            jobs.publish(job.run, &job.token, &p, &worker()).map(|_| ())
        }
        Err(_) if lost.load(Ordering::Relaxed) => {
            return Err(conflict(
                "mirror-superseded",
                "another request ended this promotion",
            ));
        }
        // the lease ends with this process, and the next start runs it again
        Err(_) if stopping(st) => Ok(()),
        Err(_) if opts.check().is_err() => jobs.cancel(job.run, &submitter()).map(|_| ()),
        Err(e) => {
            let reason = e.1["error"].as_str().unwrap_or("the promotion failed");
            let failure = Failure {
                transient: !requested && e.status().is_server_error(),
                reason: reason.chars().take(500).collect(),
                retry_after_ms: None,
            };
            jobs.fail(job.run, &job.token, &failure, None, &worker())
                .map(|_| ())
        }
    };
    if let Err(e) = recorded {
        // The commit stands. The run ends when it is claimed again after its lease.
        tracing::warn!(target: "sparkles::resources", dataset = name, run = %job.run, error = %e, "the end of a promotion was not recorded");
    }
    result
}

fn run(
    st: &Arc<AppState>,
    name: &str,
    ds: &Dataset,
    job: &Claimed,
    opts: &WriteOptions,
    progress: &Progress,
    lost: &Arc<AtomicBool>,
) -> ApiResult<(u64, bool)> {
    let refuse = |message: &str| conflict("mirror-failed", message);
    let jobs = ds.dataset.jobs();
    let submitted = jobs
        .get(job.run, &worker())?
        .is_some_and(|v| v.principal == SOURCE_MIRROR_SUBMITTER);
    if !submitted || job.kind != KIND_SOURCE_MIRROR || job.kind_version != 1 {
        return Err(refuse("the run was not submitted by the mirror route"));
    }
    let wanted: Payload = serde_json::from_value(job.payload.clone())
        .map_err(|_| refuse("the run has an unknown payload"))?;
    if !wanted.writes(settings(&ds.store)?.as_ref()) {
        return Err(refuse(
            "the dataset no longer mirrors this resource and graph",
        ));
    }
    let p = requester(st, name, &wanted.requested_by)
        .ok_or_else(|| refuse("the requester may no longer administer the dataset"))?;
    if let Some(commit) = held(st, ds, &wanted, opts)? {
        return Ok((commit, false));
    }

    // Checked again right before the commit publishes, with the roles of that moment.
    let lease: load::Lease = {
        let (st, jobs, name) = (Arc::downgrade(st), jobs.clone(), name.to_owned());
        let (run, token, by) = (job.run, job.token.clone(), wanted.requested_by.clone());
        Arc::new(move || {
            jobs.check_lease_live(run, &token, None, &worker())?;
            st.upgrade()
                .and_then(|st| requester(&st, &name, &by))
                .ok_or_else(|| {
                    sparkles::Error::NotPermitted(
                        "the requester may no longer administer the dataset".into(),
                    )
                })
        })
    };
    let promotion = load::Promotion {
        files: wanted.files.clone(),
        lease,
    };
    let ended = sparkles::task::Cancellation::from_flags([lost.clone()]);
    let opts = WriteOptions {
        cancellation: Some(
            opts.cancellation
                .as_ref()
                .map_or_else(|| ended.clone(), |c| c.combine(&ended)),
        ),
        ..opts.clone()
    };
    let loaded = std::thread::scope(|scope| {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (jobs, lost) = (&jobs, &**lost);
        scope.spawn(move || {
            let mut renewed = Instant::now();
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(CHECK) {
                let kept = if renewed.elapsed() >= RENEW {
                    renewed = Instant::now();
                    jobs.renew(job.run, &job.token, None, None, &worker())
                        .map(|_| ())
                } else {
                    jobs.check_lease_live(job.run, &job.token, None, &worker())
                };
                if kept.is_err() {
                    lost.store(true, Ordering::Relaxed);
                    return;
                }
            }
        });
        let loaded = load::execute_with(
            st,
            ds,
            &p,
            wanted.recipe(),
            None,
            opts,
            progress,
            Some(promotion),
        );
        drop(done);
        loaded
    })?;
    Ok((loaded.receipt.commit.seq, true))
}

/// Continue the promotions that a stopped server left, and those that wait to run again.
#[doc(hidden)]
pub fn tick(st: &Arc<AppState>, runtime: &tokio::runtime::Handle) {
    let definitions = [DEFINITION.to_owned()];
    for (name, ds) in st.datasets() {
        if !matches!(settings(&ds.store), Ok(Some(_)))
            || !matches!(ds.dataset.jobs().has_due(&definitions, &worker()), Ok(true))
        {
            continue;
        }
        let Some(turn) = st.resources.mirrors.turn(&ds) else {
            continue;
        };
        let Some(permit) = st.workers.enter() else {
            return;
        };
        let (state, runtime) = (st.clone(), runtime.clone());
        let started = std::thread::Builder::new()
            .name("source-mirror".into())
            .spawn(move || {
                let (_permit, _turn) = (permit, turn);
                let _runtime = runtime.enter();
                while !stopping(&state) {
                    let job = match claim(&ds) {
                        Ok(Some(job)) => job,
                        Ok(None) => return,
                        Err(e) => {
                            tracing::warn!(target: "sparkles::resources", dataset = %name, error = %e, "cannot claim a promotion");
                            return;
                        }
                    };
                    let opts = WriteOptions::default();
                    let progress = Progress::default();
                    if let Err(e) = execute(&state, &name, &ds, &job, &opts, &progress, false) {
                        tracing::warn!(target: "sparkles::resources", dataset = %name, reason = %e.1, "a promotion failed");
                    }
                }
            });
        if let Err(e) = started {
            tracing::warn!(target: "sparkles::resources", error = %e, "cannot start a promotion");
            return;
        }
    }
}

/// `POST /api/v1/server/catalog/resources/{id}/versions/{version}/mirror`
pub(super) async fn mirror(
    State(st): State<Arc<AppState>>,
    Path((resource, version)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    super::manager::view(&st, &p).changes(&resource)?;
    let Target { dataset, graph } = super::manager::parse(&body)?;
    let wanted = Payload {
        resource: resource.clone(),
        version,
        graph,
        // known once the request is admitted
        files: String::new(),
        requested_by: crate::evidence::principal_iri(&p).as_str().to_owned(),
    };
    let (asked, name) = (wanted.clone(), dataset.clone());
    task::respond(
        st,
        p,
        task::MIRROR,
        (resource, dataset.clone()),
        &uri,
        &headers,
        move |st, p| admit(st, p, &dataset, &asked).map(|_| ()),
        move |st, p, opts, progress| promote(st, p, &name, &wanted, opts, progress),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_that_is_claimed_during_the_scan_is_still_found() {
        let ds = sparkles::Dataset::memory();
        let jobs = ds.jobs();
        let mut defined = jobs.settings().unwrap().settings;
        defined.enabled = true;
        defined
            .definitions
            .insert(DEFINITION.into(), Definition::source_mirror());
        jobs.configure(&defined).unwrap();
        let queue = |key: &str| {
            let submission = Submission::new(DEFINITION, serde_json::json!({}), key);
            jobs.submit(&submission, &submitter()).unwrap().run
        };
        let (older, newer) = (queue("older"), queue("newer"));
        let mut seen = Vec::new();
        let scanned = unfinished(&jobs, 1, |run| {
            if seen.is_empty() {
                // the background worker takes the older run between two pages
                let claimed = jobs
                    .claim_run_with_fence(
                        older,
                        DEFINITION,
                        &worker(),
                        KIND_SOURCE_MIRROR,
                        |_, _| Ok(Some(())),
                    )
                    .unwrap();
                assert_eq!(claimed.map(|c| c.run), Some(older));
            }
            seen.push((run.id, run.state));
            Ok(())
        });
        assert!(scanned.is_ok());
        assert_eq!(seen, [(newer, RunState::Queued), (older, RunState::Leased)]);
    }
}
