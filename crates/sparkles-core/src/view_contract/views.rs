//! View definitions (spec F13 §2.1): `<root>/views/{name}/view.json`, with the state the
//! runtime reports for each view.

use super::PlanNode;
use crate::error::{Error, Result};
pub use crate::store::definitions::Paused;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The directory of a dataset's views.
pub const DIR: &str = "views";
/// A view's definition file.
pub const FILE: &str = "view.json";
/// The format of `view.json` this release writes for a view that runs.
pub const FORMAT: u32 = 1;
/// The format of a paused `view.json`: format 1 with a `paused` member, written for a
/// restored or cloned view until it is resumed. Releases that read only format 1 refuse
/// it, so they never run a view that waits for its checks.
pub const PAUSED_FORMAT: u32 = 2;
/// Extended definitions can also carry the restore pause.
pub const EXTENDED_FORMAT: u32 = 3;
/// The longest IRI that a definition may name as its output graph.
const MAX_GRAPH_BYTES: usize = 2048;
/// The default budget of a view's state: 256 MiB.
pub const DEFAULT_MEMORY_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    Table,
    Graph,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    #[default]
    None,
    Count,
    Why,
    Lineage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Maintenance {
    #[default]
    Async,
    Commit,
}

/// What a failed pass of a view maintained at commit does (spec F13 §3.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnFailure {
    /// suspend the view and let the commit through
    #[default]
    Suspend,
    /// refuse the commit with `view-maintenance`
    Reject,
}

fn on_failure_is_default(v: &Option<OnFailure>) -> bool {
    v.is_none_or(|f| f == OnFailure::Suspend)
}

fn declassify_is_default(v: &Option<bool>) -> bool {
    v.is_none_or(|d| !d)
}

fn main_branch() -> Vec<String> {
    vec!["main".into()]
}

fn default_memory() -> u64 {
    DEFAULT_MEMORY_BYTES
}

/// A view's definition, as `PUT /$/views/{ds}/{name}` takes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewDef {
    /// a SELECT or CONSTRUCT query (or `storedQuery`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// a stored query (C16) by name, in place of `query`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_query: Option<String>,
    /// where the result lives: in the view's own `table` (the default), or as the
    /// triples of a named `graph` of the dataset, which needs a CONSTRUCT query
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ViewMode>,
    /// the named graph of a `graph` view (`urn:x-sparkles:view:{name}` when absent)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    /// whose view of the dataset the query reads (the definer, when absent)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default)]
    pub provenance: Provenance,
    #[serde(default)]
    pub maintenance: Maintenance,
    #[serde(default = "main_branch")]
    pub branches: Vec<String>,
    #[serde(default = "default_memory")]
    pub memory_bytes: u64,
    #[serde(default)]
    pub keep_commits: u64,
    /// what a failed pass at commit does (`view.json` format 3). The default, `suspend`,
    /// is not written, so a format 1 file stays readable by releases that do not know
    /// the member.
    #[serde(default, skip_serializing_if = "on_failure_is_default")]
    pub on_failure: Option<OnFailure>,
    /// whether a `graph` view's output is released to whoever reads its graph
    /// (`view.json` format 3). A dataset whose policy restricts reads needs it. `false`
    /// is not written, as for `onFailure`.
    #[serde(default, skip_serializing_if = "declassify_is_default")]
    pub declassify: Option<bool>,
}

impl Default for ViewDef {
    fn default() -> ViewDef {
        ViewDef {
            query: None,
            stored_query: None,
            mode: None,
            graph: None,
            principal: None,
            provenance: Provenance::None,
            maintenance: Maintenance::Async,
            branches: main_branch(),
            memory_bytes: DEFAULT_MEMORY_BYTES,
            keep_commits: 0,
            on_failure: None,
            declassify: None,
        }
    }
}

impl ViewDef {
    /// A `table` view of `query`.
    pub fn table(query: impl Into<String>) -> ViewDef {
        ViewDef {
            query: Some(query.into()),
            ..Default::default()
        }
    }

    /// A `graph` view of the CONSTRUCT query `query`.
    pub fn graph(query: impl Into<String>) -> ViewDef {
        ViewDef {
            query: Some(query.into()),
            mode: Some(ViewMode::Graph),
            ..Default::default()
        }
    }

    /// Whether the view writes its result to a named graph.
    pub fn is_graph(&self) -> bool {
        self.mode == Some(ViewMode::Graph)
    }

    /// The graph that this definition writes as the view `name`, `None` for a table
    /// view.
    pub fn output_graph(&self, name: &str) -> Option<String> {
        self.is_graph().then(|| {
            self.graph
                .clone()
                .unwrap_or_else(|| super::graphs::default_graph(name))
        })
    }

