//! A Fuseki service description sent to a running server (`POST /$/datasets` with an RDF
//! body, spec G08): the converter of `serve --fuseki-config` reads its dataset, and what
//! it finds becomes the new dataset's own settings, its first load and its first
//! materialization.
//!
//! The files a description names are read under the rules of `LOAD <file:…>`
//! (`serve --load-dir`), and every file and setting is checked before the dataset is
//! created. Settings that Sparkles keeps for the whole server (timeouts, access rules)
//! are refused.

use super::convert::{
    Converter, DatasetPlan, Inputs, Mode, Reasoning, SCHEMA_GRAPH, ServerPlan, context_entry,
    context_symbol, parse_timeout,
};
use super::graph::{
    self, ACCESS, ConfigGraph, FUSEKI, GEO, JA, TDB1, TDB2, TEXT, as_subject, short,
};
use super::report::{Kind, Report};
use crate::state::{AppState, Dataset, DbType, Task};
use anyhow::Result;
use oxrdf::NamedOrBlankNode;
use serde_json::Value;
use sparkles::Error;
use sparkles::io::Source;
use sparkles::sparql::FileLoads;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Parse a description. Its relative file names are relative to the load directory.
pub fn parse(body: &[u8], format: oxrdfio::RdfFormat, files: &FileLoads) -> Result<ConfigGraph> {
    let (path, base) = match files {
        FileLoads::Under(dir) => {
            let path = dir.join("description");
            let base = graph::file_iri(&path);
            (path, base)
        }
        FileLoads::Anywhere | FileLoads::Disabled => {
            (PathBuf::from("description"), "http://base/".to_string())
        }
    };
    ConfigGraph::parse(body, format, &base, &path)
}

/// The properties a description gives at most once. The converter of a file reads a
/// repeated one as missing, which is not enough before a setting takes effect.
const SINGLE: [(&str, &[&str]); 6] = [
    ("http://jena.hpl.hp.com/2003/RuleReasoner#", &["ruleMode"]),
    (
        JA,
        &[
            "dataset",
            "rdfsSchema",
            "defaultGraph",
            "graphName",
            "graph",
            "baseModel",
            "reasoner",
            "reasonerURL",
        ],
    ),
    (TDB2, &["location", "unionDefaultGraph", "dataset"]),
    (TDB1, &["location", "unionDefaultGraph", "dataset"]),
    (TEXT, &["dataset", "index", "entityMap"]),
    (
        GEO,
        &[
            "dataset",
            "inference",
            "queryRewrite",
            "applyDefaultGeometry",
        ],
    ),
];

