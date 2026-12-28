//! `sparkles config import fuseki` and `serve --fuseki-config` (spec G08): a Fuseki
//! configuration (`config.ttl`, `run/configuration/*.ttl`, `shiro.ini` or the password
//! file) converted into `serve` flags, settings files and an auth configuration, with a
//! report of every element.

pub mod access;
pub mod convert;
pub mod endpoints;
pub mod graph;
mod parts;
pub mod report;
pub mod runtime;
mod service;
pub mod users;
pub mod write;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail};
use convert::{Inputs, Mode, Plan};
use graph::{ConfigGraph, FUSEKI, format_of};
use std::path::{Path, PathBuf};

/// Where the users come from.
#[derive(Default)]
pub struct UserSource {
    pub shiro: Option<PathBuf>,
    pub passwd: Option<PathBuf>,
}

/// Read the configuration files and the user file.
pub fn read_inputs(paths: &[PathBuf], users: &UserSource) -> Result<(Inputs, Vec<String>)> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut shiro_found: Option<PathBuf> = None;
    let mut notes: Vec<String> = Vec::new();
    let rdf_files = |dir: &Path| -> Result<Vec<PathBuf>> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && format_of(p).is_some()
                    && !p
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            })
            .collect();
        v.sort();
        Ok(v)
    };
    for p in paths {
        if p.is_dir() {
            let cfg = p.join("config.ttl");
            if cfg.is_file() {
                files.push(cfg);
            }
            let conf = p.join("configuration");
            if conf.is_dir() {
                files.extend(rdf_files(&conf)?);
            }
            let s = p.join("shiro.ini");
            if s.is_file() && shiro_found.is_none() {
                shiro_found = Some(s);
            }
        } else if p.is_file() {
            files.push(p.clone());
            let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
            let dir = if dir.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                dir
            };
            let conf = dir.join("configuration");
            if p.file_name().is_some_and(|n| n == "config.ttl") && conf.is_dir() {
                for f in rdf_files(&conf)? {
                    if !paths.contains(&f) && !files.contains(&f) {
                        notes.push(format!(
                            "{} (next to {})",
                            graph::shown(&f),
                            graph::shown(p)
                        ));
                        files.push(f);
                    }
                }
            }
            let s = dir.join("shiro.ini");
            if s.is_file() && shiro_found.is_none() {
                shiro_found = Some(s);
            }
        } else {
            bail!("{}: no such file or directory", p.display());
        }
    }
    if files.is_empty() {
        bail!("no configuration file found (a directory needs config.ttl or configuration/)");
    }
    let mut graphs = Vec::new();
    for f in &files {
        graphs.push(ConfigGraph::read(f)?);
    }
    let mut read: Vec<String> = files.iter().map(|f| graph::shown(f)).collect();
    for n in notes {
        if let Some(r) = read.iter_mut().find(|r| n.starts_with(r.as_str())) {
            *r = n;
        }
    }

    // the user file: --shiro, --passwd, fuseki:passwd, then a shiro.ini nearby
    let server_passwd = graphs.iter().find_map(|g| {
        g.of_type(&format!("{FUSEKI}Server"))
            .into_iter()
            .find_map(|s| {
                g.one(&s, &format!("{FUSEKI}passwd"))
                    .ok()
                    .flatten()
                    .and_then(|t| g.file_ref(t))
            })
    });
    let (path, shiro) = if let Some(s) = &users.shiro {
        (Some(s.clone()), true)
    } else if let Some(p) = &users.passwd {
        (Some(p.clone()), false)
    } else if let Some(p) = &server_passwd {
        (Some(p.clone()), false)
    } else if let Some(s) = shiro_found {
        (Some(s), true)
    } else {
        (None, false)
    };
    let user_file = match path {
        Some(p) => {
            let f = if shiro {
                users::read_shiro(&p)
            } else {
                users::read_passwd(&p)
            };
            match f {
                Ok(f) => {
                    read.push(graph::shown(&p));
                    Some((p, f))
                }
                Err(_) if users.shiro.is_none() && users.passwd.is_none() => {
                    // the file fuseki:passwd names, relative to Fuseki's directory
                    read.push(format!(
                        "{} (not readable; pass --passwd)",
                        graph::shown(&p)
                    ));
                    None
                }
                Err(e) => return Err(e),
            }
        }
        None => None,
    };
    Ok((
        Inputs {
            graphs,
            users: user_file,
            shiro,
        },
        read,
    ))
}

/// Read and convert.
pub fn plan_for(paths: &[PathBuf], users: &UserSource, mode: Mode) -> Result<Plan> {
    let (inputs, read) = read_inputs(paths, users)?;
    let mut plan = convert::convert(&inputs, mode)?;
    let unreadable_passwd = read.iter().any(|r| r.contains("pass --passwd"));
    plan.report.inputs = read;
    if unreadable_passwd {
        plan.report.unsupported(
            "server",
            "the password file of fuseki:passwd cannot be read, so no user is converted",
        );
    }
    Ok(plan)
}