    /// Whether the definer released the output to whoever reads the graph.
    pub fn declassifies(&self) -> bool {
        self.declassify == Some(true)
    }

    fn extended(&self) -> bool {
        self.keep_commits != 0
            || self.branches != main_branch()
            || self.provenance != Provenance::None
            || self.is_graph()
            || self.graph.is_some()
            || self.declassifies()
            || self.maintenance != Maintenance::Async
            || self.rejects()
    }

    /// Whether a failed pass refuses the commit.
    pub fn rejects(&self) -> bool {
        self.on_failure == Some(OnFailure::Reject)
    }

    /// Check options at definition, restore and attachment.
    /// `put` runs it, and so do the runtime when a definition loads or attaches and a
    /// restore, so a `view.json` that holds a member of a later phase at format 1 never
    /// runs as an asynchronous table view. A member set to its default, which means
    /// what Phase 1 does, is accepted.
    pub fn check(&self) -> Result<()> {
        let no = |what: &str| -> Result<()> {
            Err(super::error(
                "unsupported-option",
                format!("{what} is not supported yet (spec F13 Phase 2 or 3)"),
            ))
        };
        match (&self.query, &self.stored_query) {
            (None, None) => {
                return Err(super::error(
                    "invalid-view",
                    "a view needs a query or a storedQuery",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(super::error(
                    "invalid-view",
                    "a view has a query or a storedQuery, not both",
                ));
            }
            _ => {}
        }
        if !self.is_graph() && (self.graph.is_some() || self.declassifies()) {
            return Err(super::error(
                "invalid-view",
                "graph and declassify need mode graph",
            ));
        }
        if let Some(g) = &self.graph {
            check_output_graph(g)?;
        }
        // the triples of a graph view are written by a commit of their own
        if self.is_graph() && self.maintenance != Maintenance::Async {
            return no("maintenance at commit of a graph view");
        }
        if self.branches.is_empty() || self.branches.iter().any(String::is_empty) {
            return Err(super::error(
                "invalid-view",
                "branches needs at least one nonempty branch name or glob",
            ));
        }
        if self.rejects() && self.maintenance != Maintenance::Commit {
            return Err(super::error(
                "invalid-view",
                "onFailure reject needs maintenance commit: an asynchronous pass runs after the write is published",
            ));
        }
        if self.memory_bytes == 0 {
            return Err(super::error("invalid-view", "memoryBytes must be positive"));
        }
        Ok(())
    }
}

/// Refuse a graph that no view may write.
fn check_output_graph(graph: &str) -> Result<()> {
    let bad = |why: &str| {
        Err(super::error(
            "invalid-view",
            format!("graph {graph:?} {why}"),
        ))
    };
    if graph.len() > MAX_GRAPH_BYTES {
        return bad("is too long");
    }
    // access rules read `*` in a graph's name as a pattern
    if graph.contains('*') || oxrdf::NamedNode::new(graph).is_err() {
        return bad("is not an absolute IRI without '*'");
    }
    if crate::managed::builtin(graph) || graph == crate::INFERRED_GRAPH {
        return bad("belongs to the dataset itself");
    }
    Ok(())
}

/// What a view is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum ViewState {
    /// evaluated from scratch
    Building,
    /// at the head commit
    Current,
    /// maintained, this many commits behind the head
    Behind { commits: u64 },
    /// not maintained until a rebuild (`over-budget`, `pass-timeout`, `cancelled`,
    /// `declassify-required`)
    Suspended { reason: String },
    /// not maintained: `code` is `view-failed`, and `error` is written for callers, so
    /// the text of an unexpected failure is only in the log
    Failed { code: String, error: String },
}

/// A view as `GET /$/views/{ds}` lists it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewInfo {
    pub name: String,
    pub definition: ViewDef,
    #[serde(flatten)]
    pub state: ViewState,
    /// the commit the rows reflect
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<u64>,
    /// the graph a `graph` view writes
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_graph: Option<String>,
    /// the `view` commit that last changed the output graph since the dataset opened
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_commit: Option<u64>,
    /// the result's columns
    pub columns: Vec<String>,
    /// the number of rows, multiplicities counted
    pub rows: u64,
    /// the approximate memory of the view's state
    pub state_bytes: u64,
    /// passes run, and passes the footprint skipped
    pub passes: u64,
    pub skipped: u64,
    /// time spent in passes and in `recompute` nodes, in milliseconds
    pub pass_ms: f64,
    pub recompute_ms: f64,
    /// `recompute` when every relevant commit evaluates the whole query again, as on a
    /// dataset with RDFS on read or materialized inferences, `incremental` otherwise
    /// (absent while the view has no circuit)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<super::Mode>,
    /// why the whole query is evaluated again
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluation_reason: Option<String>,
    /// the plan with each operator's mode
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanNode>,
}

