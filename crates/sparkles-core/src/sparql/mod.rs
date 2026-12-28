//! SPARQL 1.1 query & update engine (ARQ equivalent).

pub mod aggerrors;
pub mod aggext;
pub mod algoexport;
pub mod algorun;
pub mod algosvc;
pub mod arqpf;
mod arrowipc;
pub mod bignum;
pub(crate) mod bound_service;
pub mod cache;
mod case_ignorable;
pub mod catalog;
pub mod cdt;
mod charged;
pub mod charsets;
mod checked_layout;
mod checked_syntax;
mod colfilter;
mod compound;
mod constkeys;
pub mod ctx;
pub mod cursor;
pub mod cypher;
mod demand;
pub mod depth;
pub mod describe;
mod distinct;
pub mod enhancer;
mod eqkey;
pub mod evidence;
pub mod exec;
mod exists;
pub mod expr;
mod exprcache;
pub mod extensions;
mod factorize;
mod fnformat;
mod fnlib;
pub mod geojoin;
pub mod geopf;
pub mod georewrite;
mod graph_group;
#[doc(hidden)]
pub mod group;
pub mod history_svc;
pub mod hybrid;
pub mod indexjoin;
mod join;
mod joinorder;
mod keyfilter;
mod keyprobe;
pub mod lateral;
mod lateral_batch;
#[cfg(unix)]
mod localtz;
#[cfg(not(unix))]
mod localtz {
    /// The local timezone is read on Unix only, and is UTC elsewhere.
    pub fn local_offset() -> i64 {
        0
    }
}
pub mod output;
mod path_tc;
pub mod pathsearch;
pub mod patternplan;
pub mod plan;
pub mod policy;
pub mod pool;
pub mod progress;
mod propertyext;
pub(crate) mod query_memory;
mod query_regex;
mod rangemask;
pub mod rdfs;
pub mod reasoning;
mod registeredagg;
mod registeredcall;
pub mod results;
mod sample;
pub mod seed;
#[doc(hidden)]
pub mod sortkey;
pub mod spatialsearch;
pub(crate) mod stable;
pub mod stats;
pub mod svccache;
pub mod svcdisk;
mod svcfn;
mod svcread;
pub mod table;
pub mod telemetry;
pub mod textpf;
mod unionpush;
pub mod update;
pub mod value;
mod valuespush;
mod vectortopk;
pub mod viewsvc;
mod walk;

use crate::error::{Error, Result};
use crate::id::Id;
use crate::ioacct;
use crate::store::{Snapshot, tier};
use crate::validation::GraphSel;
pub use aggerrors::AggregateErrors;
#[doc(hidden)]
pub use ctx::Optimizations;
pub use ctx::{Ctx, DatasetSpec};
pub use cursor::{
    AskResult, CursorOptions, CursorPlan, CursorStats, CursorStatus, ExecutionMode, FallbackPolicy,
    GraphBatch, GraphCursor, MaterializedResult, MemoryMeter, QueryBatch, QueryCursor,
    QueryExecution, ask_streaming, graph_cursor, query_cursor, query_execution,
    query_execution_parsed, query_execution_parsed_with_plan, query_execution_with_plan,
    request_cursor, select_cursor, select_source_cursor,
};
pub use exec::{PlanFidelity, PlanInfo};
pub use policy::{Consumer, PolicyError, choose_execution};
pub use telemetry::{QueryPhase, QueryTelemetry};

/// `s` in Unicode Normalization Form C, as `fn:normalize-unicode` gives it.
pub fn nfc(s: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(s)
        .into_owned()
}

/// Whether the full canonical decomposition of `c` begins with a starter, a character of
/// combining class 0. Normalization never moves a mark across such a character, so what
/// precedes it can change only by composing with it.
pub fn nfc_starter(c: char) -> bool {
    use icu_normalizer::properties::{
        CanonicalCombiningClassMapBorrowed, CanonicalDecompositionBorrowed, Decomposed,
    };
    let decomposition = CanonicalDecompositionBorrowed::new();
    let mut first = c;
    while let Decomposed::Singleton(d) | Decomposed::Expansion(d, _) =
        decomposition.decompose(first)
    {
        first = d;
    }
    CanonicalCombiningClassMapBorrowed::new().get_u8(first) == 0
}
#[cfg(test)]
use oxrdf::BlankNode;
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term, Triple};
use plan::{ActiveGraph, Planner};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use spargebra::algebra::{GraphPattern, QueryDataset};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
use spargebra::{GraphTemplate, Query, SparqlParser};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
pub use table::Table;
pub use walk::visit_graph_patterns;

#[derive(Clone, Debug, Default)]
pub struct QueryOptions {
    /// Return a distinguishable path visit limit to callers composing bounded reads.
    /// Ordinary SPARQL keeps the invalid-query error for path:maxVisited.
    #[doc(hidden)]
    pub typed_path_limits: bool,
    /// Immutable application scalar and aggregate callbacks resolved for this query only.
    pub extensions: Option<Arc<extensions::ExtensionRegistry>>,
    pub timeout: Option<Duration>,
    /// An absolute deadline, intersected with the relative timeout without renewal.
    pub deadline: Option<Instant>,
    /// Additional cancellation sources, intersected with `cancel` at work checks.
    pub cancellation: Option<crate::task::Cancellation>,
    /// options for write guards (updates)
    pub write: crate::guard::WriteOptions,
    /// protocol `default-graph-uri` (overrides FROM)
    pub default_graph_uris: Vec<String>,
    /// protocol `named-graph-uri` (overrides FROM NAMED)
    pub named_graph_uris: Vec<String>,
    pub base_iri: Option<String>,
    /// Maximum rows in an intermediate table or distinct CONSTRUCT graph output.
    pub max_rows: Option<usize>,
    /// Budget for intermediate results, retained decoded graph output and
    /// preparation of a guarded query's read view. Exceeding this limit
    /// returns [`Error::BudgetExceeded`]. `None` sets no local byte limit.
    pub max_memory_bytes: Option<u64>,
    /// Maximum terminology triples in an ontology read. None uses the F21 default.
    pub max_ontology_triples: Option<usize>,
    /// The query's reservation in a server-wide memory pool (see [`pool`]). The server
    /// admits the request and passes the grant it got, and the query grows and shrinks
    /// it with its charges. An update's WHERE clauses share it, one at a time.
    pub grant: Option<Arc<pool::PoolGrant>>,
    /// A pool to take a grant from when `grant` is unset. The query then starts with an
    /// empty grant and fails with [`BudgetKind::ServerMemory`](crate::BudgetKind) when
    /// the pool cannot cover its charges. Nothing queues.
    pub pool: Option<Arc<pool::QueryPool>>,
    /// Where cursor operators may move state that outgrows the memory budget (see
    /// [`crate::spill`]). `None` turns spill off, and such operators fail with their
    /// memory budget.
    pub spill: Option<Arc<crate::spill::Spill>>,
    /// The disk this query's spill files may take, at most the server's limit for one
    /// query (`None`: that limit).
    pub max_spill_bytes: Option<u64>,
    /// Budget for the rows all operators of a query produce together, including
    /// distinct CONSTRUCT output (`None`: unlimited); exceeding it fails with
    /// [`Error::BudgetExceeded`]. An update's WHERE clauses share one count.
    pub max_rows_produced: Option<u64>,
    pub allow_service: bool,
    /// Refuse SERVICE with [`Error::NotPermitted`] (the caller lacks the permission;
    /// `allow_service: false` means SERVICE is disabled for everyone).
    pub forbid_service: bool,
    /// Refuse `LOAD <http…>` with [`Error::NotPermitted`].
    pub forbid_remote_load: bool,
    /// Refuse `LOAD <file:…>` with [`Error::NotPermitted`] (the caller lacks the
    /// permission; see [`file_loads`](Self::file_loads) for what may be read at all).
    pub forbid_file_load: bool,
    /// Which files `LOAD <file:…>` may read (any, by default).
    pub file_loads: FileLoads,
    /// Where SERVICE and `LOAD <http…>` may connect, with their timeouts and response
    /// ceiling (the default refuses loopback, private and link-local destinations); a
    /// refused destination fails with [`Error::NotPermitted`].
    pub outbound: crate::outbound::OutboundPolicy,
    pub cancel: Option<Arc<AtomicBool>>,
    /// Graphs merged into the store's default graph when the query does not specify a
    /// dataset (used for the materialized-inference overlay).
    pub default_graph_extra: Vec<String>,
    /// Bypass the result cache (read and write).
    pub no_cache: bool,
    /// Leave out the plan's references to the query's text, the `patterns`,
    /// `filterVars` and `joinVars` of spec U04 §11.3. A caller that never shows the plan
    /// sets it, so that a plain query does not name its patterns for nobody.
    pub no_plan_patterns: bool,
    /// Pre-bound variables (Jena `QueryExec.substitution`): every occurrence of the
    /// variable is replaced by the term; projected variables report the bound value.
    /// A blank node with a stored node's label (`_:b…`) is that stored node. Any other
    /// label, such as a node a query minted (`_:q…`), is a new blank node of this query.
    pub initial_bindings: Vec<(String, Term)>,
    /// List bindings (stored query list parameters): each entry becomes a `VALUES`
    /// block joined at the top of the WHERE clause during planning.
    pub list_bindings: Vec<(String, Vec<Term>)>,
    /// Node ids that an earlier query of the same request read on the same snapshot, for
    /// the placeholder of this query's pattern (see [`seed`]). Not available together
    /// with query-time reasoning or RDFS on read, whose rewrites read the terms.
    #[doc(hidden)]
    pub seed: Option<Arc<seed::Seed>>,
    /// prefixes made available to the query (Fuseki doesn't do this; the CLI does)
    pub prefixes: Vec<(String, String)>,
    /// Executor optimizations in effect (all on by default; see [`Optimizations`]).
    #[doc(hidden)]
    pub optimizations: Option<Optimizations>,
    /// The graphs the request may read (and, in an update, write); `None` is every
    /// graph. See [`crate::access`].
    pub graphs: Option<Arc<crate::access::GraphAccess>>,
    /// RDFS on read: patterns match the RDFS closure of each graph with respect to this
    /// schema (see [`rdfs`]).
    pub rdfs: Option<Arc<rdfs::RdfsOnRead>>,
    /// Query-time reasoning (spec F17): the reasoner that derives, for this query, the
    /// facts its patterns need (see [`reasoning`]). With it, the query reads neither the
    /// inferred graph of `default_graph_extra` nor RDFS on read.
    pub reasoning: Option<Arc<dyn reasoning::ReasoningProvider>>,
    /// The named projections of the dataset, for `algo:projection` in a graph algorithm
    /// call (see [`crate::algo::catalog`]).
    pub algo_projections: Option<Arc<crate::algo::catalog::Catalog>>,
    /// The dataset's views, which `SERVICE view:read` reads (see [`viewsvc`]).
    pub views: Option<Arc<dyn viewsvc::ViewSource>>,
    /// The outbound budget the request spends (`None`: a new one from
    /// [`outbound`](Self::outbound)), shared by several requests that count as one.
    pub outbound_budget: Option<Arc<crate::outbound::RequestBudget>>,
    /// How DESCRIBE describes a resource (see [`describe`]).
    pub describe: describe::DescribeOptions,
    /// The application's handler for a `query:NAME` mode. It takes the place of a stored
    /// query of the dataset with that name.
    pub describe_handler: Option<Arc<dyn describe::DescribeHandler>>,
    #[doc(hidden)]
    pub stored_describe: Option<describe::StoredDescribe>,
    /// The count of rows produced that [`max_rows_produced`](Self::max_rows_produced)
    /// limits (`None`: a new one), shared by several queries that count as one request,
    /// such as the fetch groups of one GraphQL request.
    pub work: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// Who the request runs for, as far as the cache of remote SERVICE results is
    /// concerned (see [`svccache`]): entries written under one scope are never read
    /// under another. The server sets it to the caller and the endpoint, so callers
    /// with different credentials or views never share results; `None` is one shared
    /// scope.
    pub service_scope: Option<Arc<str>>,
    /// Whether the query may remove entries of its scope from the cache of remote
    /// SERVICE results with `se:cacheRm` (see [`svcfn`]), as Jena's `enableMgmt`
    /// context symbol allows it. The server sets it for a caller with `admin` on the
    /// dataset when `serve --service-cache-mgmt` is on. A query that calls the function
    /// without it fails with [`Error::NotPermitted`].
    pub service_cache_mgmt: bool,
    /// Whether the default graph is the union of the named graphs for this request,
    /// overriding the store's [`StoreOptions::union_default_graph`](crate::store::StoreOptions)
    /// (`None`: the store's setting). Unlike a protocol dataset whose default graph is
    /// `urn:x-arq:UnionGraph`, it leaves the named graphs as they are.
    pub union_default_graph: Option<bool>,
    /// Omit the materialized inference graph from a default union. Explicit
    /// GRAPH and FROM selections still follow the caller's graph permissions.
    pub exclude_inferred_from_union: bool,
    /// Exclude materialized inferences from all graphs of an asserted-only
    /// search before ranking. Absent inferred IRIs leave the view unchanged.
    pub exclude_inferred_from_search: bool,
    /// How aggregates treat errors and values that are not strings for this request
    /// (`None`: the snapshot's, which is the store's setting). See [`AggregateErrors`].
    pub aggregate_errors: Option<AggregateErrors>,
    /// Whether these options already hold a dataset's query defaults, which are RDFS on
    /// read, the overlay of materialized inferences and the DESCRIBE setting.
    /// `sparkles::Dataset::query_options` returns options with this set, and a
    /// `sparkles::Dataset` then uses every field as given. When it is false, the
    /// dataset fills each of those fields that the caller left unset. The engine itself
    /// does not read it.
    #[doc(hidden)]
    pub defaults_applied: bool,
    /// The query endpoints of the process that runs the query. A SERVICE whose IRI one
    /// of them names exactly runs in this process instead of over HTTP (see
    /// [`LocalEndpoints`]).
    pub local_endpoints: Option<Arc<dyn LocalEndpoints>>,
    /// How many in-process SERVICE calls this query runs inside (0 for a request's own
    /// query). A call deeper than [`MAX_SERVICE_DEPTH`] fails.
    #[doc(hidden)]
    pub service_depth: u32,
    /// Where the query keeps its live progress for another thread to read (see
    /// [`telemetry`]). `None` keeps none.
    pub telemetry: Option<Arc<QueryTelemetry>>,
    /// Where the operators of the query report what they do while it runs (see
    /// [`progress`]). Without it they report nothing, at the cost of one test per batch.
    /// The `query` and `query_execution` functions read it. A cursor that is opened by
    /// itself, such as with [`select_cursor`], runs without progress.
    pub progress: Option<Arc<progress::Progress>>,
}

/// The most in-process SERVICE calls that nest inside one another.
pub const MAX_SERVICE_DEPTH: u32 = 8;

/// The query endpoints of the process that runs a query, so that a SERVICE call to the
/// same server runs in process under the caller's grant, deadline and cancellation
/// instead of queueing behind the caller for admission (X08-P1-nested-service).
pub trait LocalEndpoints: Send + Sync + std::fmt::Debug {
    /// For an IRI that exactly names one of this process's query endpoints, the
    /// snapshot to query and the options the caller would have there, with the caller's
    /// view of the dataset. `None` leaves the call to HTTP. An error fails the call, for
    /// a caller that may not query the dataset it names or a dataset that is out of
    /// service.
    fn resolve(&self, iri: &str) -> Option<Result<LocalTarget>>;
}

/// The dataset an in-process SERVICE call queries (see [`LocalEndpoints`]).
pub struct LocalTarget {
    pub snap: Arc<Snapshot>,
    /// The caller's options on that dataset. The engine lowers their budgets to the
    /// calling query's and gives them its deadline, cancellation and grant.
    pub options: QueryOptions,
    /// Held until the call ends, such as the server's handle that keeps a dataset from
    /// being swapped out by a restore while a request reads it.
    pub hold: Option<Box<dyn std::any::Any + Send + Sync>>,
}

impl QueryOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    pub fn with_max_rows(mut self, max_rows: usize) -> Self {
        self.max_rows = Some(max_rows);
        self
    }

    pub fn with_max_memory_bytes(mut self, bytes: u64) -> Self {
        self.max_memory_bytes = Some(bytes);
        self
    }

    pub fn with_allow_service(mut self, allow: bool) -> Self {
        self.allow_service = allow;
        self
    }

    pub fn with_outbound(mut self, outbound: crate::outbound::OutboundPolicy) -> Self {
        self.outbound = outbound;
        self
    }

    pub fn with_no_cache(mut self, no_cache: bool) -> Self {
        self.no_cache = no_cache;
        self
    }

    pub fn with_initial_bindings(mut self, bindings: Vec<(String, Term)>) -> Self {
        self.initial_bindings = bindings;
        self
    }

    pub fn with_union_default_graph(mut self, union: bool) -> Self {
        self.union_default_graph = Some(union);
        self
    }

    /// Whether this request supplies a resource limit or stop condition for
    /// read-view preparation, independently of result row limits.
    pub fn has_preparation_controls(&self) -> bool {
        self.has_preparation_budget()
            || self.deadline.is_some()
            || self.timeout.is_some()
            || self.cancel.is_some()
            || self.cancellation.is_some()
    }

    fn has_preparation_budget(&self) -> bool {
        self.max_memory_bytes.is_some() || self.pool.is_some() || self.grant.is_some()
    }

    /// Replace a pool by one grant from it, so that every query of a request shares the
    /// grant. Without this each query would open its own.
    pub fn pin_grant(&mut self) {
        self.grant = self.query_grant();
        self.pool = None;
    }

    /// The grant a query under these options holds: the one given, else an empty one from
    /// the pool.
    pub(crate) fn query_grant(&self) -> Option<Arc<pool::PoolGrant>> {
        match (&self.grant, &self.pool) {
            (Some(g), _) => Some(g.clone()),
            (None, Some(p)) => Some(Arc::new(p.empty_grant())),
            (None, None) => None,
        }
    }

    /// The earlier absolute or relative bound, anchored once by the caller.
    pub(crate) fn effective_deadline(&self, started: Instant) -> Result<Option<Instant>> {
        let relative = self
            .timeout
            .map(|timeout| {
                started
                    .checked_add(timeout)
                    .ok_or_else(|| Error::invalid("query timeout is too large"))
            })
            .transpose()?;
        Ok(earlier_deadline(self.deadline, relative))
    }
}

pub(crate) fn earlier_deadline(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    a.into_iter().chain(b).min()
}

/// `snap` with the request's union default graph setting, if it overrides the store's.
pub fn with_union_default(snap: Arc<Snapshot>, opts: &QueryOptions) -> Arc<Snapshot> {
    match opts.union_default_graph {
        Some(u) if u != snap.union_default_graph => {
            let mut s = (*snap).clone();
            s.union_default_graph = u;
            Arc::new(s)
        }
        _ => snap,
    }
}

/// Which files `LOAD <file:…>` may read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileLoads {
    /// Any file the process can read (the local command line, embedders).
    #[default]
    Anywhere,
    /// Regular files under this directory: the file's path, with `..` and symbolic
    /// links resolved, must be inside the directory's canonical path (see
    /// [`FileLoads::under`]).
    Under(std::path::PathBuf),
    /// None: `LOAD <file:…>` fails with [`Error::NotPermitted`].
    Disabled,
}

