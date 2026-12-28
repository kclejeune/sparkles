//! `sparkles analysis`: the maintained analyses of a local database directory or of a
//! server (spec F22 §8). An analysis is a private job definition, and each evaluation is
//! a durable job run. A local command evaluates its run in this process. On a server the
//! background reconciler does, and the command names the run's job route.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::jobs::analysis::{Executor, Plan};
use sparkles::jobs::{
    Caller, Definition, Jobs, KIND_ANALYSIS, Settings, SettingsFence, Submission, SubmissionFence,
};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::time::Duration;
#[cfg(feature = "auth")]
use std::time::Instant;
use uuid::Uuid;

/// The principal of a server that runs without authentication, so that the server can
/// go on with an analysis that was defined while it was stopped.
const LOCAL_PRINCIPAL: &str = "urn:x-sparkles:principal:local";

/// The longest `--wait`, one day.
const MAX_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// `--wait`, checked before the command changes anything.
fn wait_seconds(s: &str) -> Result<Duration, String> {
    s.parse::<f64>()
        .ok()
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .filter(|wait| *wait <= MAX_WAIT)
        .ok_or_else(|| format!("give seconds from 0 to {}", MAX_WAIT.as_secs()))
}

#[derive(Args, Debug)]
pub struct AnalysisArgs {
    #[command(subcommand)]
    pub cmd: AnalysisCmd,
    /// Database directory
    #[arg(long, global = true)]
    pub loc: Option<PathBuf>,
    /// text or json
    #[arg(long, global = true, default_value = "text", value_parser = crate::cli::report::text_or_json)]
    pub format: String,
    /// A server to ask instead of a local database (with --dataset); analyses there need
    /// unrestricted admin on the dataset
    #[arg(long, global = true, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, global = true)]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long, global = true)]
    pub insecure_http: bool,
}

#[derive(Subcommand, Debug)]
pub enum AnalysisCmd {
    /// Register an analysis and the named graphs it reads, or change its graphs
    Define {
        name: String,
        /// A named graph the analysis reads (repeat for several)
        #[arg(long = "graph", value_name = "IRI", required = true)]
        graphs: Vec<String>,
        /// The administrator that owns the analysis (default: the existing owner, the
        /// server's caller, or the local principal)
        #[arg(long, value_name = "IRI")]
        principal: Option<String>,
    },
    /// Pin the current commit and evaluate the analysis: a count of the graphs' quads, or
    /// the plan in --plan
    Run {
        name: String,
        #[command(flatten)]
        plan: PlanArgs,
        /// A key that makes a repeated request return the same run
        #[arg(long, value_name = "KEY")]
        idempotency_key: Option<String>,
        /// Wait up to this many seconds for the server to finish the run
        #[arg(long, value_name = "SECONDS", value_parser = wait_seconds)]
        wait: Option<Duration>,
    },
    /// Show the definition with its newest run, or one run by its id
    Status {
        name: String,
        #[arg(long, value_name = "UUID")]
        run: Option<Uuid>,
    },
    /// Show the installed result with its freshness
    Results { name: String },
    /// Evaluate the newest run's plan again when its result is not current
    Reconcile {
        name: String,
        /// Wait up to this many seconds for the server to finish the run
        #[arg(long, value_name = "SECONDS", value_parser = wait_seconds)]
        wait: Option<Duration>,
    },
}

#[derive(Args, Debug, Default)]
pub struct PlanArgs {
    /// Count only the quads with this predicate
    #[arg(long, value_name = "IRI")]
    pub predicate: Option<String>,
    /// Let a server refresh the result when its inputs change
    #[arg(long)]
    pub automatic: bool,
    /// Treat the result as stale after this many milliseconds (at least 1000)
    #[arg(long, value_name = "MS")]
    pub valid_for_ms: Option<u64>,
    /// The configured delivery destination that hears of a changed result
    #[arg(long, value_name = "NAME")]
    pub destination: Option<String>,
    /// A file holding the JSON plan (`-` reads standard input)
    #[arg(
        long = "plan",
        value_name = "FILE",
        conflicts_with_all = ["predicate", "automatic", "valid_for_ms", "destination"]
    )]
    pub file: Option<PathBuf>,
}

impl PlanArgs {
    fn plan(&self) -> Result<Plan> {
        match &self.file {
            Some(f) => serde_json::from_str(&crate::cli::common::read_text(f)?)
                .with_context(|| format!("{}: not an analysis plan", f.display())),
            None => Ok(Plan {
                executor: Executor::Count {
                    predicate: self.predicate.clone(),
                },
                automatic: self.automatic,
                valid_for_ms: self.valid_for_ms,
                destination: self.destination.clone(),
            }),
        }
    }
}

/// Where the analyses are. Both sides answer with the JSON of the jobs routes.
enum Target {
    Local(Jobs),
    #[cfg(feature = "auth")]
    Remote {
        remote: crate::remote::Remote,
        dataset: String,
    },
}

/// The caller of a local command, which has the authority of the database's files and so
/// acts as the definition's owner.
fn owner(principal: &str) -> Result<Caller> {
    let iri = oxrdf::NamedNode::new(principal)
        .with_context(|| format!("{principal:?} is not a principal IRI"))?;
    Ok(Caller::admin(iri))
}