/// `sparkles config import fuseki` and `sparkles config check fuseki`: convert, write
/// the files into `out` (a directory and whether to write into it when it is not
/// empty) unless it is `None`, and print the report. The exit status is 1 when
/// something important could not be converted and 2 on an error.
pub fn import(
    inputs: &[PathBuf],
    users: &UserSource,
    out: Option<(&Path, bool)>,
    json: bool,
) -> Result<()> {
    let mut plan = match plan_for(inputs, users, Mode::Files) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    };
    if let Some((dir, force)) = out
        && let Err(e) = write::write_dir(&mut plan, dir, force)
    {
        eprintln!("error: {e:#}");
        std::process::exit(2);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&plan.report)?);
    } else {
        print!("{}", plan.report.text());
        if let Some((dir, _)) = out {
            println!("wrote {}: run load.sh once, then serve.sh", dir.display());
        }
    }
    if plan.report.has_unsupported() {
        std::process::exit(1);
    }
    Ok(())
}

/// What `serve --fuseki-config` adds to the server's own flags.
#[derive(Default, Debug)]
pub struct ServeAdditions {
    pub mem: Vec<String>,
    pub loc: Vec<String>,
    pub text: Vec<String>,
    pub geo: Vec<String>,
    pub rdfs: Vec<String>,
    pub auth_config: Option<PathBuf>,
    pub timeout: Option<f64>,
    pub update_timeout: Option<f64>,
    pub union_default_graph: bool,
    /// the server's reading of errors in aggregates, which `--aggregate-errors` overrides
    pub aggregate_errors: Option<sparkles::sparql::AggregateErrors>,
    /// the datasets' own readings, which a dataset with a setting of its own keeps
    pub dataset_aggregate_errors: Vec<(String, sparkles::sparql::AggregateErrors)>,
    pub read_only: bool,
    /// the values of `--gsp-direct-naming`
    pub gsp_direct_naming: Vec<String>,
    pub metrics_fuseki_names: bool,
    pub auto_reason: bool,
    /// data files to load into in-memory datasets: dataset, file, graph
    pub data: Vec<(String, PathBuf, Option<String>)>,
    /// datasets whose inferences to materialize at the start
    pub reason: Vec<(String, convert::Reasoning, Option<PathBuf>)>,
}

/// Conversion has no output side effects until the deployment is accepted.
pub struct Prepared {
    pub additions: ServeAdditions,
    pub plan: Plan,
    dir: PathBuf,
    auth: Option<String>,
}

impl Prepared {
    pub fn install(self) -> Result<ServeAdditions> {
        std::fs::create_dir_all(&self.dir)?;
        let mut report = report::Report::default();
        write::write_dataset_files(&self.plan, &self.dir, &mut report)?;
        if report.has_unsupported() {
            bail!("{}", report.text());
        }
        if let Some(toml) = self.auth {
            write::write_private(&self.dir.join("auth.toml"), toml.as_bytes())?;
        }
        Ok(self.additions)
    }
}