impl FileLoads {
    /// [`FileLoads::Under`] a directory, canonicalized (it must exist).
    pub fn under(dir: &std::path::Path) -> Result<FileLoads> {
        let d = std::fs::canonicalize(dir)?;
        if !d.is_dir() {
            return Err(Error::invalid(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        Ok(FileLoads::Under(d))
    }

    /// The local path of a `file:` URL, if these rules let it be read (the errors name
    /// `LOAD`): any path for `Anywhere`, relative ones (`file://data.ttl`) included; a
    /// regular file inside the directory, with `..` and symbolic links resolved, for
    /// `Under`; [`Error::NotPermitted`] otherwise.
    pub fn check(&self, url: &str) -> Result<std::path::PathBuf> {
        use std::path::PathBuf;
        let parsed = reqwest::Url::parse(url)
            .ok()
            .filter(|u| u.scheme() == "file")
            .and_then(|u| u.to_file_path().ok());
        let dir = match self {
            FileLoads::Anywhere => {
                return Ok(parsed
                    .unwrap_or_else(|| PathBuf::from(url.strip_prefix("file://").unwrap_or(url))));
            }
            FileLoads::Disabled => {
                return Err(Error::NotPermitted(
                    "LOAD <file:…> is not enabled: no load directory is configured".into(),
                ));
            }
            FileLoads::Under(dir) => dir,
        };
        let outside =
            || Error::NotPermitted(format!("LOAD <{url}>: not a file in the load directory"));
        // (the URL parser already resolved `..` segments)
        let path = parsed.ok_or_else(outside)?;
        match std::fs::canonicalize(&path) {
            // with symbolic links resolved, inside the directory, and a regular file (a
            // FIFO would block the reader)
            Ok(real)
                if real.starts_with(dir) && std::fs::metadata(&real).is_ok_and(|m| m.is_file()) =>
            {
                Ok(real)
            }
            // a missing file is told apart only inside the directory, so that files
            // elsewhere cannot be probed
            Err(_) if path.starts_with(dir) => {
                Err(Error::invalid(format!("LOAD <{url}>: no such file")))
            }
            _ => Err(outside()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum QueryKind {
    Select,
    Ask,
    Construct,
    Describe,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Timing {
    pub parse_ms: f64,
    pub plan_ms: f64,
    pub exec_ms: f64,
    pub serialize_ms: f64,
    pub total_ms: f64,
}

/// An opaque immutable result. Clones retain the same physical backing and
/// original query account; they neither copy payload nor mint receiving credit.
#[derive(Clone)]
pub struct QueryResult {
    pub kind: QueryKind,
    pub boolean: bool,
    pub timing: Timing,
    pub mem_peak_bytes: u64,
    pub rows_produced: u64,
    pub describe_truncated: bool,
    inner: Arc<ResultBacking>,
}

enum ResultVariables {
    Eager(cursor::Variables),
    Shared(Arc<cursor::Variables>),
}

struct ResultBacking {
    variables: Option<ResultVariables>,
    table: Table,
    triples: Vec<Triple>,
    quads: Vec<Quad>,
    named_graphs: bool,
    plan: PlanInfo,
    depth: usize,
    ctx: Arc<Ctx>,
    _table_credit: Option<table::FinalTableCredit>,
    _graph_credit: Option<ctx::OutputCredit>,
    _header: ctx::OutputCredit,
}
impl Drop for ResultBacking {
    fn drop(&mut self) {
        depth::with_stack(self.depth, || {
            self.triples.clear();
            self.quads.clear();
            self.plan.children.clear();
        });
    }
}

// Mutable construction is private. Freeze cannot lend mutable owning fields to
// callers or detach a credited payload, even when the public handle is cloned.
struct ResultParts {
    kind: QueryKind,
    variables: Option<ResultVariables>,
    table: Table,
    boolean: bool,
    triples: Vec<Triple>,
    quads: Vec<Quad>,
    named_graphs: bool,
    plan: PlanInfo,
    timing: Timing,
    mem_peak_bytes: u64,
    rows_produced: u64,
    describe_truncated: bool,
    ctx: Arc<Ctx>,
    _table_credit: Option<table::FinalTableCredit>,
    _graph_credit: Option<ctx::OutputCredit>,
}
impl ResultParts {
    /// Publish the parts as a shared result. Only a graph result's term scan grows with
    /// the answer, so only a graph result times this into its execution, and the only
    /// check follows the header's admission. A SELECT or ASK result takes no timing here.
    fn freeze(self) -> Result<QueryResult> {
        let started = (!self.triples.is_empty() || !self.quads.is_empty()).then(Instant::now);
        fn levels(plan: &PlanInfo) -> usize {
            stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
                1 + plan.children.iter().map(levels).max().unwrap_or(0)
            })
        }
        let header = self
            .ctx
            .charge(cursor::arc_backing_bytes::<ResultBacking>(&self.ctx)?)?
            .into_output(&self.ctx);
        #[cfg(test)]
        {
            use crate::algo::memory::probe;
            probe::at(probe::Point::Allocation("query-result-backing", 1));
            if probe::fails("query-result-backing") {
                return Err(Error::invalid("injected result backing allocation failure"));
            }
        }
        let graph_depth = self
            .triples
            .iter()
            .map(|t| output::term_depth(&t.object))
            .chain(self.quads.iter().map(|q| output::term_depth(&q.object)))
            .max()
            .unwrap_or(0);
        let depth = levels(&self.plan).max(graph_depth);
        self.ctx.check()?;
        let mut result = QueryResult {
            kind: self.kind,
            boolean: self.boolean,
            timing: self.timing,
            mem_peak_bytes: self.mem_peak_bytes.max(self.ctx.mem_peak()),
            rows_produced: self.rows_produced,
            describe_truncated: self.describe_truncated,
            inner: Arc::new(ResultBacking {
                variables: self.variables,
                table: self.table,
                triples: self.triples,
                quads: self.quads,
                named_graphs: self.named_graphs,
                plan: self.plan,
                depth,
                ctx: self.ctx,
                _table_credit: self._table_credit,
                _graph_credit: self._graph_credit,
                _header: header,
            }),
        };
        if let Some(started) = started {
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            result.timing.exec_ms += elapsed;
            result.timing.total_ms += elapsed;
        }
        Ok(result)
    }
}

impl QueryResult {
    // Test observability is absent from application/binding library builds.
    #[cfg(test)]
    pub(crate) fn test_context(&self) -> &Arc<Ctx> {
        &self.inner.ctx
    }
    #[cfg(test)]
    pub(crate) fn test_table(&self) -> &Table {
        &self.inner.table
    }
    // Explicit application copies used only by semantic comparison fixtures.
    // Ownership regressions use the actual public owner APIs, never this helper.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn test_application_rows(&self) -> Vec<Vec<Option<Term>>> {
        self.rows()
            .expect("application test answer decoding")
            .iter()
            .map(|row| row.values().to_vec())
            .collect()
    }

    /// Query-owned bytes still live, including any result rows decoded by this owner.
    #[doc(hidden)]
    pub fn live_memory_bytes(&self) -> u64 {
        self.inner.ctx.live_bytes()
    }

    pub fn variables(&self) -> &[String] {
        match &self.inner.variables {
            Some(ResultVariables::Eager(variables)) => &variables.names,
            Some(ResultVariables::Shared(variables)) => &variables.names,
            None => &[],
        }
    }
    pub fn table(&self) -> table::TableView<'_> {
        table::TableView::new(&self.inner.table)
    }
    pub fn triples(&self) -> &[Triple] {
        &self.inner.triples
    }
    pub fn quads(&self) -> &[Quad] {
        &self.inner.quads
    }
    pub fn plan(&self) -> &PlanInfo {
        &self.inner.plan
    }

    /// The triples and quads of a CONSTRUCT or DESCRIBE result, moved out when this is
    /// the result's only handle and copied otherwise. The graph leaves the result's
    /// memory account either way, as an application copy does.
    pub fn into_graph(mut self) -> (Vec<Triple>, Vec<Quad>) {
        match Arc::get_mut(&mut self.inner) {
            Some(backing) => (
                std::mem::take(&mut backing.triples),
                std::mem::take(&mut backing.quads),
            ),
            None => (self.inner.triples.clone(), self.inner.quads.clone()),
        }
    }

    /// Whether this query actually called an algorithm.
    pub fn uses_algorithms(&self) -> bool {
        self.inner.ctx.calls_algorithm()
    }

    /// Whether the first `n` rows or triples are less than the whole answer.
    fn cut_at(&self, n: usize) -> bool {
        self.describe_truncated || (self.kind != QueryKind::Ask && n < self.len())
    }

    /// Whether the answer lacks a source, since a `SERVICE SILENT` call failed.
    pub fn is_partial(&self) -> bool {
        self.inner.ctx.is_partial()
    }

    /// The C08 warning selected with this result's materialization.
    #[doc(hidden)]
    pub fn read_warning(&self) -> Option<reasoning::ReadWarning> {
        self.inner.ctx.read_warning
    }

    /// Borrow query-time reasoning metadata while the actual result stays live.
    pub fn reasoning(&self) -> Option<&reasoning::Applied> {
        self.inner
            .ctx
            .description
            .as_ref()
            .and_then(|d| d.completed.get().map(Arc::as_ref))
            .or(self.inner.ctx.reasoning.as_deref())
    }

    /// Decode an ID into an immutable owner of its original query credit.
    /// New decoding checks current controls and can refuse; a previously decoded
    /// owner can still borrow its payload after the result or query has stopped.
    pub fn term(&self, id: Id) -> Result<Option<output::OwnedTerm>> {
        self.output_budget().decode(id)
    }

    /// The kind of term an id of this result stands for, without decoding the term.
    pub fn term_kind(&self, id: Id) -> ctx::TermKind {
        self.inner.ctx.kind(id)
    }

    /// The original receiving account for explicit, independently owned copies.
    pub fn output_budget(&self) -> output::OutputBudget {
        output::OutputBudget::new(self.inner.ctx.clone())
    }

    /// Decode a complete SELECT row before publishing its credited owner.
    pub fn row(&self, row: usize) -> Result<output::OwnedRow> {
        self.inner.ctx.check()?;
        if row >= self.inner.table.len() {
            return Err(Error::invalid("query result row is out of bounds"));
        }
        self.output_budget()
            .decode_rows(1, self.inner.table.width(), |_, column| {
                self.inner.table.get(row, column)
            })?
            .row_handle(0)
    }

    /// Report the whole result in the query's live progress. Its maker calls this once
    /// nothing can fail any more, so that a query that fails has emitted no rows. An ASK
    /// counts the solution that makes it true.
    fn published(self) -> Self {
        self.inner.ctx.report_rows(match self.kind {
            QueryKind::Ask => u64::from(self.boolean),
            _ => self.len() as u64,
        });
        self
    }

    pub fn len(&self) -> usize {
        match self.kind {
            QueryKind::Select => self.inner.table.len(),
            QueryKind::Ask => 1,
            _ => self.inner.triples.len() + self.inner.quads.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Decode the complete SELECT answer under its original receiving account.
    /// The immutable returned backing retains all cells and row shape until the
    /// last row/cell/clone drops, including zero-width solutions.
    pub fn rows(&self) -> Result<output::OwnedRows> {
        self.output_budget().decode_rows(
            self.inner.table.len(),
            self.inner.table.width(),
            |row, column| self.inner.table.get(row, column),
        )
    }

    /// Decode only the selected half-open page under this actual result owner.
    /// Unselected payloads are not copied. Bounds refuse before allocating.
    pub fn rows_range(&self, range: std::ops::Range<usize>) -> Result<output::OwnedRows> {
        self.inner.ctx.check()?;
        if self.kind != QueryKind::Select
            || range.start > range.end
            || range.end > self.inner.table.len()
        {
            return Err(Error::invalid("query result SELECT range is out of bounds"));
        }
        self.output_budget()
            .decode_rows(range.len(), self.inner.table.width(), |row, column| {
                self.inner.table.get(range.start + row, column)
            })
    }

    /// Decode `ids` as one column under this result's receiving account, one row per
    /// id, for a binding that decodes each distinct id of a page once. Like
    /// [`QueryResult::rows_range`] it checks the query's controls first, even when
    /// `ids` is empty.
    pub fn decode_ids(&self, ids: &[Id]) -> Result<output::OwnedRows> {
        self.inner.ctx.check()?;
        self.output_budget()
            .decode_rows(ids.len(), 1, |row, _| ids[row])
    }
}

pub fn parse_query(q: &str, base: Option<&str>, prefixes: &[(String, String)]) -> Result<Query> {
    parse_query_inner(q, base, prefixes, None, Vec::new())
}

/// Like [`parse_query`], while bounding cumulative resolved IRI bytes materialized by
/// `spargebra` during parsing (`BASE` / `PREFIX` declarations, `IRIREF`s, and
/// `PrefixedName` expansions).
pub fn parse_query_with_max_resolved_iri_bytes(
    q: &str,
    base: Option<&str>,
    prefixes: &[(String, String)],
    max_resolved_iri_bytes: usize,
) -> Result<Query> {
    parse_query_inner(q, base, prefixes, Some(max_resolved_iri_bytes), Vec::new())
}

/// Parse query `q` with the base IRI, prefixes and list bindings of `opts`. Each list
/// binding is a `VALUES` block written first in the query's outermost WHERE group (see
/// [`SparqlParser::with_leading_values`]), so it has the scope a block written there has.
/// The options returned are `opts` without its list bindings, which the parsed query
/// carries now, so that nothing downstream applies them again. They are a copy only
/// when there are list bindings.
pub fn parse_query_for<'o>(
    q: &str,
    opts: &'o QueryOptions,
) -> Result<(Query, std::borrow::Cow<'o, QueryOptions>)> {
    parse_query_for_held(q, opts, None)
}

fn parse_query_for_held<'o>(
    q: &str,
    opts: &'o QueryOptions,
    mut held: Option<&mut crate::access::Reservation>,
) -> Result<(Query, std::borrow::Cow<'o, QueryOptions>)> {
    if opts.list_bindings.is_empty() {
        let parsed = parse_query_inner(
            q,
            opts.base_iri.as_deref(),
            &opts.prefixes,
            None,
            Vec::new(),
        )?;
        return Ok((parsed, std::borrow::Cow::Borrowed(opts)));
    }
    if let Some(h) = &mut held {
        for (name, term) in &opts.initial_bindings {
            h.grow_by(
                (size_of::<(String, Term)>()
                    + name.len()
                    + crate::access::preparation::term_heap_bytes(term)) as u64,
            )?;
        }
    }
    let values = list_values_held(&opts.list_bindings, held)?;
    let parsed = parse_query_inner(q, opts.base_iri.as_deref(), &opts.prefixes, None, values)?;
    let mut rest = opts.clone();
    rest.list_bindings.clear();
    Ok((parsed, std::borrow::Cow::Owned(rest)))
}

/// [`parse_query`] with the list bindings `lists` as `VALUES` blocks written first in
/// the outermost WHERE group, as [`parse_query_for`] places them, for a caller that
/// parses before it has its options. The options it then runs with carry no list
/// bindings.
pub fn parse_query_listed(
    q: &str,
    base: Option<&str>,
    prefixes: &[(String, String)],
    lists: &[(String, Vec<Term>)],
) -> Result<Query> {
    parse_query_inner(q, base, prefixes, None, list_values(lists)?)
}

/// [`parse_query_for`] on options the caller owns, which lose their list bindings in
/// place.
fn parse_query_taking(q: &str, opts: &mut QueryOptions) -> Result<Query> {
    let values = list_values(&std::mem::take(&mut opts.list_bindings))?;
    parse_query_inner(q, opts.base_iri.as_deref(), &opts.prefixes, None, values)
}

/// The `VALUES` blocks of list bindings, one per list, in order. An empty list is an
/// empty block, which has no solutions. A value that is not an IRI or a literal is an
/// error.
pub(crate) fn list_values(lists: &[(String, Vec<Term>)]) -> Result<Vec<GraphPattern>> {
    list_values_held(lists, None)
}

fn list_values_held(
    lists: &[(String, Vec<Term>)],
    mut held: Option<&mut crate::access::Reservation>,
) -> Result<Vec<GraphPattern>> {
    use spargebra::term::{GroundTerm, Variable};
    if let Some(h) = &mut held {
        h.grow_by(
            (lists.len() * (size_of::<GraphPattern>() + size_of::<(String, Vec<Term>)>())) as u64,
        )?;
    }
    let mut blocks = Vec::with_capacity(lists.len());
    for (name, terms) in lists {
        // The leading VALUES rows and the temporary options clone coexist
        // with the caller's list during parsing.
        if let Some(h) = &mut held {
            let row = size_of::<Vec<Option<GroundTerm>>>()
                + size_of::<Option<GroundTerm>>()
                + size_of::<Term>();
            h.grow_by((size_of::<Variable>() + 2 * name.len() + terms.len() * row) as u64)?;
        }
        let mut bindings: Vec<Vec<Option<spargebra::term::GroundTerm>>> =
            Vec::with_capacity(terms.len());
        for t in terms {
            if let Some(h) = &mut held {
                h.grow_by(2 * crate::access::preparation::term_heap_bytes(t) as u64)?;
            }
            let g = match t {
                Term::NamedNode(n) => spargebra::term::GroundTerm::NamedNode(n.clone()),
                Term::Literal(l) => spargebra::term::GroundTerm::Literal(l.clone()),
                _ => {
                    return Err(Error::invalid(format!(
                        "list parameter '{name}': {t} is not an IRI or a literal"
                    )));
                }
            };
            bindings.push(vec![Some(g)]);
        }
        blocks.push(GraphPattern::Values {
            variables: vec![spargebra::term::Variable::new_unchecked(name)],
            bindings,
        });
    }
    Ok(blocks)
}

/// The refusal of list bindings that reach a query already parsed, which cannot take
/// them: a list left out would leave its variable free.
fn refuse_list_bindings(opts: &QueryOptions) -> Result<()> {
    if opts.list_bindings.is_empty() {
        Ok(())
    } else {
        Err(Error::invalid(
            "list parameters apply when the query is parsed from its text",
        ))
    }
}

/// The stack left on a thread that parses without measuring the text first. It covers the
/// parser at the deepest nesting spargebra accepts, about 1.5 MiB.
const PARSE_STACK: usize = 2 << 20;

/// An immutable parsed and depth-checked SPARQL query algebra, safe to share across
/// requests and drop on any thread without recursion.
#[derive(Debug)]
pub struct ParsedQuery {
    query: Option<Query>,
    depth: usize,
    estimated_bytes: usize,
}

impl ParsedQuery {
    /// Parse and validate `q` with `base` and `prefixes`, protecting the parser stack
    /// when the calling thread has less than 2 MiB of stack remaining.
    pub fn parse(q: &str, base: Option<&str>, prefixes: &[(String, String)]) -> Result<Self> {
        Self::parse_listed(q, base, prefixes, &[])
    }

    /// Parse with leading VALUES blocks while retaining depth-safe execution and drop.
    pub fn parse_listed(
        q: &str,
        base: Option<&str>,
        prefixes: &[(String, String)],
        lists: &[(String, Vec<Term>)],
    ) -> Result<Self> {
        let parser_depth = if stacker::remaining_stack().is_some_and(|left| left >= PARSE_STACK) {
            0
        } else {
            // The parser refuses a text that the scan refuses, without recursion.
            spargebra::nesting::scan(q).map_or(0, |scan| scan.nesting.depth)
        };
        let (query, depth) = depth::with_stack(parser_depth, || {
            parse_query_inner_with_depth(q, base, prefixes, None, list_values(lists)?)
        })?;
        let estimated_bytes = depth::with_stack(depth, || estimate_query_bytes(&query));
        Ok(Self {
            query: Some(query),
            depth,
            estimated_bytes,
        })
    }

    /// Reparse the same prepared source with leading VALUES, preserving its
    /// original projection. A filter-only variable can become in scope for
    /// SELECT * during parsing. Restore the Project inside DISTINCT and Slice
    /// so those operators still see exactly the prepared solution columns.
    pub fn reparse_listed(
        &self,
        q: &str,
        base: Option<&str>,
        prefixes: &[(String, String)],
        lists: &[(String, Vec<Term>)],
    ) -> Result<Self> {
        let mut listed = Self::parse_listed(q, base, prefixes, lists)?;
        let (
            Query::Select {
                pattern: original, ..
            },
            Query::Select { pattern: bound, .. },
        ) = (self.query(), listed.query.as_mut().expect("just parsed"))
        else {
            return Ok(listed);
        };
        let (mut original, mut bound) = (original, bound);
        loop {
            use GraphPattern as G;
            match (original, bound) {
                (G::Slice { inner: a, .. }, G::Slice { inner: b, .. })
                | (G::Distinct { inner: a }, G::Distinct { inner: b })
                | (G::Reduced { inner: a }, G::Reduced { inner: b }) => {
                    original = a;
                    bound = b;
                }
                (G::Project { variables: a, .. }, G::Project { variables: b, .. }) => {
                    if a != b {
                        *b = a.clone();
                        listed.estimated_bytes = depth::with_stack(listed.depth, || {
                            estimate_query_bytes(listed.query())
                        });
                    }
                    return Ok(listed);
                }
                _ => return Err(Error::invalid("prepared SELECT projection changed")),
            }
        }
    }

    /// Borrow the parsed SPARQL algebra.
    pub fn query(&self) -> &Query {
        self.query
            .as_ref()
            .expect("parsed query present until drop")
    }

    /// Measured plan depth of the parsed algebra, for [`depth::with_stack`].
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Estimated heap size in bytes of the parsed algebra.
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }
}

impl Drop for ParsedQuery {
    fn drop(&mut self) {
        if let Some(q) = self.query.take() {
            depth::discard_query(q);
        }
    }
}

fn estimate_query_bytes(query: &Query) -> usize {
    let (pattern, dataset, base_iri) = split(query);
    let mut bytes = std::mem::size_of::<Query>() as u64;
    bytes = bytes.saturating_add(checked_layout::pattern_bytes(pattern));
    if let Some(ds) = dataset {
        bytes = bytes.saturating_add(
            ds.default
                .len()
                .saturating_add(ds.named.as_ref().map_or(0, Vec::len))
                .saturating_mul(std::mem::size_of::<oxrdf::NamedNode>()) as u64,
        );
        for node in &ds.default {
            bytes = bytes.saturating_add(node.as_str().len() as u64);
        }
        if let Some(named) = &ds.named {
            for node in named {
                bytes = bytes.saturating_add(node.as_str().len() as u64);
            }
        }
    }
    if let Some(base) = base_iri {
        bytes = bytes.saturating_add(base.as_str().len() as u64);
    }
    if let Query::Construct {
        template,
        graph_templates,
        ..
    } = query
    {
        bytes = bytes.saturating_add(estimate_construct_template_bytes(template, graph_templates));
    }
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

fn estimate_construct_template_bytes(
    template: &[TriplePattern],
    graph_templates: &[GraphTemplate],
) -> u64 {
    fn named_node_pattern_bytes(pattern: &NamedNodePattern) -> u64 {
        match pattern {
            NamedNodePattern::NamedNode(node) => node.as_str().len() as u64,
            NamedNodePattern::Variable(var) => var.as_str().len() as u64,
        }
    }

    let mut bytes = (template
        .len()
        .saturating_mul(std::mem::size_of::<TriplePattern>()) as u64)
        .saturating_add(
            graph_templates
                .len()
                .saturating_mul(std::mem::size_of::<GraphTemplate>()) as u64,
        );
    let mut terms: Vec<&TermPattern> = Vec::new();
    for tp in template {
        bytes = bytes.saturating_add(named_node_pattern_bytes(&tp.predicate));
        terms.push(&tp.subject);
        terms.push(&tp.object);
    }
    for gt in graph_templates {
        bytes = bytes.saturating_add(
            gt.triples
                .len()
                .saturating_mul(std::mem::size_of::<TriplePattern>()) as u64,
        );
        terms.push(&gt.name);
        for tp in &gt.triples {
            bytes = bytes.saturating_add(named_node_pattern_bytes(&tp.predicate));
            terms.push(&tp.subject);
            terms.push(&tp.object);
        }
    }
    while let Some(term) = terms.pop() {
        match term {
            TermPattern::NamedNode(node) => {
                bytes = bytes.saturating_add(node.as_str().len() as u64);
            }
            TermPattern::BlankNode(node) => {
                bytes = bytes.saturating_add(node.as_str().len() as u64);
            }
            TermPattern::Variable(var) => {
                bytes = bytes.saturating_add(var.as_str().len() as u64);
            }
            TermPattern::Literal(literal) => {
                bytes = bytes
                    .saturating_add(literal.value().len() as u64)
                    .saturating_add(literal.datatype().as_str().len() as u64)
                    .saturating_add(literal.language().map_or(0, |lang| lang.len() as u64));
            }
            TermPattern::Triple(triple) => {
                bytes = bytes
                    .saturating_add(std::mem::size_of::<TriplePattern>() as u64)
                    .saturating_add(named_node_pattern_bytes(&triple.predicate));
                terms.push(&triple.subject);
                terms.push(&triple.object);
            }
        }
    }
    bytes
}

fn parse_query_inner(
    q: &str,
    base: Option<&str>,
    prefixes: &[(String, String)],
    max_resolved_iri_bytes: Option<usize>,
    leading_values: Vec<GraphPattern>,
) -> Result<Query> {
    parse_query_inner_with_depth(q, base, prefixes, max_resolved_iri_bytes, leading_values)
        .map(|(query, _)| query)
}

fn parse_query_inner_with_depth(
    q: &str,
    base: Option<&str>,
    prefixes: &[(String, String)],
    max_resolved_iri_bytes: Option<usize>,
    leading_values: Vec<GraphPattern>,
) -> Result<(Query, usize)> {
    let mut p = aggext::register(SparqlParser::new());
    if !leading_values.is_empty() {
        p = p.with_leading_values(leading_values);
    }
    if let Some(limit) = max_resolved_iri_bytes {
        p = p.with_max_resolved_iri_bytes(limit);
    }
    if let Some(b) = base {
        p = p
            .with_base_iri(b)
            .map_err(|e| Error::invalid(e.to_string()))?;
    }
    for (k, v) in prefixes {
        p = p
            .with_prefix(k, v)
            .map_err(|e| Error::invalid(e.to_string()))?;
    }
    let (query, depth) = depth::checked_query(p.parse_query(q)?)?;
    let (pattern, _, _) = split(&query);
    depth::with_stack(depth, || validate_scoping(pattern))?;
    Ok((query, depth))
}

/// SPARQL 1.1 §18.2.1: the target of `BIND(... AS ?v)` / `(expr AS ?v)` must not already
/// be in scope. spargebra does not check this; Jena and QLever reject such queries.
pub fn validate_scoping(gp: &GraphPattern) -> Result<()> {
    use GraphPattern as GP;
    match gp {
        GP::Extend {
            inner, variable, ..
        } => {
            let mut in_scope = false;
            inner.on_in_scope_variable(|v| in_scope |= v == variable);
            // `SELECT (agg AS ?v)`: ?v must not occur in the grouped WHERE clause either
            if let GP::Group { inner: body, .. } = &**inner {
                body.on_in_scope_variable(|v| in_scope |= v == variable);
            }
            if in_scope {
                return Err(Error::invalid(format!(
                    "variable ?{} is already in scope and cannot be the target of AS",
                    variable.as_str()
                )));
            }
            validate_scoping(inner)
        }
        GP::Join { left, right }
        | GP::Lateral { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right }
        | GP::LeftJoin { left, right, .. } => {
            validate_scoping(left)?;
            validate_scoping(right)
        }
        GP::Filter { inner, .. }
        | GP::Graph { inner, .. }
        | GP::OrderBy { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. }
        | GP::Group { inner, .. }
        | GP::Assign { inner, .. }
        | GP::Unfold { inner, .. }
        | GP::Service { inner, .. } => validate_scoping(inner),
        _ => Ok(()),
    }
}

fn make_ctx(
    snap: Arc<Snapshot>,
    opts: &QueryOptions,
    dataset: Option<&QueryDataset>,
    base: Option<&oxiri::Iri<String>>,
) -> Result<Ctx> {
    make_ctx_input(snap, opts, dataset, base, None)
}

#[test]
fn asserted_memory_search_keeps_unrestricted_access_without_inferences() {
    let store = crate::store::Store::in_memory(Default::default());
    let opts = QueryOptions {
        exclude_inferred_from_search: true,
        graphs: Some(Arc::new(crate::access::GraphAccess::all())),
        ..Default::default()
    };
    let ctx = make_ctx(store.snapshot(), &opts, None, None).unwrap();
    assert!(ctx.graphs.is_none());
    assert!(ctx.use_cache);
}

fn make_ctx_input(
    snap: Arc<Snapshot>,
    opts: &QueryOptions,
    dataset: Option<&QueryDataset>,
    base: Option<&oxiri::Iri<String>>,
    source: Option<crate::store::BoundReadSource>,
) -> Result<Ctx> {
    make_ctx_input_policy(snap, opts, dataset, base, source, None, None, None, None)
}

pub(super) enum DefaultDatasetOverride<'a> {
    /// Validation/selector query: default graph is the selected graph IDs and
    /// named graphs are empty (`selector_default_only = true`).
    Selector(&'a GraphSel),
    /// Protection pattern query (C12b §2.3): default graph is the union of the
    /// default graph and every physical named graph (including blank-node-named
    /// graphs) resolved by graph ID, using the controlled distinct-graph iterator
    /// when a preparation is active, while `GRAPH` reaches all named graphs.
    AllGraphsWithNamed,
}

// Only the application root which just prepared this policy supplies the override.
// Checked public sources retain the existing exact-policy replacement refusal.
#[allow(clippy::too_many_arguments)]
fn make_ctx_input_policy(
    snap: Arc<Snapshot>,
    opts: &QueryOptions,
    dataset: Option<&QueryDataset>,
    base: Option<&oxiri::Iri<String>>,
    source: Option<crate::store::BoundReadSource>,
    prepared_policy: Option<&Arc<crate::access::GraphAccess>>,
    parent: Option<sparkles_budget::ParentHandle>,
    default_override: Option<DefaultDatasetOverride<'_>>,
    inherited: Option<&ViewExecution>,
) -> Result<Ctx> {
    #[cfg(feature = "geo")]
    let op_vertices = snap.geo_op_vertices;
    let mut parent = parent;
    let (mut ctx, mut graphs) = match (source, &opts.graphs) {
        (Some(source), _) => make_source_ctx_policy(source, opts, prepared_policy)?,
        // The eager, prepared and cursor entry points all construct their
        // context here. Keep the prepared owner in Ctx through the last result.
        (None, Some(policy))
            if inherited.is_none()
                && (parent.is_some() || opts.has_preparation_budget())
                && (!policy.reads_everything() || policy.has_guards()) =>
        {
            // The source's ledger now forwards every charge, starting with
            // permission binding. Do not attach the same parent again below.
            let preparation = crate::access::Preparation::for_guarded_query(opts, parent.take())?;
            let view = policy.masked_controlled(&snap, &preparation)?;
            make_source_ctx_policy(view.read_source(), opts, Some(view.query_input().1))?
        }
        (None, _) => {
            let snap = with_union_default(snap, opts);
            // Legacy guards are bound before their mask, as before.
            let graphs = opts.graphs.as_ref().map(|a| a.bound(&snap));
            let snap = match &graphs {
                Some(a) => a.masked(&snap)?,
                None => snap,
            };
            (Ctx::new(snap), graphs)
        }
    };
    // the store's limit on one geometry operation
    #[cfg(feature = "geo")]
    ctx.geo.set_op_vertices(op_vertices);
    // The rebuild of a view and an in-process SERVICE call are parts of the query that
    // needs them, whose own context reports its progress.
    if inherited.is_none() && opts.service_depth == 0 {
        ctx.telemetry = opts.telemetry.clone();
        if let Some(telemetry) = &ctx.telemetry {
            telemetry.set_memory_bytes(ctx.budget_bytes());
        }
    }
    if let Some(inherited) = inherited {
        ctx.view_source_controls = inherited.preparation.clone();
        ctx.check()?;
    }
    if ctx.read_source.is_none() {
        ctx.deadline = match opts.timeout {
            Some(_) => opts.effective_deadline(Instant::now())?,
            None => opts.deadline,
        };
    }
    ctx.cancellation = opts.cancellation.clone();
    if let Some(c) = &opts.cancel {
        ctx.cancel = c.clone();
    }
    if let Some(m) = opts.max_rows {
        ctx.max_rows = m;
    }
    if let Some(m) = opts.max_memory_bytes {
        ctx.mem_limit = m;
    }
    ctx.spill = inherited.and_then(|view| view.spill.clone()).or_else(|| {
        opts.spill
            .as_ref()
            .map(|spill| Arc::new(spill.query(opts.max_spill_bytes)))
    });
    if ctx.read_source.is_none() {
        ctx.set_grant(opts.query_grant());
    }
    // an in-process SERVICE call charges its caller's query too, from its first charge,
    // once its grant is set
    if let Some(parent) = parent {
        ctx.set_memory_parent(parent)?;
    }
    if let Some(m) = opts.max_rows_produced {
        ctx.max_rows_produced = m;
    }
    if let Some(w) = &opts.work {
        ctx.rows_produced = w.clone();
    }
    ctx.allow_service = opts.allow_service;
    ctx.forbid_service = opts.forbid_service;
    ctx.outbound = opts.outbound.clone();
    ctx.outbound_budget = opts
        .outbound_budget
        .clone()
        .unwrap_or_else(|| crate::outbound::RequestBudget::new(&opts.outbound));
    ctx.rdfs = match &opts.rdfs {
        Some(r) => Some(r.schema_in_ctx(&ctx)?),
        None => None,
    };
    ctx.use_cache = !opts.no_cache && default_override.is_none();
    ctx.plan_patterns = !opts.no_plan_patterns;
    ctx.algo_projections = opts.algo_projections.clone();
    ctx.views = opts.views.clone();
    ctx.extensions = opts.extensions.clone();
    ctx.describe_handler = opts.describe_handler.clone();
    ctx.stored_describe = opts.stored_describe.clone();
    ctx.typed_path_limits = opts.typed_path_limits;
    if let Some(s) = &opts.service_scope {
        ctx.service_scope = s.clone();
    }
    ctx.service_cache_mgmt = opts.service_cache_mgmt;
    ctx.local_endpoints = opts.local_endpoints.clone();
    ctx.service_depth = opts.service_depth;
    if let Some(seed) = &opts.seed {
        if opts.reasoning.is_some() || opts.rdfs.is_some() {
            return Err(Error::invalid(
                "a seeded query does not run with reasoning on read",
            ));
        }
        seed.check(&ctx.snap)?;
        ctx.seed = Some(seed.clone());
    }
    if let Some(o) = opts.optimizations {
        ctx.opt = o;
    }
    ctx.aggregate_errors = opts.aggregate_errors.unwrap_or(ctx.snap.aggregate_errors);
    ctx.base_iri = base.cloned();
    let mut ds = DatasetSpec::default();
    if let Some(override_mode) = default_override {
        match override_mode {
            DefaultDatasetOverride::Selector(graphs) => {
                ds.default = Some(resolve_selector_graphs(&mut ctx, graphs)?);
                ds.named = Some(Vec::new());
                ctx.selector_default_only = true;
            }
            DefaultDatasetOverride::AllGraphsWithNamed => {
                ds.default = Some(resolve_all_graphs(&mut ctx)?);
            }
        }
    } else if !opts.default_graph_uris.is_empty() || !opts.named_graph_uris.is_empty() {
        if opts
            .default_graph_uris
            .iter()
            .any(|g| g == ctx::UNION_GRAPH_IRI)
        {
            ds.union_default = true;
        } else if !opts.default_graph_uris.is_empty() {
            ds.default = Some(resolve_graphs(
                &mut ctx,
                opts.default_graph_uris.iter().map(String::as_str),
                opts.default_graph_uris.len(),
            )?);
        }
        if !opts.named_graph_uris.is_empty() {
            ds.named = Some(resolve_graphs(
                &mut ctx,
                opts.named_graph_uris.iter().map(String::as_str),
                opts.named_graph_uris.len(),
            )?);
        }
        // a protocol dataset replaces the store's: whichever part was not given is empty
        if (ds.default.is_some() || ds.union_default) && ds.named.is_none() {
            ds.named = Some(Vec::new());
        }
        if ds.named.is_some() && ds.default.is_none() && !ds.union_default {
            ds.default = Some(Vec::new());
        }
    } else if let Some(d) = dataset {
        ds.default = Some(resolve_graphs(
            &mut ctx,
            d.default.iter().map(|n| n.as_str()),
            d.default.len(),
        )?);
        ds.named = Some(resolve_graphs(
            &mut ctx,
            d.named.iter().flatten().map(|n| n.as_str()),
            d.named.as_ref().map_or(0, Vec::len),
        )?);
    }
    // extra graphs merged into the store's default graph (inference overlay)
    if ds.default.is_none() && !ds.union_default && !opts.default_graph_extra.is_empty() {
        ds.default = Some(resolve_graphs(
            &mut ctx,
            std::iter::once(ctx::DEFAULT_GRAPH_IRI)
                .chain(opts.default_graph_extra.iter().map(String::as_str)),
            opts.default_graph_extra
                .len()
                .checked_add(1)
                .ok_or_else(|| Error::invalid("default dataset size overflow"))?,
        )?);
    }
    let asserted_union = opts.exclude_inferred_from_union
        && ds.default.is_none()
        && (ds.union_default || ctx.snap.union_default_graph);
    ctx.dataset = ds;
    if opts.exclude_inferred_from_search
        && ctx
            .lookup_existing_iri_checked(crate::INFERRED_GRAPH, true, true, false)?
            .is_some()
    {
        let access = graphs.get_or_insert_with(|| Arc::new(crate::access::GraphAccess::all()));
        let access = Arc::make_mut(access);
        access.read = access.read.without_iri(crate::INFERRED_GRAPH);
    }
    if ctx.read_source.is_some() {
        restrict_source_ctx(&mut ctx, graphs.as_ref())?;
    } else {
        restrict_ctx(&mut ctx, graphs.as_ref())?;
    }
    // A restricted union may already be a list of visible graphs. Narrow that
    // list in place. Otherwise resolve the union on this snapshot only when
    // the inferred IRI exists. The resulting dataset also keys the result cache.
    if asserted_union
        && let Some(inferred) =
            ctx.lookup_existing_iri_checked(crate::INFERRED_GRAPH, true, true, false)?
    {
        let mut ids = match ctx.dataset.default.take() {
            Some(visible) => visible,
            None => resolve_all_graphs(&mut ctx)?,
        };
        ids.retain(|&id| id != Id::DEFAULT_GRAPH && id != inferred);
        ctx.dataset.default = Some(ids);
        ctx.dataset.union_default = false;
    }
    Ok(ctx)
}

pub(crate) fn source_grant(
    preparation: &crate::access::Preparation,
    opts: &QueryOptions,
) -> Result<Option<Arc<pool::PoolGrant>>> {
    let original = preparation.grant();
    if let Some(requested) = &opts.grant {
        if original.is_some_and(|grant| Arc::ptr_eq(grant, requested)) {
            return Ok(Some(requested.clone()));
        }
        let same_pool = original.is_some_and(|grant| Arc::ptr_eq(grant.pool(), requested.pool()));
        let (code, reason) = if same_pool {
            (
                "foreign-grant",
                sparkles_budget::ParentRefused::DifferentParent,
            )
        } else {
            (
                "foreign-domain",
                sparkles_budget::ParentRefused::ForeignDomain,
            )
        };
        return Err(Error::Component(Box::new(
            crate::error::ComponentError::new(
                "query-memory",
                code,
                "checked source retains its actual original grant",
            )
            .with_source(reason),
        )));
    }
    if let Some(pool) = &opts.pool
        && original.is_none_or(|grant| !Arc::ptr_eq(grant.pool(), pool))
    {
        return Err(Error::Component(Box::new(
            crate::error::ComponentError::new(
                "query-memory",
                "foreign-domain",
                "checked source belongs to another accounting pool",
            )
            .with_source(sparkles_budget::ParentRefused::ForeignDomain),
        )));
    }
    Ok(original.cloned())
}

#[cfg(test)]
fn make_source_ctx(
    source: crate::store::BoundReadSource,
    opts: &QueryOptions,
) -> Result<(Ctx, Option<Arc<crate::access::GraphAccess>>)> {
    make_source_ctx_policy(source, opts, None)
}

fn make_source_ctx_policy(
    source: crate::store::BoundReadSource,
    opts: &QueryOptions,
    prepared_policy: Option<&Arc<crate::access::GraphAccess>>,
) -> Result<(Ctx, Option<Arc<crate::access::GraphAccess>>)> {
    let deadline = opts.effective_deadline(Instant::now())?;
    let (snapshot, _, preparation) = source.query_input();
    let view_pause = preparation.execution_pause();
    let preparation = preparation.with_query_controls(
        opts.cancel.clone(),
        opts.cancellation.clone(),
        if view_pause.is_some() { None } else { deadline },
    )?;
    let snapshot = snapshot.clone();
    // Covers the actual Ctx Arc, snapshot header, lazy ledger/owner bookkeeping,
    // and the fixed Arc-backed counters/default policy fields created by Ctx::new.
    // All variable-size query/graph data needs separate admission.
    let setup_bytes = std::mem::size_of::<Ctx>()
        .checked_add(std::mem::size_of::<Snapshot>())
        .and_then(|n| n.checked_add(4096))
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| Error::invalid("checked context setup overflow"))?;
    // Validate real grant/pool identity before reserving or allocating a new Ctx.
    // A shared pool is not permission to relabel the source's existing parent.
    let grant = source_grant(&preparation, opts)?;
    let setup = preparation.reserve(setup_bytes)?;
    let parent = preparation.memory_parent()?;
    let mut ctx = Ctx::new(snapshot);
    if let Some(pause) = view_pause {
        ctx.deadline_pause = pause;
    }
    ctx.read_source = Some(source);
    ctx.source_setup = Some(setup);
    ctx.source_preparation = Some(preparation.clone());
    ctx.deadline = deadline;
    ctx.cancellation = opts.cancellation.clone();
    if let Some(cancel) = &opts.cancel {
        ctx.cancel = cancel.clone();
    }
    ctx.set_grant(grant);
    ctx.set_memory_parent(parent)?;
    #[cfg(test)]
    checked_source_tests::observe_source_context(&ctx);
    ctx.check()?;
    ctx.snap = with_union_default(ctx.snap.clone(), opts);
    // Declare this sharing handle after Ctx: even an early refusal must destroy
    // every local policy clone before the original source's credit is returned.
    let prepared_access = ctx
        .read_source
        .as_ref()
        .expect("checked source")
        .query_input()
        .1
        .cloned();
    let access = match prepared_access {
        Some(access) => {
            if prepared_policy
                .or(opts.graphs.as_ref())
                .is_some_and(|requested| !Arc::ptr_eq(requested, &access))
            {
                return Err(Error::invalid(
                    "checked prepared access cannot be replaced; prepare the required policy first",
                ));
            }
            access
        }
        None => {
            let access = opts.graphs.as_ref().ok_or_else(|| {
                Error::NotPermitted(
                    "historical source query requires an explicit current access policy".into(),
                )
            })?;
            let view = access.masked_controlled(&ctx.snap, &preparation)?;
            let (snapshot, access, _) = view.query_input();
            ctx.snap = snapshot.clone();
            let access = access.clone();
            ctx.source_view = Some(view);
            access
        }
    };
    ctx.check()?;
    Ok((ctx, Some(access)))
}

fn resolve_graphs<'a>(
    ctx: &mut Ctx,
    iris: impl Iterator<Item = &'a str>,
    count: usize,
) -> Result<Vec<Id>> {
    let Some(_source) = ctx.read_source.as_ref() else {
        return Ok(iris.map(|iri| ctx.graph_id(iri)).collect());
    };
    let preparation = ctx
        .source_preparation
        .as_ref()
        .expect("source controls")
        .clone();
    let bytes = count
        .checked_mul(std::mem::size_of::<Id>())
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| Error::invalid("dataset graph size overflow"))?;
    let held = preparation.reserve(bytes)?;
    let mut ids = Vec::new();
    ids.try_reserve_exact(count)
        .map_err(|_| Error::invalid("dataset graph allocation failed"))?;
    if ids.capacity() != count {
        return Err(Error::invalid("dataset graph capacity exceeds admission"));
    }
    for iri in iris {
        ctx.check()?;
        ids.push(ctx.graph_id(iri));
        ctx.check()?;
    }
    ctx.source_setup
        .as_mut()
        .expect("source setup owner")
        .merge(held);
    Ok(ids)
}

fn resolve_all_graphs(ctx: &mut Ctx) -> Result<Vec<Id>> {
    if ctx.source_preparation.is_some() {
        return resolve_selector_graphs(ctx, &GraphSel::All);
    }
    let named = ctx.snap.graph_ids()?;
    let mut ids = Vec::with_capacity(named.len().saturating_add(1));
    ids.push(Id::DEFAULT_GRAPH);
    ids.extend(named);
    Ok(ids)
}

fn resolve_selector_graphs(ctx: &mut Ctx, graphs: &GraphSel) -> Result<Vec<Id>> {
    let preparation = ctx.source_preparation.as_ref().expect("source controls");
    let mut selected = crate::access::PreparationBuffer::new(preparation)?;
    match graphs {
        GraphSel::Set(ids) => {
            for &id in ids {
                selected.push(Id(id))?;
            }
        }
        GraphSel::All | GraphSel::AllExcept(_) => {
            if graphs.accepts(Id::DEFAULT_GRAPH.0) {
                selected.push(Id::DEFAULT_GRAPH)?;
            }
            ctx.snap.scan_graph_ids_prepared(preparation, |id| {
                if id != Id::DEFAULT_GRAPH && graphs.accepts(id.0) {
                    selected.push(id)?;
                }
                Ok(())
            })?;
        }
    }
    let (ids, held) = selected.into_parts();
    ctx.source_setup
        .as_mut()
        .expect("source setup owner")
        .merge(held);
    Ok(ids)
}

/// Prepare an embedded query on the caller's physical validation data. Its selected
/// graph IDs form the default dataset, less those that `graphs` of `controls` does not
/// read, and `GRAPH` reaches the named graphs that `graphs` reads (`None`: all of them).
/// The policy must be bound to the snapshot of `data`, which already leaves out the
/// triples its protections hide. The returned context retains the admission for that
/// dataset.
pub fn validation_query_context(
    data: &crate::validation::DataGraph,
    controls: QueryOptions,
) -> Result<Ctx> {
    validation_query_context_with_parent(data, controls, None)
}

/// Prepare a validation query whose allocations also count against an enclosing operation.
pub fn validation_query_context_with_parent(
    data: &crate::validation::DataGraph,
    controls: QueryOptions,
    parent: Option<sparkles_budget::ParentHandle>,
) -> Result<Ctx> {
    let graphs = controls.graphs;
    let opts = QueryOptions {
        deadline: controls.deadline,
        cancel: controls.cancel,
        cancellation: controls.cancellation,
        max_rows: controls.max_rows,
        max_memory_bytes: controls.max_memory_bytes,
        max_rows_produced: controls.max_rows_produced,
        work: controls.work,
        ..Default::default()
    };
    let preparation = match parent {
        Some(parent) => crate::access::Preparation::with_upstream(&opts, parent, None, false)?,
        None => crate::access::Preparation::for_request(&opts)?,
    };
    let view = crate::access::GraphAccess::all().masked_controlled(&data.snap, &preparation)?;
    let (mut ctx, access) = make_source_ctx_policy(view.read_source(), &opts, None)?;
    ctx.use_cache = false;
    ctx.allow_service = false;
    ctx.forbid_service = true;
    if let Some(rows) = opts.max_rows {
        ctx.max_rows = ctx.max_rows.min(rows);
    }
    if let Some(bytes) = opts.max_memory_bytes {
        ctx.mem_limit = ctx.mem_limit.min(bytes);
    }
    if let Some(work) = opts.max_rows_produced {
        ctx.max_rows_produced = ctx.max_rows_produced.min(work);
    }
    if let Some(work) = opts.work {
        ctx.rows_produced = work;
    }
    ctx.dataset.default = Some(resolve_selector_graphs(&mut ctx, &data.sel)?);
    // the view above reads the snapshot as it is, and the caller's grants narrow it here
    restrict_source_ctx(&mut ctx, graphs.as_ref().or(access.as_ref()))?;
    Ok(ctx)
}

fn restrict_source_ctx(
    ctx: &mut Ctx,
    access: Option<&Arc<crate::access::GraphAccess>>,
) -> Result<()> {
    use crate::access::PreparationBuffer as Buffer;
    let Some(access) = access.filter(|access| !access.reads_everything()) else {
        return Ok(());
    };
    let preparation = ctx
        .source_preparation
        .as_ref()
        .expect("source controls")
        .clone();
    if access.reads_all() {
        ctx.graphs = Some(access.clone());
        scope_to_view(ctx)?;
        return ctx.check();
    }
    let visible_graph = |graph: Id| {
        if graph.tag() == crate::id::Tag::BNode {
            return Ok(match &access.read {
                crate::access::Graphs::Only(rule) => rule.blank_nodes,
                crate::access::Graphs::All => true,
            });
        }
        preparation.with_iri(&ctx.snap, graph, |iri| match iri {
            Some(iri) => preparation.allows_named_graph_iri(&access.read, iri),
            None => Ok(false),
        })
    };
    let mut visible = Buffer::new(&preparation)?;
    let mut every = true;
    preparation.scan_graph_ids(&ctx.snap, |graph| {
        if graph == Id::DEFAULT_GRAPH {
            return Ok(());
        }
        if visible_graph(graph)? {
            visible.push(graph)?;
        } else {
            every = false;
        }
        #[cfg(test)]
        checked_source_tests::observe_union_graph(graph);
        Ok(())
    })?;
    #[cfg(test)]
    checked_source_tests::observe_union(&preparation, None);
    // GSPO visits distinct graph ids in order; do not populate an uncredited
    // snapshot policy cache or allocate an intermediate enumeration.
    // A failed second union must destroy the first union payload before its
    // actual credit returns. Locals drop in reverse declaration order.
    let mut kept = preparation.reserve(0)?;
    let mut dataset = std::mem::take(&mut ctx.dataset);
    let allowed = |graph: Id| -> Result<bool> {
        preparation.check()?;
        if graph == Id::DEFAULT_GRAPH {
            return Ok(access.read.default_graph());
        }
        if visible.binary_search(&graph).is_ok() {
            return Ok(true);
        }
        if matches!(
            graph.tag(),
            crate::id::Tag::BNode | crate::id::Tag::Undef | crate::id::Tag::Special
        ) {
            return Ok(false);
        }
        if graph.tag() == crate::id::Tag::Local {
            let credit = ctx.charge(0)?;
            let term = ctx.output_term(graph, &credit)?;
            preparation.allows(&access.read, term.as_ref())
        } else {
            visible_graph(graph)
        }
    };
    let mut union = || -> Result<Vec<Id>> {
        let bytes = (visible.len() as u64)
            .checked_mul(std::mem::size_of::<Id>() as u64)
            .ok_or_else(|| Error::invalid("visible graph size overflow"))?;
        kept.grow_by(bytes)?;
        let mut ids = Vec::new();
        ids.try_reserve_exact(visible.len())
            .map_err(|_| Error::invalid("visible graph allocation failed"))?;
        if ids.capacity() != visible.len() {
            return Err(Error::invalid("visible graph capacity exceeds admission"));
        }
        for &graph in visible.iter() {
            preparation.check()?;
            ids.push(graph);
        }
        #[cfg(test)]
        checked_source_tests::observe_union(&preparation, Some((ids.as_ptr() as usize, bytes)));
        Ok(ids)
    };
    let filter = |mut ids: Vec<Id>| -> Result<Vec<Id>> {
        let mut out = 0;
        for index in 0..ids.len() {
            if allowed(ids[index])? {
                ids[out] = ids[index];
                out += 1;
            }
        }
        ids.truncate(out);
        Ok(ids)
    };
    dataset.default = match dataset.default.take() {
        None if every && (dataset.union_default || ctx.snap.union_default_graph) => None,
        _ if dataset.union_default => Some(union()?),
        None if ctx.snap.union_default_graph => Some(union()?),
        None if access.read.default_graph() => None,
        None => Some(Vec::new()),
        Some(ids) => Some(filter(ids)?),
    };
    if dataset.default.is_some() {
        dataset.union_default = false;
    }
    dataset.named = match dataset.named.take() {
        None if every => None,
        None => Some(union()?),
        Some(ids) => Some(filter(ids)?),
    };
    ctx.source_setup
        .as_mut()
        .expect("source setup owner")
        .merge(kept);
    ctx.dataset = dataset;
    ctx.graphs = Some(access.clone());
    scope_to_view(ctx)?;
    ctx.check()
}

/// Limit a query context's dataset to a graph view that does not read every graph (see
/// [`DatasetSpec::restrict`]).
#[doc(hidden)]
pub fn restrict_ctx(ctx: &mut Ctx, graphs: Option<&Arc<crate::access::GraphAccess>>) -> Result<()> {
    let Some(a) = graphs.filter(|a| !a.reads_everything()) else {
        return Ok(());
    };
    let snap = ctx.snap.clone();
    // a view not bound yet is decided against the context's snapshot
    let a = &a.bound(&snap);
    let mut ds = ctx.dataset.clone();
    ds.restrict_checked(&snap, a, &|id| ctx.term_checked(id))?;
    ctx.dataset = ds;
    ctx.graphs = Some(a.clone());
    scope_to_view(ctx)?;
    Ok(())
}

/// Narrow the request's scope in the cache of remote SERVICE results to the graph view
/// it reads, once its guards are decided against its snapshot. The caller's scope
/// names the view as configured, and a guard's exemptions follow the data, so two
/// requests of one caller whose guards let different graphs through never share an
/// entry, and a listing in the narrower view shows none of the broader one's.
fn scope_to_view(ctx: &mut Ctx) -> Result<()> {
    if let Some(view) = &ctx.graphs
        && view.has_guards()
    {
        // A temporary String and the resulting Arc<str> overlap.
        let bytes = (ctx.service_scope.len() as u64).saturating_add(96);
        let preparation = ctx.source_preparation.as_ref();
        let _scratch = preparation.map(|p| p.reserve(bytes)).transpose()?;
        if let Some(held) = ctx.source_setup.as_mut() {
            held.grow_by(bytes)?;
        }
        ctx.service_scope = svccache::view_scope(&ctx.service_scope, view, preparation)?;
    }
    Ok(())
}

fn split(
    q: &Query,
) -> (
    &GraphPattern,
    Option<&QueryDataset>,
    Option<&oxiri::Iri<String>>,
) {
    match q {
        Query::Select {
            pattern,
            dataset,
            base_iri,
        }
        | Query::Ask {
            pattern,
            dataset,
            base_iri,
        }
        | Query::Describe {
            pattern,
            dataset,
            base_iri,
        }
        | Query::Construct {
            pattern,
            dataset,
            base_iri,
            ..
        } => (pattern, dataset.as_ref(), base_iri.as_ref()),
    }
}

/// Refuse any SERVICE operation, including local, SILENT and variable
/// endpoints, before the query can be evaluated.
pub fn check_no_service(query: &Query) -> Result<()> {
    visit_graph_patterns(split(query).0, |pattern| {
        if matches!(pattern, GraphPattern::Service { .. }) {
            return Err(Error::invalid("SERVICE is not allowed in this query"));
        }
        Ok(())
    })
}

/// Execute a SPARQL query against a snapshot.
pub fn query(snap: Arc<Snapshot>, q: &str, opts: &QueryOptions) -> Result<QueryResult> {
    query_with_plan(snap, q, opts).map_err(|f| f.error)
}

/// Query a genuine retained source. Current policy is still required for an
/// evidence source; a prepared source retains and applies its exact bound policy.
/// Neither source grants current authorization. Trusted callers must establish
/// current authority and source availability, and prepare a changed required
/// policy rather than bypass a rejected override by retrying without one.
/// The source and descendants share its original Preparation allowance. This
/// entry does not make legacy raw result extractors a bounded ownership API.
pub fn query_source(
    source: crate::store::BoundReadSource,
    store: &crate::store::Store,
    q: &str,
    opts: &QueryOptions,
) -> Result<QueryResult> {
    source.validate_query_instance(store)?;
    source.query_input().2.check()?;
    let started = Instant::now();
    let (parsed, unlisted) = parse_query_for(q, opts)?;
    let opts: &QueryOptions = &unlisted;
    let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut result = execute_retained_source(source, &parsed, opts, parse_ms, None)?;
    if result.kind == QueryKind::Select {
        select_star_order(q, &mut result)?;
    }
    Ok(result.published())
}

/// Query a trusted application's physical snapshot under one preparation and its
/// retained accounting. The caller supplies the actual snapshot and applicable
/// current graph policy. This establishes no Store authority or history proof.
pub fn query_snapshot_prepared(
    snapshot: Arc<Snapshot>,
    q: &str,
    mut opts: QueryOptions,
) -> Result<QueryResult> {
    opts.deadline = opts.effective_deadline(Instant::now())?;
    opts.timeout = None;
    let preparation = crate::access::Preparation::for_request(&opts)?;
    let policy = opts.graphs.take();
    let all = crate::access::GraphAccess::all();
    let prepared = policy
        .as_deref()
        .unwrap_or(&all)
        .masked_controlled(&snapshot, &preparation)?;
    // Execution uses exactly the policy bound to the retained source.
    let source = prepared.read_source();
    preparation.check()?;
    let started = Instant::now();
    let parsed = parse_query_taking(q, &mut opts)?;
    let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
    preparation.check()?;
    let mut result = execute_retained_source(source, &parsed, &opts, parse_ms, None)?;
    if result.kind == QueryKind::Select {
        select_star_order(q, &mut result)?;
    }
    preparation.check()?;
    Ok(result.published())
}

/// Run query text over a source that this crate has just prepared, without the store
/// instance check of [`query_source`].
#[cfg(test)]
pub(crate) fn query_prepared_source(
    source: crate::store::BoundReadSource,
    q: &str,
    opts: &QueryOptions,
) -> Result<QueryResult> {
    source.query_input().2.check()?;
    let (parsed, unlisted) = parse_query_for(q, opts)?;
    let opts: &QueryOptions = &unlisted;
    execute_retained_source(source, &parsed, opts, 0.0, None)
}

/// Run a protection pattern query (C12b §2.3) over an unmasked snapshot with every
/// physical graph of the snapshot (default, IRI-named and blank-node-named) merged
/// into the default dataset by graph ID, while `GRAPH` still reaches all named graphs.
pub(crate) fn query_pattern(
    snap: Arc<Snapshot>,
    q: &str,
    opts: &QueryOptions,
) -> Result<QueryResult> {
    let (parsed, unlisted) = parse_query_for(q, opts)?;
    let opts: &QueryOptions = &unlisted;
    let stack = depth::check_query(&parsed)?;
    tier::whole_query(tier::needs_own_pool(&snap), || {
        depth::with_stack(stack, || {
            let start = Instant::now();
            let prepared = prepare_query_input_policy(
                snap,
                &parsed,
                opts,
                None,
                None,
                None,
                None,
                Some(DefaultDatasetOverride::AllGraphsWithNamed),
                None,
            )?;
            let plan_ms = start.elapsed().as_secs_f64() * 1000.0;
            depth::with_stack(prepared.plan_depth, || {
                prepared
                    .collect(&parsed, opts, 0.0, plan_ms)
                    .map_err(|failed| failed.error)
            })
        })
    })
}

/// Run a protection pattern query (C12b §2.3) over an unmasked prepared source with
/// every physical graph of the snapshot merged into the default dataset by graph ID,
/// while `GRAPH` still reaches all named graphs.
pub(crate) fn query_prepared_pattern_source<T>(
    source: crate::store::BoundReadSource,
    q: &str,
    longest_prefix: usize,
    opts: &QueryOptions,
    consume: impl FnOnce(&QueryResult) -> Result<T>,
) -> Result<T> {
    let preparation = source.query_input().2.clone();
    preparation.stage("admitting protection pattern syntax")?;
    // spargebra builds vectors of terms, expressions and graph patterns before
    // handing us an algebra. Allow a growing and an old vector plus temporary
    // grammar values per source byte. A property list can repeat its subject
    // and predicate for every separator. SELECT * can copy all visible names.
    let len = q.len() as u64;
    let mut copies = 1u64;
    let mut colons = 0u64;
    for chunk in q.as_bytes().chunks(4096) {
        preparation.check()?;
        colons += chunk.iter().filter(|&&b| b == b':').count() as u64;
        copies = copies.saturating_add(
            chunk
                .iter()
                .filter(|b| matches!(b, b',' | b';' | b'*'))
                .count() as u64,
        );
    }
    let syntax = len
        .saturating_mul(1024)
        .saturating_add(len.saturating_mul(copies).saturating_mul(8))
        .saturating_add(16 << 10);
    let mut held = preparation.reserve(syntax)?;
    // Count even colons in literals and explicit IRIs. This estimates the
    // first reservation only. A registered aggregate can parse its argument
    // several times, and the parser counts resolved bytes on every attempt.
    let per_iri = copies.saturating_mul(8);
    let estimate = len
        .saturating_add(colons.saturating_mul(longest_prefix as u64))
        .saturating_mul(2)
        .saturating_mul(per_iri);
    let mut cap = preparation.available_room();
    if preparation.grant().is_some() {
        cap /= 2;
    }
    depth::with_parser_stack(q, move || {
        let mut request = estimate.min(cap);
        let (parsed, levels) = loop {
            let (admitted, expansion) = preparation.reserve_up_to(request)?;
            match parse_query_inner_with_depth(
                q,
                None,
                &[],
                Some(usize::try_from(admitted / per_iri).unwrap_or(usize::MAX)),
                Vec::new(),
            ) {
                Err(Error::SparqlSyntax(e)) if e.is_resolved_iri_limit_exceeded() => {
                    // Drop this attempt's credit before retrying. A partial
                    // admission or the pool cap leaves no room to grow.
                    if admitted < request || request == cap {
                        return Err(preparation.exhausted());
                    }
                    request = request.saturating_mul(2).min(cap);
                }
                result => {
                    held.merge(expansion);
                    break result?;
                }
            }
        };
        depth::with_stack(levels, move || {
            // Destroy the algebra before returning its storage credit on any exit.
            let mut syntax_credit = held;
            let query = parsed;
            // Measure in place on the algebra stack. An iterative walk would
            // allocate a worklist for every IN argument while the parser still
            // owns the expansion allowance. Retire its surplus before planning.
            let mut layout = checked_layout::Layout::retained(&preparation);
            walk::visit_algebra_inline(walk::Algebra::Pattern(split(&query).0), |item| {
                preparation.check()?;
                layout.syntax_item(item)
            })?;
            let retained = layout.bytes().saturating_mul(8).saturating_add(4096);
            syntax_credit.grow_to(retained)?;
            syntax_credit.release_to(retained);
            preparation.stage("planning protection pattern")?;
            let result = execute_retained_source(
                source,
                &query,
                opts,
                0.0,
                Some(DefaultDatasetOverride::AllGraphsWithNamed),
            )?;
            preparation.check()?;
            let value = consume(&result)?;
            preparation.check()?;
            Ok(value)
        })
    })
}

/// Execute an already parsed query using a genuine physical source and the
/// actual Store. The caller still supplies current policy and original controls;
/// retaining a source grants no authority and cannot relabel its paid parent.
pub fn execute_source(
    source: crate::store::BoundReadSource,
    store: &crate::store::Store,
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
) -> Result<QueryResult> {
    source.validate_query_instance(store)?;
    source.query_input().2.check()?;
    execute_retained_source(source, parsed, opts, parse_ms, None).map(QueryResult::published)
}

fn execute_retained_source(
    source: crate::store::BoundReadSource,
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
    default_override: Option<DefaultDatasetOverride<'_>>,
) -> Result<QueryResult> {
    source.query_input().2.check()?;
    let stack = depth::check_query(parsed)?;
    tier::whole_query(tier::needs_own_pool(source.query_input().0), || {
        depth::with_stack(stack, || {
            let snapshot = source.query_input().0.clone();
            let start = Instant::now();
            let prepared = prepare_query_input_policy(
                snapshot,
                parsed,
                opts,
                None,
                Some(source),
                None,
                None,
                default_override,
                None,
            )?;
            let plan_ms = start.elapsed().as_secs_f64() * 1000.0;
            depth::with_stack(prepared.plan_depth, || {
                prepared
                    .collect(parsed, opts, parse_ms, plan_ms)
                    .map_err(|failed| failed.error)
            })
        })
    })
}

/// A query that failed, with its plan as far as it ran when the failure came while it
/// ran (spec C18 §6.6.5). The nodes whose counts stop at the failure are marked
/// incomplete.
#[derive(Debug)]
pub struct Failed {
    pub error: Error,
    pub plan: Option<PlanInfo>,
}

impl From<Error> for Box<Failed> {
    fn from(error: Error) -> Self {
        Box::new(Failed { error, plan: None })
    }
}

/// [`query`], with the plan of a query that failed while it ran.
pub fn query_with_plan(
    snap: Arc<Snapshot>,
    q: &str,
    opts: &QueryOptions,
) -> std::result::Result<QueryResult, Box<Failed>> {
    let delivery = choose_execution(&Consumer::whole_result()).map_err(Error::from)?;
    cursor::query_execution_with_plan(snap, q, opts, &CursorOptions::default(), delivery)?
        .collect()
        .map_err(Into::into)
}

/// [`query_with_plan`] for a query already parsed with [`ParsedQuery::parse`].
///
/// The caller supplies the original query text `q` for `SELECT *` column ordering,
/// `parse_ms` for the recorded parse timing, and per-request `opts` (which must not
/// carry `list_bindings`, since list parameters are applied at parse time).
pub fn query_parsed_with_plan(
    snap: Arc<Snapshot>,
    parsed: &ParsedQuery,
    q: &str,
    opts: &QueryOptions,
    parse_ms: f64,
) -> std::result::Result<QueryResult, Box<Failed>> {
    let delivery = choose_execution(&Consumer::whole_result()).map_err(Error::from)?;
    cursor::query_execution_parsed_with_plan(
        snap,
        parsed,
        q,
        opts,
        &CursorOptions::default(),
        delivery,
        Instant::now(),
        parse_ms,
    )?
    .collect()
    .map_err(Into::into)
}

/// `SELECT *`: spargebra projects variables in sorted order; Jena (and users) expect the
/// order of first appearance in the query text. [`query`] applies this; callers of
/// [`execute_query`] apply it themselves.
pub fn select_star_order(q: &str, r: &mut QueryResult) -> Result<()> {
    if !is_select_star(q) {
        return Ok(());
    }
    r.inner.ctx.check()?;
    if Arc::strong_count(&r.inner) != 1
        || matches!(&r.inner.variables, Some(ResultVariables::Shared(vars)) if Arc::strong_count(vars) != 1)
    {
        return Err(Error::invalid("cannot reorder a shared query result"));
    }
    let started = Instant::now();
    let names = r.variables();
    let longest = names.iter().map(String::len).max().unwrap_or(0);
    let bytes = names
        .len()
        .checked_mul(3 * std::mem::size_of::<usize>())
        .and_then(|bytes| longest.checked_add(64)?.checked_mul(4)?.checked_add(bytes))
        .and_then(|bytes| bytes.checked_add(256))
        .ok_or_else(|| r.inner.ctx.memory_exceeded(u64::MAX))?;
    let context = r.inner.ctx.clone();
    let _workspace =
        context.charge(u64::try_from(bytes).map_err(|_| context.memory_exceeded(u64::MAX))?)?;
    let Some(mut order) = select_star_columns_checked(q, names, || r.inner.ctx.check())? else {
        return Ok(());
    };
    r.inner.ctx.check()?;
    // No fallible operation remains once the first visible permutation starts.
    let backing = Arc::get_mut(&mut r.inner).expect("unique query result");
    let variables = match &mut backing.variables {
        Some(ResultVariables::Eager(variables)) => variables,
        Some(ResultVariables::Shared(variables)) => {
            Arc::get_mut(variables).expect("unique query variables")
        }
        None => return Ok(()),
    };
    for first in 0..order.len() {
        let mut at = first;
        while order[at] != at {
            let next = order[at];
            order[at] = at;
            if next == first {
                break;
            }
            variables.names.swap(at, next);
            variables.ids.swap(at, next);
            backing.table.vars.swap(at, next);
            backing.table.cols.swap(at, next);
            at = next;
        }
    }
    r.mem_peak_bytes = r.mem_peak_bytes.max(context.mem_peak());
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    r.timing.exec_ms += elapsed;
    r.timing.total_ms += elapsed;
    Ok(())
}

fn is_select_star(q: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // the expression needs a `*`, which most small queries do not have
    q.contains('*')
        && RE
            .get_or_init(|| {
                regex::Regex::new(r"(?is)\bselect\s+(distinct\s+|reduced\s+)?\*").unwrap()
            })
            .is_match(q)
}

fn select_star_columns_checked(
    q: &str,
    vars: &[String],
    mut check: impl FnMut() -> Result<()>,
) -> Result<Option<Vec<usize>>> {
    // Callers have just checked. Each key scans the query text, so a long sort checks
    // every 64 keys, and a short one only once at the end.
    if !is_select_star(q) {
        return Ok(None);
    }
    let pos = |v: &str| {
        [format!("?{v}"), format!("${v}")]
            .iter()
            .filter_map(|pat| {
                q.match_indices(pat.as_str())
                    .find(|(i, _)| {
                        !q[i + pat.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
                    })
                    .map(|(i, _)| i)
            })
            .min()
            .unwrap_or(usize::MAX)
    };
    let mut order: Vec<usize> = (0..vars.len()).collect();
    let mut failure = None;
    let mut keys = 0usize;
    let mut position = |&i: &usize| {
        if failure.is_some() {
            return usize::MAX;
        }
        keys += 1;
        match if keys.is_multiple_of(64) {
            check()
        } else {
            Ok(())
        } {
            Ok(()) => pos(&vars[i]),
            Err(error) => {
                failure = Some(error);
                usize::MAX
            }
        }
    };
    if vars.len() <= 16 {
        order.sort_by_key(&mut position);
    } else {
        order.sort_by_cached_key(&mut position);
    }
    if let Some(error) = failure {
        return Err(error);
    }
    check()?;
    Ok(Some(order))
}

pub fn execute_query(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
) -> Result<QueryResult> {
    execute_query_with_plan(snap, parsed, opts, parse_ms).map_err(|f| f.error)
}

/// [`execute_query`] charging an upstream [`sparkles_budget::ParentHandle`] (used by
/// incremental view `recompute` evaluation).
#[doc(hidden)]
pub fn execute_query_with_parent(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
    parent: Option<sparkles_budget::ParentHandle>,
) -> Result<QueryResult> {
    let depth = depth::check_query(parsed)?;
    tier::whole_query(tier::needs_own_pool(&snap), || {
        depth::with_stack(depth, || {
            let t1 = Instant::now();
            let prepared = prepare_query_input_policy(
                snap, parsed, opts, None, None, None, parent, None, None,
            )?;
            let plan_ms = t1.elapsed().as_secs_f64() * 1000.0;
            depth::with_stack(prepared.plan_depth, || {
                prepared.collect(parsed, opts, parse_ms, plan_ms)
            })
            .map(QueryResult::published)
            .map_err(|f| f.error)
        })
    })
}

/// [`execute_query`], with the plan of a query that failed while it ran.
pub fn execute_query_with_plan(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
) -> std::result::Result<QueryResult, Box<Failed>> {
    let depth = depth::check_query(parsed)?;
    let delivery = choose_execution(&Consumer::whole_result()).map_err(Error::from)?;
    depth::with_stack(depth, || {
        cursor::deliver(
            snap,
            parsed,
            depth,
            "",
            opts,
            &CursorOptions::default(),
            delivery,
            Instant::now(),
            parse_ms,
        )?
        .collect()
        .map_err(Into::into)
    })
}

struct PreparedQuery {
    ctx: Arc<Ctx>,
    node: plan::Node,
    plan_payload: Option<crate::access::Reservation>,
    pattern: GraphPattern,
    bound: Vec<(table::VarId, Id)>,
    kind: QueryKind,
    /// the depth of `node`, which the evaluation and the drop of the plan need stack for
    plan_depth: usize,
    /// Keeps rewritten algebra credit charged until `node` and `pattern` drop.
    _rewrite_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

/// With query-time reasoning, the options the context is made with: without the inferred
/// graph in the default graph and without RDFS on read (spec F17 §2.1, §4.4), and whether
/// RDFS on read was set and does not apply.
fn demand_options(opts: &QueryOptions) -> (Option<QueryOptions>, bool) {
    let Some(provider) = &opts.reasoning else {
        return (None, false);
    };
    // under `auto`, the inferred graph stays until the session finds that the
    // materialization cannot answer (`reasoning::apply`)
    let o = QueryOptions {
        default_graph_extra: if provider.auto() {
            opts.default_graph_extra.clone()
        } else {
            Vec::new()
        },
        rdfs: None,
        ..opts.clone()
    };
    (Some(o), opts.rdfs.is_some())
}

/// Semantic preparation shared by eager execution and snapshot-owning cursors.
fn prepare_query(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    started: Option<Instant>,
) -> Result<PreparedQuery> {
    prepare_query_input(snap, parsed, opts, started, None)
}

fn prepare_query_input(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    started: Option<Instant>,
    source: Option<crate::store::BoundReadSource>,
) -> Result<PreparedQuery> {
    prepare_query_input_policy(snap, parsed, opts, started, source, None, None, None, None)
}

struct ViewExecution {
    preparation: Option<crate::access::Preparation>,
    spill: Option<Arc<crate::spill::QuerySpill>>,
    patterns: Option<Arc<viewsvc::ViewPatterns>>,
}

#[allow(clippy::too_many_arguments)]
fn prepare_query_input_policy(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    started: Option<Instant>,
    source: Option<crate::store::BoundReadSource>,
    prepared_policy: Option<&Arc<crate::access::GraphAccess>>,
    parent: Option<sparkles_budget::ParentHandle>,
    default_override: Option<DefaultDatasetOverride<'_>>,
    inherited: Option<&ViewExecution>,
) -> Result<PreparedQuery> {
    if let Some(preparation) = inherited.and_then(|view| view.preparation.as_ref()) {
        preparation.check()?;
    }
    let (_, dataset, base) = split(parsed);
    extensions::check_family(snap.dataset_id)?;
    let (demand_opts, rdfs_skipped) = demand_options(opts);
    let mut ctx = make_ctx_input_policy(
        snap,
        demand_opts.as_ref().unwrap_or(opts),
        dataset,
        base,
        source,
        prepared_policy,
        parent,
        default_override,
        inherited,
    )?;
    if let Some(started) = started {
        ctx.deadline = opts.effective_deadline(started)?;
    }
    // Reasoning inputs, constants and a prefetch can read cold ranges before the plan runs.
    let _waiting = ctx.tier_wait();
    // a provider that rewrites the query (OWL 2 QL, spec F17 §7) plans the rewritten one
    if opts.reasoning.is_some()
        && ctx
            .read_source
            .as_ref()
            .is_some_and(crate::store::BoundReadSource::is_txn)
    {
        return Err(Error::Unsupported(
            "query-time reasoning is not supported on a scoped transaction view".into(),
        ));
    }
    let rewritten = match &opts.reasoning {
        Some(provider) => reasoning::rewrite(&ctx, provider, parsed, opts)?,
        None => None,
    };
    if let Some(r) = &rewritten {
        ctx.set_reasoning_inputs(&r.rewritten.inputs);
    }
    let parsed = rewritten.as_ref().map_or(parsed, |r| &r.rewritten.query);
    let (pattern, _, _) = split(parsed);
    ctx.configure_extensions(pattern);
    if matches!(parsed, Query::Describe { .. }) {
        ctx.configure_describe(&opts.describe.mode);
    }
    if let Some(provider) = &opts.reasoning {
        reasoning::apply(
            &mut ctx,
            provider,
            pattern,
            matches!(parsed, Query::Describe { .. }),
            rewritten
                .as_ref()
                .map(reasoning::GuardedRewritten::rewritten),
            opts,
            dataset,
            base,
            rdfs_skipped,
            true,
        )?;
    }
    // EXISTS is planned only when rows reach it, so the algebra decides, not the planner
    if algosvc::calls_algorithm(pattern) {
        ctx.note_algorithm_call();
    }
    // Every plan admits retained expression state to the same account.
    let ctx = ctx.into_shared();
    crate::geo::validate_query(pattern, &mut |w| ctx.warn(w))?;
    // the keys are visited only when asking for their groups can do something
    #[cfg(not(test))]
    let prefetch_constants = true;
    #[cfg(test)]
    let prefetch_constants = ctx.opt.prefetch_constants;
    if prefetch_constants && let Some(mut prefetch) = ctx.snap.generation.vocab.key_prefetch() {
        constkeys::for_each_key(pattern, &mut |key| prefetch.add(key));
        prefetch.finish();
    }
    let mut planner = Planner::new(&ctx);
    planner.source = Some(parsed);
    let bound: Vec<_> = rdfs::initial_bindings(&ctx, pattern, &opts.initial_bindings)
        .map(|(name, term)| planner.bind_initial(name, term))
        .collect();
    let saved_pattern = pattern;
    refuse_list_bindings(opts)?;
    let pattern_ref = pattern;
    let (kind, pattern) = match parsed {
        Query::Select { .. } => (QueryKind::Select, pattern_ref.clone()),
        Query::Ask { .. } => (
            QueryKind::Ask,
            GraphPattern::Slice {
                inner: Box::new(pattern_ref.clone()),
                start: 0,
                length: Some(1),
            },
        ),
        Query::Construct { .. } => (QueryKind::Construct, pattern_ref.clone()),
        Query::Describe { .. } => (QueryKind::Describe, pattern_ref.clone()),
    };
    planner.view_patterns = inherited.and_then(|view| view.patterns.as_deref());
    let input = if planner.view_patterns.is_some() {
        debug_assert!(matches!(kind, QueryKind::Select | QueryKind::Construct));
        saved_pattern
    } else {
        &pattern
    };
    let (planned, rewrite_charge) = rdfs::apply(&ctx, input, &opts.initial_bindings)?;
    ioacct::mark("plan");
    let node = planner.plan(&planned, &ActiveGraph::Default, Vec::new())?;
    drop(planned);
    drop(rewrite_charge);
    ctx.release_variable_index();
    // the count of the parsed query bounds the plan, and this makes it true of the plan
    let plan_depth = depth::check_plan(node.depth())?;
    ioacct::mark("planned");
    exec::prefetch_scans(&ctx, &node);
    ctx.check()?;
    let plan_payload = planner.take_root_payload();
    let rewrite_guard = rewritten.and_then(|r| r.memory_guard);
    Ok(PreparedQuery {
        plan_payload,
        ctx,
        node,
        pattern,
        bound,
        kind,
        plan_depth,
        _rewrite_guard: rewrite_guard,
    })
}

impl PreparedQuery {
    /// Collect this fresh cursor before any rows have been handed to a reader.
    fn collect(
        self,
        parsed: &Query,
        opts: &QueryOptions,
        parse_ms: f64,
        plan_ms: f64,
    ) -> std::result::Result<QueryResult, Box<Failed>> {
        execute_prepared_parts(parsed, opts, parse_ms, plan_ms, self)?
            .freeze()
            .map_err(|error| Box::new(Failed { error, plan: None }))
    }
}

#[cfg(test)]
fn execute_prepared(
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
    plan_ms: f64,
    prepared: PreparedQuery,
) -> std::result::Result<QueryResult, Box<Failed>> {
    prepared.collect(parsed, opts, parse_ms, plan_ms)
}

/// The variables and retained table of an eager SELECT result. The body stays out of
/// line, with one error exit, so that the result path of a small query runs through a
/// short stretch of code rather than blocks spread across its caller.
#[inline(never)]
fn select_output(
    ctx: &Arc<Ctx>,
    variables: cursor::Variables,
    bound: &[(table::VarId, Id)],
    materialized: table::Materialized<'_>,
    result: &mut ResultParts,
) -> Result<()> {
    // A table already in the projection's column order keeps its owner unchanged.
    let projected = if materialized.table.vars == variables.ids {
        materialized
    } else {
        materialized.project(ctx, &variables.ids)?
    };
    let retained = projected.into_retained(ctx)?;
    result.variables = Some(ResultVariables::Eager(variables));
    result.table = retained.table;
    result._table_credit = retained.credit;
    // substituted variables report their bound value
    for (v, id) in bound {
        if let Some(c) = result.table.col_of(*v) {
            result.table.cols[c].iter_mut().for_each(|x| *x = *id);
        }
    }
    Ok(())
}

fn execute_prepared_parts(
    parsed: &Query,
    opts: &QueryOptions,
    parse_ms: f64,
    plan_ms: f64,
    prepared: PreparedQuery,
) -> std::result::Result<ResultParts, Box<Failed>> {
    let PreparedQuery {
        plan_payload: _plan_payload,
        _rewrite_guard,
        ctx,
        node,
        pattern,
        bound,
        kind,
        plan_depth: _,
    } = prepared;
    // A whole result is read and formed here, without a cursor's pulls.
    let _waiting = ctx.tier_wait();
    let (_, dataset, _) = split(parsed);
    // A SELECT result's variables follow from the prepared query alone, so they are
    // built and admitted before execution, as a cursor builds them when it opens. Their
    // time counts toward the planning time.
    let mut plan_ms = plan_ms;
    let variables = match parsed {
        Query::Select { .. } => {
            let started = Instant::now();
            let variables =
                cursor::Variables::eager(&ctx, &pattern, &node.vars).map_err(|error| {
                    let mut plan = ctx.failed_plan();
                    if let Some(p) = &mut plan {
                        p.warnings = ctx.warnings();
                    }
                    Box::new(Failed { error, plan })
                })?;
            plan_ms += started.elapsed().as_secs_f64() * 1000.0;
            Some(variables)
        }
        _ => None,
    };
    let t2 = Instant::now();
    // the plan of a failed query as far as it ran, under the root of a graph query
    let failed = |error: Error, plan: Option<PlanInfo>, stage: Option<Instant>| {
        let mut plan = plan.or_else(|| ctx.failed_plan());
        if let Some(p) = &mut plan {
            if matches!(kind, QueryKind::Construct | QueryKind::Describe) {
                let mut root = graph_root(kind, std::mem::take(p), stage.unwrap_or(t2));
                root.fidelity_mut().incomplete = true;
                *p = root;
            }
            p.warnings = ctx.warnings();
        }
        Box::new(Failed { error, plan })
    };
    ctx.report_executing();
    let (materialized, mut plan) = match cursor::collect_plan(&ctx, &node) {
        Ok(r) => r,
        Err(e) => return Err(failed(e, None, None)),
    };
    ioacct::mark("executed");
    if ctx.description.is_none()
        && let Some(a) = &ctx.reasoning
    {
        plan = a.wrap(plan);
    }
    plan.warnings = ctx.warnings();
    if ctx.should_redact_plan() {
        plan.redact();
    }
    let mut result = ResultParts {
        kind,
        variables: None,
        table: Table::default(),
        boolean: false,
        triples: Vec::new(),
        quads: Vec::new(),
        named_graphs: false,
        plan,
        timing: Timing::default(),
        mem_peak_bytes: 0,
        rows_produced: 0,
        describe_truncated: false,
        ctx: ctx.clone(),
        _table_credit: None,
        _graph_credit: None,
    };
    match parsed {
        Query::Select { .. } => {
            let variables = variables.expect("SELECT result variables");
            select_output(&ctx, variables, &bound, materialized, &mut result)
                .map_err(|error| failed(error, None, None))?;
        }
        Query::Ask { .. } => {
            result.boolean = !materialized.table.is_empty();
            drop(materialized);
        }
        Query::Construct {
            template,
            graph_templates,
            ..
        } => {
            let stage = Instant::now();
            let where_plan = std::mem::take(&mut result.plan);
            match construct(&ctx, &materialized.table, template, graph_templates) {
                Ok((triples, quads, credit)) => {
                    result.triples = triples;
                    result.quads = quads;
                    result.named_graphs = can_name_graph(graph_templates);
                    result._graph_credit = Some(credit);
                }
                Err(e) => return Err(failed(e, Some(where_plan), Some(stage))),
            }
            result.plan = graph_root(kind, where_plan, stage);
            result.plan.actual_rows = (result.triples.len() + result.quads.len()) as i64;
            drop(materialized);
        }
        Query::Describe { .. } => {
            // a dataset the query or the protocol gave, or the inference overlay
            let explicit = dataset.is_some()
                || !opts.default_graph_uris.is_empty()
                || !opts.named_graph_uris.is_empty()
                || !opts.default_graph_extra.is_empty();
            let stage = Instant::now();
            let where_plan = std::mem::take(&mut result.plan);
            let d = match describe::describe(&ctx, &materialized.table, &opts.describe, explicit) {
                Ok(d) => d,
                Err(e) => return Err(failed(e, Some(where_plan), Some(stage))),
            };
            let where_plan = if let Some(a) = ctx
                .description
                .as_ref()
                .and_then(|d| d.completed.get().map(Arc::as_ref))
            {
                let mut plan = a.wrap(where_plan);
                if ctx.should_redact_plan() {
                    plan.redact();
                }
                plan
            } else {
                where_plan
            };
            result.describe_truncated = d.truncated;
            let (triples, credit) = match d.into_output(&ctx) {
                Ok(output) => output,
                Err(e) => return Err(failed(e, Some(where_plan), Some(stage))),
            };
            result.triples = triples;
            result._graph_credit = Some(credit);
            result.plan = graph_root(kind, where_plan, stage);
            result.plan.actual_rows = result.triples.len() as i64;
            result.plan.warnings = ctx.warnings();
            drop(materialized);
        }
    }
    let exec_ms = t2.elapsed().as_secs_f64() * 1000.0;
    result.timing = Timing {
        parse_ms,
        plan_ms,
        exec_ms,
        serialize_ms: 0.0,
        total_ms: parse_ms + plan_ms + exec_ms,
    };
    result.mem_peak_bytes = ctx.mem_peak();
    result.rows_produced = ctx.rows_produced();
    if let Err(error) = ctx.check() {
        let plan = Some(std::mem::take(&mut result.plan));
        return Err(Box::new(Failed { error, plan }));
    }
    // The operators' state goes with the plan, so the pool keeps only what the result
    // holds. The plan's retained charges, such as an EXISTS memo or key set, are
    // released before the shrink, which they would otherwise keep. Graph
    // output owns its credit just as the columns of a SELECT do.
    drop(node);
    ctx.release_work();
    if let Err(error) = ctx.shrink_retained(0) {
        return Err(Box::new(Failed {
            error,
            plan: Some(std::mem::take(&mut result.plan)),
        }));
    }
    Ok(result)
}

/// The root of a graph query's plan: the `CONSTRUCT` or `DESCRIBE` stage over the plan
/// of its `WHERE` clause, timed from `stage`. Streaming graph cursors have the same
/// root, so both plans have the same shape (spec C18 §6.6.5).
fn graph_root(kind: QueryKind, mut where_plan: PlanInfo, stage: Instant) -> PlanInfo {
    let warnings = std::mem::take(&mut where_plan.warnings);
    let stage_ms = stage.elapsed().as_secs_f64() * 1000.0;
    PlanInfo {
        operator: format!("{kind:?}").to_uppercase(),
        columns: vec!["s".into(), "p".into(), "o".into(), "g".into()],
        estimated_rows: where_plan.estimated_rows,
        estimated_cost: where_plan.estimated_cost,
        actual_rows: -1,
        time_ms: where_plan.time_ms + stage_ms,
        warnings,
        fidelity: where_plan.fidelity().incomplete.then(|| {
            Box::new(PlanFidelity {
                incomplete: true,
                ..Default::default()
            })
        }),
        children: vec![where_plan],
        ..Default::default()
    }
}

/// EXPLAIN: source algebra (SSE) and the plan with the request's bindings applied,
/// without executing it.
pub fn explain(snap: Arc<Snapshot>, q: &str, opts: &QueryOptions) -> Result<(String, PlanInfo)> {
    let (parsed, unlisted) = parse_query_for(q, opts)?;
    explain_query(snap, &parsed, &unlisted, None)
}

/// [`explain`] for a query that is already algebra, as the Cypher compiler builds it. With
/// `budget`, planning charges the memory of that request.
pub fn explain_query(
    snap: Arc<Snapshot>,
    parsed: &Query,
    opts: &QueryOptions,
    budget: Option<&output::OutputBudget>,
) -> Result<(String, PlanInfo)> {
    let _local = snap
        .generation
        .meta
        .directory
        .as_ref()
        .map(|_| crate::store::tier::LocalOnly::enter());
    let depth = depth::check_query(parsed)?;
    depth::with_stack(depth, || {
        let (_, dataset, base) = split(parsed);
        extensions::check_family(snap.dataset_id)?;
        let (demand_opts, rdfs_skipped) = demand_options(opts);
        let parent = budget
            .map(output::OutputBudget::memory_parent)
            .transpose()?;
        let mut ctx = make_ctx_input_policy(
            snap,
            demand_opts.as_ref().unwrap_or(opts),
            dataset,
            base,
            None,
            None,
            parent,
            None,
            None,
        )?;
        let rewritten = match &opts.reasoning {
            Some(provider) => reasoning::rewrite(&ctx, provider, parsed, opts)?,
            None => None,
        };
        if let Some(r) = &rewritten {
            ctx.set_reasoning_inputs(&r.rewritten.inputs);
        }
        let parsed = rewritten.as_ref().map_or(parsed, |r| &r.rewritten.query);
        let (pattern, _, _) = split(parsed);
        ctx.configure_extensions(pattern);
        if matches!(parsed, Query::Describe { .. }) {
            ctx.configure_describe(&opts.describe.mode);
        }
        if let Some(provider) = &opts.reasoning {
            reasoning::apply(
                &mut ctx,
                provider,
                pattern,
                matches!(parsed, Query::Describe { .. }),
                rewritten
                    .as_ref()
                    .map(reasoning::GuardedRewritten::rewritten),
                opts,
                dataset,
                base,
                rdfs_skipped,
                false,
            )?;
        }
        crate::geo::validate_query(pattern, &mut |w| ctx.warn(w))?;
        let mut planner = Planner::new(&ctx);
        planner.source = Some(parsed);
        for (name, term) in rdfs::initial_bindings(&ctx, pattern, &opts.initial_bindings) {
            planner.bind_initial(name, term);
        }
        refuse_list_bindings(opts)?;
        let pattern = pattern.clone();
        // the shape that execution plans: ASK as a slice of one solution
        let kind = match parsed {
            Query::Select { .. } => QueryKind::Select,
            Query::Ask { .. } => QueryKind::Ask,
            Query::Construct { .. } => QueryKind::Construct,
            Query::Describe { .. } => QueryKind::Describe,
        };
        let pattern = match kind {
            QueryKind::Ask => GraphPattern::Slice {
                inner: Box::new(pattern),
                start: 0,
                length: Some(1),
            },
            _ => pattern,
        };
        let (planned, rewrite_charge) = rdfs::apply(&ctx, &pattern, &opts.initial_bindings)?;
        let node = planner.plan(&planned, &ActiveGraph::Default, Vec::new())?;
        drop(planned);
        drop(rewrite_charge);
        depth::check_plan(node.depth())?;
        let mut info = exec::try_describe(&ctx, &node)?;
        // a constant that the memory limit refused leaves no value in the plan
        ctx.check()?;
        if let Some(a) = &ctx.reasoning {
            info = a.wrap(info);
        }
        if matches!(kind, QueryKind::Construct | QueryKind::Describe) {
            info = graph_root(kind, info, Instant::now());
            info.time_ms = 0.0;
        }
        info.warnings = ctx.warnings();
        if ctx.should_redact_plan() {
            info.redact();
        }
        Ok((parsed.to_sse(), info))
    })
}

/// Instantiate a template term (CONSTRUCT / INSERT), recursing into RDF 1.2 triple
/// terms. `var` resolves variables, `bnode` maps template blank node labels.
pub fn instantiate(
    tp: &TermPattern,
    var: &mut dyn FnMut(&str) -> Option<Term>,
    bnode: &mut dyn FnMut(&str) -> Term,
) -> Option<Term> {
    Some(match tp {
        TermPattern::Variable(v) => var(v.as_str())?,
        TermPattern::BlankNode(b) => bnode(b.as_str()),
        TermPattern::NamedNode(n) => Term::NamedNode(n.clone()),
        TermPattern::Literal(l) => Term::Literal(l.clone()),
        TermPattern::Triple(t) => {
            let s = match instantiate(&t.subject, var, bnode)? {
                Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
                _ => return None,
            };
            let p = match &t.predicate {
                NamedNodePattern::NamedNode(n) => n.clone(),
                NamedNodePattern::Variable(v) => match var(v.as_str())? {
                    Term::NamedNode(n) => n,
                    _ => return None,
                },
            };
            let o = instantiate(&t.object, var, bnode)?;
            Term::Triple(Box::new(Triple::new(s, p, o)))
        }
    })
}

/// Fallible [`instantiate`] that short-circuits on the first variable or blank-node error
/// before instantiating later subterms or allocating further blank nodes.
pub(crate) fn try_instantiate(
    tp: &TermPattern,
    var: &mut dyn FnMut(&str) -> Result<Option<Term>>,
    bnode: &mut dyn FnMut(&str) -> Result<Term>,
) -> Result<Option<Term>> {
    Ok(Some(match tp {
        TermPattern::Variable(v) => match var(v.as_str())? {
            Some(t) => t,
            None => return Ok(None),
        },
        TermPattern::BlankNode(b) => bnode(b.as_str())?,
        TermPattern::NamedNode(n) => Term::NamedNode(n.clone()),
        TermPattern::Literal(l) => Term::Literal(l.clone()),
        TermPattern::Triple(t) => {
            let s = match try_instantiate(&t.subject, var, bnode)? {
                Some(Term::NamedNode(n)) => NamedOrBlankNode::NamedNode(n),
                Some(Term::BlankNode(b)) => NamedOrBlankNode::BlankNode(b),
                _ => return Ok(None),
            };
            let p = match &t.predicate {
                NamedNodePattern::NamedNode(n) => n.clone(),
                NamedNodePattern::Variable(v) => match var(v.as_str())? {
                    Some(Term::NamedNode(n)) => n,
                    _ => return Ok(None),
                },
            };
            let Some(o) = try_instantiate(&t.object, var, bnode)? else {
                return Ok(None);
            };
            Term::Triple(Box::new(Triple::new(s, p, o)))
        }
    }))
}

/// The wire layout follows the template even if no graph variable is bound
/// or the caller requests a prefix before the first named statement.
fn can_name_graph(graphs: &[GraphTemplate]) -> bool {
    graphs.iter().any(|g| {
        let default = matches!(
            &g.name,
            spargebra::term::TermPattern::NamedNode(n)
                if matches!(n.as_str(), ctx::DEFAULT_GRAPH_IRI | ctx::DEFAULT_GRAPH_NODE_IRI)
        );
        !default && !g.triples.is_empty()
    })
}

/// Compact 64-bit same-term identifier used by CONSTRUCT deduplication before decoding.
///
/// Top 4 bits use `crate::id::Tag` values `0..=11` verbatim for store/inline/bnode/local
/// [`Id`]s, and reserve tags `12..=14` for CONSTRUCT-local template constants, synthetic
/// RDF 1.2 nested triple terms, and orphan local-triple child keys.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[repr(transparent)]
pub(in crate::sparql) struct ConstructId(u64);

impl ConstructId {
    const TAG_TEMPLATE_CONST: u64 = 12;
    const TAG_SYNTH_TRIPLE: u64 = 13;
    const TAG_EXTRA_KEY: u64 = 14;

    pub(in crate::sparql) const DEFAULT_GRAPH: Self = Self(Id::DEFAULT_GRAPH.0);

    #[inline]
    fn from_id(id: Id) -> Self {
        Self(id.0)
    }

    #[inline]
    fn template_const(index: u32) -> Self {
        Self((Self::TAG_TEMPLATE_CONST << crate::id::PAYLOAD_BITS) | u64::from(index))
    }

    #[inline]
    fn synth_triple(index: u32) -> Self {
        Self((Self::TAG_SYNTH_TRIPLE << crate::id::PAYLOAD_BITS) | u64::from(index))
    }

    #[inline]
    fn extra_key(index: u32) -> Self {
        Self((Self::TAG_EXTRA_KEY << crate::id::PAYLOAD_BITS) | u64::from(index))
    }

    #[inline]
    fn as_id(self) -> Option<Id> {
        ((self.0 >> crate::id::PAYLOAD_BITS) < Self::TAG_TEMPLATE_CONST).then_some(Id(self.0))
    }

    #[inline]
    fn tag_kind(self) -> u64 {
        self.0 >> crate::id::PAYLOAD_BITS
    }

    #[inline]
    fn index(self) -> usize {
        (self.0 & crate::id::PAYLOAD_MASK) as usize
    }
}

pub(in crate::sparql) type ConstructQuadKey = [ConstructId; 4];

/// Common exact-admission interface shared by eager [`ctx::Charge`] and cursor [`ctx::OwnedCharge`].
pub(in crate::sparql) trait BudgetSink {
    fn bytes(&self) -> u64;
    fn add(&mut self, ctx: &Ctx, bytes: u64) -> Result<()>;
    fn resize(&mut self, bytes: u64) -> Result<()>;
}

impl BudgetSink for &ctx::Charge<'_> {
    #[inline]
    fn bytes(&self) -> u64 {
        (*self).bytes()
    }
    #[inline]
    fn add(&mut self, _ctx: &Ctx, bytes: u64) -> Result<()> {
        (*self).add(bytes)
    }
    #[inline]
    fn resize(&mut self, bytes: u64) -> Result<()> {
        (*self).resize(bytes)
    }
}

impl BudgetSink for ctx::OwnedCharge {
    #[inline]
    fn bytes(&self) -> u64 {
        ctx::OwnedCharge::bytes(self)
    }
    #[inline]
    fn add(&mut self, ctx: &Ctx, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let next = self
            .bytes()
            .checked_add(bytes)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        ctx::OwnedCharge::resize(self, next)
    }
    #[inline]
    fn resize(&mut self, bytes: u64) -> Result<()> {
        ctx::OwnedCharge::resize(self, bytes)
    }
}

// Physical output containers precede their guard on every error and final drop.
struct Constructed<'a> {
    triples: Vec<Triple>,
    quads: Vec<Quad>,
    seen: FxHashSet<[ConstructId; 3]>,
    seen_quads: FxHashSet<ConstructQuadKey>,
    seen_storage: u64,
    quad_storage: u64,
    credit: Option<ctx::Charge<'a>>,
}
impl Drop for Constructed<'_> {
    fn drop(&mut self) {
        let depth = self
            .triples
            .iter()
            .map(|t| output::term_depth(&t.object))
            .chain(self.quads.iter().map(|q| output::term_depth(&q.object)))
            .max()
            .unwrap_or(0);
        depth::with_stack(depth, || {
            self.triples.clear();
            self.quads.clear();
            self.seen.clear();
            self.seen_quads.clear();
        });
    }
}