/// The directory of view `name` under the dataset root.
pub fn dir(root: &Path, name: &str) -> PathBuf {
    root.join(DIR).join(name)
}

/// Whether `name` can name a view: letters, digits, `_` and `-`, starting with a letter
/// or digit, at most 64 characters (the rule of stored queries).
pub fn valid_name(name: &str) -> bool {
    crate::stored::valid_name(name)
}

/// Read the definitions under `root`, by name, each with its pause when it was
/// restored or cloned and not resumed. A newer format refuses the whole set with
/// [`Error::Unsupported`], so it is never overwritten.
pub fn read_all(root: &Path) -> Result<Vec<(String, ViewDef, Option<Paused>)>> {
    let mut out = Vec::new();
    crate::store::definitions::read_views_strict(root, |v| {
        out.push((v.name, v.def, v.paused));
    })?;
    Ok(out)
}

/// Parse the `view.json` at `path` (for messages): its version, its schema and, in
/// format 2, its pause. The definition is not checked against what this release
/// supports ([`ViewDef::check`]).
pub fn parse(path: &str, bytes: &[u8]) -> Result<(ViewDef, Option<Paused>)> {
    let v = serde_json::from_slice(bytes).map_err(|e| Error::Corrupt(format!("{path}: {e}")))?;
    parse_value(path, v)
}

pub(crate) fn parse_value(
    path: &str,
    mut v: serde_json::Value,
) -> Result<(ViewDef, Option<Paused>)> {
    let format = crate::formats::check_settings(FILE, &v).map_err(|e| match e {
        Error::Unsupported(m) => Error::Unsupported(format!("{path}: {m}")),
        Error::Corrupt(m) => Error::Corrupt(format!("{path}: {m}")),
        e => e,
    })?;
    let Some(o) = v.as_object_mut() else {
        return Err(Error::Corrupt(format!("{path}: not a JSON object")));
    };
    o.remove("format");
    let paused = match (format, o.remove("paused")) {
        (PAUSED_FORMAT | EXTENDED_FORMAT, Some(p)) => Some(
            serde_json::from_value::<Paused>(p)
                .map_err(|e| Error::Corrupt(format!("{path}: paused: {e}")))?,
        ),
        (PAUSED_FORMAT, None) => {
            return Err(Error::Corrupt(format!("{path}: format 2 without `paused`")));
        }
        (_, Some(_)) => {
            return Err(Error::Corrupt(format!("{path}: `paused` needs format 2")));
        }
        (_, None) => None,
    };
    let def: ViewDef =
        serde_json::from_value(v).map_err(|e| Error::Corrupt(format!("{path}: {e}")))?;
    if format < EXTENDED_FORMAT && def.extended() {
        return Err(Error::Corrupt(format!(
            "{path}: branch selection, keepCommits, provenance, graph views and maintenance at commit need format 3"
        )));
    }
    Ok((def, paused))
}

/// The lowest version that can represent this running definition.
pub fn running_format(def: &ViewDef) -> u32 {
    if def.extended() {
        EXTENDED_FORMAT
    } else {
        FORMAT
    }
}

/// The bytes of `def` as `view.json`, paused when `paused` is given.
pub fn to_bytes(def: &ViewDef, paused: Option<&Paused>) -> Result<Vec<u8>> {
    let mut v = serde_json::to_value(def).map_err(|e| Error::Invalid(format!("{FILE}: {e}")))?;
    let mut format = match (paused, v.as_object_mut()) {
        (Some(p), Some(o)) => {
            o.insert(
                "paused".into(),
                serde_json::to_value(p).map_err(|e| Error::Invalid(e.to_string()))?,
            );
            PAUSED_FORMAT
        }
        _ => FORMAT,
    };
    format = format.max(running_format(def));
    crate::formats::settings_to_vec_at(FILE, &v, format)
}

/// Write a definition atomically.
pub fn write(root: &Path, name: &str, def: &ViewDef) -> Result<()> {
    let d = dir(root, name);
    std::fs::create_dir_all(&d)?;
    let bytes = to_bytes(def, None)?;
    crate::store::write_atomic(&d.join(FILE), &bytes)
}

/// Remove a view's definition and state.
pub fn remove(root: &Path, name: &str) -> Result<()> {
    match std::fs::remove_dir_all(dir(root, name)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