pub fn prepare_serve(path: &Path, data_dir: &Path, own_auth: bool) -> Result<Prepared> {
    let mut plan = plan_for(&[path.to_path_buf()], &UserSource::default(), Mode::Serve)?;
    let dir = data_dir.join("fuseki");
    let mut auth = None;
    let mut report = std::mem::take(&mut plan.report);
    for ds in &plan.datasets {
        for src in ds
            .rdfs
            .iter()
            .chain(ds.reasoning.iter().flat_map(|r| &r.rule_files))
            .chain(ds.data.iter().map(|d| &d.path))
        {
            std::fs::File::open(src).with_context(|| format!("reading {}", src.display()))?;
        }
    }
    let mut add = ServeAdditions::default();
    if let Some(a) = &plan.auth {
        if own_auth {
            report.approximated(
                "server",
                "--auth-config is given, so the converted access rules are not used",
            );
        } else {
            let toml = write::auth_toml(a, plan.server.realm.as_deref(), &mut report)?;
            let p = dir.join("auth.toml");
            auth = Some(toml);
            add.auth_config = Some(p);
        }
    }
    for line in report.text().lines() {
        if !line.is_empty() {
            tracing::info!(target: "sparkles::fuseki_config", "fuseki-config: {line}");
        }
    }
    if report.has_unsupported() {
        let bad: Vec<String> = report
            .items
            .iter()
            .filter(|i| i.kind == report::Kind::Unsupported)
            .map(|i| format!("  {}: {}", i.place, i.message))
            .collect();
        bail!(
            "--fuseki-config {}: these parts have no Sparkles equivalent; convert the \
             configuration with `sparkles config import fuseki` and edit the result:\n{}",
            path.display(),
            bad.join("\n")
        );
    }
    let s = &plan.server;
    add.timeout = s.timeout;
    add.update_timeout = s.update_timeout;
    add.union_default_graph = s.union_default_graph;
    add.aggregate_errors = s.aggregate_errors;
    add.read_only = s.read_only;
    add.gsp_direct_naming = write::direct_naming_values(s);
    add.metrics_fuseki_names = s.metrics_fuseki_names;
    add.auto_reason = s.auto_reason;
    for ds in &plan.datasets {
        if let Some(m) = ds.aggregate_errors {
            add.dataset_aggregate_errors.push((ds.name.clone(), m));
        }
        let files = write::dataset_files(ds);
        if ds.persistent(Mode::Serve) {
            add.loc.push(format!(
                "{}={}",
                ds.name,
                dir.join(write::db_dir(ds)).display()
            ));
            if let Some(t) = &ds.tdb {
                tracing::warn!(
                    target: "sparkles::fuseki_config",
                    "fuseki-config: /{} starts empty; export Fuseki's database at {} with \
                     tdb2.tdbdump and load it with sparkles load or POST /{}/data",
                    ds.name,
                    t.display(),
                    ds.name
                );
            }
        } else {
            add.mem.push(ds.name.clone());
            for f in &ds.data {
                add.data
                    .push((ds.name.clone(), f.path.clone(), f.graph.clone()));
            }
            for f in ds.reasoning.iter().flat_map(|r| &r.schema) {
                add.data.push((
                    ds.name.clone(),
                    f.clone(),
                    Some(convert::SCHEMA_GRAPH.to_string()),
                ));
            }
        }
        if let Some(p) = files.text {
            add.text
                .push(format!("{}={}", ds.name, dir.join(p).display()));
        }
        if let Some(p) = files.geo {
            add.geo
                .push(format!("{}={}", ds.name, dir.join(p).display()));
        }
        if let Some(p) = files.rdfs {
            add.rdfs
                .push(format!("{}={}", ds.name, dir.join(p).display()));
        }
        if let Some(r) = &ds.reasoning {
            add.reason
                .push((ds.name.clone(), r.clone(), files.rules.map(|p| dir.join(p))));
        }
    }
    plan.report = report;
    Ok(Prepared {
        additions: add,
        plan,
        dir,
        auth,
    })
}

/// Give the query-time `setting` the reasoner's profile or rules and its input graphs, so
/// that a query derives on demand while no materialization is there: under the backward
/// mode always, and under the hybrid mode until the first materialization ends, or when it
/// fails (Codex review qtr-step2 #4).
#[cfg(feature = "reasoning")]
fn query_profile(
    setting: &mut sparkles::reasoning::setting::QuerySetting,
    r: &convert::Reasoning,
    rules: Option<&str>,
) {
    match rules {
        Some(text) => {
            setting.profile = Some("rules".into());
            setting.rules = Some(text.into());
        }
        None => {
            setting.profile = Some(r.profile.as_deref().unwrap_or("rdfs").into());
            setting.rules = None;
        }
    }
    if !r.schema.is_empty() {
        setting.inputs = Some(serde_json::json!({
            "ontologyGraphs": [convert::SCHEMA_GRAPH],
        }));
    }
}

/// The query-time default of the GenericRuleReasoner's rule mode (spec F17 §5.3), set
/// once: a dataset whose setting names a default keeps it. Returns whether the settings
/// file let it be written.
#[cfg(feature = "reasoning")]
fn set_query_default(
    st: &crate::state::AppState,
    ds: &crate::state::Dataset,
    r: &convert::Reasoning,
    rules: Option<&str>,
    author: &str,
) -> sparkles::Result<bool> {
    let current = ds.dataset.query_reasoning();
    let Some(mode) = r.query_default else {
        return Ok(true);
    };
    if current.as_ref().is_some_and(|s| s.default.is_some()) {
        return Ok(true);
    }
    let mut setting = current.unwrap_or_default();
    setting.default = Some(mode.to_string());
    query_profile(&mut setting, r, rules);
    let written = st
        .settings
        .write_query_reasoning(st, ds, Some(setting), author)?;
    if written {
        tracing::info!(target: "sparkles::fuseki_config", "fuseki-config: /{} answers queries with reasoning={mode}", ds.name);
    }
    Ok(written)
}

/// The profile, extras and input graphs that materialize a reasoner's inferences.
#[cfg(feature = "reasoning")]
type Materialization = (
    sparkles_reasoner::Profile,
    sparkles_reasoner::Extras,
    sparkles_reasoner::Inputs,
);