// Admit replacement storage while old and new allocations may coexist. The old
// envelope is released only after reserve has freed the previous allocation.
fn graph_vec_room<T, B: BudgetSink>(ctx: &Ctx, held: &mut B, values: &mut Vec<T>) -> Result<()> {
    if values.len() < values.capacity() {
        return Ok(());
    }
    let old = values.capacity();
    let cap = old.saturating_mul(2).max(4);
    let bytes = cap
        .checked_mul(std::mem::size_of::<T>())
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    held.add(ctx, bytes)?;
    values
        .try_reserve_exact(cap - values.len())
        .map_err(|_| ctx.memory_exceeded(bytes))?;
    if values.capacity() > cap {
        return Err(Error::invalid("graph allocation exceeds admission"));
    }
    held.resize(held.bytes() - (old * std::mem::size_of::<T>()) as u64)?;
    Ok(())
}
/// The buckets hashbrown allocates for a table that must hold `items`, following
/// its `capacity_to_buckets`.
fn set_buckets(items: usize) -> Option<usize> {
    if items < 4 {
        Some(4)
    } else if items < 8 {
        Some(8)
    } else {
        items
            .checked_mul(8)
            .map(|n| n / 7)?
            .checked_next_power_of_two()
    }
}
/// The buckets of an allocated table with `capacity`, the inverse of hashbrown's
/// `bucket_mask_to_capacity`, which gives `buckets - 1` below 8 buckets and 7/8 of
/// them above. A table with no capacity has no allocation.
fn set_buckets_of(capacity: usize) -> Option<usize> {
    if capacity == 0 {
        Some(0)
    } else if capacity < 8 {
        capacity.checked_add(1)?.checked_next_power_of_two()
    } else {
        (capacity / 7).checked_mul(8)?.checked_next_power_of_two()
    }
}
/// The allocation of a hashbrown table of `T` with `buckets`: the values rounded up
/// to the control alignment, then one control byte per bucket and one trailing group.
/// A group of 16 bytes is exact with SSE2 and an upper bound for 8-byte groups.
fn set_table_bytes<T>(buckets: usize) -> Option<u64> {
    if buckets == 0 {
        return Some(0);
    }
    const GROUP: usize = 16;
    let align = std::mem::align_of::<T>().max(GROUP);
    let values = buckets
        .checked_mul(std::mem::size_of::<T>())?
        .checked_next_multiple_of(align)?;
    u64::try_from(values.checked_add(buckets)?.checked_add(GROUP)?).ok()
}
pub(in crate::sparql) fn graph_set_room<T: std::hash::Hash + Eq, B: BudgetSink>(
    ctx: &Ctx,
    held: &mut B,
    values: &mut FxHashSet<T>,
    storage: &mut u64,
) -> Result<()> {
    if values.len() < values.capacity() {
        return Ok(());
    }
    // The sets are insert-only, so a full table resizes to hold one more item than
    // its capacity, and the old and new tables coexist while it moves.
    let bytes = values
        .capacity()
        .checked_add(1)
        .and_then(set_buckets)
        .and_then(set_table_bytes::<T>)
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    held.add(ctx, bytes)?;
    values
        .try_reserve(1)
        .map_err(|_| ctx.memory_exceeded(bytes))?;
    let actual = set_buckets_of(values.capacity())
        .and_then(set_table_bytes::<T>)
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    if actual > bytes {
        return Err(Error::invalid("graph set exceeds admission"));
    }
    // The old table is freed, and the new one keeps its actual allocation.
    held.resize(held.bytes() - *storage - (bytes - actual))?;
    *storage = actual;
    Ok(())
}