/// Convert the dataset of the service `svc` for a server whose datasets have the given
/// union-default-graph setting. The report's unsupported items refuse the description.
pub fn convert(
    g: ConfigGraph,
    svc: &NamedOrBlankNode,
    union_default_graph: bool,
) -> Result<(Option<DatasetPlan>, Report)> {
    let inputs = Inputs {
        graphs: vec![g],
        users: None,
        shiro: false,
    };
    let g = &inputs.graphs[0];
    let mut c = Converter::new(&inputs, Mode::Runtime);
    for (ns, names) in SINGLE {
        for name in names {
            let p = format!("{ns}{name}");
            let mut subjects = std::collections::HashSet::new();
            for t in g.triples.iter().filter(|t| t.predicate.as_str() == p) {
                if !subjects.insert(&t.subject) {
                    c.report.unsupported(
                        "description",
                        format!("{} has more than one {}", g.show(&t.subject), short(&p)),
                    );
                }
            }
        }
    }
    for s in g.of_type(&format!("{FUSEKI}Server")) {
        for t in g.about(&s) {
            let p = t.predicate.as_str();
            // a timeout of the server is refused below, as one of the dataset is
            if p == format!("{JA}context")
                && let Some(entry) = as_subject(&t.object)
            {
                let (name, value) = context_entry(g, &entry);
                let limits = match context_symbol(&name) {
                    "queryTimeout" | "timeout" => Some(&mut c.timeouts.query),
                    "updateTimeout" => Some(&mut c.timeouts.update),
                    _ => None,
                };
                if let Some(limits) = limits {
                    match parse_timeout(&value) {
                        Some((secs, _)) => limits.push(("server".to_string(), secs)),
                        None => c.report.unsupported(
                            "server",
                            format!("{name} \"{value}\" is not a timeout in milliseconds"),
                        ),
                    }
                    continue;
                }
            }
            if p == format!("{FUSEKI}allowedUsers") {
                c.report.unsupported(
                    "server",
                    "fuseki:allowedUsers of the server: configure access with --auth-config",
                );
            } else if p != graph::RDF_TYPE && p != format!("{FUSEKI}services") {
                c.report.ignored(
                    "server",
                    format!(
                        "{}: a description creates a dataset and leaves the server's own \
                         settings as they are",
                        short(p)
                    ),
                );
            }
        }
    }
    let converted = c.service(g, 0, svc, &mut Vec::new(), &mut ServerPlan::default())?;
    let Some((plan, access)) = converted else {
        return Ok((None, c.report));
    };
    let place = format!("dataset /{}", plan.name);
    for (what, limits) in [("query", &c.timeouts.query), ("update", &c.timeouts.update)] {
        for (at, secs) in limits {
            c.report.unsupported(
                at,
                format!(
                    "{what} timeout {secs} s: Sparkles' timeouts apply to every dataset (serve \
                     --timeout and --update-timeout)"
                ),
            );
        }
    }
    if let Some(on) = plan.union
        && on != union_default_graph
    {
        c.report.unsupported(
            &place,
            format!(
                "unionDefaultGraph {on} does not match the server, which runs {} \
                 --union-default-graph",
                if union_default_graph {
                    "with"
                } else {
                    "without"
                }
            ),
        );
    }
    // access rules live in the auth configuration file, which no request changes
    let name = &plan.name;
    let mut allowed = |place: String, users: &[String]| {
        let users: Vec<String> = users.iter().map(|u| format!("\"{u}\"")).collect();
        c.report.unsupported(
            place,
            format!(
                "fuseki:allowedUsers {}: grant these users access to \"{name}\" in the \
                 --auth-config file (`sparkles config import fuseki` writes the entries)",
                users.join(", ")
            ),
        );
    };
    if let Some(users) = &access.service_allowed {
        allowed(format!("service /{name}"), users);
    }
    for e in &access.endpoints {
        if let Some(users) = &e.allowed {
            allowed(format!("service /{name}/{}", e.name), users);
        }
    }
    if let Some(registry) = &access.graphs {
        let grants: Vec<String> = registry
            .iter()
            .map(|(user, graphs)| format!("\"{user}\" to {}", graphs.join(" ")))
            .collect();
        c.report.unsupported(
            &place,
            format!(
                "{}: limit these users to their graphs in the --auth-config file (`sparkles \
                 config import fuseki` writes the entries): {}",
                short(&format!("{ACCESS}AccessControlledDataset")),
                grants.join(", ")
            ),
        );
    }
    if plan.reasoning.as_ref().is_some_and(|r| !r.demand_only) {
        c.report.approximated(
            &place,
            format!(
                "inference: Jena's inference models answer over the current data, and Sparkles \
                 materializes the inferences once; later writes follow the server's \
                 --auto-reason or PUT /api/v1/datasets/{name}/settings/reason-auto"
            ),
        );
    }
    if plan.reasoning.is_some() && !cfg!(feature = "reasoning") {
        c.report
            .unsupported(&place, "inference: this build has no reasoner");
    }
    let report = std::mem::take(&mut c.report);
    Ok((Some(plan), report))
}

/// The unsupported items of a report as one message.
pub fn refusal(report: &Report) -> Option<String> {
    let bad: Vec<String> = report
        .items
        .iter()
        .filter(|i| i.kind == Kind::Unsupported)
        .map(|i| format!("{}: {}", i.place, i.message))
        .collect();
    (!bad.is_empty()).then(|| bad.join("; "))
}

/// A converted dataset with its files checked and its settings read, ready to create.
pub struct Prepared {
    pub name: String,
    pub kind: DbType,
    /// the `text` and `geo` options of the create request
    pub text: Value,
    pub geo: Value,
    rdfs: Option<Vec<oxrdf::Triple>>,
    aggregate_errors: Option<sparkles::sparql::AggregateErrors>,
    sources: Vec<Source>,
    reasoning: Option<(Reasoning, Option<String>)>,
}