/// What to materialize for a reasoner, or `None` when it only derives on demand.
#[cfg(feature = "reasoning")]
fn materialization(r: &convert::Reasoning, rules: Option<&str>) -> Result<Option<Materialization>> {
    if r.demand_only {
        return Ok(None);
    }
    let profile = match rules {
        Some(text) => sparkles_reasoner::Profile::Rules(text.into()),
        None => r
            .profile
            .as_deref()
            .unwrap_or("rdfs")
            .parse()
            .map_err(|_| anyhow::anyhow!("unknown profile"))?,
    };
    let vocabs: Vec<&str> = if r.geo_vocab {
        vec!["geosparql"]
    } else {
        vec![]
    };
    let extras = sparkles_reasoner::Extras::parse(&vocabs, r.default_geometry)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut inputs = sparkles_reasoner::Inputs::default();
    if !r.schema.is_empty() {
        inputs.ontology_graphs = vec![sparkles_reasoner::GraphRef::Named(
            convert::SCHEMA_GRAPH.into(),
        )];
    }
    Ok(Some((profile, extras, inputs)))
}

/// Start the task that materializes the inferences of `ds`.
#[cfg(feature = "reasoning")]
fn start_materialization(
    st: &std::sync::Arc<crate::state::AppState>,
    ds: std::sync::Arc<crate::state::Dataset>,
    (profile, extras, inputs): Materialization,
) -> crate::state::Task {
    crate::reasoning::start_reason(
        st,
        ds,
        profile,
        extras,
        inputs,
        crate::reasoning::Trigger::Request,
        false,
        false,
        None,
        None,
    )
}

/// After the datasets are attached: load the data files of in-memory datasets, and
/// materialize the inferences of datasets that have none recorded yet.
/// A shutdown (`stop`) starts no further load or materialization.
pub fn start(
    st: &std::sync::Arc<crate::state::AppState>,
    add: &ServeAdditions,
    stop: &crate::startup::StopFlag,
) -> Result<()> {
    // a dataset's reading of errors in aggregates, set once: one with a setting of its
    // own, such as from `PUT /api/v1/datasets/{ds}/settings/aggregate-errors`, keeps it
    for (name, m) in &add.dataset_aggregate_errors {
        let ds = st
            .get(name)
            .with_context(|| format!("--fuseki-config: no dataset /{name}"))?;
        if ds.store.aggregate_errors_setting().is_none() {
            ds.dataset
                .settings()
                .aggregate_errors()
                .set(*m)
                .with_context(|| format!("--fuseki-config: the aggregate errors of /{name}"))?;
            tracing::info!(target: "sparkles::fuseki_config", "fuseki-config: /{name} reads aggregate errors as {m}");
        }
    }
    for (name, path, graph) in &add.data {
        stop.check()?;
        let ds = st
            .get(name)
            .with_context(|| format!("--fuseki-config: no dataset /{name}"))?;
        let g = graph.as_deref().map(oxrdf::NamedNode::new).transpose()?;
        let src = sparkles::io::Source::from_path(path, g)?;
        ds.store
            .load_with(
                &[src],
                sparkles::commit::CommitKind::Load,
                &sparkles::guard::WriteOptions::default(),
            )
            .with_context(|| format!("--fuseki-config: loading {} into /{name}", path.display()))?;
        tracing::info!(target: "sparkles::fuseki_config", "fuseki-config: loaded {} into /{name}", path.display());
        #[cfg(any(test, feature = "failpoints"))]
        crate::startup::step_hook(name);
    }
    #[cfg(feature = "reasoning")]
    for (name, r, rules) in &add.reason {
        stop.check()?;
        let ds = st
            .get(name)
            .with_context(|| format!("--fuseki-config: no dataset /{name}"))?;
        let rules = rules
            .as_ref()
            .map(|p| std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display())))
            .transpose()?;
        anyhow::ensure!(
            set_query_default(st, &ds, r, rules.as_deref(), "serve --fuseki-config")
                .with_context(|| format!("--fuseki-config: the query-time reasoning of /{name}"))?,
            "--fuseki-config: the settings file locks queryReasoning for /{name}"
        );
        if ds.read_reasoning().is_some() {
            continue;
        }
        let Some(work) = materialization(r, rules.as_deref())? else {
            continue;
        };
        let task = start_materialization(st, ds, work);
        tracing::info!(
            target: "sparkles::fuseki_config",
            "fuseki-config: materializing the inferences of /{name} (task {})",
            task.id
        );
    }
    #[cfg(not(feature = "reasoning"))]
    if !add.reason.is_empty() {
        bail!("--fuseki-config: the configuration has inference, and this build has no reasoner");
    }
    Ok(())
}