fn graph_map_room<K: std::hash::Hash + Eq, V, B: BudgetSink>(
    ctx: &Ctx,
    held: &mut B,
    values: &mut FxHashMap<K, V>,
    storage: &mut u64,
) -> Result<()> {
    if values.len() < values.capacity() {
        return Ok(());
    }
    let bytes = values
        .capacity()
        .checked_add(1)
        .and_then(set_buckets)
        .and_then(set_table_bytes::<(K, V)>)
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    held.add(ctx, bytes)?;
    values
        .try_reserve(1)
        .map_err(|_| ctx.memory_exceeded(bytes))?;
    let actual = set_buckets_of(values.capacity())
        .and_then(set_table_bytes::<(K, V)>)
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    if actual > bytes {
        return Err(Error::invalid("graph map exceeds admission"));
    }
    held.resize(held.bytes() - *storage - (bytes - actual))?;
    *storage = actual;
    Ok(())
}

#[cfg(test)]
#[test]
fn graph_set_charge_is_its_table_allocation() {
    use crate::test_alloc::record_largest;
    let mut set: FxHashSet<u64> = FxHashSet::default();
    for n in 0..3000u64 {
        if set.len() == set.capacity() {
            let bound = set_buckets(set.capacity() + 1)
                .and_then(set_table_bytes::<u64>)
                .unwrap();
            let largest = record_largest(|| set.reserve(1));
            let actual = set_buckets_of(set.capacity())
                .and_then(set_table_bytes::<u64>)
                .unwrap();
            // SSE2 groups are 16 bytes and the size is exact. Other groups are 8
            // bytes, and the size is an upper bound.
            if cfg!(all(
                any(target_arch = "x86", target_arch = "x86_64"),
                target_feature = "sse2"
            )) {
                assert_eq!(actual, largest as u64, "capacity {}", set.capacity());
            } else {
                assert!(actual >= largest as u64, "capacity {}", set.capacity());
            }
            assert_eq!(bound, actual, "capacity {}", set.capacity());
        }
        set.insert(n);
    }
}

