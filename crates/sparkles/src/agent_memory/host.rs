//! Host abstraction separating transport-free [`crate::agent_memory`] logic from
//! server/MCP policy hooks, plus [`EmbeddedHost`] for direct [`crate::Dataset`] calls.

use super::error::{ErrorContext, ToolError};
use super::reader::{Reader, remaining, selector};
use crate::Dataset;
use crate::access::{GraphAccess, Preparation};
use crate::error::Error;
use crate::history::At;
use crate::schema::{GraphSelection, ObjectKinds, PredicateEntry, SchemaOptions, SchemaReport};
use crate::sparql::QueryOptions;
use crate::store::{BoundEvidenceView, Snapshot};
use crate::task::Control;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Default per-call byte limit for embedded agent-memory operations (1 MiB).
pub const DEFAULT_MAX_BYTES: usize = 1 << 20;
/// Default timeout for embedded calls that supply neither `Control::deadline` nor
/// `timeoutSeconds`.
const DEFAULT_EMBEDDED_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for `timeoutSeconds` on embedded calls without an explicit `Control::deadline`.
const DEFAULT_EMBEDDED_MAX_TIMEOUT: Duration = Duration::from_secs(3600);
/// Memory limit an evidence view of a recall may hold while selecting its pair.
pub(crate) const VIEW_BYTES: u64 = 64 << 20;

/// Dataset handle resolved for an agent-memory operation.
#[derive(Clone)]
pub struct MemoryDataset {
    pub name: String,
    pub dataset: Dataset,
    /// The main dataset when `dataset` is a non-main branch handle.
    pub main: Option<Dataset>,
}

impl MemoryDataset {
    pub fn from_main(ds: Dataset) -> Self {
        let name = ds.name().unwrap_or("memory").to_string();
        Self {
            name,
            dataset: ds,
            main: None,
        }
    }

    pub fn from_branch(name: impl Into<String>, branch_ds: Dataset, main: Dataset) -> Self {
        Self {
            name: name.into(),
            dataset: branch_ds,
            main: Some(main),
        }
    }

    pub fn main_dataset(&self) -> &Dataset {
        self.main.as_ref().unwrap_or(&self.dataset)
    }
}

/// Compact summary of a GraphRAG community report rendered by `memory_brief` and `recall`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityReportSummary {
    pub iri: String,
    pub community: String,
    pub level: u32,
    pub title: String,
    pub summary: String,
    pub status: &'static str,
    pub member_count: u64,
}

/// Community reports attached to a `recall` response (`communities: true`).
#[derive(Clone, Debug, Default)]
pub struct SeedCommunities {
    /// The level asked for, or `None` for each seed's finest community.
    pub level: Option<u32>,
    /// Each report with the seed numbers its community holds.
    pub reports: Vec<(CommunityReportSummary, Vec<usize>)>,
    /// Why no report is shown, when none can be (`"off"` or `"access"`).
    pub unavailable: Option<&'static str>,
}

/// Result of an agent-memory operation before transport framing.
pub enum Outcome {
    Structured(Value),
    Text(String),
}

impl Outcome {
    /// Convert to a JSON value (parsing compact JSON text when applicable).
    pub fn into_json_value(self) -> Value {
        match self {
            Outcome::Structured(v) => v,
            Outcome::Text(t) => serde_json::from_str(&t).unwrap_or(Value::String(t)),
        }
    }
}

/// Host capabilities required by `link_entities`, `recall`, `assert_facts`, and
/// `shape_template`. Implemented by [`EmbeddedHost`] directly against a [`Dataset`]
/// and by `sparkles-mcp`'s `Tools` for authenticated server/MCP sessions.
pub trait MemoryHost {
    type Dataset;

