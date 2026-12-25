//! `sparkles analysis`: the maintained analyses of a local database directory or of a
//! server (spec F22 §8). An analysis is a private job definition, and each evaluation is
//! a durable job run. A local command evaluates its run in this process. On a server the
//! background reconciler does, and the command names the run's job route.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::jobs::analysis::{Executor, Plan};
use sparkles::jobs::{Caller, Definition, Jobs, KIND_ANALYSIS, Settings};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

/// The principal of a server that runs without authentication, so that the server can
/// go on with an analysis that was defined while it was stopped.
const LOCAL_PRINCIPAL: &str = "urn:x-sparkles:principal:local";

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
        #[arg(long, value_name = "SECONDS")]
        wait: Option<f64>,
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
        #[arg(long, value_name = "SECONDS")]
        wait: Option<f64>,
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
        let path = format!(
            "/$/jobs/{}{rest}",
            crate::cli::common::percent_encode(dataset)
        );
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

    fn configure(&self, settings: &Settings) -> Result<J> {
        match self {
            Target::Local(jobs) => Ok(serde_json::to_value(jobs.configure(settings)?)?),
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => Self::send(
                remote,
                dataset,
                reqwest::Method::PUT,
                "/settings",
                Some(&serde_json::to_value(settings)?),
            ),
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
                    "/$/whoami",
                    None,
                    None,
                )?;
                caller_principal(&who["principal"])
                    .context("the server did not name its caller; give --principal")
            }
        }
    }

    fn submit(&self, name: &str, principal: &str, plan: &Plan, key: &str) -> Result<Uuid> {
        match self {
            Target::Local(jobs) => Ok(jobs
                .submit_analysis(name, plan, key, &owner(principal)?)?
                .run),
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let body = json!({ "definition": name, "payload": plan, "idempotencyKey": key });
                let submitted =
                    Self::send(remote, dataset, reqwest::Method::POST, "", Some(&body))?;
                run_id(&submitted["run"])
            }
        }
    }

    /// The newest visible run of the definition, in `state` when one is given.
    fn newest(&self, name: &str, principal: &str, state: Option<&str>) -> Result<Option<Uuid>> {
        let page = match self {
            Target::Local(jobs) => {
                let filter = sparkles::jobs::ListFilter {
                    state: state
                        .map(|s| serde_json::from_value(s.into()))
                        .transpose()?,
                    definition: Some(name.into()),
                    limit: Some(1),
                };
                serde_json::to_value(jobs.list_page(&filter, &owner(principal)?, None)?)?
            }
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let name = crate::cli::common::percent_encode(name);
                let state = state.map(|s| format!("&state={s}")).unwrap_or_default();
                Self::send(
                    remote,
                    dataset,
                    reqwest::Method::GET,
                    &format!("?limit=1&definition={name}{state}"),
                    None,
                )?
            }
        };
        match page["runs"].get(0) {
            Some(run) => run_id(&run["id"]).map(Some),
            None => Ok(None),
        }
    }

    /// A run with its `analysis` member, as `GET /$/jobs/{ds}/{id}` answers it.
    fn get(&self, run: Uuid, principal: &str) -> Result<J> {
        match self {
            Target::Local(jobs) => {
                let caller = owner(principal)?;
                let found = jobs
                    .get(run, &caller)?
                    .zip(jobs.analysis_status(run, &caller)?);
                let (view, status) =
                    found.with_context(|| format!("run {run} is not a visible analysis run"))?;
                let mut view = serde_json::to_value(view)?;
                view["analysis"] = serde_json::to_value(status)?;
                Ok(view)
            }
            #[cfg(feature = "auth")]
            Target::Remote { remote, dataset } => {
                let path = format!("/{run}");
                Self::send(remote, dataset, reqwest::Method::GET, &path, None)
            }
        }
    }

    /// The durable identity of a run. No process-local task stands for it.
    fn job(&self, run: Uuid) -> J {
        match self {
            Target::Local(_) => json!({ "run": run }),
            #[cfg(feature = "auth")]
            Target::Remote { dataset, .. } => json!({
                "run": run,
                "href": format!("/$/jobs/{}/{run}", crate::cli::common::percent_encode(dataset)),
            }),
        }
    }

    /// Bring a run as far as this command takes it: evaluate it here on a local database,
    /// or wait up to `wait` seconds for the server. The run as it is then, and why a local
    /// attempt failed.
    fn finish(
        &self,
        name: &str,
        def: &Definition,
        run: Uuid,
        wait: Option<f64>,
    ) -> Result<(J, Option<String>)> {
        let principal = &def.submitters[0];
        match self {
            Target::Local(jobs) => {
                let _ = wait;
                let caller = owner(principal)?;
                let claimed = jobs.claim_kind_with_fence(
                    &[name.to_owned()],
                    &caller,
                    KIND_ANALYSIS,
                    |_, _| Ok(Some(())),
                )?;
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
                let why = (view["state"] != "succeeded").then(|| match error {
                    Some(e) => format!("{}: {e}", ended(&view)),
                    None => ended(&view),
                });
                Ok((view, why))
            }
            #[cfg(feature = "auth")]
            Target::Remote { .. } => {
                let wait = Duration::try_from_secs_f64(wait.unwrap_or(0.0))
                    .context("--wait is not a number of seconds")?;
                let start = std::time::Instant::now();
                loop {
                    let view = self.get(run, principal)?;
                    if terminal(&view) {
                        let why = (view["state"] != "succeeded").then(|| ended(&view));
                        return Ok((view, why));
                    }
                    let left = wait.saturating_sub(start.elapsed());
                    if left.is_zero() {
                        let why = (!wait.is_zero()).then(|| ended(&view));
                        return Ok((view, why));
                    }
                    std::thread::sleep(left.min(Duration::from_millis(250)));
                }
            }
        }
    }
}