/// Instantiate a CONSTRUCT template per solution: the default graph's triples, and the
/// quads of Jena ARQ's `GRAPH` blocks. A block whose name is unbound, or not an IRI or a
/// blank node, gives nothing for that solution; `urn:x-arq:DefaultGraph` and
/// `urn:x-arq:DefaultGraphNode` name the default graph. Blank nodes, the graph names'
/// included, are fresh per solution.
fn construct(
    ctx: &Arc<Ctx>,
    t: &Table,
    template: &[TriplePattern],
    graphs: &[GraphTemplate],
) -> Result<(Vec<Triple>, Vec<Quad>, ctx::OutputCredit)> {
    ctx.check()?;
    let map_bytes = ctx
        .nvars()
        .checked_mul(std::mem::size_of::<Option<usize>>())
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    let _map_credit = ctx.charge(map_bytes)?;
    let map = t.var_map(ctx.nvars());
    let mut out = Constructed {
        triples: Vec::new(),
        quads: Vec::new(),
        seen: FxHashSet::default(),
        seen_quads: FxHashSet::default(),
        seen_storage: 0,
        quad_storage: 0,
        credit: Some(ctx.charge(0)?),
    };
    // `state` is declared after `out` so its scratch containers drop before `out.credit`.
    let mut state = ConstructState::new();
    let mut work = 0usize;
    {
        struct EagerConstructSink<'a, 'b> {
            ctx: &'a Ctx,
            triples: &'b mut Vec<Triple>,
            quads: &'b mut Vec<Quad>,
            seen: &'b mut FxHashSet<[ConstructId; 3]>,
            seen_quads: &'b mut FxHashSet<ConstructQuadKey>,
            seen_storage: &'b mut u64,
            quad_storage: &'b mut u64,
        }
        impl<'a> ConstructSink<'a, &ctx::Charge<'a>> for EagerConstructSink<'a, '_> {
            #[inline]
            fn contains_key(&self, key: ConstructQuadKey) -> bool {
                if key[0] == ConstructId::DEFAULT_GRAPH {
                    self.seen.contains(&[key[1], key[2], key[3]])
                } else {
                    self.seen_quads.contains(&key)
                }
            }
            fn emit_candidate(
                &mut self,
                held: &mut &ctx::Charge<'a>,
                key: ConstructQuadKey,
                materialize: &mut ConstructMaterializer<'a, '_>,
            ) -> Result<()> {
                if key[0] == ConstructId::DEFAULT_GRAPH {
                    let tkey = [key[1], key[2], key[3]];
                    if self.seen.contains(&tkey) {
                        return Ok(());
                    }
                    self.ctx.check_rows(
                        self.triples
                            .len()
                            .saturating_add(self.quads.len())
                            .saturating_add(1),
                    )?;
                    self.ctx.produced(1)?;
                    graph_set_room(self.ctx, held, self.seen, self.seen_storage)?;
                    let (q, mut incoming) = materialize()?;
                    let tr = Triple::new(q.subject, q.predicate, q.object);
                    (*held).adopt_charge(&mut incoming)?;
                    graph_vec_room(self.ctx, held, self.triples)?;
                    self.seen.insert(tkey);
                    self.triples.push(tr);
                } else {
                    if self.seen_quads.contains(&key) {
                        return Ok(());
                    }
                    self.ctx.check_rows(
                        self.triples
                            .len()
                            .saturating_add(self.quads.len())
                            .saturating_add(1),
                    )?;
                    self.ctx.produced(1)?;
                    graph_set_room(self.ctx, held, self.seen_quads, self.quad_storage)?;
                    let (q, mut incoming) = materialize()?;
                    (*held).adopt_charge(&mut incoming)?;
                    graph_vec_room(self.ctx, held, self.quads)?;
                    self.seen_quads.insert(key);
                    self.quads.push(q);
                }
                Ok(())
            }
        }
        let mut credit_sink = out.credit.as_ref().expect("live graph credit");
        let mut sink = EagerConstructSink {
            ctx,
            triples: &mut out.triples,
            quads: &mut out.quads,
            seen: &mut out.seen,
            seen_quads: &mut out.seen_quads,
            seen_storage: &mut out.seen_storage,
            quad_storage: &mut out.quad_storage,
        };
        for i in 0..t.len() {
            construct_row(
                ctx,
                t,
                &map,
                i,
                template,
                graphs,
                None,
                &mut state,
                &mut credit_sink,
                &mut work,
                &mut sink,
            )?;
        }
    }
    ctx.check()?;
    // Dispose traversal/dedup scratch before reconciling original admission down.
    state.clear();
    out.seen = FxHashSet::default();
    out.seen_quads = FxHashSet::default();
    let retained = out.triples.iter().try_fold(
        (out.triples.capacity() as u64)
            .checked_mul(std::mem::size_of::<Triple>() as u64)
            .and_then(|n| {
                n.checked_add(
                    (out.quads.capacity() as u64).checked_mul(std::mem::size_of::<Quad>() as u64)?,
                )
            })
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?,
        |n, t| {
            n.checked_add(graph_triple_bytes(t))
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))
        },
    )?;
    let retained = out.quads.iter().try_fold(retained, |n, q| {
        n.checked_add(graph_quad_bytes(q))
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))
    })?;
    let held = out.credit.as_ref().expect("live graph credit");
    if retained > held.bytes() {
        return Err(Error::invalid("construct exceeds original admission"));
    }
    held.resize(retained)?;
    ctx.check()?;
    let credit = out
        .credit
        .take()
        .expect("validated graph credit")
        .into_output(ctx);
    Ok((
        std::mem::take(&mut out.triples),
        std::mem::take(&mut out.quads),
        credit,
    ))
}

#[derive(Copy, Clone, Debug)]
enum ConstPos {
    Subject,
    Predicate,
    Object,
}

#[derive(Copy, Clone, Debug)]
enum ConstRoot {
    DefaultTriple(u32),
    GraphName(u32),
    GraphTriple(u32, u32),
}

#[derive(Copy, Clone, Debug)]
enum ConstLoc {
    Direct {
        root: ConstRoot,
        pos: Option<ConstPos>,
    },
    Nested {
        root: ConstRoot,
        start: u32,
        len: u32,
    },
}

#[derive(Copy, Clone, Debug)]
enum ConstTerm<'a> {
    Iri(&'a oxrdf::NamedNode),
    Lit(&'a oxrdf::Literal),
}

const CONST_KIND_IRI: u8 = 1;
const CONST_KIND_LIT: u8 = 2;
const FNV1A_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x100_0000_01b3;
const CONSTRUCT_KEY_CHUNK_BYTES: usize = 4096;
const MAX_INLINE_DICT_KEY_BYTES: usize = 512;
const CANONICAL_NAN_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_0000;

#[inline]
fn canonical_inline_id(id: Id) -> Id {
    if id.tag() == crate::id::Tag::Double && id.as_f64().is_nan() {
        Id::from_f64(f64::from_bits(CANONICAL_NAN_DOUBLE_BITS))
            .expect("canonical quiet NaN double is inlineable")
    } else {
        id
    }
}

#[inline]
fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A_PRIME);
    }
    h
}

#[cfg(test)]
#[inline]
fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    fnv1a_update(FNV1A_OFFSET, bytes)
}

#[inline]
fn key_chunk_checkpoint(ctx: &Ctx) -> Result<()> {
    #[cfg(test)]
    crate::algo::memory::probe::at(crate::algo::memory::probe::Point::Allocation(
        "construct-key-chunk",
        1,
    ));
    ctx.check()
}

fn fnv1a_update_checked(ctx: &Ctx, mut h: u64, bytes: &[u8]) -> Result<u64> {
    for chunk in bytes.chunks(CONSTRUCT_KEY_CHUNK_BYTES) {
        key_chunk_checkpoint(ctx)?;
        h = fnv1a_update(h, chunk);
    }
    Ok(h)
}

fn fnv1a_bytes_checked(ctx: &Ctx, bytes: &[u8]) -> Result<u64> {
    fnv1a_update_checked(ctx, FNV1A_OFFSET, bytes)
}

fn bytes_eq_checked(ctx: &Ctx, a: &[u8], b: &[u8]) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (ca, cb) in a
        .chunks(CONSTRUCT_KEY_CHUNK_BYTES)
        .zip(b.chunks(CONSTRUCT_KEY_CHUNK_BYTES))
    {
        key_chunk_checkpoint(ctx)?;
        if ca != cb {
            return Ok(false);
        }
    }
    Ok(true)
}

fn hash_local_key_checked(ctx: &Ctx, payload: u64, key_len: usize) -> Result<u64> {
    let mut h = FNV1A_OFFSET;
    let mut offset = 0usize;
    while offset < key_len {
        key_chunk_checkpoint(ctx)?;
        let end = (offset + CONSTRUCT_KEY_CHUNK_BYTES).min(key_len);
        let Some(next) = ctx.with_local_key(payload, |key| {
            let start = offset.min(key.len());
            let slice_end = end.min(key.len());
            fnv1a_update(h, &key[start..slice_end])
        }) else {
            break;
        };
        h = next;
        offset = end;
    }
    Ok(h)
}

fn local_key_eq_segments_checked(
    ctx: &Ctx,
    payload: u64,
    expected_len: usize,
    segments: &[&[u8]],
) -> Result<bool> {
    let mut offset = 0usize;
    for &seg in segments {
        let mut pos = 0usize;
        while pos < seg.len() {
            key_chunk_checkpoint(ctx)?;
            let step = (seg.len() - pos).min(CONSTRUCT_KEY_CHUNK_BYTES);
            let expected = &seg[pos..pos + step];
            let matches = ctx
                .with_local_key(payload, |key| {
                    key.len() == expected_len && key.get(offset..offset + step) == Some(expected)
                })
                .unwrap_or(false);
            if !matches {
                return Ok(false);
            }
            offset += step;
            pos += step;
        }
    }
    Ok(offset == expected_len)
}

impl<'a> ConstTerm<'a> {
    fn kind_bit(self) -> u8 {
        match self {
            Self::Iri(_) => CONST_KIND_IRI,
            Self::Lit(_) => CONST_KIND_LIT,
        }
    }

    fn key_len(self) -> Option<usize> {
        match self {
            Self::Iri(n) => n.as_str().len().checked_add(1),
            Self::Lit(l) => crate::id::term_key_len(oxrdf::TermRef::Literal(l.as_ref())),
        }
    }

    fn key_segments(self) -> ([&'a [u8]; 6], usize) {
        match self {
            Self::Iri(n) => ([b"<", n.as_str().as_bytes(), b"", b"", b"", b""], 2),
            Self::Lit(l) => {
                let mut segs: [&'a [u8]; 6] = [
                    b"\"",
                    l.value().as_bytes(),
                    &[crate::id::KEY_SEP],
                    b"",
                    b"",
                    b"",
                ];
                let mut count = 3usize;
                if let Some(lang) = l.language() {
                    segs[3] = b"@";
                    segs[4] = lang.as_bytes();
                    count = 5;
                    if let Some(dir) = l.direction() {
                        segs[5] = match dir {
                            oxrdf::BaseDirection::Ltr => b"--ltr",
                            oxrdf::BaseDirection::Rtl => b"--rtl",
                        };
                        count = 6;
                    }
                } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                    segs[3] = b"^";
                    segs[4] = l.datatype().as_str().as_bytes();
                    count = 5;
                }
                (segs, count)
            }
        }
    }

    #[cfg(test)]
    fn key_hash(self) -> u64 {
        let (segs, count) = self.key_segments();
        let mut h = FNV1A_OFFSET;
        for seg in &segs[..count] {
            h = fnv1a_update(h, seg);
        }
        h
    }

    fn key_hash_checked(self, ctx: &Ctx) -> Result<u64> {
        let (segs, count) = self.key_segments();
        let mut h = FNV1A_OFFSET;
        for seg in &segs[..count] {
            h = fnv1a_update_checked(ctx, h, seg)?;
        }
        Ok(h)
    }

    #[cfg(test)]
    fn matches_key(self, key: &[u8]) -> bool {
        let Some(expected_len) = self.key_len() else {
            return false;
        };
        if key.len() != expected_len {
            return false;
        }
        let (segs, count) = self.key_segments();
        let mut offset = 0usize;
        for seg in &segs[..count] {
            if key.get(offset..offset + seg.len()) != Some(*seg) {
                return false;
            }
            offset += seg.len();
        }
        offset == key.len()
    }

    fn matches_key_checked(self, ctx: &Ctx, key: &[u8]) -> Result<bool> {
        let Some(expected_len) = self.key_len() else {
            return Ok(false);
        };
        if key.len() != expected_len {
            return Ok(false);
        }
        let (segs, count) = self.key_segments();
        let mut offset = 0usize;
        for seg in &segs[..count] {
            if !bytes_eq_checked(ctx, &key[offset..offset + seg.len()], seg)? {
                return Ok(false);
            }
            offset += seg.len();
        }
        Ok(offset == key.len())
    }

    fn matches_local_key_checked(self, ctx: &Ctx, payload: u64, key_len: usize) -> Result<bool> {
        let Some(expected_len) = self.key_len() else {
            return Ok(false);
        };
        if key_len != expected_len {
            return Ok(false);
        }
        let (segs, count) = self.key_segments();
        local_key_eq_segments_checked(ctx, payload, expected_len, &segs[..count])
    }
}

fn is_inlineable_datatype(dt: &str) -> bool {
    use oxrdf::vocab::xsd;
    dt == xsd::BOOLEAN.as_str()
        || dt == xsd::INTEGER.as_str()
        || dt == xsd::DOUBLE.as_str()
        || dt == xsd::DECIMAL.as_str()
        || dt == xsd::DATE_TIME.as_str()
        || dt == xsd::DATE.as_str()
}

fn try_inline_dict_literal(ctx: &Ctx, id: Id) -> Result<Option<Id>> {
    ctx.check()?;
    let mut stack_buf = [0u8; MAX_INLINE_DICT_KEY_BYTES];
    let mut copied_len: Option<usize> = None;
    let found = ctx.with_controlled_key(id, |key| {
        if key.len() > MAX_INLINE_DICT_KEY_BYTES || key.first() != Some(&b'"') {
            return Ok(());
        }
        if let Some(crate::id::TextKey::Typed(_, dt)) = crate::id::TextKey::parse(key)
            && is_inlineable_datatype(dt)
        {
            stack_buf[..key.len()].copy_from_slice(key);
            copied_len = Some(key.len());
        }
        Ok(())
    })?;
    let (Some(()), Some(len)) = (found, copied_len) else {
        return Ok(None);
    };
    let key = &stack_buf[..len];
    let Some(crate::id::TextKey::Typed(lex, dt)) = crate::id::TextKey::parse(key) else {
        return Ok(None);
    };
    let scratch_bytes = inline_datatype_scratch_bytes(dt);
    let _scratch = if scratch_bytes > 0 {
        Some(ctx.charge(scratch_bytes as u64)?)
    } else {
        None
    };
    Ok(crate::id::inline_literal(lex, dt).map(canonical_inline_id))
}

fn inline_literal_scratch_bytes(l: &oxrdf::Literal) -> usize {
    use oxrdf::vocab::xsd;
    if l.language().is_some() {
        return 0;
    }
    let dt = l.datatype().as_str();
    if dt == xsd::DOUBLE.as_str() {
        crate::id::INLINE_DOUBLE_DECODE_PEAK_BYTES
    } else if dt == xsd::INTEGER.as_str()
        || dt == xsd::DECIMAL.as_str()
        || dt == xsd::DATE_TIME.as_str()
        || dt == xsd::DATE.as_str()
    {
        crate::id::INLINE_OTHER_DECODE_PEAK_BYTES
    } else {
        0
    }
}

fn lookup_const_in_snap(ctx: &Ctx, term: ConstTerm<'_>) -> Result<Option<Id>> {
    ctx.check()?;
    if ctx.snap.generation.vocab.is_empty() && ctx.snap.dvocab_len == 0 {
        return Ok(None);
    }
    let len = term
        .key_len()
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
    let bytes = u64::try_from(len).map_err(|_| ctx.memory_exceeded(u64::MAX))?;
    let _scratch = ctx.charge(bytes)?;
    let mut key = Vec::new();
    key.try_reserve_exact(len)
        .map_err(|_| ctx.memory_exceeded(bytes))?;
    match term {
        ConstTerm::Iri(n) => {
            key.push(b'<');
            key.extend_from_slice(n.as_str().as_bytes());
        }
        ConstTerm::Lit(l) => crate::id::write_literal_ref_key(l.as_ref(), &mut key),
    }
    ctx.snap
        .lookup_key_controlled(&key, |_, _| Ok(()), |_| Ok(()), || ctx.check())
}

fn resolve_ast_at<'a>(
    loc: ConstLoc,
    paths: &[ConstPos],
    template: &'a [TriplePattern],
    graphs: &'a [GraphTemplate],
) -> Result<(Option<&'a TermPattern>, Option<&'a NamedNodePattern>)> {
    let (root, steps): (ConstRoot, &[ConstPos]) = match loc {
        ConstLoc::Direct { root, pos: None } => (root, &[]),
        ConstLoc::Direct {
            root,
            pos: Some(pos),
        } => {
            return match root {
                ConstRoot::DefaultTriple(i) => Ok(step_triple(&template[i as usize], pos)),
                ConstRoot::GraphTriple(g, i) => {
                    Ok(step_triple(&graphs[g as usize].triples[i as usize], pos))
                }
                ConstRoot::GraphName(_) => Err(Error::invalid("invalid graph name constant path")),
            };
        }
        ConstLoc::Nested { root, start, len } => {
            (root, &paths[start as usize..(start + len) as usize])
        }
    };
    let mut cur_triple: Option<&'a TriplePattern> = None;
    let mut cur_term: Option<&'a TermPattern> = None;
    match root {
        ConstRoot::DefaultTriple(i) => cur_triple = Some(&template[i as usize]),
        ConstRoot::GraphName(g) => cur_term = Some(&graphs[g as usize].name),
        ConstRoot::GraphTriple(g, i) => cur_triple = Some(&graphs[g as usize].triples[i as usize]),
    }
    if steps.is_empty() {
        return Ok((cur_term, None));
    }
    for (idx, &step) in steps.iter().enumerate() {
        let tp = match (cur_triple, cur_term) {
            (Some(tp), _) => tp,
            (None, Some(TermPattern::Triple(tp))) => tp.as_ref(),
            _ => return Err(Error::invalid("invalid nested constant path")),
        };
        let (next_term, next_pred) = step_triple(tp, step);
        if idx + 1 == steps.len() {
            return Ok((next_term, next_pred));
        }
        cur_triple = None;
        cur_term = next_term;
    }
    Err(Error::invalid("empty nested constant path"))
}

#[inline]
fn step_triple(
    tp: &TriplePattern,
    pos: ConstPos,
) -> (Option<&TermPattern>, Option<&NamedNodePattern>) {
    match pos {
        ConstPos::Subject => (Some(&tp.subject), None),
        ConstPos::Predicate => (None, Some(&tp.predicate)),
        ConstPos::Object => (Some(&tp.object), None),
    }
}

fn resolve_const_term<'a>(
    loc: ConstLoc,
    paths: &[ConstPos],
    template: &'a [TriplePattern],
    graphs: &'a [GraphTemplate],
) -> Result<ConstTerm<'a>> {
    match resolve_ast_at(loc, paths, template, graphs)? {
        (Some(TermPattern::NamedNode(n)), _) | (_, Some(NamedNodePattern::NamedNode(n))) => {
            Ok(ConstTerm::Iri(n))
        }
        (Some(TermPattern::Literal(l)), _) => Ok(ConstTerm::Lit(l)),
        _ => Err(Error::invalid("construct constant location mismatch")),
    }
}