    fn memory_dataset<'a>(&self, ds: &'a Self::Dataset) -> &'a MemoryDataset;
    fn max_bytes(&self) -> usize;
    fn max_timeout_secs(&self) -> f64;
    fn request_id(&self) -> &str;
    fn cancel(&self) -> Arc<AtomicBool>;
    fn arrived(&self) -> Instant;
    fn branch(&self) -> Option<&str>;

    fn timeout(&self, secs: Option<f64>) -> Result<Duration, ToolError>;
    fn deadline(&self, timeout: Duration) -> Instant;

    fn ctx<'n>(&'n self, prefix_names: &'n [&'n str], timeout_secs: f64) -> ErrorContext<'n> {
        ErrorContext {
            timeout_secs,
            max_timeout_secs: self.max_timeout_secs(),
            prefix_names,
            request_id: self.request_id(),
        }
    }

    fn dataset(&self, name: Option<&str>) -> Result<Self::Dataset, ToolError>;
    fn check_info_endpoint(&self, ds: &Self::Dataset) -> Result<(), ToolError>;
    fn info_view(&self, ds: &Self::Dataset) -> Option<Arc<GraphAccess>>;
    fn check_write_access(&self, ds: &Self::Dataset) -> Result<(), ToolError>;
    fn commit_message(&self, arg: Option<&str>) -> Result<Option<Arc<str>>, ToolError>;
    fn principal_name(&self) -> String;
    fn author(&self) -> Option<Arc<str>>;
    fn before_publish(&self) -> Option<crate::guard::PublishHook>;

    fn update_options(
        &self,
        ds: &Self::Dataset,
        deadline: Instant,
        prefixes: &BTreeMap<String, String>,
    ) -> Result<QueryOptions, Error>;

    fn reader(
        &self,
        ds: &Self::Dataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError>;

    fn evidence_view(
        &self,
        ds: &Self::Dataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<BoundEvidenceView, ToolError>;

    fn reader_on_evidence(
        &self,
        ds: &Self::Dataset,
        view: BoundEvidenceView,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError>;

    fn view_report(
        &self,
        ds: &Self::Dataset,
        r: &Reader,
        ctx: &ErrorContext,
    ) -> Result<Option<Arc<SchemaReport>>, ToolError>;

    fn entry_objects<'r>(
        &self,
        ds: &Self::Dataset,
        snap: &Arc<Snapshot>,
        report: &SchemaReport,
        entry: &'r PredicateEntry,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<(Cow<'r, ObjectKinds>, Option<u64>), ToolError>;

    fn preparation_for_query(
        &self,
        opts: &QueryOptions,
        ctx: &ErrorContext,
    ) -> Result<Preparation, ToolError>;

    fn has_agent_graphs(&self, ds: &Self::Dataset) -> bool;
    fn is_agent_graph(&self, ds: &Self::Dataset, graph: &str) -> bool;

    /// Open a reader on the `main` branch for `Proposed` status detection when on a
    /// non-main branch. Returns `Ok(None)` when already on `main` or no main handle exists.
    fn main_reader_for_proposed(
        &self,
        ds: &Self::Dataset,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Option<Reader>, ToolError>;

    fn seed_communities(
        &self,
        ds: &Self::Dataset,
        r: &Reader,
        seeds: &[(usize, String)],
        level: Option<u32>,
        review_policy_iri: Option<&str>,
    ) -> Result<SeedCommunities, Error>;

    fn outside_ingest_profile(&self, ds: &Self::Dataset, profile: &str, predicate: &str) -> bool;

    fn profile_vector_search<T, E>(
        &self,
        _commit: u64,
        f: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        f()
    }
}

/// Direct, transport-free host backed solely by a [`Dataset`] handle and a [`Control`].
///
/// Honors caller deadlines directly without clamping to an MCP server timeout and
/// requires no `AppState`, HTTP router, pin table, or background workers.
pub struct EmbeddedHost {
    ds: MemoryDataset,
    branch: Option<String>,
    agent_graphs: Vec<String>,
    arrived: Instant,
    deadline_cap: Option<Instant>,
    cancel: Arc<AtomicBool>,
    preparation: Preparation,
    max_bytes: usize,
}

fn load_agent_graphs(main: &Dataset) -> Vec<String> {
    let Some(root) = main.store().root() else {
        return Vec::new();
    };
    let path = root.join("memory.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    if bytes.len() > 1 << 20 {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    if sparkles_core::formats::check_settings("memory.json", &v).is_err() {
        return Vec::new();
    }
    v.get("agentGraphs")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl EmbeddedHost {
    pub fn new(main: &Dataset, branch: Option<&str>, ctl: &Control) -> Result<Self, ToolError> {
        let arrived = Instant::now();
        let cancel = ctl.cancel.flag();
        let ctx = ErrorContext {
            timeout_secs: ctl
                .deadline
                .map_or(DEFAULT_EMBEDDED_TIMEOUT.as_secs_f64(), |d| {
                    d.saturating_duration_since(arrived).as_secs_f64()
                }),
            max_timeout_secs: ctl
                .deadline
                .map_or(DEFAULT_EMBEDDED_MAX_TIMEOUT.as_secs_f64(), |d| {
                    d.saturating_duration_since(arrived).as_secs_f64()
                }),
            prefix_names: &[],
            request_id: "embedded",
        };
        ctl.check().map_err(|e| ctx.engine(e))?;

        let (ds, resolved_branch) = match branch.filter(|b| *b != crate::branch::MAIN) {
            None => (MemoryDataset::from_main(main.clone()), None),
            Some(b) => {
                if !crate::branch::valid_name(b) {
                    return Err(ToolError::new(
                        "invalid-branch",
                        400,
                        format!("invalid branch name '{b}'"),
                    ));
                }
                let name = main.name().unwrap_or("memory");
                let branch_ds = main.branch(b).map_err(|e| ctx.engine(e))?;
                (
                    MemoryDataset::from_branch(name, branch_ds, main.clone()),
                    Some(b.to_string()),
                )
            }
        };

        let mut prep_opts = ds.dataset.query_options();
        prep_opts.cancel = Some(cancel.clone());
        prep_opts.deadline = ctl.deadline;
        let preparation = Preparation::for_request(&prep_opts).map_err(|e| ctx.engine(e))?;

        let agent_graphs = load_agent_graphs(main);

        Ok(Self {
            ds,
            branch: resolved_branch,
            agent_graphs,
            arrived,
            deadline_cap: ctl.deadline,
            cancel,
            preparation,
            max_bytes: DEFAULT_MAX_BYTES,
        })
    }

    fn base_query_options(
        &self,
        ds: &MemoryDataset,
        reasoning: bool,
        deadline: Instant,
        prefixes: &BTreeMap<String, String>,
    ) -> Result<QueryOptions, Error> {
        let mut opts = ds.dataset.query_options();
        ds.dataset.stored_inference_view(reasoning).apply(&mut opts);
        opts.timeout = Some(remaining(deadline)?);
        opts.deadline = Some(deadline);
        opts.cancel = Some(self.cancel.clone());
        opts.allow_service = false;
        opts.prefixes = prefixes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(opts)
    }

    fn effective_reasoning(ds: &MemoryDataset, arg: Option<bool>) -> bool {
        arg != Some(false) && ds.dataset.reasoning_record().is_some()
    }
}

impl MemoryHost for EmbeddedHost {
    type Dataset = MemoryDataset;

    fn memory_dataset<'a>(&self, ds: &'a MemoryDataset) -> &'a MemoryDataset {
        ds
    }

    fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    fn max_timeout_secs(&self) -> f64 {
        match self.deadline_cap {
            Some(cap) => cap.saturating_duration_since(self.arrived).as_secs_f64(),
            None => DEFAULT_EMBEDDED_MAX_TIMEOUT.as_secs_f64(),
        }
    }

    fn request_id(&self) -> &str {
        "embedded"
    }

    fn cancel(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    fn arrived(&self) -> Instant {
        self.arrived
    }

    fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    fn timeout(&self, secs: Option<f64>) -> Result<Duration, ToolError> {
        match (secs, self.deadline_cap) {
            (None, Some(cap)) => cap
                .checked_duration_since(self.arrived)
                .filter(|d| !d.is_zero())
                .ok_or_else(|| self.ctx(&[], 0.0).engine(Error::Timeout)),
            (None, None) => Ok(DEFAULT_EMBEDDED_TIMEOUT),
            (Some(s), Some(cap)) => {
                let left = cap
                    .checked_duration_since(self.arrived)
                    .filter(|d| !d.is_zero())
                    .ok_or_else(|| self.ctx(&[], 0.0).engine(Error::Timeout))?;
                if s.is_finite() && s > 0.0 && s <= left.as_secs_f64() {
                    Ok(Duration::from_secs_f64(s))
                } else {
                    Err(ToolError::bad_argument(format!(
                        "timeoutSeconds must be > 0 and ≤ {}",
                        super::error::secs(left.as_secs_f64())
                    )))
                }
            }
            (Some(s), None) => {
                let max = DEFAULT_EMBEDDED_MAX_TIMEOUT.as_secs_f64();
                if s.is_finite() && s > 0.0 && s <= max {
                    Ok(Duration::from_secs_f64(s))
                } else {
                    Err(ToolError::bad_argument(format!(
                        "timeoutSeconds must be > 0 and ≤ {}",
                        super::error::secs(max)
                    )))
                }
            }
        }
    }

    fn deadline(&self, timeout: Duration) -> Instant {
        let d = self.arrived + timeout;
        match self.deadline_cap {
            Some(cap) => d.min(cap),
            None => d,
        }
    }

    fn dataset(&self, name: Option<&str>) -> Result<MemoryDataset, ToolError> {
        if let Some(n) = name
            && n != self.ds.name
        {
            return Err(ToolError::bad_argument(
                "the dataset handle selects the dataset",
            ));
        }
        Ok(self.ds.clone())
    }

    fn check_info_endpoint(&self, _ds: &MemoryDataset) -> Result<(), ToolError> {
        Ok(())
    }

    fn info_view(&self, _ds: &MemoryDataset) -> Option<Arc<GraphAccess>> {
        None
    }

    fn check_write_access(&self, _ds: &MemoryDataset) -> Result<(), ToolError> {
        Ok(())
    }

    fn commit_message(&self, arg: Option<&str>) -> Result<Option<Arc<str>>, ToolError> {
        match arg {
            Some(m) => crate::annotations::validate_user_message(m)
                .map_err(|e| ToolError::bad_argument(format!("message: {e}"))),
            None => Ok(None),
        }
    }

    fn principal_name(&self) -> String {
        std::env::var("USER").unwrap_or_else(|_| "local".into())
    }

    fn author(&self) -> Option<Arc<str>> {
        None
    }

    fn before_publish(&self) -> Option<crate::guard::PublishHook> {
        None
    }

    fn update_options(
        &self,
        ds: &MemoryDataset,
        deadline: Instant,
        prefixes: &BTreeMap<String, String>,
    ) -> Result<QueryOptions, Error> {
        let mut opts = self.base_query_options(ds, false, deadline, prefixes)?;
        opts.forbid_remote_load = true;
        opts.forbid_file_load = true;
        Ok(opts)
    }

    fn reader(
        &self,
        ds: &MemoryDataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        let reasoning = Self::effective_reasoning(ds, reasoning);
        let opts = self
            .base_query_options(ds, reasoning, deadline, &BTreeMap::new())
            .map_err(|e| ctx.engine(e))?;
        let snap = match selector(at_commit, at)? {
            None => ds.dataset.store().snapshot(),
            Some(sel) => {
                let controlled = self
                    .preparation
                    .checked_for_query(&opts)
                    .map_err(|e| ctx.engine(e))?;
                ds.dataset
                    .store()
                    .snapshot_at_controlled(&sel, &controlled)
                    .map_err(|e| match e {
                        Error::NotFound(_)
                        | Error::HistoryGone(_)
                        | Error::HistoryUnsupported(_) => {
                            ToolError::new("unknown-commit", 404, e.to_string())
                        }
                        _ => ctx.engine(e),
                    })?
            }
        };
        Ok(Reader::for_probes(snap, opts, deadline, reasoning))
    }

    fn evidence_view(
        &self,
        ds: &MemoryDataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<BoundEvidenceView, ToolError> {
        let sel = selector(at_commit, at)?.unwrap_or(At::Head);
        let main = ds.main_dataset();
        let control = Control {
            deadline: Some(deadline),
            ..Control::with_cancel(self.cancel.clone())
        };
        let query_opts = ds.dataset.query_options();
        let query_limit = query_opts.max_memory_bytes.unwrap_or(u64::MAX);
        let grant = query_opts.pool.map(|pool| Arc::new(pool.empty_grant()));
        let preparation = match grant {
            Some(grant) => Preparation::with_grant(control, query_limit, grant),
            None => Preparation::new(control, query_limit),
        }
        .and_then(|prep| prep.with_selection_limit(VIEW_BYTES))
        .map_err(|e| ctx.engine(e))?;
        main.store()
            .evidence_view_with_branch(ds.dataset.store(), &sel, &preparation)
            .map_err(|e| match &e {
                Error::Managed(m) if m.code == "configuration-history-inactive" => {
                    ToolError::new(m.code, m.status(), m.message.clone()).hint(
                        "claim citations and identity resolution need activated configuration history; leave out reviewPolicy and matchingPolicy to recall facts alone",
                    )
                }
                _ => ctx.engine(e),
            })
    }

    fn reader_on_evidence(
        &self,
        ds: &MemoryDataset,
        view: BoundEvidenceView,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        let reasoning = Self::effective_reasoning(ds, reasoning);
        let mut opts = self
            .base_query_options(ds, reasoning, deadline, &BTreeMap::new())
            .map_err(|e| ctx.engine(e))?;
        opts.union_default_graph = Some(false);
        opts.default_graph_extra.clear();
        Ok(Reader::from_evidence(
            view,
            ds.dataset.clone(),
            opts,
            deadline,
            reasoning,
        ))
    }

    fn view_report(
        &self,
        ds: &MemoryDataset,
        r: &Reader,
        ctx: &ErrorContext,
    ) -> Result<Option<Arc<SchemaReport>>, ToolError> {
        let opts = SchemaOptions {
            graph: GraphSelection::Union,
            inferred_graph: Some(sparkles_core::INFERRED_GRAPH.to_string()),
            include_inferred: r.reasoning,
            deadline: Some(r.deadline),
            cancel: Some(self.cancel.clone()),
            ..Default::default()
        };
        let (report, _) = ds
            .dataset
            .schema()
            .report_at(r.snap(), &opts)
            .map_err(|e| ctx.schema_call(e))?;
        Ok(Some(report))
    }

    fn entry_objects<'r>(
        &self,
        ds: &MemoryDataset,
        snap: &Arc<Snapshot>,
        report: &SchemaReport,
        entry: &'r PredicateEntry,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<(Cow<'r, ObjectKinds>, Option<u64>), ToolError> {
        if report.basis.is_exact() {
            return Ok((Cow::Borrowed(&entry.observed.objects), None));
        }
        let opts = SchemaOptions {
            graph: GraphSelection::parse(&report.selection.graph)
                .map_err(ToolError::bad_argument)?,
            inferred_graph: Some(sparkles_core::INFERRED_GRAPH.to_string()),
            include_inferred: report.selection.reasoning,
            deadline: Some(deadline),
            cancel: Some(self.cancel.clone()),
            ..Default::default()
        };
        let measured = ds
            .dataset
            .schema()
            .predicate_objects_at(snap, &entry.iri, &opts, crate::schema::DEFAULT_OBJECT_ROWS)
            .map_err(|e| ctx.schema_call(e))?;
        Ok(match measured {
            Some(m) => (Cow::Owned(m.objects.clone()), m.sampled),
            None => (Cow::Owned(Default::default()), None),
        })
    }

    fn preparation_for_query(
        &self,
        opts: &QueryOptions,
        ctx: &ErrorContext,
    ) -> Result<Preparation, ToolError> {
        self.preparation
            .checked_for_query(opts)
            .map_err(|e| ctx.engine(e))
    }

    fn has_agent_graphs(&self, _ds: &MemoryDataset) -> bool {
        !self.agent_graphs.is_empty()
    }

    fn is_agent_graph(&self, _ds: &MemoryDataset, graph: &str) -> bool {
        self.agent_graphs
            .iter()
            .any(|p| sparkles_core::access::glob(p, graph))
    }

    fn main_reader_for_proposed(
        &self,
        ds: &MemoryDataset,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Option<Reader>, ToolError> {
        let Some(main) = ds.main.as_ref().filter(|_| self.branch.is_some()) else {
            return Ok(None);
        };
        let main_ds = MemoryDataset::from_main(main.clone());
        self.reader(&main_ds, None, None, Some(false), deadline, ctx)
            .map(Some)
    }

    fn seed_communities(
        &self,
        _ds: &MemoryDataset,
        _r: &Reader,
        _seeds: &[(usize, String)],
        _level: Option<u32>,
        _review_policy_iri: Option<&str>,
    ) -> Result<SeedCommunities, Error> {
        Ok(SeedCommunities {
            unavailable: Some("off"),
            ..Default::default()
        })
    }

    fn outside_ingest_profile(
        &self,
        _ds: &MemoryDataset,
        _profile: &str,
        _predicate: &str,
    ) -> bool {
        false
    }
}