impl Target {
    fn open(a: &AnalysisArgs, opts: StoreOptions) -> Result<Target> {
        if let Some(loc) = &a.loc {
            let ds = crate::cli::common::open_dataset(loc, opts)?;
            return Ok(Target::Local(ds.jobs()));
        }
        #[cfg(feature = "auth")]
        {
            let Some(dataset) = a.dataset.clone() else {
                bail!("give --loc (a local database) or --server URL --dataset NAME");
            };
            let remote = crate::remote::Remote::open(a.server.as_deref(), a.insecure_http)?;
            Ok(Target::Remote { remote, dataset })
        }
        #[cfg(not(feature = "auth"))]
        {
            crate::cli::common::remote_unavailable()
        }
    }

    #[cfg(feature = "auth")]
    fn send(
        remote: &crate::remote::Remote,
        dataset: &str,
        method: reqwest::Method,
        rest: &str,
        body: Option<&J>,
    ) -> Result<J> {
        let ds = crate::cli::common::percent_encode(dataset);
        let path = if rest == "/settings" {
            format!("/api/v1/datasets/{ds}/settings/jobs")
        } else {
            format!("/api/v1/datasets/{ds}/jobs{rest}")
        };
        crate::cli::common::send_remote_json(remote, method, &path, Some(dataset), body)
    }