fn resolve_blank_label<'a>(
    loc: ConstLoc,
    paths: &[ConstPos],
    template: &'a [TriplePattern],
    graphs: &'a [GraphTemplate],
) -> Result<&'a str> {
    match resolve_ast_at(loc, paths, template, graphs)? {
        (Some(TermPattern::BlankNode(b)), _) => Ok(b.as_str()),
        _ => Err(Error::invalid("construct blank location mismatch")),
    }
}

#[derive(Copy, Clone, Debug)]
struct ConstEntry {
    loc: ConstLoc,
    key_len: usize,
    kind_bit: u8,
    next: Option<u32>,
}

#[derive(Copy, Clone, Debug)]
enum CompiledTerm {
    Invalid,
    Var(usize),
    Const(ConstructId),
    Blank(u32),
    Triple(u32),
}

#[derive(Copy, Clone, Debug)]
enum CompiledPred {
    Invalid,
    Var(usize),
    Const(ConstructId),
}

#[derive(Copy, Clone, Debug)]
struct CompiledTriple {
    subject: CompiledTerm,
    predicate: CompiledPred,
    object: CompiledTerm,
}

#[derive(Clone, Debug)]
struct CompiledGraph {
    name: CompiledTerm,
    triples: Vec<CompiledTriple>,
}

/// Reusable compiled template and same-term ID resolution state shared across rows of
/// an eager CONSTRUCT or across batches of a streaming [`cursor::GraphCursor`].
///
/// All growing buffers are admitted into the caller's [`BudgetSink`] before allocation.
#[derive(Default)]
pub(in crate::sparql) struct ConstructState {
    compiled: bool,
    default_triples: Vec<CompiledTriple>,
    graphs: Vec<CompiledGraph>,
    nested_triples: Vec<CompiledTriple>,
    const_paths: Vec<ConstPos>,
    consts: Vec<ConstEntry>,
    const_by_hash: FxHashMap<u64, u32>,
    const_hash_storage: u64,
    const_kind_mask: u8,
    min_const_len: usize,
    max_const_len: usize,
    has_long_const: bool,
    local_const_cache: FxHashMap<u64, ConstructId>,
    local_const_storage: u64,
    blank_locs: Vec<ConstLoc>,
    row_bnodes: Vec<Option<Id>>,
    snap_default_graph_iri: Option<Id>,
    snap_default_graph_node_iri: Option<Id>,
    has_triple_template: bool,
    triple_by_parts: FxHashMap<[ConstructId; 3], ConstructId>,
    triple_parts_storage: u64,
    synth_parts: Vec<[ConstructId; 3]>,
    local_triple_cache: FxHashMap<u64, ConstructId>,
    local_triple_storage: u64,
    extra_keys: Vec<Vec<u8>>,
    extra_next: Vec<Option<u32>>,
    extra_by_hash: FxHashMap<u64, u32>,
    extra_hash_storage: u64,
    extra_kind_mask: u8,
    local_var_entries: Vec<(u64, Option<u32>)>,
    local_var_by_hash: FxHashMap<u64, u32>,
    local_var_hash_storage: u64,
    local_var_seen: FxHashSet<u64>,
    local_var_seen_storage: u64,
    dict_inline_aliases: FxHashMap<Id, Id>,
    dict_inline_storage: u64,
}

impl ConstructState {
    pub(in crate::sparql) fn new() -> Self {
        Self {
            min_const_len: usize::MAX,
            ..Self::default()
        }
    }

    pub(in crate::sparql) fn clear(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    pub(in crate::sparql) fn retained_alias_entries(&self) -> usize {
        self.local_var_seen.len()
            + self.local_const_cache.len()
            + self.dict_inline_aliases.len()
            + self.triple_by_parts.len()
            + self.synth_parts.len()
            + self.local_triple_cache.len()
            + self.extra_keys.len()
    }

    fn ensure_compiled<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        map: &[Option<usize>],
        held: &mut B,
    ) -> Result<()> {
        if self.compiled {
            return Ok(());
        }
        ctx.check()?;
        let blank_scratch = ctx.charge(0)?;
        let mut blank_scratch_storage = 0u64;
        let mut blank_sink = &blank_scratch;
        let mut blank_index: FxHashMap<&str, u32> = FxHashMap::default();
        let mut path_buf: Vec<ConstPos> = Vec::new();
        let mut need_default_graph_lookup = false;

        for (i, tp) in template.iter().enumerate() {
            ctx.check()?;
            let root =
                ConstRoot::DefaultTriple(u32::try_from(i).map_err(|_| {
                    Error::invalid("construct template exceeds maximum triple count")
                })?);
            let compiled = self.compile_triple(
                ctx,
                tp,
                root,
                &mut path_buf,
                template,
                graphs,
                map,
                &mut blank_index,
                &mut blank_sink,
                &mut blank_scratch_storage,
                held,
            )?;
            graph_vec_room(ctx, held, &mut self.default_triples)?;
            self.default_triples.push(compiled);
        }

        for (g_idx, graph) in graphs.iter().enumerate() {
            ctx.check()?;
            let g_u32 = u32::try_from(g_idx)
                .map_err(|_| Error::invalid("construct template exceeds maximum graph count"))?;
            let name_root = ConstRoot::GraphName(g_u32);
            let name = match &graph.name {
                TermPattern::NamedNode(n)
                    if n.as_str() == ctx::DEFAULT_GRAPH_IRI
                        || n.as_str() == ctx::DEFAULT_GRAPH_NODE_IRI =>
                {
                    CompiledTerm::Const(ConstructId::DEFAULT_GRAPH)
                }
                TermPattern::NamedNode(n) => {
                    let loc = ConstLoc::Direct {
                        root: name_root,
                        pos: None,
                    };
                    let cid =
                        self.compile_const(ctx, ConstTerm::Iri(n), loc, template, graphs, held)?;
                    CompiledTerm::Const(cid)
                }
                TermPattern::BlankNode(b) => {
                    let loc = ConstLoc::Direct {
                        root: name_root,
                        pos: None,
                    };
                    let bidx = self.compile_blank(
                        ctx,
                        b.as_str(),
                        loc,
                        &mut blank_index,
                        &mut blank_sink,
                        &mut blank_scratch_storage,
                        held,
                    )?;
                    CompiledTerm::Blank(bidx)
                }
                TermPattern::Variable(v) => {
                    need_default_graph_lookup = true;
                    match resolve_var_col(ctx, map, v.as_str()) {
                        Some(col) => CompiledTerm::Var(col),
                        None => CompiledTerm::Invalid,
                    }
                }
                TermPattern::Literal(_) | TermPattern::Triple(_) => CompiledTerm::Invalid,
            };
            let mut compiled_triples = Vec::new();
            if !matches!(name, CompiledTerm::Invalid) {
                for (i, tp) in graph.triples.iter().enumerate() {
                    ctx.check()?;
                    let root = ConstRoot::GraphTriple(
                        g_u32,
                        u32::try_from(i).map_err(|_| {
                            Error::invalid("construct graph template exceeds maximum triple count")
                        })?,
                    );
                    let compiled = self.compile_triple(
                        ctx,
                        tp,
                        root,
                        &mut path_buf,
                        template,
                        graphs,
                        map,
                        &mut blank_index,
                        &mut blank_sink,
                        &mut blank_scratch_storage,
                        held,
                    )?;
                    graph_vec_room(ctx, held, &mut compiled_triples)?;
                    compiled_triples.push(compiled);
                }
            }
            graph_vec_room(ctx, held, &mut self.graphs)?;
            self.graphs.push(CompiledGraph {
                name,
                triples: compiled_triples,
            });
        }

        drop(path_buf);
        drop(blank_index);
        drop(blank_scratch);

        if need_default_graph_lookup
            && (!ctx.snap.generation.vocab.is_empty() || ctx.snap.dvocab_len > 0)
        {
            let scratch = ctx.charge(0)?;
            let mut admit = |need: usize| {
                let bytes = u64::try_from(need).map_err(|_| ctx.memory_exceeded(u64::MAX))?;
                scratch.resize(bytes)
            };
            let mut check = || ctx.check();
            self.snap_default_graph_iri =
                ctx.snap
                    .lookup_iri_controlled(ctx::DEFAULT_GRAPH_IRI, &mut admit, &mut check)?;
            self.snap_default_graph_node_iri = ctx.snap.lookup_iri_controlled(
                ctx::DEFAULT_GRAPH_NODE_IRI,
                &mut admit,
                &mut check,
            )?;
        }

        if !self.blank_locs.is_empty() {
            let n = self.blank_locs.len();
            let bytes = n
                .checked_mul(std::mem::size_of::<Option<Id>>())
                .and_then(|v| u64::try_from(v).ok())
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
            held.add(ctx, bytes)?;
            self.row_bnodes
                .try_reserve_exact(n)
                .map_err(|_| ctx.memory_exceeded(bytes))?;
            self.row_bnodes.resize(n, None);
        }

        self.compiled = true;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_triple<'a, B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        tp: &'a TriplePattern,
        root: ConstRoot,
        path_buf: &mut Vec<ConstPos>,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        map: &[Option<usize>],
        blank_index: &mut FxHashMap<&'a str, u32>,
        blank_sink: &mut &ctx::Charge<'_>,
        blank_storage: &mut u64,
        held: &mut B,
    ) -> Result<CompiledTriple> {
        ctx.check()?;
        stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
            graph_vec_room(ctx, blank_sink, path_buf)?;
            path_buf.push(ConstPos::Subject);
            let subject = self.compile_term(
                ctx,
                &tp.subject,
                true,
                root,
                path_buf,
                template,
                graphs,
                map,
                blank_index,
                blank_sink,
                blank_storage,
                held,
            )?;
            path_buf.pop();

            graph_vec_room(ctx, blank_sink, path_buf)?;
            path_buf.push(ConstPos::Predicate);
            let predicate = match &tp.predicate {
                NamedNodePattern::NamedNode(n) => {
                    let loc = self.make_loc(ctx, root, path_buf, held)?;
                    let cid =
                        self.compile_const(ctx, ConstTerm::Iri(n), loc, template, graphs, held)?;
                    CompiledPred::Const(cid)
                }
                NamedNodePattern::Variable(v) => match resolve_var_col(ctx, map, v.as_str()) {
                    Some(col) => CompiledPred::Var(col),
                    None => CompiledPred::Invalid,
                },
            };
            path_buf.pop();

            graph_vec_room(ctx, blank_sink, path_buf)?;
            path_buf.push(ConstPos::Object);
            let object = self.compile_term(
                ctx,
                &tp.object,
                false,
                root,
                path_buf,
                template,
                graphs,
                map,
                blank_index,
                blank_sink,
                blank_storage,
                held,
            )?;
            path_buf.pop();

            Ok(CompiledTriple {
                subject,
                predicate,
                object,
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_term<'a, B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        tp: &'a TermPattern,
        subject_only: bool,
        root: ConstRoot,
        path_buf: &mut Vec<ConstPos>,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        map: &[Option<usize>],
        blank_index: &mut FxHashMap<&'a str, u32>,
        blank_sink: &mut &ctx::Charge<'_>,
        blank_storage: &mut u64,
        held: &mut B,
    ) -> Result<CompiledTerm> {
        ctx.check()?;
        match tp {
            TermPattern::Variable(v) => Ok(match resolve_var_col(ctx, map, v.as_str()) {
                Some(col) => CompiledTerm::Var(col),
                None => CompiledTerm::Invalid,
            }),
            TermPattern::NamedNode(n) => {
                let loc = self.make_loc(ctx, root, path_buf, held)?;
                let cid =
                    self.compile_const(ctx, ConstTerm::Iri(n), loc, template, graphs, held)?;
                Ok(CompiledTerm::Const(cid))
            }
            TermPattern::Literal(l) => {
                if subject_only {
                    return Ok(CompiledTerm::Invalid);
                }
                let loc = self.make_loc(ctx, root, path_buf, held)?;
                let cid =
                    self.compile_const(ctx, ConstTerm::Lit(l), loc, template, graphs, held)?;
                Ok(CompiledTerm::Const(cid))
            }
            TermPattern::BlankNode(b) => {
                let loc = self.make_loc(ctx, root, path_buf, held)?;
                let bidx = self.compile_blank(
                    ctx,
                    b.as_str(),
                    loc,
                    blank_index,
                    blank_sink,
                    blank_storage,
                    held,
                )?;
                Ok(CompiledTerm::Blank(bidx))
            }
            TermPattern::Triple(inner) => {
                if subject_only {
                    return Ok(CompiledTerm::Invalid);
                }
                self.has_triple_template = true;
                let compiled = self.compile_triple(
                    ctx,
                    inner,
                    root,
                    path_buf,
                    template,
                    graphs,
                    map,
                    blank_index,
                    blank_sink,
                    blank_storage,
                    held,
                )?;
                let idx = u32::try_from(self.nested_triples.len()).map_err(|_| {
                    Error::invalid("construct template exceeds nested triple limit")
                })?;
                graph_vec_room(ctx, held, &mut self.nested_triples)?;
                self.nested_triples.push(compiled);
                Ok(CompiledTerm::Triple(idx))
            }
        }
    }

    fn make_loc<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        root: ConstRoot,
        path_buf: &[ConstPos],
        held: &mut B,
    ) -> Result<ConstLoc> {
        if path_buf.len() == 1 {
            return Ok(ConstLoc::Direct {
                root,
                pos: Some(path_buf[0]),
            });
        }
        let start = u32::try_from(self.const_paths.len())
            .map_err(|_| Error::invalid("construct constant path table overflow"))?;
        let len = u32::try_from(path_buf.len())
            .map_err(|_| Error::invalid("construct constant nesting overflow"))?;
        for &step in path_buf {
            graph_vec_room(ctx, held, &mut self.const_paths)?;
            self.const_paths.push(step);
        }
        Ok(ConstLoc::Nested { root, start, len })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_blank<'a, B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        label: &'a str,
        loc: ConstLoc,
        blank_index: &mut FxHashMap<&'a str, u32>,
        blank_sink: &mut &ctx::Charge<'_>,
        blank_storage: &mut u64,
        held: &mut B,
    ) -> Result<u32> {
        if let Some(&idx) = blank_index.get(label) {
            return Ok(idx);
        }
        let idx = u32::try_from(self.blank_locs.len())
            .map_err(|_| Error::invalid("construct template exceeds blank node limit"))?;
        graph_vec_room(ctx, held, &mut self.blank_locs)?;
        self.blank_locs.push(loc);
        graph_map_room(ctx, blank_sink, blank_index, blank_storage)?;
        blank_index.insert(label, idx);
        Ok(idx)
    }

    fn compile_const<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        term: ConstTerm<'_>,
        loc: ConstLoc,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        held: &mut B,
    ) -> Result<ConstructId> {
        if let ConstTerm::Lit(l) = term {
            let scratch_bytes = inline_literal_scratch_bytes(l);
            let _scratch = if scratch_bytes > 0 {
                Some(ctx.charge(scratch_bytes as u64)?)
            } else {
                None
            };
            if let Some(id) = crate::id::inline_literal(l.value(), l.datatype().as_str()) {
                return Ok(ConstructId::from_id(canonical_inline_id(id)));
            }
        }
        if let Some(id) = lookup_const_in_snap(ctx, term)? {
            return Ok(ConstructId::from_id(id));
        }
        let hash = term.key_hash_checked(ctx)?;
        let key_len = term
            .key_len()
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let kind_bit = term.kind_bit();
        if let Some(&head) = self.const_by_hash.get(&hash) {
            let mut cur = Some(head);
            while let Some(idx) = cur {
                ctx.check()?;
                let entry = self.consts[idx as usize];
                if entry.key_len == key_len && entry.kind_bit == kind_bit {
                    let existing =
                        resolve_const_term(entry.loc, &self.const_paths, template, graphs)?;
                    if const_terms_equal_checked(ctx, existing, term)? {
                        return Ok(ConstructId::template_const(idx));
                    }
                }
                cur = entry.next;
            }
        }
        let idx = u32::try_from(self.consts.len())
            .map_err(|_| Error::invalid("construct template exceeds constant limit"))?;
        graph_vec_room(ctx, held, &mut self.consts)?;
        let prev = self.const_by_hash.get(&hash).copied();
        if prev.is_none() {
            graph_map_room(
                ctx,
                held,
                &mut self.const_by_hash,
                &mut self.const_hash_storage,
            )?;
        }
        self.consts.push(ConstEntry {
            loc,
            key_len,
            kind_bit,
            next: prev,
        });
        self.const_by_hash.insert(hash, idx);
        self.const_kind_mask |= kind_bit;
        self.min_const_len = self.min_const_len.min(key_len);
        self.max_const_len = self.max_const_len.max(key_len);
        if key_len >= 128 {
            self.has_long_const = true;
        }
        Ok(ConstructId::template_const(idx))
    }

    fn find_const_by_key(
        &self,
        ctx: &Ctx,
        key: &[u8],
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
    ) -> Result<Option<ConstructId>> {
        if self.consts.is_empty() {
            return Ok(None);
        }
        let kind_bit = match key.first() {
            Some(b'<') => CONST_KIND_IRI,
            Some(b'"') => CONST_KIND_LIT,
            _ => return Ok(None),
        };
        if (self.const_kind_mask & kind_bit) == 0
            || key.len() < self.min_const_len
            || key.len() > self.max_const_len
        {
            return Ok(None);
        }
        let hash = fnv1a_bytes_checked(ctx, key)?;
        let mut cur = self.const_by_hash.get(&hash).copied();
        while let Some(idx) = cur {
            ctx.check()?;
            let entry = self.consts[idx as usize];
            if entry.key_len == key.len() && entry.kind_bit == kind_bit {
                let term = resolve_const_term(entry.loc, &self.const_paths, template, graphs)?;
                if term.matches_key_checked(ctx, key)? {
                    return Ok(Some(ConstructId::template_const(idx)));
                }
            }
            cur = entry.next;
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn find_const_by_local_hash(
        &self,
        ctx: &Ctx,
        payload: u64,
        key_len: usize,
        kind_bit: u8,
        hash: u64,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
    ) -> Result<Option<ConstructId>> {
        if self.consts.is_empty()
            || (self.const_kind_mask & kind_bit) == 0
            || key_len < self.min_const_len
            || key_len > self.max_const_len
        {
            return Ok(None);
        }
        let mut cur = self.const_by_hash.get(&hash).copied();
        while let Some(idx) = cur {
            ctx.check()?;
            let entry = self.consts[idx as usize];
            if entry.key_len == key_len && entry.kind_bit == kind_bit {
                let term = resolve_const_term(entry.loc, &self.const_paths, template, graphs)?;
                if term.matches_local_key_checked(ctx, payload, key_len)? {
                    return Ok(Some(ConstructId::template_const(idx)));
                }
            }
            cur = entry.next;
        }
        Ok(None)
    }

    fn find_extra_by_key(&self, ctx: &Ctx, key: &[u8]) -> Result<Option<ConstructId>> {
        if self.extra_keys.is_empty() {
            return Ok(None);
        }
        let kind_bit = match key.first() {
            Some(b'<') => CONST_KIND_IRI,
            Some(b'"') => CONST_KIND_LIT,
            _ => return Ok(None),
        };
        if (self.extra_kind_mask & kind_bit) == 0 {
            return Ok(None);
        }
        let hash = fnv1a_bytes_checked(ctx, key)?;
        let mut cur = self.extra_by_hash.get(&hash).copied();
        while let Some(idx) = cur {
            ctx.check()?;
            if bytes_eq_checked(ctx, self.extra_keys[idx as usize].as_slice(), key)? {
                return Ok(Some(ConstructId::extra_key(idx)));
            }
            cur = self.extra_next[idx as usize];
        }
        Ok(None)
    }

    fn find_extra_by_local_hash(
        &self,
        ctx: &Ctx,
        payload: u64,
        key_len: usize,
        kind_bit: u8,
        hash: u64,
    ) -> Result<Option<ConstructId>> {
        if self.extra_keys.is_empty() || (self.extra_kind_mask & kind_bit) == 0 {
            return Ok(None);
        }
        let mut cur = self.extra_by_hash.get(&hash).copied();
        while let Some(idx) = cur {
            ctx.check()?;
            let candidate = self.extra_keys[idx as usize].as_slice();
            if candidate.len() == key_len
                && local_key_eq_segments_checked(ctx, payload, key_len, &[candidate])?
            {
                return Ok(Some(ConstructId::extra_key(idx)));
            }
            cur = self.extra_next[idx as usize];
        }
        Ok(None)
    }

    fn intern_extra_key<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        key: &[u8],
        held: &mut B,
    ) -> Result<ConstructId> {
        if let Some(cid) = self.find_extra_by_key(ctx, key)? {
            return Ok(cid);
        }
        let idx = u32::try_from(self.extra_keys.len())
            .map_err(|_| Error::invalid("construct extra key table overflow"))?;
        let key_bytes = u64::try_from(key.len()).map_err(|_| ctx.memory_exceeded(u64::MAX))?;
        held.add(ctx, key_bytes)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(key.len())
            .map_err(|_| ctx.memory_exceeded(key_bytes))?;
        owned.extend_from_slice(key);
        graph_vec_room(ctx, held, &mut self.extra_keys)?;
        graph_vec_room(ctx, held, &mut self.extra_next)?;
        let hash = fnv1a_bytes_checked(ctx, key)?;
        let prev = self.extra_by_hash.get(&hash).copied();
        if prev.is_none() {
            graph_map_room(
                ctx,
                held,
                &mut self.extra_by_hash,
                &mut self.extra_hash_storage,
            )?;
        }
        self.extra_keys.push(owned);
        self.extra_next.push(prev);
        self.extra_by_hash.insert(hash, idx);
        match key.first() {
            Some(b'<') => self.extra_kind_mask |= CONST_KIND_IRI,
            Some(b'"') => self.extra_kind_mask |= CONST_KIND_LIT,
            _ => {}
        }
        Ok(ConstructId::extra_key(idx))
    }

    fn is_default_graph_iri(&self, ctx: &Ctx, id: Id) -> bool {
        match id.tag() {
            crate::id::Tag::Vocab | crate::id::Tag::Delta => {
                self.snap_default_graph_iri == Some(id)
                    || self.snap_default_graph_node_iri == Some(id)
            }
            crate::id::Tag::Local => ctx
                .with_local_key(id.payload(), |key| {
                    key.first() == Some(&b'<')
                        && (&key[1..] == ctx::DEFAULT_GRAPH_IRI.as_bytes()
                            || &key[1..] == ctx::DEFAULT_GRAPH_NODE_IRI.as_bytes())
                })
                .unwrap_or(false),
            _ => false,
        }
    }

    fn remember_local_var<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        payload: u64,
        key_hash: u64,
        held: &mut B,
    ) -> Result<()> {
        if self.local_var_seen.contains(&payload) {
            return Ok(());
        }
        let idx = u32::try_from(self.local_var_entries.len())
            .map_err(|_| Error::invalid("construct local variable table overflow"))?;
        graph_set_room(
            ctx,
            held,
            &mut self.local_var_seen,
            &mut self.local_var_seen_storage,
        )?;
        graph_vec_room(ctx, held, &mut self.local_var_entries)?;
        let prev = self.local_var_by_hash.get(&key_hash).copied();
        if prev.is_none() {
            graph_map_room(
                ctx,
                held,
                &mut self.local_var_by_hash,
                &mut self.local_var_hash_storage,
            )?;
        }
        self.local_var_seen.insert(payload);
        self.local_var_entries.push((payload, prev));
        self.local_var_by_hash.insert(key_hash, idx);
        Ok(())
    }

    fn find_local_var_by_key(&self, ctx: &Ctx, key: &[u8]) -> Result<Option<Id>> {
        if self.local_var_entries.is_empty() {
            return Ok(None);
        }
        let hash = fnv1a_bytes_checked(ctx, key)?;
        let mut cur = self.local_var_by_hash.get(&hash).copied();
        while let Some(idx) = cur {
            ctx.check()?;
            let (payload, next) = self.local_var_entries[idx as usize];
            if local_key_eq_segments_checked(ctx, payload, key.len(), &[key])? {
                return Ok(Some(Id::local(payload)));
            }
            cur = next;
        }
        Ok(None)
    }