impl Prepared {
    /// Check every file against the load directory's rules, and read the settings that
    /// files hold. The data files are opened by the load.
    pub fn new(plan: DatasetPlan, files: &FileLoads) -> sparkles::Result<Prepared> {
        let allowed = |p: &Path| allowed(files, p);
        let source = |p: &Path, graph: Option<&str>| -> sparkles::Result<Source> {
            let graph = graph
                .map(oxrdf::NamedNode::new)
                .transpose()
                .map_err(|e| Error::invalid(format!("a graph name: {e}")))?;
            Source::from_path(&allowed(p)?, graph)
        };
        let mut sources = Vec::new();
        for d in &plan.data {
            sources.push(source(&d.path, d.graph.as_deref())?);
        }
        let rdfs = plan
            .rdfs
            .as_deref()
            .map(|p| {
                let path = allowed(p)?;
                crate::rdfs::read_file(&path)
                    .map_err(|e| Error::invalid(format!("{}: {e:#}", graph::shown(p))))
            })
            .transpose()?;
        let reasoning = plan
            .reasoning
            .map(|mut r| -> sparkles::Result<(Reasoning, Option<String>)> {
                for f in &r.schema {
                    sources.push(source(f, Some(SCHEMA_GRAPH))?);
                }
                for f in &mut r.rule_files {
                    *f = allowed(f)?;
                }
                let rules = (!r.rule_files.is_empty() || !r.rule_texts.is_empty())
                    .then(|| {
                        let mut failed = None;
                        let text = super::write::rules_text(&r, |f, e| {
                            failed = Some(Error::invalid(format!("{}: {e}", graph::shown(f))));
                        });
                        failed.map_or(Ok(text), Err)
                    })
                    .transpose()?;
                #[cfg(feature = "reasoning")]
                {
                    if let Some(text) = &rules {
                        sparkles_reasoner::parser::parse_rules(text)
                            .map_err(|e| Error::invalid(format!("the reasoner's rules: {e}")))?;
                    }
                    super::materialization(&r, rules.as_deref())
                        .map_err(|e| Error::invalid(format!("the reasoner: {e:#}")))?;
                }
                Ok((r, rules))
            })
            .transpose()?;
        Ok(Prepared {
            kind: if plan.memory {
                DbType::Mem
            } else {
                DbType::Persistent
            },
            name: plan.name,
            text: plan.text.unwrap_or(Value::Null),
            geo: plan.geo.unwrap_or(Value::Null),
            rdfs,
            aggregate_errors: plan.aggregate_errors,
            sources,
            reasoning,
        })
    }

    /// Whether [`Self::start`] starts a task.
    pub fn has_work(&self) -> bool {
        !self.sources.is_empty() || self.reasoning.as_ref().is_some_and(|(r, _)| !r.demand_only)
    }

    /// Write the settings of the new dataset that its creation does not take, for `author`.
    pub fn configure(&mut self, st: &AppState, ds: &Dataset, author: &str) -> sparkles::Result<()> {
        if let Some(schema) = self.rdfs.take() {
            ds.dataset
                .reasoning()
                .rdfs()
                .set(crate::rdfs::NewSchema::Triples(schema))?;
        }
        if let Some(m) = self.aggregate_errors {
            ds.dataset.settings().aggregate_errors().set(m)?;
        }
        #[cfg(feature = "reasoning")]
        if let Some((r, rules)) = &self.reasoning
            && !super::set_query_default(st, ds, r, rules.as_deref(), author)?
        {
            return Err(Error::Conflict(format!(
                "the settings file locks queryReasoning for /{}",
                ds.name
            )));
        }
        #[cfg(not(feature = "reasoning"))]
        let _ = (st, author);
        Ok(())
    }

    /// Start the load of the data files, which commits all of them or none, followed by
    /// the materialization in a task of its own, or the materialization alone.
    pub fn start(self, st: &Arc<AppState>, ds: Arc<Dataset>) -> Result<Option<Task>> {
        #[cfg(feature = "reasoning")]
        let work = match &self.reasoning {
            Some((r, rules)) => super::materialization(r, rules.as_deref())?,
            None => None,
        };
        if self.sources.is_empty() {
            #[cfg(feature = "reasoning")]
            return Ok(work.map(|w| super::start_materialization(st, ds, w)));
            #[cfg(not(feature = "reasoning"))]
            return Ok(None);
        }
        let sources = self.sources;
        #[cfg(feature = "reasoning")]
        let st2 = st.clone();
        let name = ds.name.clone();
        let id = st.next_task_id();
        Ok(Some(st.start_task_opts(
            id,
            "load",
            &name,
            None,
            true,
            move |h| {
                h.progress(0.1, "loading the files of the service description");
                let options = sparkles::guard::WriteOptions {
                    cancel: Some(h.cancel_flag()),
                    ..Default::default()
                };
                let files = sources.len();
                ds.store
                    .load_with(&sources, sparkles::commit::CommitKind::Load, &options)?;
                #[cfg(feature = "reasoning")]
                if let Some(w) = work {
                    let task = super::start_materialization(&st2, ds, w);
                    h.set_detail(serde_json::json!({ "reasonTask": task.id }));
                }
                Ok(format!("loaded {files} files"))
            },
        )))
    }
}

/// The path of a file a description names, if the load directory's rules let it be read.
fn allowed(files: &FileLoads, path: &Path) -> sparkles::Result<PathBuf> {
    let shown = graph::shown(path);
    if *files == FileLoads::Disabled {
        return Err(Error::NotPermitted(format!(
            "the description names the file {shown}, and no load directory is configured (serve \
             --load-dir)"
        )));
    }
    let real = files.check(&graph::file_iri(path)).map_err(|e| match e {
        Error::NotPermitted(_) => Error::NotPermitted(format!(
            "{shown}: not a file in the load directory (serve --load-dir)"
        )),
        _ => Error::invalid(format!("{shown}: no such file")),
    })?;
    if !real.is_file() {
        return Err(Error::invalid(format!("{shown}: no such file")));
    }
    Ok(real)
}