    /// The status of the jobs settings, whose `settings` member is what is stored.
    fn settings(&self) -> Result<(J, Settings)> {
        let status = match self {
            Target::Local(jobs) => serde_json::to_value(jobs.settings()?)?,
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                Self::send(remote, dataset, reqwest::Method::GET, "/settings", None)?
            }
        };
        let settings = serde_json::from_value(status["settings"].clone())
            .context("the jobs settings cannot be read by this release")?;
        Ok((status, settings))
    }

    /// Record settings derived from registry revision `revision`, only while no run of
    /// the analysis `name` is pending. The caller may not see such a run, since it is
    /// private to its owner, so the store decides under the writer.
    fn configure(&self, settings: &Settings, revision: u64, name: &str) -> Result<J> {
        match self {
            Target::Local(jobs) => {
                let fence = SettingsFence {
                    revision: Some(revision),
                    idle_analysis: Some(name.into()),
                };
                Ok(serde_json::to_value(
                    jobs.configure_when(settings, &fence)?,
                )?)
            }
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let mut body = serde_json::to_value(settings)?;
                body["expect"] = json!({ "revision": revision, "idleAnalysis": name });
                Self::send(
                    remote,
                    dataset,
                    reqwest::Method::PUT,
                    "/settings",
                    Some(&body),
                )
            }
        }
    }

    /// The owner of a new definition when the command names none.
    fn default_principal(&self) -> Result<String> {
        match self {
            Target::Local(_) => Ok(LOCAL_PRINCIPAL.into()),
            #[cfg(feature = "auth")]
            Target::Remote { remote, .. } => {
                let who = crate::cli::common::send_remote_json(
                    remote,
                    reqwest::Method::GET,
                    "/api/v1/auth/me",
                    None,
                    None,
                )?;
                caller_principal(&who["principal"])
                    .context("the server did not name its caller; give --principal")
            }
        }
    }

    /// Submit `plan` under the definition that this command read, and only as the
    /// successor of `after` when it is given. Either change since then is a conflict.
    /// The answer is the run as the receipt of the submission describes it, without the
    /// `analysis` member.
    fn submit(
        &self,
        name: &str,
        def: &Definition,
        plan: &Plan,
        key: &str,
        after: Option<Uuid>,
    ) -> Result<J> {
        let revision = def.revision();
        let receipt = match self {
            Target::Local(jobs) => {
                let submission = Submission::new(name, serde_json::to_value(plan)?, key);
                let fence = SubmissionFence {
                    revision: Some(revision),
                    predecessor: after,
                };
                let caller = owner(&def.submitters[0])?;
                serde_json::to_value(jobs.submit_when(&submission, &caller, true, &fence)?)?
            }
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let mut body = json!({
                    "definition": name,
                    "payload": plan,
                    "idempotencyKey": key,
                    "expectedRevision": revision,
                });
                if let Some(after) = after {
                    body["expectedPredecessor"] = json!(after);
                }
                Self::send(remote, dataset, reqwest::Method::POST, "", Some(&body))?
            }
        };
        Ok(json!({
            "id": run_id(&receipt["run"])?,
            "kind": KIND_ANALYSIS,
            "definition": name,
            "state": receipt["state"],
        }))
    }

    /// A page of the visible runs of the definition, newest first.
    fn page(
        &self,
        name: &str,
        principal: &str,
        state: Option<&str>,
        cursor: Option<u64>,
    ) -> Result<J> {
        const LIMIT: usize = 20;
        match self {
            Target::Local(jobs) => {
                let filter = sparkles::jobs::ListFilter {
                    state: state
                        .map(|s| serde_json::from_value(s.into()))
                        .transpose()?,
                    definition: Some(name.into()),
                    limit: Some(LIMIT),
                };
                Ok(serde_json::to_value(jobs.list_page(
                    &filter,
                    &owner(principal)?,
                    cursor,
                )?)?)
            }
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let name = crate::cli::common::percent_encode(name);
                let state = state.map(|s| format!("&state={s}")).unwrap_or_default();
                let cursor = cursor.map(|c| format!("&cursor={c}")).unwrap_or_default();
                Self::send(
                    remote,
                    dataset,
                    reqwest::Method::GET,
                    &format!("?limit={LIMIT}&definition={name}{state}{cursor}"),
                    None,
                )
            }
        }
    }

    /// The first answer of `pick` over the visible analysis runs of the definition,
    /// newest first. The name may also have runs of another kind, from before it was
    /// an analysis.
    fn find<T>(
        &self,
        name: &str,
        principal: &str,
        state: Option<&str>,
        pick: impl Fn(Uuid) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let mut cursor = None;
        loop {
            let page = self.page(name, principal, state, cursor)?;
            for run in page["runs"].as_array().into_iter().flatten() {
                if run["kind"] == KIND_ANALYSIS
                    && let Some(found) = pick(run_id(&run["id"])?)?
                {
                    return Ok(Some(found));
                }
            }
            cursor = page["nextCursor"].as_u64();
            if cursor.is_none() {
                return Ok(None);
            }
        }
    }

    fn newest(&self, name: &str, principal: &str) -> Result<Option<Uuid>> {
        self.find(name, principal, None, |id| Ok(Some(id)))
    }

    /// The run whose result is installed: the one published result that no later one
    /// has superseded.
    fn installed(&self, name: &str, principal: &str) -> Result<Option<J>> {
        self.find(name, principal, Some("succeeded"), |id| {
            let view = self.get(id, principal)?;
            Ok(installed(&view).then_some(view))
        })
    }

    /// A run with its `analysis` member, as `GET /api/v1/datasets/{ds}/jobs/{id}` answers it.
    fn get(&self, run: Uuid, principal: &str) -> Result<J> {
        self.get_within(run, principal, None)?
            .with_context(|| format!("the server did not answer about run {run}"))
    }

    /// [`get`](Self::get), or `None` when a server does not answer within `limit`.
    fn get_within(&self, run: Uuid, principal: &str, limit: Option<Duration>) -> Result<Option<J>> {
        let view = match self {
            Target::Local(jobs) => {
                let _ = limit;
                let caller = owner(principal)?;
                let view = jobs
                    .get(run, &caller)?
                    .with_context(|| format!("run {run} is not a visible analysis run"))?;
                let mut view = serde_json::to_value(view)?;
                if let Some(status) = jobs.analysis_status(run, &caller)? {
                    view["analysis"] = serde_json::to_value(status)?;
                }
                view
            }
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let path = format!(
                    "/api/v1/datasets/{}/jobs/{run}",
                    crate::cli::common::percent_encode(dataset)
                );
                let answer = crate::cli::common::get_remote_json_within(
                    remote,
                    &path,
                    Some(dataset),
                    limit,
                )?;
                match answer {
                    Some(view) => view,
                    None => return Ok(None),
                }
            }
        };
        if view["kind"] != KIND_ANALYSIS || !view["analysis"].is_object() {
            bail!("run {run} is not a visible analysis run");
        }
        Ok(Some(view))
    }

    /// The durable identity of a run. No process-local task stands for it.
    fn job(&self, run: Uuid) -> J {
        match self {
            Target::Local(_) => json!({ "run": run }),
            #[cfg(feature = "auth")]
            Target::Remote { dataset, .. } => json!({
                "run": run,
                "href": format!("/api/v1/datasets/{}/jobs/{run}", crate::cli::common::percent_encode(dataset)),
            }),
        }
    }

    /// Bring a run as far as this command takes it: evaluate it here on a local database,
    /// or wait up to `wait` for the server. The run as it is then, and why it did not
    /// succeed. `seen` is the run as the command last read it, which is the answer of a
    /// wait of zero, since that leaves no time to ask the server.
    fn finish(
        &self,
        name: &str,
        def: &Definition,
        seen: J,
        wait: Option<Duration>,
    ) -> Result<(J, Option<String>)> {
        let run = run_id(&seen["id"])?;
        let principal = &def.submitters[0];
        let why = |view: &J| (view["state"] != "succeeded").then(|| ended(view));
        match self {
            Target::Local(jobs) => {
                let _ = wait;
                let view = self.get(run, principal)?;
                // a repeated key can name a run that ended before another one started
                if terminal(&view) {
                    let why = why(&view);
                    return Ok((view, why));
                }
                let caller = owner(principal)?;
                let claimed =
                    jobs.claim_run_with_fence(run, name, &caller, KIND_ANALYSIS, |_, _| {
                        Ok(Some(()))
                    })?;
                let error = match claimed {
                    Some(c) => jobs.evaluate_analysis_with_fence(
                        &c,
                        &caller,
                        Duration::from_millis((def.lease_ms / 2).min(30_000)),
                        || Ok(()),
                    )?,
                    None => None,
                };
                let view = self.get(run, principal)?;
                let why = why(&view).map(|why| match error {
                    Some(e) => format!("{why}: {e}"),
                    None => why,
                });
                Ok((view, why))
            }
            #[cfg(feature = "auth")]
            Target::Remote { .. } => {
                let wait = match wait {
                    Some(wait) if !wait.is_zero() => wait,
                    none => {
                        let view = match none {
                            Some(_) => seen,
                            None => self.get(run, principal)?,
                        };
                        let why = terminal(&view).then(|| why(&view)).flatten();
                        return Ok((view, why));
                    }
                };
                let start = Instant::now();
                let left = || wait.saturating_sub(start.elapsed());
                let mut last = None;
                while !left().is_zero() {
                    let Some(view) = self.get_within(run, principal, Some(left()))? else {
                        break;
                    };
                    if terminal(&view) {
                        let why = why(&view);
                        return Ok((view, why));
                    }
                    last = Some(view);
                    std::thread::sleep(left().min(Duration::from_millis(250)));
                }
                match last {
                    Some(view) => {
                        let why = ended(&view);
                        Ok((view, Some(why)))
                    }
                    None => bail!(
                        "the server accepted run {run} but did not report it within --wait; read it with `analysis status {name} --run {run}`"
                    ),
                }
            }
        }
    }
}