    fn normalize_dict_inline_literal<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        id: Id,
        held: &mut B,
    ) -> Result<Option<Id>> {
        if let Some(&inline_id) = self.dict_inline_aliases.get(&id) {
            return Ok(Some(inline_id));
        }
        if let Some(inline_id) = try_inline_dict_literal(ctx, id)? {
            graph_map_room(
                ctx,
                held,
                &mut self.dict_inline_aliases,
                &mut self.dict_inline_storage,
            )?;
            self.dict_inline_aliases.insert(id, inline_id);
            return Ok(Some(inline_id));
        }
        Ok(None)
    }

    fn normalize_var_id<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        id: Id,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        held: &mut B,
    ) -> Result<ConstructId> {
        match id.tag() {
            crate::id::Tag::Vocab | crate::id::Tag::Delta => {
                if ctx.kind(id) == ctx::TermKind::Literal
                    && let Some(inline_id) = self.normalize_dict_inline_literal(ctx, id, held)?
                {
                    return Ok(ConstructId::from_id(inline_id));
                }
                return Ok(ConstructId::from_id(id));
            }
            crate::id::Tag::Local => {}
            _ => return Ok(ConstructId::from_id(canonical_inline_id(id))),
        }
        let kind = ctx.kind(id);
        if kind == ctx::TermKind::Literal
            && let Some(inline_id) = self.normalize_dict_inline_literal(ctx, id, held)?
        {
            return Ok(ConstructId::from_id(inline_id));
        }
        if self.has_triple_template && kind == ctx::TermKind::Triple {
            return self.normalize_local_triple_id(ctx, id, template, graphs, held);
        }
        if self.consts.is_empty() && self.extra_keys.is_empty() && !self.has_triple_template {
            return Ok(ConstructId::from_id(id));
        }
        if let Some(&cached) = self.local_const_cache.get(&id.payload()) {
            return Ok(cached);
        }
        let Some((key_len, first_byte)) =
            ctx.with_local_key(id.payload(), |key| (key.len(), key.first().copied()))
        else {
            return Ok(ConstructId::from_id(id));
        };
        let kind_bit = match first_byte {
            Some(b'<') => CONST_KIND_IRI,
            Some(b'"') => CONST_KIND_LIT,
            _ => 0,
        };
        let may_match_const = !self.consts.is_empty()
            && (self.const_kind_mask & kind_bit) != 0
            && key_len >= self.min_const_len
            && key_len <= self.max_const_len;
        let may_match_extra = !self.extra_keys.is_empty() && (self.extra_kind_mask & kind_bit) != 0;
        let need_local_var =
            self.has_triple_template && !self.local_var_seen.contains(&id.payload());
        if !may_match_const && !may_match_extra && !need_local_var {
            return Ok(ConstructId::from_id(id));
        }
        let hash = hash_local_key_checked(ctx, id.payload(), key_len)?;
        let mut matched = if may_match_const {
            self.find_const_by_local_hash(
                ctx,
                id.payload(),
                key_len,
                kind_bit,
                hash,
                template,
                graphs,
            )?
        } else {
            None
        };
        if matched.is_none() && may_match_extra {
            matched = self.find_extra_by_local_hash(ctx, id.payload(), key_len, kind_bit, hash)?;
        }
        if let Some(cid) = matched {
            if self.has_long_const && key_len >= 128 {
                graph_map_room(
                    ctx,
                    held,
                    &mut self.local_const_cache,
                    &mut self.local_const_storage,
                )?;
                self.local_const_cache.insert(id.payload(), cid);
            }
            return Ok(cid);
        }
        if need_local_var {
            self.remember_local_var(ctx, id.payload(), hash, held)?;
        }
        Ok(ConstructId::from_id(id))
    }

    fn normalize_local_triple_id<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        id: Id,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        held: &mut B,
    ) -> Result<ConstructId> {
        if let Some(&cached) = self.local_triple_cache.get(&id.payload()) {
            return Ok(cached);
        }
        let Some(len) = ctx.with_local_key(id.payload(), <[u8]>::len) else {
            return Ok(ConstructId::from_id(id));
        };
        let bytes = u64::try_from(len).map_err(|_| ctx.memory_exceeded(u64::MAX))?;
        let _scratch = ctx.charge(bytes)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)
            .map_err(|_| ctx.memory_exceeded(bytes))?;
        let copied = ctx.with_local_key(id.payload(), |key| buf.extend_from_slice(key));
        if copied.is_none() {
            return Ok(ConstructId::from_id(id));
        }
        crate::id::validate_key_framing(&buf)?;
        let parts = self.resolve_triple_key_parts(ctx, &buf, template, graphs, held)?;
        let cid = if let Some(&existing) = self.triple_by_parts.get(&parts) {
            existing
        } else {
            let cid = ConstructId::from_id(id);
            graph_map_room(
                ctx,
                held,
                &mut self.triple_by_parts,
                &mut self.triple_parts_storage,
            )?;
            self.triple_by_parts.insert(parts, cid);
            cid
        };
        graph_map_room(
            ctx,
            held,
            &mut self.local_triple_cache,
            &mut self.local_triple_storage,
        )?;
        self.local_triple_cache.insert(id.payload(), cid);
        Ok(cid)
    }

    fn resolve_triple_key_parts<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        key: &[u8],
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        held: &mut B,
    ) -> Result<[ConstructId; 3]> {
        ctx.check()?;
        let children = parse_triple_key_children(key)?;
        let mut out = [ConstructId::DEFAULT_GRAPH; 3];
        for (slot, child) in out.iter_mut().zip(children) {
            *slot = self.resolve_encoded_child_key(ctx, child, template, graphs, held)?;
        }
        Ok(out)
    }

    fn resolve_encoded_child_key<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        key: &[u8],
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        held: &mut B,
    ) -> Result<ConstructId> {
        ctx.check()?;
        stacker::maybe_grow(
            exec::PLAN_RED_ZONE,
            exec::PLAN_STACK_SEGMENT,
            || match key.first() {
                Some(b'_') => {
                    if key.len() != 9 {
                        return Err(Error::Corrupt(
                            "invalid blank node key in triple term".into(),
                        ));
                    }
                    let mut raw = [0u8; 8];
                    raw.copy_from_slice(&key[1..9]);
                    Ok(ConstructId::from_id(Id::bnode(u64::from_be_bytes(raw))))
                }
                Some(b'(') => {
                    if let Some(snap_id) = ctx.snap.lookup_key_controlled(
                        key,
                        |_, _| Ok(()),
                        |_| Ok(()),
                        || ctx.check(),
                    )? {
                        return Ok(ConstructId::from_id(snap_id));
                    }
                    let parts = self.resolve_triple_key_parts(ctx, key, template, graphs, held)?;
                    self.intern_triple_parts(ctx, parts, template, graphs, held)
                }
                Some(b'"') => {
                    if let Some(crate::id::TextKey::Typed(lex, dt)) = crate::id::TextKey::parse(key)
                    {
                        let scratch_bytes = inline_datatype_scratch_bytes(dt);
                        let _scratch = if scratch_bytes > 0 {
                            Some(ctx.charge(scratch_bytes as u64)?)
                        } else {
                            None
                        };
                        if let Some(inline) = crate::id::inline_literal(lex, dt) {
                            return Ok(ConstructId::from_id(canonical_inline_id(inline)));
                        }
                    }
                    if let Some(snap_id) = ctx.snap.lookup_key_controlled(
                        key,
                        |_, _| Ok(()),
                        |_| Ok(()),
                        || ctx.check(),
                    )? {
                        return Ok(ConstructId::from_id(snap_id));
                    }
                    if let Some(cid) = self.find_const_by_key(ctx, key, template, graphs)? {
                        return Ok(cid);
                    }
                    if let Some(cid) = self.find_extra_by_key(ctx, key)? {
                        return Ok(cid);
                    }
                    if let Some(local_id) = self.find_local_var_by_key(ctx, key)? {
                        return Ok(ConstructId::from_id(local_id));
                    }
                    self.intern_extra_key(ctx, key, held)
                }
                Some(b'<') => {
                    if let Some(snap_id) = ctx.snap.lookup_key_controlled(
                        key,
                        |_, _| Ok(()),
                        |_| Ok(()),
                        || ctx.check(),
                    )? {
                        return Ok(ConstructId::from_id(snap_id));
                    }
                    if let Some(cid) = self.find_const_by_key(ctx, key, template, graphs)? {
                        return Ok(cid);
                    }
                    if let Some(cid) = self.find_extra_by_key(ctx, key)? {
                        return Ok(cid);
                    }
                    if let Some(local_id) = self.find_local_var_by_key(ctx, key)? {
                        return Ok(ConstructId::from_id(local_id));
                    }
                    self.intern_extra_key(ctx, key, held)
                }
                _ => Err(Error::Corrupt("invalid child key in triple term".into())),
            },
        )
    }

    fn cid_can_exist_in_snap(&self, cid: ConstructId) -> bool {
        if let Some(id) = cid.as_id() {
            return match id.tag() {
                crate::id::Tag::Undef | crate::id::Tag::Special => false,
                crate::id::Tag::BNode => (id.payload() & Id::LOCAL_BNODE_BIT) == 0,
                _ => true,
            };
        }
        if cid.tag_kind() == ConstructId::TAG_SYNTH_TRIPLE {
            let parts = self.synth_parts[cid.index()];
            return parts.iter().all(|&p| self.cid_can_exist_in_snap(p));
        }
        true
    }

    fn measure_cid_encoded_key(
        &self,
        ctx: &Ctx,
        cid: ConstructId,
        lens: &mut Vec<usize>,
        scratch: &mut &ctx::Charge<'_>,
    ) -> Result<Option<usize>> {
        ctx.check()?;
        stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
            if let Some(id) = cid.as_id() {
                return Ok(match id.tag() {
                    crate::id::Tag::BNode => Some(9),
                    crate::id::Tag::Vocab | crate::id::Tag::Delta | crate::id::Tag::Local => {
                        ctx.with_controlled_key(id, |k| Ok(k.len()))?
                    }
                    crate::id::Tag::Undef | crate::id::Tag::Special => None,
                    _ => {
                        // Scope inline leaf decode credit strictly to this leaf's lifetime.
                        let _leaf =
                            ctx.charge(crate::id::inline_decode_peak_bytes(id.tag()) as u64)?;
                        let Some(lit) = crate::id::inline_to_literal(id) else {
                            return Ok(None);
                        };
                        let len = crate::id::term_key_len(oxrdf::TermRef::Literal(lit.as_ref()))
                            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                        Some(len)
                    }
                });
            }
            match cid.tag_kind() {
                ConstructId::TAG_TEMPLATE_CONST => Ok(Some(self.consts[cid.index()].key_len)),
                ConstructId::TAG_EXTRA_KEY => Ok(Some(self.extra_keys[cid.index()].len())),
                ConstructId::TAG_SYNTH_TRIPLE => {
                    let parts = self.synth_parts[cid.index()];
                    let base = lens.len();
                    for _ in 0..3 {
                        graph_vec_room(ctx, scratch, lens)?;
                        lens.push(0);
                    }
                    let mut total = 1usize;
                    for (offset, p) in parts.into_iter().enumerate() {
                        let Some(len) = self.measure_cid_encoded_key(ctx, p, lens, scratch)? else {
                            return Ok(None);
                        };
                        lens[base + offset] = len;
                        total = total
                            .checked_add(varint_len(len))
                            .and_then(|n| n.checked_add(len))
                            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                    }
                    Ok(Some(total))
                }
                _ => Ok(None),
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn write_cid_encoded_key(
        &self,
        ctx: &Ctx,
        cid: ConstructId,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        lens: &[usize],
        cursor: &mut usize,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        ctx.check()?;
        stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
            if let Some(id) = cid.as_id() {
                return match id.tag() {
                    crate::id::Tag::BNode => {
                        out.push(b'_');
                        out.extend_from_slice(&id.payload().to_be_bytes());
                        Ok(true)
                    }
                    crate::id::Tag::Vocab | crate::id::Tag::Delta | crate::id::Tag::Local => {
                        let written = ctx.with_controlled_key(id, |bytes| {
                            out.extend_from_slice(bytes);
                            Ok(())
                        })?;
                        Ok(written.is_some())
                    }
                    crate::id::Tag::Undef | crate::id::Tag::Special => Ok(false),
                    _ => {
                        // Scope inline leaf decode credit strictly to this leaf's lifetime.
                        let _leaf =
                            ctx.charge(crate::id::inline_decode_peak_bytes(id.tag()) as u64)?;
                        let Some(lit) = crate::id::inline_to_literal(id) else {
                            return Ok(false);
                        };
                        crate::id::write_literal_ref_key(lit.as_ref(), out);
                        Ok(true)
                    }
                };
            }
            match cid.tag_kind() {
                ConstructId::TAG_TEMPLATE_CONST => {
                    let loc = self.consts[cid.index()].loc;
                    match resolve_const_term(loc, &self.const_paths, template, graphs)? {
                        ConstTerm::Iri(n) => {
                            out.push(b'<');
                            out.extend_from_slice(n.as_str().as_bytes());
                        }
                        ConstTerm::Lit(l) => crate::id::write_literal_ref_key(l.as_ref(), out),
                    }
                    Ok(true)
                }
                ConstructId::TAG_EXTRA_KEY => {
                    out.extend_from_slice(&self.extra_keys[cid.index()]);
                    Ok(true)
                }
                ConstructId::TAG_SYNTH_TRIPLE => {
                    let parts = self.synth_parts[cid.index()];
                    let base = *cursor;
                    *cursor += 3;
                    out.push(b'(');
                    for (offset, p) in parts.into_iter().enumerate() {
                        let len = lens[base + offset];
                        crate::vocab::write_varint(out, len as u64);
                        if !self
                            .write_cid_encoded_key(ctx, p, template, graphs, lens, cursor, out)?
                        {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                _ => Ok(false),
            }
        })
    }

    fn lookup_triple_parts_in_snap(
        &self,
        ctx: &Ctx,
        parts: [ConstructId; 3],
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
    ) -> Result<Option<Id>> {
        ctx.check()?;
        if (ctx.snap.generation.vocab.is_empty() && ctx.snap.dvocab_len == 0)
            || !parts.iter().all(|&c| self.cid_can_exist_in_snap(c))
        {
            return Ok(None);
        }
        let scratch = ctx.charge(0)?;
        let mut scratch_sink = &scratch;
        let mut lens: Vec<usize> = Vec::new();
        let mut part_lens = [0usize; 3];
        let mut total = 1usize;
        for (slot, &part) in part_lens.iter_mut().zip(&parts) {
            let Some(len) =
                self.measure_cid_encoded_key(ctx, part, &mut lens, &mut scratch_sink)?
            else {
                return Ok(None);
            };
            *slot = len;
            total = total
                .checked_add(varint_len(len))
                .and_then(|n| n.checked_add(len))
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        }
        let total_bytes = u64::try_from(total).map_err(|_| ctx.memory_exceeded(u64::MAX))?;
        scratch.add(total_bytes)?;
        let mut key = Vec::new();
        key.try_reserve_exact(total)
            .map_err(|_| ctx.memory_exceeded(total_bytes))?;
        key.push(b'(');
        let mut cursor = 0usize;
        for (&part, &len) in parts.iter().zip(&part_lens) {
            crate::vocab::write_varint(&mut key, len as u64);
            if !self.write_cid_encoded_key(
                ctx,
                part,
                template,
                graphs,
                &lens,
                &mut cursor,
                &mut key,
            )? {
                return Ok(None);
            }
        }
        debug_assert_eq!(cursor, lens.len());
        debug_assert_eq!(key.len(), total);
        drop(lens);
        ctx.snap
            .lookup_key_controlled(&key, |_, _| Ok(()), |_| Ok(()), || ctx.check())
    }

    fn intern_triple_parts<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        parts: [ConstructId; 3],
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        held: &mut B,
    ) -> Result<ConstructId> {
        if let Some(&cid) = self.triple_by_parts.get(&parts) {
            return Ok(cid);
        }
        let cid = if let Some(snap_id) =
            self.lookup_triple_parts_in_snap(ctx, parts, template, graphs)?
        {
            ConstructId::from_id(snap_id)
        } else {
            let idx = u32::try_from(self.synth_parts.len())
                .map_err(|_| Error::invalid("construct synthetic triple table overflow"))?;
            graph_vec_room(ctx, held, &mut self.synth_parts)?;
            self.synth_parts.push(parts);
            ConstructId::synth_triple(idx)
        };
        graph_map_room(
            ctx,
            held,
            &mut self.triple_by_parts,
            &mut self.triple_parts_storage,
        )?;
        self.triple_by_parts.insert(parts, cid);
        Ok(cid)
    }

    fn resolve_row_blank(
        &mut self,
        ctx: &Ctx,
        bidx: u32,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        mint: Option<&BlankMint<'_>>,
    ) -> Result<ConstructId> {
        let slot = &mut self.row_bnodes[bidx as usize];
        if let Some(id) = *slot {
            return Ok(ConstructId::from_id(id));
        }
        let id = match mint {
            Some(f) => {
                let label = resolve_blank_label(
                    self.blank_locs[bidx as usize],
                    &self.const_paths,
                    template,
                    graphs,
                )?;
                f(label)?
            }
            None => ctx.fresh_bnode(),
        };
        *slot = Some(id);
        Ok(ConstructId::from_id(id))
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_triple_cids<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        t: &Table,
        row: usize,
        tp: CompiledTriple,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        mint: Option<&BlankMint<'_>>,
        held: &mut B,
    ) -> Result<Option<[ConstructId; 3]>> {
        ctx.check()?;
        let p_cid = match tp.predicate {
            CompiledPred::Invalid => return Ok(None),
            CompiledPred::Const(cid) => cid,
            CompiledPred::Var(col) => {
                let id = t.cols[col][row];
                if id.is_undef() || ctx.kind(id) != ctx::TermKind::Iri {
                    return Ok(None);
                }
                self.normalize_var_id(ctx, id, template, graphs, held)?
            }
        };
        let Some(s_cid) =
            self.resolve_term_cid(ctx, t, row, tp.subject, true, template, graphs, mint, held)?
        else {
            return Ok(None);
        };
        let Some(o_cid) =
            self.resolve_term_cid(ctx, t, row, tp.object, false, template, graphs, mint, held)?
        else {
            return Ok(None);
        };
        Ok(Some([s_cid, p_cid, o_cid]))
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_term_cid<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        t: &Table,
        row: usize,
        term: CompiledTerm,
        subject_only: bool,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        mint: Option<&BlankMint<'_>>,
        held: &mut B,
    ) -> Result<Option<ConstructId>> {
        ctx.check()?;
        match term {
            CompiledTerm::Invalid => Ok(None),
            CompiledTerm::Const(cid) => Ok(Some(cid)),
            CompiledTerm::Var(col) => {
                let id = t.cols[col][row];
                if id.is_undef() || id.tag() == crate::id::Tag::Special {
                    return Ok(None);
                }
                if subject_only
                    && !matches!(ctx.kind(id), ctx::TermKind::Iri | ctx::TermKind::BNode)
                {
                    return Ok(None);
                }
                Ok(Some(
                    self.normalize_var_id(ctx, id, template, graphs, held)?,
                ))
            }
            CompiledTerm::Blank(bidx) => Ok(Some(
                self.resolve_row_blank(ctx, bidx, template, graphs, mint)?,
            )),
            CompiledTerm::Triple(tidx) => {
                if subject_only {
                    return Ok(None);
                }
                let inner = self.nested_triples[tidx as usize];
                stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
                    let Some(parts) =
                        self.resolve_triple_cids(ctx, t, row, inner, template, graphs, mint, held)?
                    else {
                        return Ok(None);
                    };
                    Ok(Some(
                        self.intern_triple_parts(ctx, parts, template, graphs, held)?,
                    ))
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_graph_cid<B: BudgetSink>(
        &mut self,
        ctx: &Ctx,
        t: &Table,
        row: usize,
        name: CompiledTerm,
        template: &[TriplePattern],
        graphs: &[GraphTemplate],
        mint: Option<&BlankMint<'_>>,
        held: &mut B,
    ) -> Result<Option<ConstructId>> {
        ctx.check()?;
        match name {
            CompiledTerm::Invalid | CompiledTerm::Triple(_) => Ok(None),
            CompiledTerm::Const(cid) => Ok(Some(cid)),
            CompiledTerm::Blank(bidx) => Ok(Some(
                self.resolve_row_blank(ctx, bidx, template, graphs, mint)?,
            )),
            CompiledTerm::Var(col) => {
                let id = t.cols[col][row];
                if id.is_undef() || id.tag() == crate::id::Tag::Special {
                    return Ok(None);
                }
                match ctx.kind(id) {
                    ctx::TermKind::Iri => {
                        if self.is_default_graph_iri(ctx, id) {
                            Ok(Some(ConstructId::DEFAULT_GRAPH))
                        } else {
                            Ok(Some(
                                self.normalize_var_id(ctx, id, template, graphs, held)?,
                            ))
                        }
                    }
                    ctx::TermKind::BNode => Ok(Some(ConstructId::from_id(id))),
                    _ => Ok(None),
                }
            }
        }
    }
}

fn is_graph_name_valid(ctx: &Ctx, t: &Table, row: usize, name: CompiledTerm) -> Result<bool> {
    ctx.check()?;
    Ok(match name {
        CompiledTerm::Invalid | CompiledTerm::Triple(_) => false,
        CompiledTerm::Const(_) | CompiledTerm::Blank(_) => true,
        CompiledTerm::Var(col) => {
            let id = t.cols[col][row];
            !id.is_undef()
                && id.tag() != crate::id::Tag::Special
                && matches!(ctx.kind(id), ctx::TermKind::Iri | ctx::TermKind::BNode)
        }
    })
}

fn is_triple_valid(
    ctx: &Ctx,
    t: &Table,
    row: usize,
    tp: CompiledTriple,
    nested: &[CompiledTriple],
) -> Result<bool> {
    ctx.check()?;
    let pred_ok = match tp.predicate {
        CompiledPred::Invalid => false,
        CompiledPred::Const(_) => true,
        CompiledPred::Var(col) => {
            let id = t.cols[col][row];
            !id.is_undef() && ctx.kind(id) == ctx::TermKind::Iri
        }
    };
    if !pred_ok {
        return Ok(false);
    }
    if !is_term_valid(ctx, t, row, tp.subject, true, nested)? {
        return Ok(false);
    }
    is_term_valid(ctx, t, row, tp.object, false, nested)
}

fn is_term_valid(
    ctx: &Ctx,
    t: &Table,
    row: usize,
    term: CompiledTerm,
    subject_only: bool,
    nested: &[CompiledTriple],
) -> Result<bool> {
    ctx.check()?;
    match term {
        CompiledTerm::Invalid => Ok(false),
        CompiledTerm::Const(_) | CompiledTerm::Blank(_) => Ok(true),
        CompiledTerm::Var(col) => {
            let id = t.cols[col][row];
            if id.is_undef() || id.tag() == crate::id::Tag::Special {
                return Ok(false);
            }
            if subject_only {
                Ok(matches!(
                    ctx.kind(id),
                    ctx::TermKind::Iri | ctx::TermKind::BNode
                ))
            } else {
                Ok(true)
            }
        }
        CompiledTerm::Triple(tidx) => {
            if subject_only {
                return Ok(false);
            }
            stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
                is_triple_valid(ctx, t, row, nested[tidx as usize], nested)
            })
        }
    }
}

#[inline]
fn try_raw_term_cid(t: &Table, row: usize, term: CompiledTerm) -> Option<ConstructId> {
    match term {
        CompiledTerm::Const(cid) => Some(cid),
        CompiledTerm::Var(col) => Some(ConstructId::from_id(t.cols[col][row])),
        _ => None,
    }
}

#[inline]
fn try_raw_quad_key(
    t: &Table,
    row: usize,
    g_raw: ConstructId,
    tp: CompiledTriple,
) -> Option<ConstructQuadKey> {
    let p = match tp.predicate {
        CompiledPred::Const(cid) => cid,
        CompiledPred::Var(col) => ConstructId::from_id(t.cols[col][row]),
        CompiledPred::Invalid => return None,
    };
    let s = try_raw_term_cid(t, row, tp.subject)?;
    let o = try_raw_term_cid(t, row, tp.object)?;
    Some([g_raw, s, p, o])
}

fn const_terms_equal_checked(ctx: &Ctx, a: ConstTerm<'_>, b: ConstTerm<'_>) -> Result<bool> {
    match (a, b) {
        (ConstTerm::Iri(x), ConstTerm::Iri(y)) => {
            bytes_eq_checked(ctx, x.as_str().as_bytes(), y.as_str().as_bytes())
        }
        (ConstTerm::Lit(x), ConstTerm::Lit(y)) => {
            if x.direction() != y.direction() {
                return Ok(false);
            }
            if !bytes_eq_checked(
                ctx,
                x.datatype().as_str().as_bytes(),
                y.datatype().as_str().as_bytes(),
            )? {
                return Ok(false);
            }
            match (x.language(), y.language()) {
                (Some(lx), Some(ly)) => {
                    if !bytes_eq_checked(ctx, lx.as_bytes(), ly.as_bytes())? {
                        return Ok(false);
                    }
                }
                (None, None) => {}
                _ => return Ok(false),
            }
            bytes_eq_checked(ctx, x.value().as_bytes(), y.value().as_bytes())
        }
        _ => Ok(false),
    }
}

fn inline_datatype_scratch_bytes(dt: &str) -> usize {
    use oxrdf::vocab::xsd;
    if dt == xsd::DOUBLE.as_str() {
        crate::id::INLINE_DOUBLE_DECODE_PEAK_BYTES
    } else if dt == xsd::INTEGER.as_str()
        || dt == xsd::DECIMAL.as_str()
        || dt == xsd::DATE_TIME.as_str()
        || dt == xsd::DATE.as_str()
    {
        crate::id::INLINE_OTHER_DECODE_PEAK_BYTES
    } else {
        0
    }
}

fn resolve_var_col(ctx: &Ctx, map: &[Option<usize>], name: &str) -> Option<usize> {
    let var = { ctx.var_names.read().iter().position(|v| v == name) };
    var.and_then(|v| map.get(v).copied().flatten())
}

fn parse_triple_key_children(key: &[u8]) -> Result<[&[u8]; 3]> {
    let malformed = || Error::Corrupt("invalid vocabulary triple-term key".into());
    if key.first() != Some(&b'(') {
        return Err(malformed());
    }
    let mut pos = 1usize;
    let mut parts: [&[u8]; 3] = [&[], &[], &[]];
    for part in &mut parts {
        let mut len = 0u64;
        let mut shift = 0u32;
        loop {
            let next = *key.get(pos).ok_or_else(malformed)?;
            pos += 1;
            if shift == 63 && next > 1 {
                return Err(malformed());
            }
            len |= u64::from(next & 0x7f) << shift;
            if next & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        let len = usize::try_from(len).map_err(|_| malformed())?;
        let end = pos.checked_add(len).ok_or_else(malformed)?;
        *part = key.get(pos..end).ok_or_else(malformed)?;
        pos = end;
    }
    if pos != key.len() {
        return Err(malformed());
    }
    Ok(parts)
}

fn varint_len(mut n: usize) -> usize {
    let mut len = 1;
    while n >= 128 {
        len += 1;
        n >>= 7;
    }
    len
}

pub(in crate::sparql) type BlankMint<'a> = dyn Fn(&str) -> Result<Id> + 'a;

pub(in crate::sparql) type ConstructMaterializer<'a, 'b> =
    dyn FnMut() -> Result<(Quad, Option<ctx::Charge<'a>>)> + 'b;

pub(in crate::sparql) trait ConstructSink<'a, B: BudgetSink> {
    fn contains_key(&self, key: ConstructQuadKey) -> bool;
    fn emit_candidate(
        &mut self,
        dedup_charge: &mut B,
        key: ConstructQuadKey,
        materialize: &mut ConstructMaterializer<'a, '_>,
    ) -> Result<()>;
}

/// Shared eager/cursor CONSTRUCT row instantiation.
///
/// Validates each candidate triple/quad before mutating any alias state, checks a zero-cost
/// raw-ID fast path against already-seen canonical keys, and hands the canonical
/// [`ConstructQuadKey`] to `sink` *before* decoding variable terms or cloning template
/// literals. The sink invokes the supplied `materialize` closure only for unique outputs.
#[allow(clippy::too_many_arguments)]
pub(in crate::sparql) fn construct_row<'a, B: BudgetSink, S: ConstructSink<'a, B>>(
    ctx: &'a Ctx,
    t: &Table,
    map: &[Option<usize>],
    row: usize,
    template: &[TriplePattern],
    graphs: &[GraphTemplate],
    mint: Option<&'a BlankMint<'a>>,
    state: &mut ConstructState,
    dedup_charge: &mut B,
    work: &mut usize,
    sink: &mut S,
) -> Result<()> {
    let mut check = || {
        *work = work.wrapping_add(1);
        ctx.check()
    };
    check()?;
    state.ensure_compiled(ctx, template, graphs, map, dedup_charge)?;
    state.row_bnodes.fill(None);

    let default_count = state.default_triples.len();
    for idx in 0..default_count {
        check()?;
        let tp = state.default_triples[idx];
        if !is_triple_valid(ctx, t, row, tp, &state.nested_triples)? {
            continue;
        }
        if let Some(raw_key) = try_raw_quad_key(t, row, ConstructId::DEFAULT_GRAPH, tp)
            && sink.contains_key(raw_key)
        {
            continue;
        }
        let Some([s_cid, p_cid, o_cid]) =
            state.resolve_triple_cids(ctx, t, row, tp, template, graphs, mint, dedup_charge)?
        else {
            continue;
        };
        let key = [ConstructId::DEFAULT_GRAPH, s_cid, p_cid, o_cid];
        let raw_tp = &template[idx];
        let nested = &state.nested_triples;
        let row_bnodes = &state.row_bnodes;
        sink.emit_candidate(dedup_charge, key, &mut || {
            let held = Some(ctx.charge(0)?);
            let triple = materialize_triple(
                ctx,
                t,
                row,
                tp,
                raw_tp,
                nested,
                row_bnodes,
                held.as_ref().unwrap(),
            )?;
            Ok((triple.in_graph(GraphName::DefaultGraph), held))
        })?;
    }

    let graph_count = state.graphs.len();
    for g_idx in 0..graph_count {
        check()?;
        let g_name = state.graphs[g_idx].name;
        if !is_graph_name_valid(ctx, t, row, g_name)? {
            continue;
        }
        let g_raw = try_raw_term_cid(t, row, g_name);
        let mut resolved_g_cid: Option<ConstructId> = None;
        let name_credit = ctx.charge(0)?;
        let mut decoded_graph_name: Option<GraphName> = None;
        let raw_graph = &graphs[g_idx];
        let triple_count = state.graphs[g_idx].triples.len();
        for t_idx in 0..triple_count {
            check()?;
            let tp = state.graphs[g_idx].triples[t_idx];
            if !is_triple_valid(ctx, t, row, tp, &state.nested_triples)? {
                continue;
            }
            if let Some(g_fast) = resolved_g_cid.or(g_raw)
                && let Some(raw_key) = try_raw_quad_key(t, row, g_fast, tp)
                && sink.contains_key(raw_key)
            {
                continue;
            }
            let g_cid = match resolved_g_cid {
                Some(cid) => cid,
                None => {
                    let Some(cid) = state.resolve_graph_cid(
                        ctx,
                        t,
                        row,
                        g_name,
                        template,
                        graphs,
                        mint,
                        dedup_charge,
                    )?
                    else {
                        break;
                    };
                    resolved_g_cid = Some(cid);
                    cid
                }
            };
            let Some([s_cid, p_cid, o_cid]) =
                state.resolve_triple_cids(ctx, t, row, tp, template, graphs, mint, dedup_charge)?
            else {
                continue;
            };
            let key = [g_cid, s_cid, p_cid, o_cid];
            let raw_tp = &raw_graph.triples[t_idx];
            let nested = &state.nested_triples;
            let row_bnodes = &state.row_bnodes;
            sink.emit_candidate(dedup_charge, key, &mut || {
                let held = Some(ctx.charge(0)?);
                let triple = materialize_triple(
                    ctx,
                    t,
                    row,
                    tp,
                    raw_tp,
                    nested,
                    row_bnodes,
                    held.as_ref().unwrap(),
                )?;
                let graph_name = if g_cid == ConstructId::DEFAULT_GRAPH {
                    GraphName::DefaultGraph
                } else {
                    if decoded_graph_name.is_none() {
                        decoded_graph_name = Some(materialize_graph_name(
                            ctx,
                            t,
                            row,
                            g_name,
                            &raw_graph.name,
                            row_bnodes,
                            &name_credit,
                        )?);
                    }
                    let name = decoded_graph_name
                        .as_ref()
                        .expect("materialized graph name");
                    let bytes = match name {
                        GraphName::NamedNode(n) => n.as_str().len() as u64 + 64,
                        GraphName::BlankNode(b) => b.as_str().len() as u64 + 64,
                        GraphName::DefaultGraph => 0,
                    };
                    held.as_ref().unwrap().add(bytes)?;
                    name.clone()
                };
                Ok((triple.in_graph(graph_name), held))
            })?;
        }
    }
    Ok(())
}

fn graph_allocation(ctx: &Ctx, label: &'static str) -> Result<()> {
    #[cfg(test)]
    {
        use crate::algo::memory::probe;
        probe::at(probe::Point::Allocation(label, 1));
        if probe::fails(label) {
            return Err(Error::invalid("injected construct allocation failure"));
        }
    }
    #[cfg(not(test))]
    let _ = label;
    ctx.check()
}

fn materialize_variable(
    ctx: &Ctx,
    t: &Table,
    col: usize,
    row: usize,
    held: &ctx::Charge<'_>,
) -> Result<Term> {
    let id = t.cols[col][row];
    // Admit the conservative decode bound before decoding, then keep only the
    // decoded term's actual graph bytes. Inline literals use their proven peak bound
    // so retained lexical + datatype bytes never exceed the pre-decode reservation.
    let mut estimate = ctx.decoded_bytes(id)?;
    if id.is_inline() || id.tag() == crate::id::Tag::BNode {
        estimate = estimate.max(crate::id::inline_decode_peak_bytes(id.tag()) as u64);
    }
    held.add(estimate)?;
    graph_allocation(ctx, "construct-decode")?;
    let term = ctx
        .reserved_batch_term(id)?
        .ok_or_else(|| Error::invalid("construct variable vanished during materialization"))?;
    let actual = graph_term_bytes(term.as_ref());
    if actual > estimate {
        held.add(actual - estimate)?;
    } else {
        held.resize(held.bytes() - (estimate - actual))?;
    }
    Ok(term)
}

fn materialize_blank_node(ctx: &Ctx, id: Id, held: &ctx::Charge<'_>) -> Result<oxrdf::BlankNode> {
    let peak = crate::id::INLINE_OTHER_DECODE_PEAK_BYTES as u64;
    held.add(peak)?;
    graph_allocation(ctx, "construct-bnode")?;
    let node = crate::store::bnode_for(id);
    let actual = node.as_str().len() as u64 + 64;
    if actual > peak {
        held.add(actual - peak)?;
    } else {
        held.resize(held.bytes() - (peak - actual))?;
    }
    Ok(node)
}

fn materialize_graph_name(
    ctx: &Ctx,
    t: &Table,
    row: usize,
    compiled: CompiledTerm,
    raw: &TermPattern,
    row_bnodes: &[Option<Id>],
    held: &ctx::Charge<'_>,
) -> Result<GraphName> {
    match (compiled, raw) {
        (CompiledTerm::Var(col), TermPattern::Variable(_)) => {
            match materialize_variable(ctx, t, col, row, held)? {
                Term::NamedNode(n)
                    if n.as_str() == ctx::DEFAULT_GRAPH_IRI
                        || n.as_str() == ctx::DEFAULT_GRAPH_NODE_IRI =>
                {
                    Ok(GraphName::DefaultGraph)
                }
                Term::NamedNode(n) => Ok(GraphName::NamedNode(n)),
                Term::BlankNode(b) => Ok(GraphName::BlankNode(b)),
                _ => Err(Error::invalid("invalid graph name during materialization")),
            }
        }
        (CompiledTerm::Const(_), TermPattern::NamedNode(n)) => {
            held.add(n.as_str().len() as u64 + 64)?;
            Ok(GraphName::NamedNode(n.clone()))
        }
        (CompiledTerm::Blank(bidx), TermPattern::BlankNode(_)) => {
            let id = row_bnodes[bidx as usize].expect("resolved row blank node");
            Ok(GraphName::BlankNode(materialize_blank_node(ctx, id, held)?))
        }
        _ => Err(Error::invalid("graph name pattern mismatch")),
    }
}

#[allow(clippy::too_many_arguments)]
fn materialize_term(
    ctx: &Ctx,
    t: &Table,
    row: usize,
    compiled: CompiledTerm,
    raw: &TermPattern,
    nested: &[CompiledTriple],
    row_bnodes: &[Option<Id>],
    held: &ctx::Charge<'_>,
) -> Result<Term> {
    ctx.check()?;
    stacker::maybe_grow(exec::PLAN_RED_ZONE, exec::PLAN_STACK_SEGMENT, || {
        match (compiled, raw) {
            (CompiledTerm::Var(col), TermPattern::Variable(_)) => {
                materialize_variable(ctx, t, col, row, held)
            }
            (CompiledTerm::Const(_), TermPattern::NamedNode(n)) => {
                held.add(n.as_str().len() as u64 + 64)?;
                Ok(Term::NamedNode(n.clone()))
            }
            (CompiledTerm::Const(_), TermPattern::Literal(l)) => {
                held.add(
                    (l.value().len() as u64)
                        .checked_add(l.datatype().as_str().len() as u64)
                        .and_then(|n| n.checked_add(l.language().map_or(0, |s| s.len() as u64)))
                        .and_then(|n| n.checked_add(64))
                        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?,
                )?;
                graph_allocation(ctx, "construct-literal")?;
                Ok(Term::Literal(l.clone()))
            }
            (CompiledTerm::Blank(bidx), TermPattern::BlankNode(_)) => {
                let id = row_bnodes[bidx as usize].expect("resolved row blank node");
                Ok(Term::BlankNode(materialize_blank_node(ctx, id, held)?))
            }
            (CompiledTerm::Triple(tidx), TermPattern::Triple(inner_raw)) => {
                let value = materialize_triple(
                    ctx,
                    t,
                    row,
                    nested[tidx as usize],
                    inner_raw,
                    nested,
                    row_bnodes,
                    held,
                )?;
                held.add(std::mem::size_of::<Triple>() as u64 + 64)?;
                Ok(Term::Triple(Box::new(value)))
            }
            _ => Err(Error::invalid("construct term pattern mismatch")),
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn materialize_triple(
    ctx: &Ctx,
    t: &Table,
    row: usize,
    compiled: CompiledTriple,
    raw: &TriplePattern,
    nested: &[CompiledTriple],
    row_bnodes: &[Option<Id>],
    held: &ctx::Charge<'_>,
) -> Result<Triple> {
    let s = materialize_term(
        ctx,
        t,
        row,
        compiled.subject,
        &raw.subject,
        nested,
        row_bnodes,
        held,
    )?;
    let p = match (compiled.predicate, &raw.predicate) {
        (CompiledPred::Const(_), NamedNodePattern::NamedNode(n)) => {
            held.add(n.as_str().len() as u64 + 64)?;
            n.clone()
        }
        (CompiledPred::Var(col), NamedNodePattern::Variable(_)) => {
            match materialize_variable(ctx, t, col, row, held)? {
                Term::NamedNode(n) => n,
                _ => return Err(Error::invalid("non-IRI predicate during materialization")),
            }
        }
        _ => return Err(Error::invalid("construct predicate pattern mismatch")),
    };
    let o = materialize_term(
        ctx,
        t,
        row,
        compiled.object,
        &raw.object,
        nested,
        row_bnodes,
        held,
    )?;
    let subject = match s {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        _ => return Err(Error::invalid("invalid subject during materialization")),
    };
    Ok(Triple::new(subject, p, o))
}

fn graph_quad_bytes(q: &Quad) -> u64 {
    graph_term_bytes(q.subject.as_ref().into())
        .saturating_add(graph_term_bytes(q.predicate.as_ref().into()))
        .saturating_add(graph_term_bytes(q.object.as_ref()))
        .saturating_add(match &q.graph_name {
            GraphName::NamedNode(n) => 64 + n.as_str().len() as u64,
            GraphName::BlankNode(b) => 64 + b.as_str().len() as u64,
            GraphName::DefaultGraph => 0,
        })
}

/// Conservative retained term estimate, using borrowed terms without cloning.
fn graph_term_bytes(mut t: oxrdf::TermRef<'_>) -> u64 {
    use oxrdf::TermRef;
    let mut bytes = 0u64;
    loop {
        let payload = match t {
            TermRef::NamedNode(n) => n.as_str().len() as u64,
            TermRef::BlankNode(b) => b.as_str().len() as u64,
            TermRef::Literal(l) => (l.value().len() as u64)
                .saturating_add(l.datatype().as_str().len() as u64)
                .saturating_add(l.language().map_or(0, |s| s.len() as u64)),
            TermRef::Triple(triple) => {
                let subject = match &triple.subject {
                    NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                    NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
                };
                bytes = bytes
                    .saturating_add(192)
                    .saturating_add(subject as u64)
                    .saturating_add(triple.predicate.as_str().len() as u64);
                t = triple.object.as_ref();
                continue;
            }
        };
        return bytes.saturating_add(64).saturating_add(payload);
    }
}

fn graph_triple_bytes(t: &Triple) -> u64 {
    graph_term_bytes(t.subject.as_ref().into())
        .saturating_add(graph_term_bytes(t.predicate.as_ref().into()))
        .saturating_add(graph_term_bytes(t.object.as_ref()))
}

#[cfg(test)]
mod access_tests;
#[cfg(test)]
mod callback_guard_tests;
#[cfg(test)]
mod charset_answer_tests;
#[cfg(test)]
mod charsets_tests;
#[cfg(test)]
mod costcal_tests;
#[cfg(test)]
mod depth_tests;
#[cfg(test)]
mod exists_tests;
#[cfg(test)]
mod exprcache_tests;
#[cfg(test)]
mod graph_group_tests;
#[cfg(test)]
mod group_tests;
#[cfg(test)]
mod halfjoin_distinct_tests;
#[cfg(test)]
mod indexjoin_tests;
#[cfg(test)]
mod join_tests;
#[cfg(test)]
mod joinorder_tests;
#[cfg(test)]
mod keyprobe_tests;
#[cfg(test)]
mod keyset_count_tests;
#[cfg(test)]
mod opt_tests;
#[cfg(test)]
mod page_ownership_tests;
#[cfg(test)]
mod pattern_tests;
#[cfg(test)]
mod plan_fidelity_tests;
#[cfg(test)]
mod plan_refs_tests;
#[cfg(test)]
mod sample_tests;
#[cfg(test)]
mod stats_tests;
#[cfg(test)]
mod strfilter_tests;
#[cfg(test)]
mod strict_decode_tests;
#[cfg(test)]
mod strict_decode_w2_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod paid_final_table_tests {
    use super::*;
    use crate::store::{Store, StoreOptions};

    #[test]
    fn prepared_select_retains_actual_fast_table_credit_after_return() {
        let store = Store::in_memory(StoreOptions::default());
        let pool = pool::QueryPool::new(1 << 20);
        let grant = Arc::new(pool.empty_grant());
        query_memory::LEDGER_OPS.with(|n| n.set(0));
        let result = query(
            store.snapshot(),
            "SELECT ?value WHERE { VALUES ?value { UNDEF } }",
            &QueryOptions {
                no_cache: true,
                grant: Some(grant.clone()),
                max_memory_bytes: Some(1 << 16),
                ..Default::default()
            },
        )
        .unwrap();
        let bytes = algosvc::table_capacity(result.test_table()).unwrap();
        assert_eq!(result.test_table().cols, [vec![Id::UNDEF]]);
        assert!(
            result.test_context().live_bytes() >= bytes,
            "returned SELECT must retain actual table credit"
        );
        query_memory::LEDGER_OPS.with(|n| {
            assert_eq!(
                n.get(),
                0,
                "ordinary prepared output stays on its fast account"
            )
        });
        let owner = Arc::downgrade(result.test_context());
        drop(store);
        assert!(owner.upgrade().is_some());
        assert!(grant.used() >= bytes);
        drop(result);
        assert!(owner.upgrade().is_none());
        assert_eq!(grant.used(), 0);
    }
}

#[cfg(test)]
pub(crate) mod checked_source_tests;

#[cfg(test)]
mod result_backing_tests {
    use super::*;
    use crate::algo::memory::probe;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn context(limit: u64) -> Arc<Ctx> {
        let store = crate::store::Store::in_memory(Default::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = limit;
        Arc::new(ctx)
    }
    fn parts(ctx: Arc<Ctx>) -> ResultParts {
        ResultParts {
            kind: QueryKind::Ask,
            variables: None,
            table: Table::default(),
            boolean: true,
            triples: Vec::new(),
            quads: Vec::new(),
            named_graphs: false,
            plan: PlanInfo::default(),
            timing: Timing::default(),
            mem_peak_bytes: 0,
            rows_produced: 0,
            describe_truncated: false,
            ctx,
            _table_credit: None,
            _graph_credit: None,
        }
    }

    #[test]
    fn immutable_result_header_admits_before_allocation_and_clones_keep_fast_credit() {
        let ctx = context(u64::MAX);
        let bytes = cursor::arc_backing_bytes::<ResultBacking>(&ctx).unwrap();
        drop(ctx);
        for exact in [false, true] {
            let ctx = context(bytes - u64::from(!exact));
            let allocations = Arc::new(AtomicUsize::new(0));
            let observed = allocations.clone();
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Allocation("query-result-backing", 1) = point {
                        observed.fetch_add(1, Ordering::Relaxed);
                    }
                },
                None,
            );
            query_memory::LEDGER_OPS.with(|counter| counter.set(0));
            let result = parts(ctx.clone()).freeze();
            drop(hook);
            assert_eq!(query_memory::LEDGER_OPS.with(|counter| counter.get()), 0);
            if exact {
                let result = result.unwrap();
                assert_eq!(allocations.load(Ordering::Relaxed), 1);
                assert_eq!(ctx.live_bytes(), bytes);
                let clone = result.clone();
                assert!(Arc::ptr_eq(&result.inner, &clone.inner));
                drop(result);
                assert_eq!(ctx.live_bytes(), bytes);
                assert!(clone.boolean && clone.variables().is_empty());
                drop(clone);
            } else {
                assert!(
                    matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory)
                );
                assert_eq!(allocations.load(Ordering::Relaxed), 0);
            }
            assert_eq!(ctx.live_bytes(), 0);
        }
    }

    #[test]
    fn freezing_a_result_makes_one_check() {
        let ctx = context(u64::MAX);
        let before = ctx::CHECKS.with(|n| n.get());
        let result = parts(ctx.clone()).freeze().unwrap();
        assert_eq!(ctx::CHECKS.with(|n| n.get()) - before, 1);
        drop(result);
    }

    #[test]
    fn immutable_result_header_allocation_failure_and_late_cancel_publish_nothing() {
        for cancelled in [false, true] {
            let ctx = context(4096);
            let flag = ctx.cancel.clone();
            let hook = probe::install(
                move |point| {
                    if cancelled && let probe::Point::Allocation("query-result-backing", 1) = point
                    {
                        flag.store(true, Ordering::Relaxed);
                    }
                },
                (!cancelled).then_some("query-result-backing"),
            );
            let result = parts(ctx.clone()).freeze();
            drop(hook);
            if cancelled {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert!(matches!(result, Err(Error::Invalid(_))));
            }
            assert_eq!(ctx.live_bytes(), 0);
        }

        // A whole query that fails here has emitted no rows, in either mode.
        let store = crate::store::Store::in_memory(Default::default());
        for text in [
            "SELECT * WHERE { VALUES ?x { 1 2 } }",
            "ASK { VALUES ?x { 1 2 } }",
            "CONSTRUCT { <urn:s> <urn:p> ?x } WHERE { VALUES ?x { 1 2 } }",
        ] {
            for mode in [ExecutionMode::Eager, ExecutionMode::Streaming] {
                for cancelled in [false, true] {
                    let telemetry = Arc::new(QueryTelemetry::new());
                    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let opts = QueryOptions {
                        cancel: Some(flag.clone()),
                        telemetry: Some(telemetry.clone()),
                        no_cache: true,
                        ..Default::default()
                    };
                    let run = || {
                        query_execution(
                            store.snapshot(),
                            text,
                            &opts,
                            &CursorOptions::default(),
                            mode,
                        )
                        .and_then(QueryExecution::collect)
                    };
                    let observed = flag.clone();
                    let hook = probe::install(
                        move |point| {
                            if cancelled
                                && let probe::Point::Allocation("query-result-backing", 1) = point
                            {
                                observed.store(true, Ordering::Relaxed);
                            }
                        },
                        (!cancelled).then_some("query-result-backing"),
                    );
                    let result = run();
                    drop(hook);
                    if cancelled {
                        assert!(matches!(result, Err(Error::Cancelled)), "{text} {mode:?}");
                    } else {
                        assert!(matches!(result, Err(Error::Invalid(_))), "{text} {mode:?}");
                    }
                    assert_eq!(telemetry.rows_emitted(), 0, "{text} {mode:?}");
                    assert_ne!(telemetry.phase(), QueryPhase::Streaming, "{text} {mode:?}");

                    flag.store(false, Ordering::Relaxed);
                    let rows = if text.starts_with("ASK") { 1 } else { 2 };
                    assert!(run().is_ok(), "{text} {mode:?}");
                    assert_eq!(telemetry.rows_emitted(), rows, "{text} {mode:?}");
                    assert_eq!(telemetry.phase(), QueryPhase::Streaming, "{text} {mode:?}");
                }
            }
        }
    }

    const SMALL_SELECT: &str = "SELECT ?x WHERE { VALUES ?x { 1 } }";

    #[test]
    fn small_eager_queries_share_the_pool_cap_until_the_last_result_drops() {
        let store = crate::store::Store::in_memory(Default::default());
        let cap = 64 << 10;
        let pool = pool::QueryPool::new(cap);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let snapshot = store.snapshot();
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| query(snapshot.clone(), SMALL_SELECT, &opts));
            let second = scope.spawn(|| query(snapshot.clone(), SMALL_SELECT, &opts));
            (first.join().unwrap(), second.join().unwrap())
        });
        let (result, refusal) = match (first, second) {
            (Ok(result), Err(refusal)) | (Err(refusal), Ok(result)) => (result, refusal),
            _ => panic!("one small query must take the pool's only grant"),
        };
        assert!(matches!(refusal, Error::BudgetExceeded(b)
            if b.kind == crate::BudgetKind::ServerMemory && b.limit == cap));
        assert!(matches!(
            &result.inner.variables,
            Some(ResultVariables::Eager(_))
        ));
        assert_eq!(result.variables(), ["x"]);
        assert_eq!(pool.granted(), cap);
        let last = result.clone();
        drop(result);
        assert_eq!(pool.granted(), cap);
        drop(last);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn eager_variable_credit_returns_after_result_cancellation_and_unwind() {
        struct InjectedPanic;
        let store = crate::store::Store::in_memory(Default::default());
        for unwind in [false, true] {
            let pool = pool::QueryPool::new(64 << 10);
            let grant = Arc::new(pool.empty_grant());
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let telemetry = Arc::new(QueryTelemetry::new());
            let opts = QueryOptions {
                grant: Some(grant.clone()),
                cancel: Some(cancel.clone()),
                telemetry: Some(telemetry.clone()),
                ..Default::default()
            };
            let observed_grant = grant.clone();
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Allocation("query-result-backing", 1) = point {
                        assert!(observed_grant.used() > 0);
                        if unwind {
                            std::panic::panic_any(InjectedPanic);
                        }
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
                None,
            );
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                query(store.snapshot(), SMALL_SELECT, &opts)
            }));
            drop(hook);
            if unwind {
                assert!(matches!(outcome, Err(payload) if payload.is::<InjectedPanic>()));
            } else {
                assert!(matches!(outcome.unwrap(), Err(Error::Cancelled)));
            }
            assert_eq!(telemetry.rows_emitted(), 0);
            assert_eq!(grant.used(), 0);
            drop((opts, grant));
            assert_eq!(pool.granted(), 0);
        }
    }

    #[test]
    fn checked_presentation_refuses_shared_result_without_copying_or_partial_reorder() {
        let store = crate::store::Store::in_memory(Default::default());
        let mut result = query(
            store.snapshot(),
            "SELECT ?a ?z WHERE { VALUES (?a ?z) { (1 2) } }",
            &Default::default(),
        )
        .unwrap();
        let clone = result.clone();
        let names = result.variables().to_vec();
        let ctx = result.inner.ctx.clone();
        let before = ctx.live_bytes();
        assert!(matches!(
            select_star_order("SELECT * WHERE { VALUES (?z ?a) { (2 1) } }", &mut result),
            Err(Error::Invalid(_))
        ));
        assert_eq!(result.variables(), names);
        assert_eq!(clone.variables(), names);
        assert_eq!(ctx.live_bytes(), before);
        drop(clone);
        select_star_order("SELECT * WHERE { VALUES (?z ?a) { (2 1) } }", &mut result).unwrap();
        assert_eq!(result.variables(), ["z", "a"]);
        assert_eq!(result.table().get(0, 0).unwrap(), Id::from_i64(2).unwrap());
        assert_eq!(ctx.live_bytes(), before);
        drop(result);
        assert_eq!(ctx.live_bytes(), 0);
    }
}