fn run_id(id: &J) -> Result<Uuid> {
    serde_json::from_value(id.clone()).context("the answer names no run")
}

/// The principal IRI that the server records for the caller `/$/whoami` describes. A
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
            && let Some(run) = target.newest(name, &d.submitters[0], None)?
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
        revision = target.configure(&settings)?["revisions"][name].clone();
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

fn reconcile(target: &Target, name: &str, wait: Option<f64>) -> Result<Report> {
    let (status, settings) = target.settings()?;
    let def = definition(&settings, name)?;
    let principal = &def.submitters[0];
    let Some(id) = target.newest(name, principal, None)? else {
        bail!("{name} has no run to reconcile; start one with `analysis run`");
    };
    let view = target.get(id, principal)?;
    let (action, id) = match next(name, &view, &status["revisions"][name])? {
        Next::Current => return Ok((run_report(target, name, "current", view)?, None)),
        Next::Pending => ("pending", id),
        Next::Recompute => {
            let plan = serde_json::from_value(view["analysis"]["manifest"]["plan"].clone())
                .context("this release cannot read the run's plan")?;
            // The key names the run it replaces, so a repeated request returns one run.
            let key = format!("analysis-reconcile/{id}");
            match target.submit(name, principal, &plan, &key) {
                Ok(run) => ("recompute", run),
                // the server's own reconciler can queue the refresh first
                Err(e) => match target.newest(name, principal, None)? {
                    Some(run) if run != id => ("pending", run),
                    _ => return Err(e),
                },
            }
        }
    };
    let (view, why) = target.finish(name, def, id, wait)?;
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
            let run = target.submit(name, &def.submitters[0], &plan, &key)?;
            let (view, why) = target.finish(name, def, run, *wait)?;
            Ok((run_report(target, name, "run", view)?, why))
        }
        AnalysisCmd::Status { name, run } => {
            let (status, settings) = target.settings()?;
            let def = definition(&settings, name)?;
            let principal = &def.submitters[0];
            let id = match run {
                Some(id) => Some(*id),
                None => target.newest(name, principal, None)?,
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
            // One generation is pending at a time, so the newest success is installed.
            let Some(id) = target.newest(name, principal, Some("succeeded"))? else {
                bail!("{name} has no installed result");
            };
            let view = target.get(id, principal)?;
            let analysis = &view["analysis"];
            Ok((
                json!({
                    "name": name,
                    "assessment": analysis["assessment"],
                    "freshness": analysis["freshness"],
                    "commit": analysis["manifest"]["commit"],
                    "checkedCommit": analysis["checkedCommit"],
                    "head": analysis["head"],
                    "job": target.job(id),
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
            lines.push(format!(
                "{name}: run {} {}, {} at commit {}",
                word(&run["id"]),
                word(&run["state"]),
                word(&a["freshness"]),
                a["checkedCommit"]
            ));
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
        target(&ds)
            .submit("facts", LOCAL_PRINCIPAL, &plan, "k")
            .unwrap();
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
    fn reports_print_their_state_and_links() {
        let id = Uuid::nil();
        let out = json!({
            "name": "facts",
            "run": {"id": id, "state": "failed", "reason": "refused",
                    "analysis": {"freshness": "unknown", "checkedCommit": 4, "assessment": null}},
            "job": {"run": id, "href": format!("/$/jobs/ds/{id}")},
        });
        assert_eq!(
            text(&out),
            format!(
                "facts: run {id} failed, unknown at commit 4\nreason: refused\njob: /$/jobs/ds/{id}\n"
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