fn run_id(id: &J) -> Result<Uuid> {
    serde_json::from_value(id.clone()).context("the answer names no run")
}

/// The principal IRI that the server records for the caller `/api/v1/auth/me` describes. A
/// personal token acts for its owner.
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
fn caller_principal(principal: &J) -> Option<String> {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const KEPT: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~')
        .remove(b':')
        .remove(b'@')
        .remove(b'!')
        .remove(b'$')
        .remove(b'&')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')')
        .remove(b'*')
        .remove(b'+')
        .remove(b',')
        .remove(b';')
        .remove(b'=');
    let name = match (principal["owner"].as_str(), principal["kind"].as_str()?) {
        (Some(owner), _) => owner.to_owned(),
        (None, kind @ ("local" | "anonymous")) => kind.to_owned(),
        (None, kind) => format!("{kind}:{}", principal["name"].as_str()?),
    };
    Some(format!(
        "urn:x-sparkles:principal:{}",
        utf8_percent_encode(&name, KEPT)
    ))
}

fn terminal(run: &J) -> bool {
    matches!(
        run["state"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    )
}

/// Whether the result of the run `view` is the installed one.
fn installed(view: &J) -> bool {
    let analysis = &view["analysis"];
    !analysis["assessment"].is_null() && analysis["freshness"] != "superseded"
}

/// How a run that did not succeed stands, for an error message.
fn ended(run: &J) -> String {
    let id = run["id"].as_str().unwrap_or("?");
    let state = run["state"].as_str().unwrap_or("?");
    match run["reason"].as_str().filter(|r| !r.is_empty()) {
        Some(reason) => format!("analysis run {id} is {state} ({reason})"),
        None => format!("analysis run {id} is {state}"),
    }
}

/// The definition of an analysis, which always names its one owner.
fn definition<'a>(settings: &'a Settings, name: &str) -> Result<&'a Definition> {
    let def = settings
        .definitions
        .get(name)
        .with_context(|| format!("no analysis {name}; register one with `analysis define`"))?;
    if def.kind != KIND_ANALYSIS || def.submitters.is_empty() {
        bail!("{name} is a {} job, not an analysis", def.kind);
    }
    Ok(def)
}

/// What `reconcile` does about the newest run.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// The run has not ended, so it already is the reconciliation.
    Pending,
    /// Its result holds at the head.
    Current,
    /// Its plan is evaluated again under a new pin.
    Recompute,
}

fn next(name: &str, run: &J, revision: &J) -> Result<Next> {
    if !terminal(run) {
        return Ok(Next::Pending);
    }
    let analysis = &run["analysis"];
    if analysis["manifest"]["jobRevision"] != *revision {
        bail!(
            "the definition of {name} changed after its newest run; start one with `analysis run`"
        );
    }
    if run["state"] == "succeeded" && analysis["freshness"] == "current" {
        return Ok(Next::Current);
    }
    Ok(Next::Recompute)
}

/// The report of a command, and why it exits with an error after printing it.
type Report = (J, Option<String>);

fn define(
    target: &Target,
    name: &str,
    graphs: &[String],
    principal: Option<&str>,
) -> Result<Report> {
    let (status, mut settings) = target.settings()?;
    if !settings.enabled && !status["digest"].is_null() {
        bail!("jobs are disabled in this dataset; enable them in its jobs settings first");
    }
    let old = match settings.definitions.contains_key(name) {
        true => Some(definition(&settings, name)?.clone()),
        false => None,
    };
    let principal = match (principal, &old) {
        (Some(p), _) => p.to_owned(),
        (None, Some(d)) => d.submitters[0].clone(),
        (None, None) => target.default_principal()?,
    };
    owner(&principal)?;
    let base = Definition::analysis(principal, graphs.to_vec());
    let def = match &old {
        // keep the lease and retry policy
        Some(d) => Definition {
            enabled: true,
            graphs: base.graphs,
            workers: base.workers,
            submitters: base.submitters,
            ..d.clone()
        },
        None => base,
    };
    let changed = old.as_ref() != Some(&def);
    let mut revision = status["revisions"][name].clone();
    if changed {
        // a run accepted under the old revision could never be claimed again
        if let Some(d) = &old
            && let Some(run) = target.newest(name, &d.submitters[0])?
        {
            let view = target.get(run, &d.submitters[0])?;
            if !terminal(&view) {
                bail!(
                    "{}; let it end or cancel it before changing {name}",
                    ended(&view)
                );
            }
        }
        settings.enabled = true;
        settings.definitions.insert(name.to_owned(), def.clone());
        let read = status["revision"]
            .as_u64()
            .context("the jobs settings name no revision")?;
        revision = target.configure(&settings, read, name)?["revisions"][name].clone();
    }
    Ok((
        json!({ "name": name, "definition": def, "revision": revision, "changed": changed }),
        None,
    ))
}

fn run_report(target: &Target, name: &str, action: &str, view: J) -> Result<J> {
    let job = target.job(run_id(&view["id"])?);
    Ok(json!({ "name": name, "action": action, "run": view, "job": job }))
}