#[cfg(test)]
mod eager_graph_lifecycle_tests {
    use super::*;
    use crate::store::{Store, StoreOptions};

    fn returned_graph_keeps_its_actual_live_admission(query_text: &str) {
        let store = Store::in_memory(StoreOptions::default());
        let mut write = store.write();
        let subject = write
            .intern(&oxrdf::NamedNode::new_unchecked("urn:s").into())
            .unwrap();
        let predicate = write
            .intern(&oxrdf::NamedNode::new_unchecked("urn:p").into())
            .unwrap();
        let object = write
            .intern(&oxrdf::Literal::new_simple_literal("x".repeat(64 << 10)).into())
            .unwrap();
        write
            .insert([subject, predicate, object, Id::DEFAULT_GRAPH])
            .unwrap();
        write.commit().unwrap();
        let pool = pool::QueryPool::new(16 << 20);
        let result = query(
            store.snapshot(),
            query_text,
            &QueryOptions {
                pool: Some(pool.clone()),
                max_memory_bytes: Some(4 << 20),
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.triples().len(), 1);
        let Term::Literal(value) = &result.triples()[0].object else {
            panic!("stored literal");
        };
        assert_eq!(value.value().len(), 64 << 10);
        let context = result.test_context().clone();
        assert!(
            context.live_bytes() >= 64 << 10,
            "the returned physical64KiB graph must keep its original live credit; observed live={}, pool={}",
            context.live_bytes(),
            pool.granted()
        );
        drop(result);
        assert_eq!(context.live_bytes(), 0);
        drop(context);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn returned_construct_payload_keeps_its_original_live_credit() {
        returned_graph_keeps_its_actual_live_admission(
            "CONSTRUCT { <urn:s> <urn:copy> ?o } WHERE { <urn:s> <urn:p> ?o }",
        );
    }
    #[test]
    fn returned_describe_payload_keeps_its_original_live_credit() {
        returned_graph_keeps_its_actual_live_admission("DESCRIBE <urn:s>");
    }
    #[test]
    fn construct_literal_refuses_before_copy_and_rolls_back_late_failure_or_cancel() {
        use crate::algo::memory::probe;
        use crate::error::BudgetKind;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let text = format!(
            "CONSTRUCT {{ <urn:s> <urn:p> \"{}\" }} WHERE {{}}",
            "x".repeat(64 << 10)
        );
        let Query::Construct { template, .. } = parse_query(&text, None, &[]).unwrap() else {
            unreachable!()
        };
        let store = Store::in_memory(StoreOptions::default());
        let mut context = Ctx::new(store.snapshot());
        context.mem_limit = 16 << 10;
        let context = Arc::new(context);
        let copied = Arc::new(AtomicUsize::new(0));
        let observed = copied.clone();
        let hook = probe::install(
            move |point| {
                if let probe::Point::Allocation("construct-literal", 1) = point {
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            },
            None,
        );
        assert!(
            matches!(construct(&context,&Table::unit(),&template,&[]), Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory)
        );
        drop(hook);
        assert_eq!(copied.load(Ordering::Relaxed), 0);
        assert_eq!(context.live_bytes(), 0);
        for cancel in [false, true] {
            let context = Arc::new(Ctx::new(store.snapshot()));
            let flag = context.cancel.clone();
            let hook = probe::install(
                move |point| {
                    if cancel && let probe::Point::Allocation("construct-literal", 1) = point {
                        flag.store(true, Ordering::Relaxed);
                    }
                },
                (!cancel).then_some("construct-literal"),
            );
            let result = construct(&context, &Table::unit(), &template, &[]);
            drop(hook);
            if cancel {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert!(matches!(result, Err(Error::Invalid(_))));
            }
            assert_eq!(context.live_bytes(), 0);
        }
    }
    #[test]
    fn eager_graph_clones_keep_payload_and_original_fast_owner_until_last_drop() {
        let store = Store::in_memory(StoreOptions::default());
        let pool = pool::QueryPool::new(16 << 20);
        let options = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(4 << 20),
            no_cache: true,
            ..Default::default()
        };
        let text = format!(
            "CONSTRUCT {{ _:b <urn:p> \"{}\" . _:b <urn:q> 1 }} WHERE {{}}",
            "x".repeat(64 << 10)
        );
        query_memory::LEDGER_OPS.with(|n| n.set(0));
        let result = query(store.snapshot(), &text, &options).unwrap();
        assert_eq!(query_memory::LEDGER_OPS.with(|n| n.get()), 0);
        assert_eq!(result.triples().len(), 2);
        assert_eq!(result.triples()[0].subject, result.triples()[1].subject);
        let weak = Arc::downgrade(result.test_context());
        let last = result.clone();
        drop(result);
        assert!(weak.upgrade().unwrap().live_bytes() >= 64 << 10);
        assert_eq!(last.triples().len(), 2);
        drop(last);
        assert!(weak.upgrade().is_none());
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn const_term_key_hash_and_matching_agree_with_vocab_keys() {
        use oxrdf::vocab::xsd;
        use oxrdf::{BaseDirection, Literal, NamedNode};

        let iri = NamedNode::new_unchecked("urn:example:pred/1");
        let simple = Literal::new_simple_literal("hello world");
        let typed = Literal::new_typed_literal("+01", xsd::INTEGER);
        let custom = Literal::new_typed_literal("payload", NamedNode::new_unchecked("urn:dt:x"));
        let lang = Literal::new_language_tagged_literal_unchecked("bonjour", "fr");
        let dir_ltr = Literal::new_directional_language_tagged_literal_unchecked(
            "hello",
            "en",
            BaseDirection::Ltr,
        );
        let dir_rtl = Literal::new_directional_language_tagged_literal_unchecked(
            "مرحبا",
            "ar",
            BaseDirection::Rtl,
        );
        let cases: [(ConstTerm<'_>, Term); 7] = [
            (ConstTerm::Iri(&iri), Term::NamedNode(iri.clone())),
            (ConstTerm::Lit(&simple), Term::Literal(simple.clone())),
            (ConstTerm::Lit(&typed), Term::Literal(typed.clone())),
            (ConstTerm::Lit(&custom), Term::Literal(custom.clone())),
            (ConstTerm::Lit(&lang), Term::Literal(lang.clone())),
            (ConstTerm::Lit(&dir_ltr), Term::Literal(dir_ltr.clone())),
            (ConstTerm::Lit(&dir_rtl), Term::Literal(dir_rtl.clone())),
        ];
        let keys: Vec<Vec<u8>> = cases.iter().map(|(_, t)| crate::id::term_key(t)).collect();
        for (i, (ct, _)) in cases.iter().enumerate() {
            assert_eq!(ct.key_len(), Some(keys[i].len()));
            assert_eq!(ct.key_hash(), fnv1a_bytes(&keys[i]));
            assert!(ct.matches_key(&keys[i]));
            for (j, other_key) in keys.iter().enumerate() {
                assert_eq!(ct.matches_key(other_key), i == j);
            }
        }
    }

    #[test]
    fn construct_inline_literals_above_128_bytes_preserve_original_admission() {
        let store = Store::in_memory(StoreOptions::default());
        let q = r#"
            PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT { <urn:s> <urn:p> ?v }
            WHERE {
                VALUES ?v {
                    "2024-01-01T12:34:56.789+05:30"^^xsd:dateTime
                    "1234567890123456.78"^^xsd:decimal
                    "5e-324"^^xsd:double
                    "2024-01-01T12:34:56.789+05:30"^^xsd:dateTime
                }
            }
        "#;
        let eager = query(store.snapshot(), q, &QueryOptions::default()).unwrap();
        assert_eq!(eager.triples().len(), 3);
        let mut cursor = graph_cursor(
            store.snapshot(),
            q,
            &QueryOptions::default(),
            &CursorOptions::default(),
        )
        .unwrap();
        let mut count = 0;
        while let Some(batch) = cursor.next_batch().unwrap() {
            count += batch.len();
        }
        assert_eq!(count, 3);
    }
}

// Integration fixtures that inspect private output ownership remain unit tests.
#[cfg(test)]
#[path = "../../tests/private/query_aggregates.rs"]
mod fixture_query_aggregates;
#[cfg(test)]
#[path = "../../tests/private/query_pool.rs"]
mod fixture_query_pool;
#[cfg(test)]
mod reach_agg_tests;