fn reconcile(target: &Target, name: &str, wait: Option<Duration>) -> Result<Report> {
    let (status, settings) = target.settings()?;
    let def = definition(&settings, name)?;
    let principal = &def.submitters[0];
    let Some(id) = target.newest(name, principal)? else {
        bail!("{name} has no run to reconcile; start one with `analysis run`");
    };
    let view = target.get(id, principal)?;
    let (action, seen) = match next(name, &view, &status["revisions"][name])? {
        Next::Current => return Ok((run_report(target, name, "current", view)?, None)),
        Next::Pending => ("pending", view),
        Next::Recompute => {
            let plan = serde_json::from_value(view["analysis"]["manifest"]["plan"].clone())
                .context("this release cannot read the run's plan")?;
            // The key names the run it replaces, so a repeated request returns one run.
            let key = format!("analysis-reconcile/{id}");
            let run = target.submit(name, def, &plan, &key, Some(id))?;
            ("recompute", run)
        }
    };
    let (view, why) = target.finish(name, def, seen, wait)?;
    Ok((run_report(target, name, action, view)?, why))
}

fn execute(target: &Target, cmd: &AnalysisCmd) -> Result<Report> {
    match cmd {
        AnalysisCmd::Define {
            name,
            graphs,
            principal,
        } => define(target, name, graphs, principal.as_deref()),
        AnalysisCmd::Run {
            name,
            plan,
            idempotency_key,
            wait,
        } => {
            let plan = plan.plan()?;
            let (_, settings) = target.settings()?;
            let def = definition(&settings, name)?;
            let key = match idempotency_key {
                Some(key) => key.clone(),
                None => format!("cli-{}", Uuid::new_v4()),
            };
            let run = target.submit(name, def, &plan, &key, None)?;
            let (view, why) = target.finish(name, def, run, *wait)?;
            Ok((run_report(target, name, "run", view)?, why))
        }
        AnalysisCmd::Status { name, run } => {
            let (status, settings) = target.settings()?;
            let def = definition(&settings, name)?;
            let principal = &def.submitters[0];
            let id = match run {
                Some(id) => Some(*id),
                None => target.newest(name, principal)?,
            };
            let mut out = json!({
                "name": name,
                "definition": def,
                "revision": status["revisions"][name],
                "run": null,
            });
            if let Some(id) = id {
                let view = target.get(id, principal)?;
                if view["definition"] != name.as_str() {
                    bail!("run {id} is not a run of {name}");
                }
                out["run"] = view;
                out["job"] = target.job(id);
            }
            Ok((out, None))
        }
        AnalysisCmd::Results { name } => {
            let (_, settings) = target.settings()?;
            let principal = &definition(&settings, name)?.submitters[0];
            let Some(view) = target.installed(name, principal)? else {
                bail!("{name} has no installed result");
            };
            let analysis = &view["analysis"];
            Ok((
                json!({
                    "name": name,
                    "assessment": analysis["assessment"],
                    "freshness": analysis["freshness"],
                    "commit": analysis["manifest"]["commit"],
                    "checkedCommit": analysis["checkedCommit"],
                    "head": analysis["head"],
                    "job": target.job(run_id(&view["id"])?),
                }),
                None,
            ))
        }
        AnalysisCmd::Reconcile { name, wait } => reconcile(target, name, *wait),
    }
}

pub fn run(a: AnalysisArgs, opts: StoreOptions) -> Result<()> {
    let target = Target::open(&a, opts)?;
    let (out, why) = execute(&target, &a.cmd)?;
    if a.format == "json" {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print!("{}", text(&out));
    }
    match why {
        Some(why) => bail!(why),
        None => Ok(()),
    }
}

fn conclusion_text(c: &J) -> String {
    match c["kind"].as_str() {
        Some("count") => format!("count {}", c["value"]),
        _ => c.to_string(),
    }
}

fn text(out: &J) -> String {
    let word = |v: &J| v.as_str().unwrap_or("?").to_owned();
    let mut lines = Vec::new();
    let name = word(&out["name"]);
    if let Some(def) = out.get("definition") {
        let graphs: Vec<String> = def["graphs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(word)
            .collect();
        let note = match out.get("changed") {
            Some(J::Bool(true)) => ", registered",
            Some(_) => ", unchanged",
            None => "",
        };
        lines.push(format!(
            "{name}: reads {} as {}{note}",
            graphs.join(", "),
            word(&def["submitters"][0])
        ));
    }
    if let Some(run) = out.get("run") {
        if run.is_null() {
            lines.push("no runs".into());
        } else {
            let a = &run["analysis"];
            let mut line = format!("{name}: run {} {}", word(&run["id"]), word(&run["state"]));
            // the receipt of a submission has no assessment yet
            if a.is_object() {
                line += &format!(
                    ", {} at commit {}",
                    word(&a["freshness"]),
                    a["checkedCommit"]
                );
            }
            lines.push(line);
            if let Some(reason) = run["reason"].as_str().filter(|r| !r.is_empty()) {
                lines.push(format!("reason: {reason}"));
            }
            if !a["assessment"].is_null() {
                lines.push(conclusion_text(&a["assessment"]["conclusion"]));
            }
        }
    } else if let Some(assessment) = out.get("assessment") {
        lines.push(format!(
            "{name}: {}, {} at commit {} of {}",
            conclusion_text(&assessment["conclusion"]),
            word(&out["freshness"]),
            out["checkedCommit"],
            out["head"]
        ));
    }
    if let Some(href) = out["job"]["href"].as_str() {
        lines.push(format!("job: {href}"));
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(ds: &sparkles::Dataset) -> Target {
        Target::Local(ds.jobs())
    }

    fn count(name: &str) -> AnalysisCmd {
        AnalysisCmd::Run {
            name: name.into(),
            plan: PlanArgs::default(),
            idempotency_key: None,
            wait: None,
        }
    }

    fn defined(ds: &sparkles::Dataset, name: &str, graphs: &[&str]) -> Result<J> {
        let graphs: Vec<String> = graphs.iter().map(|g| g.to_string()).collect();
        Ok(define(&target(ds), name, &graphs, None)?.0)
    }

    #[test]
    fn the_caller_principal_follows_the_server_encoding() {
        for (who, iri) in [
            (json!({"kind": "local"}), "local"),
            (json!({"kind": "anonymous"}), "anonymous"),
            (json!({"kind": "user", "name": "ann lee"}), "user:ann%20lee"),
            (
                json!({"kind": "oidc", "name": "a/b@example.org"}),
                "oidc:a%2Fb@example.org",
            ),
            (
                json!({"kind": "token", "name": "tok_1", "owner": "user:bob"}),
                "user:bob",
            ),
        ] {
            assert_eq!(
                caller_principal(&who).unwrap(),
                format!("urn:x-sparkles:principal:{iri}")
            );
        }
        assert!(caller_principal(&json!({"kind": "user"})).is_none());
    }

    #[test]
    fn reconciliation_depends_on_the_state_revision_and_freshness() {
        let run = |state: &str, freshness: &str| {
            json!({"id": Uuid::nil(), "state": state,
                   "analysis": {"freshness": freshness, "manifest": {"jobRevision": "r1"}}})
        };
        let decide = |run: &J| next("a", run, &json!("r1"));
        assert_eq!(decide(&run("queued", "unknown")).unwrap(), Next::Pending);
        assert_eq!(decide(&run("retry-wait", "stale")).unwrap(), Next::Pending);
        assert_eq!(decide(&run("succeeded", "current")).unwrap(), Next::Current);
        for (state, freshness) in [
            ("succeeded", "stale"),
            ("succeeded", "unknown"),
            ("failed", "unknown"),
            ("cancelled", "unknown"),
        ] {
            assert_eq!(decide(&run(state, freshness)).unwrap(), Next::Recompute);
        }
        let changed = next("a", &run("succeeded", "stale"), &json!("r2")).unwrap_err();
        assert!(changed.to_string().contains("analysis run"), "{changed}");
    }

    #[test]
    fn a_definition_keeps_other_jobs_and_refuses_unsafe_changes() {
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1 } }")
            .unwrap();
        let out = defined(&ds, "facts", &["urn:g"]).unwrap();
        assert_eq!(out["changed"], true);
        assert_eq!(out["definition"]["submitters"][0], LOCAL_PRINCIPAL);
        let revision = ds.jobs().settings().unwrap().revision;
        assert_eq!(defined(&ds, "facts", &["urn:g"]).unwrap()["changed"], false);
        assert_eq!(ds.jobs().settings().unwrap().revision, revision);

        // the policy of an existing definition and the other definitions are kept
        let mut settings = ds.jobs().settings().unwrap().settings;
        settings.definitions.get_mut("facts").unwrap().lease_ms = 5_000;
        settings
            .definitions
            .insert("collect".into(), Definition::quads(vec!["urn:c".into()]));
        ds.jobs().configure(&settings).unwrap();
        defined(&ds, "facts", &["urn:g", "urn:h"]).unwrap();
        let settings = ds.jobs().settings().unwrap().settings;
        assert_eq!(settings.definitions["facts"].lease_ms, 5_000);
        assert_eq!(settings.definitions["facts"].graphs, ["urn:g", "urn:h"]);
        assert!(settings.definitions.contains_key("collect"));
        assert!(defined(&ds, "collect", &["urn:g"]).is_err());

        // a queued run would be stranded under the old revision
        let plan = PlanArgs::default().plan().unwrap();
        let def = &settings.definitions["facts"];
        target(&ds).submit("facts", def, &plan, "k", None).unwrap();
        let e = defined(&ds, "facts", &["urn:g"]).unwrap_err();
        assert!(e.to_string().contains("queued"), "{e}");
    }

    #[test]
    fn disabled_jobs_are_not_enabled_by_a_definition() {
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::open(dir.path()).unwrap();
        defined(&ds, "facts", &["urn:g"]).unwrap();
        let mut settings = ds.jobs().settings().unwrap().settings;
        settings.enabled = false;
        ds.jobs().configure(&settings).unwrap();
        let e = defined(&ds, "more", &["urn:g"]).unwrap_err();
        assert!(e.to_string().contains("disabled"), "{e}");
    }

    #[test]
    fn local_analyses_run_go_stale_and_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1, 2 ; <urn:q> 3 } }")
            .unwrap();
        let t = target(&ds);
        let results = AnalysisCmd::Results {
            name: "facts".into(),
        };
        let reconcile = AnalysisCmd::Reconcile {
            name: "facts".into(),
            wait: None,
        };
        assert!(execute(&t, &count("facts")).is_err(), "not defined");
        defined(&ds, "facts", &["urn:g"]).unwrap();
        assert!(execute(&t, &results).is_err(), "no result yet");
        assert!(execute(&t, &reconcile).is_err(), "no run yet");

        let predicate = AnalysisCmd::Run {
            name: "facts".into(),
            plan: PlanArgs {
                predicate: Some("urn:p".into()),
                ..Default::default()
            },
            idempotency_key: Some("first".into()),
            wait: None,
        };
        let (first, why) = execute(&t, &predicate).unwrap();
        assert_eq!(why, None);
        assert_eq!(first["run"]["state"], "succeeded");
        assert_eq!(
            first["run"]["analysis"]["assessment"]["conclusion"],
            json!({"kind": "count", "value": 2})
        );
        assert_eq!(first["job"]["run"], first["run"]["id"]);
        // a repeated key returns the same run
        let (again, _) = execute(&t, &predicate).unwrap();
        assert_eq!(again["run"]["id"], first["run"]["id"]);

        let (out, _) = execute(&t, &reconcile).unwrap();
        assert_eq!(out["action"], "current");
        assert_eq!(out["run"]["id"], first["run"]["id"]);

        ds.update("INSERT DATA { GRAPH <urn:g> { <urn:b> <urn:p> 1 } }")
            .unwrap();
        let (out, _) = execute(&t, &results).unwrap();
        assert_eq!(out["freshness"], "stale");
        assert_eq!(out["assessment"]["conclusion"]["value"], 2);
        assert!(text(&out).starts_with("facts: count 2, stale at commit"));

        let (out, why) = execute(&t, &reconcile).unwrap();
        assert_eq!((out["action"].as_str(), why), (Some("recompute"), None));
        assert_ne!(out["run"]["id"], first["run"]["id"]);
        let (out, _) = execute(&t, &results).unwrap();
        assert_eq!(out["freshness"], "current");
        assert_eq!(out["assessment"]["conclusion"]["value"], 3);

        // the superseded run stays readable by its id
        let id = run_id(&first["run"]["id"]).unwrap();
        let status = AnalysisCmd::Status {
            name: "facts".into(),
            run: Some(id),
        };
        let (out, _) = execute(&t, &status).unwrap();
        assert_eq!(out["run"]["analysis"]["freshness"], "superseded");

        // a changed definition needs its own plan
        defined(&ds, "facts", &["urn:g", "urn:h"]).unwrap();
        let e = execute(&t, &reconcile).unwrap_err();
        assert!(e.to_string().contains("changed"), "{e}");
        let (out, _) = execute(&t, &count("facts")).unwrap();
        assert_eq!(
            out["run"]["analysis"]["assessment"]["conclusion"]["value"],
            4
        );
    }

    #[test]
    fn a_wait_is_checked_when_the_command_is_parsed() {
        assert_eq!(wait_seconds("1.5"), Ok(Duration::from_millis(1500)));
        assert_eq!(wait_seconds("0"), Ok(Duration::ZERO));
        for bad in ["-1", "NaN", "inf", "1e300", "86401", "soon", ""] {
            assert!(wait_seconds(bad).is_err(), "{bad}");
        }
    }

    /// `facts` with its first run evaluated.
    fn evaluated(ds: &sparkles::Dataset) -> Uuid {
        ds.update("INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1 } }")
            .unwrap();
        defined(ds, "facts", &["urn:g"]).unwrap();
        let (out, why) = execute(&target(ds), &count("facts")).unwrap();
        assert_eq!(why, None);
        run_id(&out["run"]["id"]).unwrap()
    }

    fn facts(ds: &sparkles::Dataset) -> Definition {
        ds.jobs().settings().unwrap().settings.definitions["facts"].clone()
    }

    #[test]
    fn a_replayed_run_leaves_the_pending_one_alone() {
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::open(dir.path()).unwrap();
        evaluated(&ds);
        let t = target(&ds);
        let keyed = AnalysisCmd::Run {
            name: "facts".into(),
            plan: PlanArgs::default(),
            idempotency_key: Some("again".into()),
            wait: None,
        };
        let (first, _) = execute(&t, &keyed).unwrap();
        let plan = PlanArgs::default().plan().unwrap();
        let def = facts(&ds);
        let pending = t.submit("facts", &def, &plan, "pending", None).unwrap();
        let (replayed, why) = execute(&t, &keyed).unwrap();
        assert_eq!(why, None);
        assert_eq!(replayed["run"]["id"], first["run"]["id"]);
        let id = run_id(&pending["id"]).unwrap();
        let state = || t.get(id, LOCAL_PRINCIPAL).unwrap()["state"].clone();
        assert_eq!(state(), "queued");
        // evaluating the requested run leases that run
        let (view, why) = t.finish("facts", &def, pending, None).unwrap();
        assert_eq!((view["id"].as_str(), why), (Some(&*id.to_string()), None));
        assert_eq!(state(), "succeeded");
    }

    #[test]
    fn a_reconciliation_does_not_replace_a_newer_plan() {
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::open(dir.path()).unwrap();
        let inspected = evaluated(&ds);
        let t = target(&ds);
        let def = facts(&ds);
        // another client evaluates another plan after this one read the newest run
        let newer = AnalysisCmd::Run {
            name: "facts".into(),
            plan: PlanArgs {
                predicate: Some("urn:q".into()),
                ..Default::default()
            },
            idempotency_key: None,
            wait: None,
        };
        let (newer, _) = execute(&t, &newer).unwrap();
        let plan = PlanArgs::default().plan().unwrap();
        let e = t
            .submit("facts", &def, &plan, "late", Some(inspected))
            .unwrap_err();
        assert!(e.to_string().contains("predecessor"), "{e}");
        let newest = t.newest("facts", LOCAL_PRINCIPAL).unwrap().unwrap();
        assert_eq!(json!(newest), newer["run"]["id"]);

        // the name now belongs to another kind, which would accept any payload
        let mut settings = ds.jobs().settings().unwrap().settings;
        settings
            .definitions
            .insert("facts".into(), Definition::quads(vec!["urn:g".into()]));
        ds.jobs().configure(&settings).unwrap();
        assert!(t.submit("facts", &def, &plan, "late", None).is_err());
        let any = Default::default();
        let runs = ds.jobs().list(&any, &owner(LOCAL_PRINCIPAL).unwrap());
        assert!(runs.unwrap().iter().all(|r| r.kind == KIND_ANALYSIS));
    }

    #[test]
    fn runs_from_before_the_name_was_an_analysis_are_not_its_results() {
        use sparkles::jobs::Publication;
        let dir = tempfile::tempdir().unwrap();
        let ds = sparkles::Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        let mut settings = Settings {
            enabled: true,
            ..Default::default()
        };
        settings
            .definitions
            .insert("facts".into(), Definition::quads(vec!["urn:g".into()]));
        jobs.configure(&settings).unwrap();
        let caller = owner(LOCAL_PRINCIPAL).unwrap();
        let old = jobs
            .submit(&Submission::new("facts", json!({}), "old"), &caller)
            .unwrap()
            .run;
        let lease = jobs.claim(&[], &caller).unwrap().unwrap();
        jobs.publish(
            old,
            &lease.token,
            &Publication::new(Uuid::new_v4()),
            &caller,
        )
        .unwrap();
        settings.definitions.clear();
        jobs.configure(&settings).unwrap();
        defined(&ds, "facts", &["urn:g"]).unwrap();
        let t = target(&ds);
        let results = AnalysisCmd::Results {
            name: "facts".into(),
        };
        let status = |run| AnalysisCmd::Status {
            name: "facts".into(),
            run,
        };
        let e = execute(&t, &results).unwrap_err();
        assert!(e.to_string().contains("no installed result"), "{e}");
        assert!(execute(&t, &status(None)).unwrap().0["run"].is_null());
        let e = execute(&t, &status(Some(old))).unwrap_err();
        assert!(e.to_string().contains("not a visible analysis"), "{e}");

        // a failed or pending successor leaves the installed result in place
        let (first, _) = execute(&t, &count("facts")).unwrap();
        let plan = PlanArgs::default().plan().unwrap();
        t.submit("facts", &facts(&ds), &plan, "next", None).unwrap();
        let (out, _) = execute(&t, &results).unwrap();
        assert_eq!(out["job"]["run"], first["run"]["id"]);
    }

    /// A server that accepts connections and never answers cannot hold `--wait`.
    #[cfg(feature = "auth")]
    #[test]
    fn a_silent_server_does_not_outlast_the_wait() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", silent.local_addr().unwrap());
        let t = Target::Remote {
            remote: crate::remote::Remote::open(Some(&url), false).unwrap(),
            dataset: "ds".into(),
        };
        let def = Definition::analysis(LOCAL_PRINCIPAL.into(), vec!["urn:g".into()]);
        let receipt = |state: &str| json!({"id": Uuid::nil(), "state": state});
        let start = Instant::now();
        let e = t
            .finish(
                "facts",
                &def,
                receipt("queued"),
                Some(Duration::from_millis(200)),
            )
            .unwrap_err();
        assert!(e.to_string().contains("--wait"), "{e}");
        // a wait of zero answers with the receipt and asks nothing
        let now = |state| {
            t.finish("facts", &def, receipt(state), Some(Duration::ZERO))
                .unwrap()
        };
        assert_eq!(now("queued"), (receipt("queued"), None));
        let (_, why) = now("failed");
        assert!(why.unwrap().contains("failed"));
        silent.set_nonblocking(true).unwrap();
        while silent.accept().is_ok() {}
        now("queued");
        assert!(silent.accept().is_err(), "a wait of zero asked the server");
        let out = run_report(&t, "facts", "run", receipt("queued")).unwrap();
        let id = Uuid::nil();
        assert_eq!(
            text(&out),
            format!("facts: run {id} queued\njob: /api/v1/datasets/ds/jobs/{id}\n")
        );
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn reports_print_their_state_and_links() {
        let id = Uuid::nil();
        let out = json!({
            "name": "facts",
            "run": {"id": id, "state": "failed", "reason": "refused",
                    "analysis": {"freshness": "unknown", "checkedCommit": 4, "assessment": null}},
            "job": {"run": id, "href": format!("/api/v1/datasets/ds/jobs/{id}")},
        });
        assert_eq!(
            text(&out),
            format!(
                "facts: run {id} failed, unknown at commit 4\nreason: refused\njob: /api/v1/datasets/ds/jobs/{id}\n"
            )
        );
        assert_eq!(
            ended(&out["run"]),
            format!("analysis run {id} is failed (refused)")
        );
        assert_eq!(
            text(
                &json!({"name": "a", "definition": {"graphs": ["urn:g"], "submitters": ["urn:o"]},
                         "run": null})
            ),
            "a: reads urn:g as urn:o\nno runs\n"
        );
    }
}
