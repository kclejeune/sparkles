//! Query-time reasoning (spec F17): a query derives, from the snapshot it reads, the facts
//! its patterns need, through a reasoner that the options carry.
//!
//! The engine does not depend on the reasoner. [`QueryOptions::reasoning`] holds a
//! [`ReasoningProvider`], which `sparkles-reasoner` implements. Before the query is
//! planned, [`apply`] collects the query's triple patterns, asks the provider which ones
//! rules can give facts for (the intensional ones), orders the patterns of each basic graph
//! pattern so that bound positions come first, and asks for the facts of each intensional
//! pattern with its bound positions as a demand. A pattern whose variable an earlier
//! pattern of its group binds gets the values of that variable as seeds: the earlier
//! patterns are evaluated first, over the snapshot with the facts derived so far.
//!
//! The derived facts are inserted into the default graph of a view of the caller's
//! snapshot, which the query then reads as it reads any snapshot, with every index and
//! join of the planner. The view is not cached by the result cache. EXPLAIN shows a
//! `Reason` node with a `Derive` node per derived pattern above the query's plan.

use super::ctx::Ctx;
use super::plan::{ActiveGraph, Planner};
use super::{QueryOptions, make_ctx};
use super::{cursor, exec::PlanInfo};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::Perm;
use crate::store::Snapshot;
use oxrdf::{Term, Variable};
use rustc_hash::FxHashMap;
use spargebra::algebra::{
    AggregateExpression, Expression, GraphPattern, OrderExpression, PropertyPathExpression,
    QueryDataset,
};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// A position of a pattern as a demand.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DemandTerm {
    /// free: any value
    Var,
    /// a constant of the query
    Const(Term),
    /// bound to the seeds given with the demand (the values an earlier join gave)
    Seeded,
}

/// The facts a pattern asks for: its constants, and the position bound by seeds, if any.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Demand {
    pub s: DemandTerm,
    pub p: DemandTerm,
    pub o: DemandTerm,
}

/// What a provider says about a demand after [`ReasoningSession::prepare`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DemandInfo {
    /// the predicate and the adornment, such as `rdf:type^fbb`
    pub adornment: String,
    /// the rules in the demand's dependency cone
    pub rules: Vec<String>,
    /// the facts a derivation of the demand is estimated to produce, from the dependency
    /// cone and the statistics of the input graphs (spec F17 §4.3)
    pub estimate: f64,
    /// whether a materialization with the same rules holds every fact of the demand: it
    /// does not when a top-level backward rule, which the materializer skips, lies in
    /// the demand's cone
    pub materialized: bool,
    /// whether the demand's table, with its constants alone, is in the cache
    pub cached: bool,
}

/// Whether the materialized inferences can answer a query's patterns under `auto`, for
/// the snapshot a session reads (spec F17 §4.1, §4.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Materialization {
    /// the query derives every intensional pattern and does not read the inferred graph
    /// (`reasoning=demand`)
    #[default]
    NotRead,
    /// fresh at the snapshot's commit, with the query-time profile, rules and inputs, and
    /// readable by the caller: a pattern may read it
    Fresh,
    /// stale, and the dataset's setting allows reading it: patterns read it and the
    /// response says so
    StaleRead { reason: String },
    /// the inferred graph cannot answer, for the reason given, so every intensional
    /// pattern is derived
    Derive { reason: String },
}

/// The C08 distinction behind an allowed F17 StaleRead. The query keeps this
/// independently of the mutable dataset record and the human-readable reason.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadWarning {
    Stale,
    Unknown,
}

/// A materialization whose run inferred nothing, and whether the store knows when the run
/// ended relative to the snapshot that a query reads.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmptyRun {
    /// the run ended at or before the snapshot's commit
    Placed,
    /// the run has no position among this store's commits
    Unplaced,
}

/// A materialized fast-path decision, including the warning from this read.
#[doc(hidden)]
#[derive(Clone)]
pub struct MaterializedRead {
    pub decision: Materialization,
    pub warnings: Vec<String>,
    pub warning: Option<ReadWarning>,
    /// set when the run that wrote the materialization inferred nothing
    pub empty_run: Option<EmptyRun>,
    /// the profile that automatic selection resolved to, when the provider selects one
    pub profile: Option<String>,
}

/// A term that a derivation made and the store does not have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalTerm {
    /// a vocabulary key (an IRI or a literal)
    Key(Vec<u8>),
    /// a blank node
    BNode,
}

/// A shared, store-stable cached demand overlay with an opaque hold handle that keeps
/// the cache entry pinned while any query snapshot references its shared B+ tree nodes.
#[derive(Clone)]
pub struct SharedTable {
    pub overlay: Arc<crate::store::SharedOverlay>,
    pub hold: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl std::fmt::Debug for SharedTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedTable")
            .field("overlay", &self.overlay)
            .field("has_hold", &self.hold.is_some())
            .finish()
    }
}

/// The facts one call of [`ReasoningSession::derive`] added.
#[derive(Clone, Debug, Default)]
pub struct Derived {
    /// subject, predicate and object; an id tagged [`Tag::Local`] names a term of
    /// `locals` (here or in an earlier call of the same session)
    pub facts: Vec<[u64; 3]>,
    /// store-stable cached demand overlays shared read-only with the table cache
    pub shared: Vec<SharedTable>,
    /// the local terms first used by these facts
    pub locals: Vec<(u64, LocalTerm)>,
    /// none of the facts is in the snapshot's default graph, so the view needs no probe
    pub absent_from_default: bool,
}

/// What a session did for one demand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DemandReport {
    /// the derived facts that match the demand
    pub derived: u64,
    /// whether its table came from the cache
    pub cached: bool,
    /// the seeds it was derived with
    pub seeds: u64,
    /// whether it was derived at all
    pub used: bool,
}

/// What a session did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// derived facts of the query, without the magic facts
    pub derived: u64,
    /// tables the query used, and how many came from the cache
    pub tables: u64,
    pub cached: u64,
    pub demands: Vec<DemandReport>,
    pub warnings: Vec<String>,
}

/// Everything a session needs to know about the query that starts it.
pub struct SessionRequest {
    /// the caller's view of the data
    pub snap: Arc<Snapshot>,
    /// the caller's bound graph access (`None`: every graph)
    pub readable: Option<Arc<crate::access::GraphAccess>>,
    /// fails with [`Error::Timeout`] or [`Error::Cancelled`] when the query must stop
    pub stop: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    /// the query's memory budget, in bytes
    pub max_memory: Option<u64>,
    /// the parent memory handle the session or rewriter reserves from (`None`: unpooled)
    pub memory_parent: Option<sparkles_budget::ParentHandle>,
    /// neither read nor fill the cache of derived tables
    pub no_cache: bool,
}

/// A session's read policy. Controlled bindings stay inside their admitted view.
/// An ordinary provider invocation can also borrow its caller's existing binding.
#[doc(hidden)]
#[derive(Clone)]
pub struct SessionPolicy(Policy);

#[derive(Clone)]
enum Policy {
    Caller(Arc<crate::access::GraphAccess>),
    Prepared(crate::access::PreparedView),
}

impl SessionPolicy {
    fn access(&self) -> &crate::access::GraphAccess {
        match &self.0 {
            Policy::Caller(a) => a,
            Policy::Prepared(view) => view.access(),
        }
    }

    pub fn allows_named_iri(&self, iri: &str) -> bool {
        self.access().read.allows_named_iri(iri)
    }

    pub fn allows_default(&self) -> bool {
        self.access().read.default_graph()
    }

    pub fn requires_support(&self) -> bool {
        self.access().read.requires_support()
    }

    pub fn hides_triples(&self) -> bool {
        self.access().hides_triples()
    }

    pub fn read_key(&self) -> String {
        let a = self.access();
        match &a.triples {
            Some(t) => format!("{}|{}", a.read_key(), t.read_key()),
            None => a.read_key(),
        }
    }
}

/// The inputs for routing and the selected provider. Every owning handle to
/// newly allocated mask storage retains its admission, even a detached delta.
/// The bound policy can be inspected only through its admitted handle.
#[doc(hidden)]
pub struct SessionRead {
    pub snap: Arc<Snapshot>,
    pub readable: Option<SessionPolicy>,
    pub stop: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    pub max_memory: Option<u64>,
    pub memory_parent: Option<sparkles_budget::ParentHandle>,
    pub no_cache: bool,
}

impl From<&SessionRequest> for SessionRead {
    fn from(req: &SessionRequest) -> Self {
        Self {
            snap: req.snap.clone(),
            readable: req
                .readable
                .clone()
                .map(|a| SessionPolicy(Policy::Caller(a))),
            stop: req.stop.clone(),
            max_memory: req.max_memory,
            memory_parent: req.memory_parent.clone(),
            no_cache: req.no_cache,
        }
    }
}

impl SessionRequest {
    /// Prepare once per provider invocation. Always apply the returned policy
    /// to the physical snapshot. Already masked inputs remain caller-owned.
    #[doc(hidden)]
    pub fn prepare_read_only(&self) -> Result<SessionRead> {
        (self.stop)()?;
        let mut req = SessionRead::from(self);
        if let Some(policy) = &self.readable {
            let prep = crate::access::Preparation::for_session(self)?;
            let view = crate::access::triples::controlled::Input::Session {
                original: policy,
                snap: &self.snap,
            }
            .prepare(&prep)?;
            req.snap = view.snapshot_arc();
            req.readable =
                (!view.reads_everything()).then(|| SessionPolicy(Policy::Prepared(view.clone())));
            req.max_memory = self
                .max_memory
                .map(|limit| limit.saturating_sub(prep.used()));
            req.stop = Arc::new(move || view.query_input().2.check());
        }
        Ok(req)
    }
}

/// A query rewritten before it is planned, as OWL 2 QL rewriting does (spec F17 §7).
/// The rewritten query reads the stored facts for the basic graph patterns the provider
/// rewrote, and the derivation of the module documentation answers the others.
#[derive(Clone, Debug)]
pub struct Rewritten {
    /// the query with its rewritten pattern
    pub query: spargebra::Query,
    /// the basic graph patterns left for derivation, as the query wrote them; a group
    /// the walk of the rewritten pattern finds is derived only when it is one of these
    pub derive: Vec<Vec<TriplePattern>>,
    /// a `Rewrite` node per basic graph pattern, for EXPLAIN
    pub nodes: Vec<PlanInfo>,
    /// warnings for the response, such as axioms the rewriting ignored
    pub warnings: Vec<String>,
    /// the named input graphs of the reasoning, which the caller may read, that the
    /// rewritten query reads with `GRAPH` names of [`INPUT_GRAPH_PREFIX`], whatever the
    /// query's dataset names
    pub inputs: Vec<oxrdf::NamedNode>,
}

/// The prefix of the graph name with which a rewritten query reads a named input graph of
/// the reasoning ([`input_graph_name`]). The planner reads such a graph only when the
/// rewriting listed it in [`Rewritten::inputs`] and the caller may read it, and then
/// whatever the query's `FROM NAMED` holds, as derivation reads its premises from it.
pub const INPUT_GRAPH_PREFIX: &str = "urn:x-sparkles:reasoning-input:";

/// The graph name with which a rewritten query reads the named input graph `iri`.
pub fn input_graph_name(iri: &str) -> oxrdf::NamedNode {
    oxrdf::NamedNode::new_unchecked(format!("{INPUT_GRAPH_PREFIX}{iri}"))
}

/// A [`Rewritten`] query paired with an optional opaque credit guard that keeps
/// rewritten algebra allocations charged until planning and execution release them.
/// Declared with `rewritten` before `memory_guard` so the algebra drops before credit
/// returns. Moving the wrapper transfers the query and its admission together.
#[derive(Debug)]
pub struct GuardedRewritten {
    pub rewritten: Rewritten,
    pub memory_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl GuardedRewritten {
    /// Wrap a [`Rewritten`] query with no attached memory guard.
    pub fn unguarded(rewritten: Rewritten) -> Self {
        Self {
            rewritten,
            memory_guard: None,
        }
    }

    /// Wrap a [`Rewritten`] query with an optional opaque memory guard.
    pub fn with_guard(
        rewritten: Rewritten,
        memory_guard: Option<Arc<dyn std::any::Any + Send + Sync>>,
    ) -> Self {
        Self {
            rewritten,
            memory_guard,
        }
    }

    /// Borrow the inner [`Rewritten`] query.
    pub fn rewritten(&self) -> &Rewritten {
        &self.rewritten
    }

    /// Clone the optional opaque memory guard.
    pub fn memory_guard(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        self.memory_guard.clone()
    }

    /// Consume the wrapper and return the inner [`Rewritten`] query, dropping any
    /// attached memory guard.
    pub fn into_rewritten(self) -> Rewritten {
        self.rewritten
    }
}

/// A reasoner that derives facts for queries (see the module documentation).
pub trait ReasoningProvider: Send + Sync {
    /// The mode and profile, for EXPLAIN, such as `demand, profile owl-rl`.
    fn label(&self) -> String;
    /// The name of the profile, such as `owl-rl`, or `None` when the provider selects one
    /// for each query. The session or the materialized read names it then.
    fn profile(&self) -> Option<String> {
        None
    }
    /// The name of the profile under which the provider rewrites a query.
    fn rewriting_profile(&self) -> Option<String> {
        self.profile()
    }
    /// A session for one query.
    fn start(&self, req: SessionRequest) -> Result<Box<dyn ReasoningSession>>;
    /// Whether the provider chooses per pattern between the materialized inferences and
    /// derivation (`reasoning=auto`, spec F17 §4). The query then keeps the inferred
    /// graph in its default graph until the session says it cannot answer.
    fn auto(&self) -> bool {
        false
    }
    /// Under `auto`, the state of the materialized inferences when they answer every
    /// pattern of a query on `req`'s snapshot, so that the query reads them and starts no
    /// session: the materialization can answer and the rules hold no backward rule, whose
    /// facts it would lack (spec F17 §4.3 as built). `None` starts a session.
    fn reads_all(&self, req: &SessionRequest) -> Option<Materialization> {
        let _ = req;
        None
    }
    /// Like [`reads_all`](Self::reads_all), also returning provider-level warnings (such
    /// as outside-RL coverage disclosures from automatic profile routing) that must still
    /// be emitted on the materialized fast path without starting a session.
    fn reads_all_with_warnings(
        &self,
        req: &SessionRequest,
    ) -> Option<(Materialization, Vec<String>)> {
        self.reads_all(req).map(|m| (m, Vec::new()))
    }
    /// A provider with typed freshness metadata can supply it in the same
    /// operation that decides whether the materialization answers all patterns.
    #[doc(hidden)]
    fn materialized_read(&self, req: &SessionRequest) -> Option<MaterializedRead> {
        self.reads_all_with_warnings(req)
            .map(|(decision, warnings)| MaterializedRead {
                decision,
                warnings,
                warning: None,
                empty_run: None,
                profile: None,
            })
    }
    /// Only probes that reserve query memory need a parent. Simple freshness
    /// checks and legacy providers keep the session-free path off the ledger.
    #[doc(hidden)]
    fn materialized_read_needs_parent(&self) -> bool {
        false
    }
    /// A miss permits derivation. An error must stop the query before checking
    /// graph eligibility or starting a session.
    #[doc(hidden)]
    fn checked_materialized_read(&self, req: &SessionRequest) -> Result<Option<MaterializedRead>> {
        Ok(self.materialized_read(req))
    }
    /// Whether [`rewrite`](Self::rewrite) can rewrite a query. Defaults to `true` so
    /// custom providers that override `rewrite` keep working without opting in.
    /// Providers that never rewrite can return `false` so callers avoid creating a child
    /// memory parent when no rewriting runs.
    fn rewrites(&self) -> bool {
        true
    }
    /// The query rewritten before planning, for the snapshot and view of `req`, or
    /// `None` when the provider rewrites nothing (spec F17 §7). The rewriting reads the
    /// provider's schema and not the query's data, and stops when `req.stop` fails.
    /// `bound` gives the variables of the query's initial bindings, without their sigil,
    /// with their values, which the planner substitutes into the rewritten query.
    /// The compatibility result is caller-owned. Use `rewrite_guarded` to
    /// retain the provider's memory admission while using the rewritten algebra.
    fn rewrite(
        &self,
        query: &spargebra::Query,
        bound: &[(String, Term)],
        req: &SessionRequest,
    ) -> Result<Option<Rewritten>> {
        let _ = (query, bound, req);
        Ok(None)
    }
    /// Like [`rewrite`](Self::rewrite), also returning an opaque memory guard that keeps
    /// rewritten algebra credit charged until planning and execution release it.
    /// Defaults to calling [`rewrite`](Self::rewrite) with no attached guard so custom
    /// providers implementing only `rewrite` keep compiling and running unchanged.
    fn rewrite_guarded(
        &self,
        query: &spargebra::Query,
        bound: &[(String, Term)],
        req: &SessionRequest,
    ) -> Result<Option<GuardedRewritten>> {
        Ok(self
            .rewrite(query, bound, req)?
            .map(GuardedRewritten::unguarded))
    }
    /// Like [`rewrite_guarded`](Self::rewrite_guarded), also supplying the query's
    /// registered extension registry so rewriters keep registered property function IRIs
    /// as constant predicates rather than hiding them behind `VALUES`-bound variables.
    fn rewrite_guarded_with_extensions(
        &self,
        query: &spargebra::Query,
        bound: &[(String, Term)],
        req: &SessionRequest,
        extensions: Option<&super::extensions::ExtensionRegistry>,
    ) -> Result<Option<GuardedRewritten>> {
        let _ = extensions;
        self.rewrite_guarded(query, bound, req)
    }

    /// The effective dataset reads exactly the physical default graph. A
    /// rewriter may now use its index directly without bypassing FROM, a
    /// protocol dataset, or a graph restriction.
    #[doc(hidden)]
    fn rewrite_on_store_default(
        &self,
        query: &spargebra::Query,
        bound: &[(String, Term)],
        req: &SessionRequest,
        extensions: Option<&super::extensions::ExtensionRegistry>,
    ) -> Result<Option<GuardedRewritten>> {
        self.rewrite_guarded_with_extensions(query, bound, req, extensions)
    }
}

/// The derivations of one query.
pub trait ReasoningSession: Send {
    /// Resolve an IRI named only by DESCRIBE, absent from the stored vocabulary.
    fn description_seed(&self, _term: &Term) -> Result<Option<u64>> {
        Ok(None)
    }

    /// Whether rules can give facts that match the pattern (`None` is a variable).
    /// Interning a constant may require memory. Return its refusal directly; the
    /// caller stops before preparing demands or checking later patterns.
    fn intensional(&self, s: Option<&Term>, p: Option<&Term>, o: Option<&Term>) -> Result<bool>;
    /// Make the program for the demands the query can ask for. Demand `i` of later
    /// calls is `demands[i]`. With `estimates` false the infos' estimates are left at
    /// zero, for a caller that neither chooses by them nor shows them, since the
    /// estimate walks the dependency cone against the statistics for every demand.
    fn prepare(&mut self, demands: &[Demand], estimates: bool) -> Result<Vec<DemandInfo>>;
    /// Derive the facts of the demands, each with the seeds of its seeded position (an
    /// empty list for a demand without one), and return the facts not returned before.
    fn derive(&mut self, seeds: Vec<(usize, Vec<u64>)>) -> Result<Derived>;
    /// What the session did so far.
    fn report(&self) -> Report;
    /// Whether the materialized inferences can answer the query's patterns, for the
    /// snapshot the session reads. A provider that is not [`ReasoningProvider::auto`]
    /// answers [`Materialization::NotRead`].
    fn materialization(&self) -> Materialization {
        Materialization::NotRead
    }
    /// The warning established by this session's materialization decision.
    #[doc(hidden)]
    fn read_warning(&self) -> Option<ReadWarning> {
        None
    }
    /// Set when the run that wrote the materialization of this session's decision inferred
    /// nothing, so that its graph has no quads.
    #[doc(hidden)]
    fn read_empty_run(&self) -> Option<EmptyRun> {
        None
    }
    /// The profile selected for this query, when the provider selects one per query.
    fn profile(&self) -> Option<String> {
        None
    }
}

/// The estimated cost of reading a pattern's facts from the inferred graph and of
/// deriving them, in the planner's unit of one scanned row (spec F17 §4.3). EXPLAIN shows
/// both, and they do not decide: a pattern that `auto` derives still reads the inferred
/// graph, which stays in the query's default graph, so deriving costs the read and the
/// derivation and is never the cheaper source ([`choose`]). The derivation constants
/// are provisional: they are measured once roadmap item 911 repairs the demand path, as
/// the F17 Outcome says. A derivation's fixed cost is the session's setup,
/// the program made for the query and the merge of its facts into the query's view, and
/// a table in the cache spares the program and the evaluation but not the merge.
pub mod cost {
    /// An index probe for a pattern's constants.
    pub const READ_BASE: f64 = 50.0;
    /// Reading one fact of the inferred graph.
    pub const READ_ROW: f64 = 1.0;
    /// Starting a derivation: the session, its program and the view's merge.
    pub const DERIVE_BASE: f64 = 500_000.0;
    /// Deriving one fact, with its magic facts and joins.
    pub const DERIVE_FACT: f64 = 1_000.0;
    /// Copying one fact of a cached table into the query's view.
    pub const CACHED_FACT: f64 = 100.0;

    /// The estimated cost of reading `rows` facts of the inferred graph.
    pub fn read(rows: f64) -> f64 {
        READ_BASE + rows * READ_ROW
    }

    /// The estimated cost of deriving `facts` facts, or of copying them from a cached
    /// table, beside the read of the pattern.
    pub fn derive(facts: f64, cached: bool) -> f64 {
        if cached {
            READ_BASE + facts * CACHED_FACT
        } else {
            DERIVE_BASE + facts * DERIVE_FACT
        }
    }
}

/// What `auto` chose for one intensional pattern, and why (spec F17 §2.4).
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    /// read the materialized inferences
    Read,
    /// derive the pattern's facts
    Derive,
}

/// The source `auto` chooses for a pattern when the materialization can answer, with
/// the estimated costs of reading `read_rows` facts and of deriving the pattern. A
/// pattern reads unless a backward rule lies in its cone, whose facts the
/// materialization lacks. Its derivation would cost the read as well, since the inferred
/// graph stays in the query's default graph, so reading is never the dearer source
/// (spec F17 §4.3 as built).
pub fn choose(info: &DemandInfo, read_rows: u64) -> (Choice, f64, f64) {
    let read = cost::read(read_rows as f64);
    let derive = read + cost::derive(info.estimate, info.cached);
    let c = if info.materialized {
        Choice::Read
    } else {
        Choice::Derive
    };
    (c, read, derive)
}

impl std::fmt::Debug for dyn ReasoningProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ReasoningProvider({})", self.label())
    }
}

/// All query forms support demand reasoning, including DESCRIBE.
pub fn check_form(_q: &spargebra::Query) -> Result<()> {
    Ok(())
}

/// What query-time reasoning did for a query, kept on its context.
#[derive(Clone, Debug, Default)]
pub struct Applied {
    pub label: String,
    /// the profile after automatic selection, or `None` when the provider does not say
    pub profile: Option<String>,
    pub report: Report,
    /// a `Derive` node per intensional pattern
    pub nodes: Vec<PlanInfo>,
    /// the dataset has RDFS on read, which did not apply
    pub rdfs_skipped: bool,
    /// time spent deriving, in milliseconds
    pub millis: f64,
    /// `reasoning=auto` (spec F17 §4)
    pub auto: bool,
    /// under `auto`, what the session said about the materialized inferences
    pub materialization: Materialization,
    /// under `auto`, the intensional patterns that read the materialized inferences
    pub read: u64,
    /// a DESCRIBE derives facts of its resources while it describes them, after `report`
    /// of an open query was made
    pub describes: bool,
}

impl Applied {
    /// Whether the query's answer can hold facts that query-time reasoning derived. The
    /// answer is the same before and after a DESCRIBE has described its resources.
    pub fn derives(&self) -> bool {
        self.describes
            || self.report.tables > 0
            || (!self.reads_inferred() && !self.nodes.is_empty())
    }

    /// The value of the `Sparkles-Reasoning` response header: present when the query
    /// derived facts for a pattern, which under `demand` is every query (spec F17 §2.3).
    pub fn header(&self) -> Option<String> {
        if self.auto && self.report.tables == 0 {
            return None;
        }
        let mode = if self.auto { "auto" } else { "demand" };
        Some(format!(
            "{mode}; derived={}; tables={}; cached={}",
            self.report.derived, self.report.tables, self.report.cached
        ))
    }

    /// Whether the query read the inferred graph as part of its default graph, so that
    /// the freshness of the materialized inferences concerns its answer.
    pub fn reads_inferred(&self) -> bool {
        matches!(
            self.materialization,
            Materialization::Fresh | Materialization::StaleRead { .. }
        )
    }

    /// `plan` under a `Reason` node with the `Derive` nodes before it.
    pub fn wrap(&self, plan: PlanInfo) -> PlanInfo {
        let mut description = format!("query-time reasoning: {}", self.label);
        if self.rdfs_skipped {
            description.push_str("; RDFS on read did not apply");
        }
        match &self.materialization {
            Materialization::NotRead => {}
            Materialization::Fresh => {
                description.push_str("; the materialized inferences are fresh");
            }
            Materialization::StaleRead { reason } => {
                description.push_str(&format!(
                    "; the materialized inferences are read although {reason}"
                ));
            }
            Materialization::Derive { reason } => {
                description.push_str(&format!(
                    "; the materialized inferences are not read: {reason}"
                ));
            }
        }
        let mut counters = serde_json::Map::new();
        counters.insert("derived".into(), self.report.derived.into());
        counters.insert("tables".into(), self.report.tables.into());
        counters.insert("cached".into(), self.report.cached.into());
        if self.auto {
            counters.insert("read".into(), self.read.into());
            counters.insert(
                "materialization".into(),
                match &self.materialization {
                    Materialization::NotRead => "not read",
                    Materialization::Fresh => "fresh",
                    Materialization::StaleRead { .. } => "stale, read",
                    Materialization::Derive { .. } => "not read",
                }
                .into(),
            );
        }
        let mut children = self.nodes.clone();
        let warnings = plan.warnings.clone();
        let (estimated_rows, estimated_cost, actual_rows, time_ms) = (
            plan.estimated_rows,
            plan.estimated_cost,
            plan.actual_rows,
            plan.time_ms,
        );
        let columns = plan.columns.clone();
        let mut plan = plan;
        plan.warnings = Vec::new();
        children.push(plan);
        PlanInfo {
            operator: "Reason".into(),
            description,
            columns,
            estimated_rows,
            estimated_cost,
            actual_rows,
            time_ms: time_ms + self.millis,
            counters: Some(counters),
            warnings,
            children,
            ..Default::default()
        }
    }
}

/// The most seeds an earlier join may give a pattern. A pattern whose join gives more is
/// derived with its constants alone, since seeding then saves little (spec F17 §3.3).
pub const MAX_SEEDS: usize = 10_000;

/// One triple pattern of the query, as the derivation sees it.
struct Pat {
    /// the group (basic graph pattern) it belongs to, and its place in the group's order
    group: usize,
    t: TriplePattern,
    /// the demand with seeds from the earlier patterns of the group, and the one with the
    /// constants alone; an index into the demands
    seeded: Option<(usize, Variable)>,
    plain: Option<usize>,
    /// the stored facts the pattern's constants match (`u64::MAX`: none, intensional)
    stored: u64,
    /// under `auto` with a readable materialization, the source chosen for the pattern
    choice: Option<Decision>,
    /// a seeded pattern derived with its constants alone, since its seeds were too many
    /// or would be read through a registered call
    fell_to_plain: bool,
    /// the seeds would be read through a registered property function
    fell_for_call: bool,
}

impl Pat {
    /// Whether the pattern reads the materialized inferences instead of deriving.
    fn reads(&self) -> bool {
        self.choice
            .as_ref()
            .is_some_and(|d| d.choice == Choice::Read)
    }
}

/// Collects the patterns that can read derived facts: those outside `GRAPH` and
/// `SERVICE`, in groups, and the predicates of property paths.
#[derive(Default)]
struct Collect {
    groups: Vec<Vec<TriplePattern>>,
    /// the IRIs of property path steps (`None`: a negated property set, any predicate)
    paths: Vec<Option<oxrdf::NamedNode>>,
}

impl Collect {
    fn walk(&mut self, gp: &GraphPattern) {
        use GraphPattern as G;
        match gp {
            G::Bgp { patterns } => {
                if !patterns.is_empty() {
                    self.groups.push(patterns.clone());
                }
            }
            G::Path {
                subject,
                path,
                object,
            } => {
                let both_const =
                    matches!(subject, TermPattern::NamedNode(_) | TermPattern::Literal(_))
                        && matches!(object, TermPattern::NamedNode(_) | TermPattern::Literal(_));
                self.path(path, !both_const);
            }
            G::Join { left, right }
            | G::Lateral { left, right }
            | G::Union { left, right }
            | G::Minus { left, right }
            | G::SemiJoin { left, right }
            | G::AntiJoin { left, right } => {
                self.walk(left);
                self.walk(right);
            }
            G::LeftJoin {
                left,
                right,
                expression,
            } => {
                self.walk(left);
                self.walk(right);
                if let Some(e) = expression {
                    self.expr(e);
                }
            }
            G::Filter { expr, inner } => {
                self.expr(expr);
                self.walk(inner);
            }
            G::Extend {
                inner, expression, ..
            }
            | G::Assign {
                inner, expression, ..
            }
            | G::Unfold {
                inner, expression, ..
            } => {
                self.expr(expression);
                self.walk(inner);
            }
            G::Project { inner, .. }
            | G::Distinct { inner }
            | G::Reduced { inner }
            | G::Slice { inner, .. } => self.walk(inner),
            G::OrderBy { inner, expression } => {
                for o in expression {
                    match o {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expr(e),
                    }
                }
                self.walk(inner);
            }
            G::Group {
                inner, aggregates, ..
            } => {
                for (_, a) in aggregates {
                    match a {
                        AggregateExpression::CountSolutions { .. } => {}
                        AggregateExpression::FunctionCall { expr, .. } => self.expr(expr),
                        AggregateExpression::Call { args, .. } => {
                            args.iter().for_each(|x| self.expr(x));
                        }
                        AggregateExpression::Fold { expr, value, .. } => {
                            self.expr(expr);
                            if let Some(v) = value {
                                self.expr(v);
                            }
                        }
                    }
                }
                self.walk(inner);
            }
            // derived facts are in the default graph; SERVICE runs remotely
            G::Graph { .. } | G::Service { .. } | G::Values { .. } => {}
        }
    }

    fn path(&mut self, p: &PropertyPathExpression, open_endpoints: bool) {
        use PropertyPathExpression as P;
        match p {
            P::NamedNode(n) => self.paths.push(Some(n.clone())),
            // A zero-length path (`*` or `?`) with an unbound endpoint enumerates every
            // node in the active graph, so demand all intensional triples. Only a
            // top-level `ZeroOrMore`/`ZeroOrOne` with constant subject and object avoids
            // graph-node enumeration; nested combinators (`+`, `/`, `|`, `^`) evaluate
            // inner sub-paths with fresh variables and therefore receive `true`.
            P::ZeroOrMore(a) | P::ZeroOrOne(a) => {
                if open_endpoints {
                    self.paths.push(None);
                } else {
                    self.path(a, true);
                }
            }
            P::Reverse(a) | P::OneOrMore(a) => self.path(a, true),
            P::Sequence(a, b) | P::Alternative(a, b) => {
                self.path(a, true);
                self.path(b, true);
            }
            P::NegatedPropertySet(_) => self.paths.push(None),
            #[allow(unreachable_patterns)]
            _ => self.paths.push(None),
        }
    }

    fn expr(&mut self, e: &Expression) {
        use Expression as E;
        match e {
            E::Exists(p) => self.walk(p),
            E::Or(a, b)
            | E::And(a, b)
            | E::Equal(a, b)
            | E::SameTerm(a, b)
            | E::Greater(a, b)
            | E::GreaterOrEqual(a, b)
            | E::Less(a, b)
            | E::LessOrEqual(a, b)
            | E::Add(a, b)
            | E::Subtract(a, b)
            | E::Multiply(a, b)
            | E::Divide(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            E::In(a, l) => {
                self.expr(a);
                l.iter().for_each(|x| self.expr(x));
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => self.expr(a),
            E::If(a, b, c) => {
                self.expr(a);
                self.expr(b);
                self.expr(c);
            }
            E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|x| self.expr(x)),
            E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => {}
        }
    }
}

fn const_term(t: &TermPattern) -> Option<Term> {
    match t {
        TermPattern::NamedNode(n) => Some(Term::NamedNode(n.clone())),
        TermPattern::Literal(l) => Some(Term::Literal(l.clone())),
        _ => None,
    }
}

fn const_pred(p: &NamedNodePattern) -> Option<Term> {
    match p {
        NamedNodePattern::NamedNode(n) => Some(Term::NamedNode(n.clone())),
        NamedNodePattern::Variable(_) => None,
    }
}

/// The variable a position joins on: a variable, or a blank node of the pattern (which
/// is a variable scoped to its group).
fn join_var(t: &TermPattern) -> Option<Variable> {
    match t {
        TermPattern::Variable(v) => Some(v.clone()),
        TermPattern::BlankNode(b) => Some(Variable::new_unchecked(format!("__bn_{}", b.as_str()))),
        _ => None,
    }
}

fn pattern_vars(t: &TriplePattern) -> Vec<Variable> {
    let mut out = Vec::new();
    out.extend(join_var(&t.subject));
    if let NamedNodePattern::Variable(v) = &t.predicate {
        out.push(v.clone());
    }
    out.extend(join_var(&t.object));
    out
}

/// `t` with its blank nodes as the variables [`join_var`] names.
fn with_vars(t: &TriplePattern) -> TriplePattern {
    let f = |x: &TermPattern| match x {
        TermPattern::BlankNode(_) => TermPattern::Variable(join_var(x).expect("blank node")),
        x => x.clone(),
    };
    TriplePattern {
        subject: f(&t.subject),
        predicate: t.predicate.clone(),
        object: f(&t.object),
    }
}

/// The text of a pattern for EXPLAIN.
fn pattern_text(t: &TriplePattern) -> String {
    format!("{} {} {}", t.subject, t.predicate, t.object)
}

/// Derive the facts the query needs and give the context a view of its snapshot with
/// them. With `execute` false (EXPLAIN), only the `Derive` nodes are made.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    ctx: &mut Ctx,
    provider: &Arc<dyn ReasoningProvider>,
    pattern: &GraphPattern,
    describe: bool,
    rewritten: Option<&Rewritten>,
    opts: &QueryOptions,
    dataset: Option<&QueryDataset>,
    base: Option<&oxiri::Iri<String>>,
    rdfs_skipped: bool,
    execute: bool,
) -> Result<()> {
    let t0 = Instant::now();
    let mut collect = Collect::default();
    let auto = provider.auto();
    if let Some(r) = rewritten {
        collect.walk(pattern);
        // a rewritten pattern reads the stored facts: only the groups the provider left
        // for derivation, and the property paths, which no rewriting covers, are derived
        collect.groups.retain(|g| r.derive.contains(g));
        for w in &r.warnings {
            ctx.warn(super::ctx::PlanWarning {
                code: "reasoning",
                message: w.clone(),
            });
        }
        if !describe && collect.groups.is_empty() && collect.paths.is_empty() {
            // nothing to derive: no session starts, and `auto` reads no materialization
            // of another profile (§4.1)
            let materialization = if auto {
                drop_extra_graphs(ctx, &opts.default_graph_extra);
                Materialization::Derive {
                    reason: "the query-time profile rewrites the query".into(),
                }
            } else {
                Materialization::NotRead
            };
            ctx.reasoning = Some(Arc::new(Applied {
                label: provider.label(),
                profile: provider.rewriting_profile(),
                nodes: r.nodes.clone(),
                rdfs_skipped,
                millis: t0.elapsed().as_secs_f64() * 1000.0,
                auto,
                materialization,
                ..Default::default()
            }));
            return Ok(());
        }
    }
    let mut req = request(ctx, opts);
    let reads_all = if auto && rewritten.is_none() {
        if provider.materialized_read_needs_parent() {
            req.memory_parent = Some(ctx.memory_parent()?);
        }
        provider.checked_materialized_read(&req)?
    } else {
        None
    };
    // A fresh materialization answering the whole query needs no pattern copies.
    if rewritten.is_none() && (!execute || reads_all.is_none()) {
        collect.walk(pattern);
    }
    apply_derive(
        ctx,
        provider,
        opts,
        dataset,
        base,
        rdfs_skipped,
        execute,
        collect,
        describe,
        req,
        reads_all,
        rewritten,
        t0,
    )
}

/// The request of a session for the query of `ctx`: its view, its stop check and its
/// memory budget.
pub(crate) fn request(ctx: &Ctx, opts: &QueryOptions) -> SessionRequest {
    let stop = {
        let cancel: Arc<AtomicBool> = ctx.cancel.clone();
        let cancellation = ctx.cancellation.clone();
        let deadline = ctx.deadline;
        Arc::new(move || -> Result<()> {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if let Some(c) = &cancellation {
                c.check()?;
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Error::Timeout);
            }
            Ok(())
        }) as Arc<dyn Fn() -> Result<()> + Send + Sync>
    };
    let readable = ctx.graphs.clone().filter(|a| !a.reads_everything());
    SessionRequest {
        snap: ctx.snap.clone(),
        readable,
        stop,
        max_memory: opts.max_memory_bytes,
        memory_parent: None,
        no_cache: opts.no_cache,
    }
}

/// The query rewritten by `provider` before it is planned, if the provider rewrites it
/// (spec F17 §7).
pub(crate) fn rewrite(
    ctx: &Ctx,
    provider: &Arc<dyn ReasoningProvider>,
    query: &spargebra::Query,
    opts: &QueryOptions,
) -> Result<Option<GuardedRewritten>> {
    if !provider.rewrites() {
        return Ok(None);
    }
    let mut req = request(ctx, opts);
    req.memory_parent = Some(ctx.memory_parent()?);
    let bound: Vec<(String, Term)> = opts
        .initial_bindings
        .iter()
        .map(|(name, t)| (name.trim_start_matches(['?', '$']).to_string(), t.clone()))
        .collect();
    if !ctx.dataset.union_default
        && !ctx.snap.union_default_graph
        && ctx
            .dataset
            .default
            .as_deref()
            .is_none_or(|gs| gs == [Id::DEFAULT_GRAPH])
        && req.readable.as_ref().is_none_or(|a| a.read.default_graph())
    {
        provider.rewrite_on_store_default(query, &bound, &req, ctx.extensions.as_deref())
    } else {
        provider.rewrite_guarded_with_extensions(query, &bound, &req, ctx.extensions.as_deref())
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_derive(
    ctx: &mut Ctx,
    provider: &Arc<dyn ReasoningProvider>,
    opts: &QueryOptions,
    dataset: Option<&QueryDataset>,
    base: Option<&oxiri::Iri<String>>,
    rdfs_skipped: bool,
    execute: bool,
    collect: Collect,
    describe: bool,
    req: SessionRequest,
    reads_all: Option<MaterializedRead>,
    rewritten: Option<&Rewritten>,
    t0: Instant,
) -> Result<()> {
    let auto = provider.auto();
    // ---- under `auto`, a materialization that answers every pattern: the query reads
    // it as materialized reasoning does, and EXPLAIN alone starts a session to show the
    // estimates (spec F17 §4.3 as built)
    if execute && let Some(read) = reads_all.clone() {
        ctx.read_warning = read.warning;
        ctx.read_empty_run = read.empty_run;
        let materialization = read.decision;
        for w in read.warnings {
            ctx.warn(super::ctx::PlanWarning {
                code: "reasoning",
                message: w,
            });
        }
        ctx.reasoning = Some(Arc::new(Applied {
            label: provider.label(),
            profile: read.profile.or_else(|| provider.profile()),
            rdfs_skipped,
            millis: t0.elapsed().as_secs_f64() * 1000.0,
            auto,
            materialization,
            ..Default::default()
        }));
        return Ok(());
    }
    // the derived facts go to the store's default graph, which the query must read,
    // unless the materialization answers every pattern and nothing is derived
    let reads_default = match &ctx.dataset.default {
        None => !ctx.dataset.union_default && !ctx.snap.union_default_graph,
        Some(l) => l.contains(&Id::DEFAULT_GRAPH),
    };
    if !reads_default && reads_all.is_none() {
        return Err(Error::Unsupported(
            "query-time reasoning adds the derived facts to the store's default graph, \
             which this query does not read (its dataset names other graphs, or the default \
             graph is the union of the named graphs)"
                .into(),
        ));
    }
    let mut req = req;
    if req.memory_parent.is_none() {
        req.memory_parent = Some(ctx.memory_parent()?);
    }
    let mut session = provider.start(req)?;
    // ---- under `auto`, whether the materialized inferences answer (spec F17 §4.1, §4.2)
    let materialization = if auto {
        ctx.read_warning = session.read_warning();
        ctx.read_empty_run = session.read_empty_run();
        session.materialization()
    } else {
        Materialization::NotRead
    };
    let reads_inferred = matches!(
        materialization,
        Materialization::Fresh | Materialization::StaleRead { .. }
    );
    if auto && !reads_inferred {
        drop_extra_graphs(ctx, &opts.default_graph_extra);
    }
    // ---- demands, in the order of each group
    let mut demands: Vec<Demand> = Vec::new();
    let mut index: FxHashMap<Demand, usize> = FxHashMap::default();
    let mut add = |d: Demand, demands: &mut Vec<Demand>| -> usize {
        *index.entry(d.clone()).or_insert_with(|| {
            demands.push(d);
            demands.len() - 1
        })
    };
    let mut pats: Vec<Pat> = Vec::new();
    for (gi, group) in collect.groups.iter().enumerate() {
        let intensional: Vec<bool> = group
            .iter()
            .map(|t| {
                session.intensional(
                    const_term(&t.subject).as_ref(),
                    const_pred(&t.predicate).as_ref(),
                    const_term(&t.object).as_ref(),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        // the stored facts each pattern's constants match: of an intensional pattern with
        // none, its derived facts may be many, so it counts as the largest
        let estimates: Vec<u64> = group
            .iter()
            .zip(&intensional)
            .map(|(t, &int)| match stored_count(ctx, t) {
                0 if int => u64::MAX,
                n => n,
            })
            .collect();
        // bound positions first, then patterns read without derivation, then the fewest
        // stored facts. The class of an `rdf:type` pattern counts after a bound subject or
        // object of any other, since a class has many instances.
        let mut left: Vec<usize> = (0..group.len()).collect();
        let mut bound: Vec<Variable> = Vec::new();
        while !left.is_empty() {
            let score = |i: usize| {
                let t = &group[i];
                let b = |x: &TermPattern| {
                    const_term(x).is_some() || join_var(x).is_some_and(|v| bound.contains(&v))
                };
                let class = matches!(&t.predicate, NamedNodePattern::NamedNode(p) if p.as_ref() == oxrdf::vocab::rdf::TYPE);
                let ends = b(&t.subject) as u8 + (b(&t.object) && !class) as u8;
                let n = b(&t.subject) as u8
                    + matches!(&t.predicate, NamedNodePattern::NamedNode(_)) as u8
                    + b(&t.object) as u8;
                (
                    ends,
                    n,
                    !intensional[i] as u8,
                    std::cmp::Reverse(estimates[i]),
                )
            };
            let k = (0..left.len())
                .max_by(|&a, &b| score(left[a]).cmp(&score(left[b])).then(b.cmp(&a)))
                .expect("patterns left");
            let i = left.remove(k);
            let t = &group[i];
            if intensional[i] {
                let pos = |x: &TermPattern| match const_term(x) {
                    Some(c) => DemandTerm::Const(c),
                    None => DemandTerm::Var,
                };
                let p = match const_pred(&t.predicate) {
                    Some(c) => DemandTerm::Const(c),
                    None => DemandTerm::Var,
                };
                let plain = Demand {
                    s: pos(&t.subject),
                    p: p.clone(),
                    o: pos(&t.object),
                };
                // the subject, else the object, bound by an earlier pattern: seeded
                let seeded_var = [(&t.subject, true), (&t.object, false)]
                    .into_iter()
                    .find_map(|(x, s)| join_var(x).filter(|v| bound.contains(v)).map(|v| (v, s)));
                let seeded = seeded_var.map(|(v, subject)| {
                    let mut d = plain.clone();
                    if subject {
                        d.s = DemandTerm::Seeded;
                    } else {
                        d.o = DemandTerm::Seeded;
                    }
                    (add(d, &mut demands), v)
                });
                // a seeded pattern uses its plain demand only when the seeds are too many
                let plain_idx = add(plain, &mut demands);
                pats.push(Pat {
                    group: gi,
                    t: t.clone(),
                    seeded,
                    plain: Some(plain_idx),
                    stored: estimates[i],
                    choice: None,
                    fell_to_plain: false,
                    fell_for_call: false,
                });
            } else {
                pats.push(Pat {
                    group: gi,
                    t: t.clone(),
                    seeded: None,
                    plain: None,
                    stored: estimates[i],
                    choice: None,
                    fell_to_plain: false,
                    fell_for_call: false,
                });
            }
            for v in pattern_vars(t) {
                if !bound.contains(&v) {
                    bound.push(v);
                }
            }
        }
    }
    // property paths: every step's predicate, free
    let mut path_demands: Vec<usize> = Vec::new();
    for p in &collect.paths {
        let pt = p.as_ref().map(|n| Term::NamedNode(n.clone()));
        if session.intensional(None, pt.as_ref(), None)? {
            let d = Demand {
                s: DemandTerm::Var,
                p: pt.map_or(DemandTerm::Var, DemandTerm::Const),
                o: DemandTerm::Var,
            };
            path_demands.push(add(d, &mut demands));
        }
    }
    // A description reads its resources only after WHERE executes. Prepare
    // the possible scans now so recursive steps use the very same rule program,
    // local terms, cancellation and derived-fact budget as the WHERE demands.
    let mut scans = Vec::new();
    if describe {
        for (incoming, predicate) in super::describe::scans(&opts.describe) {
            let term = predicate.map(|iri| Term::NamedNode(oxrdf::NamedNode::new_unchecked(iri)));
            if session.intensional(None, term.as_ref(), None)? {
                let pred = predicate
                    .map(|iri| ctx.intern_iri_checked(iri))
                    .transpose()?;
                let d = Demand {
                    s: if incoming {
                        DemandTerm::Var
                    } else {
                        DemandTerm::Seeded
                    },
                    p: term.map_or(DemandTerm::Var, DemandTerm::Const),
                    o: if incoming {
                        DemandTerm::Seeded
                    } else {
                        DemandTerm::Var
                    },
                };
                scans.push((incoming, pred, add(d, &mut demands)));
            }
        }
    }
    // EXPLAIN shows the estimates and `auto` chooses by them, so an executed query that
    // reads no materialization leaves them out of its `Derive` nodes
    let estimates = !execute || reads_inferred;
    let infos = if demands.is_empty() {
        Vec::new()
    } else {
        session.prepare(&demands, estimates)?
    };
    // ---- under `auto` with a readable materialization, the patterns that read it
    // (spec F17 §4.3). A seeded pattern has the cone, and so the choice, of its plain
    // demand.
    let decide = |pats: &mut Vec<Pat>, infos: &[DemandInfo]| {
        for p in pats.iter_mut() {
            let Some(d) = p.plain else { continue };
            let info = &infos[d];
            let variable = matches!(&p.t.predicate, NamedNodePattern::Variable(_));
            let rows = if p.stored == u64::MAX { 0 } else { p.stored };
            let (c, read, derive) = choose(info, rows);
            let reason = decision_reason(&c, variable);
            p.choice = Some(Decision {
                choice: c,
                read,
                derive,
                reason,
            });
        }
    };
    if reads_inferred {
        decide(&mut pats, &infos);
    }
    let label = provider.label();
    let profile = session.profile().or_else(|| provider.profile());
    let reason_text = |auto: bool, mat: &Materialization| -> Option<String> {
        if !auto {
            return None;
        }
        Some(match mat {
            Materialization::Fresh => "the materialization is fresh".to_string(),
            Materialization::StaleRead { reason } | Materialization::Derive { reason } => {
                reason.clone()
            }
            Materialization::NotRead => "no materialization".to_string(),
        })
    };
    let node = |d: usize,
                text: &str,
                how: &str,
                report: Option<&DemandReport>,
                decision: Option<&Decision>| {
        let info = infos.get(d).cloned().unwrap_or_default();
        let mut counters = serde_json::Map::new();
        counters.insert("adornment".into(), info.adornment.clone().into());
        counters.insert(
            "rules".into(),
            serde_json::Value::Array(info.rules.iter().map(|r| r.clone().into()).collect()),
        );
        counters.insert("seeds".into(), how.into());
        if estimates {
            counters.insert("estimatedDerived".into(), info.estimate.into());
        }
        if let Some(r) = report {
            counters.insert("derived".into(), r.derived.into());
            counters.insert("seedCount".into(), r.seeds.into());
        }
        let read = decision.is_some_and(|d| d.choice == Choice::Read);
        if auto {
            counters.insert(
                "source".into(),
                if read { "materialized" } else { "derived" }.into(),
            );
            if let Some(d) = decision {
                counters.insert("readCost".into(), d.read.into());
                counters.insert("deriveCost".into(), d.derive.into());
                counters.insert("reason".into(), d.reason.clone().into());
            } else if let Some(r) = reason_text(auto, &materialization) {
                counters.insert("reason".into(), r.into());
            }
        }
        let description = if read {
            format!("{text} as {}, read from the inferred graph", info.adornment)
        } else {
            format!("{text} as {}", info.adornment)
        };
        PlanInfo {
            operator: "Derive".into(),
            description,
            estimated_rows: 0.0,
            actual_rows: report.map_or(-1, |r| r.derived as i64),
            cached: report.is_some_and(|r| r.cached),
            counters: Some(counters),
            ..Default::default()
        }
    };
    let path_decision = |d: usize| -> Option<Decision> {
        if !reads_inferred {
            return None;
        }
        let info = &infos[d];
        let rows = stored_count_of(ctx, &demands[d]);
        let (c, read, derive) = choose(info, rows);
        Some(Decision {
            reason: decision_reason(&c, true),
            choice: c,
            read,
            derive,
        })
    };
    if !execute {
        // the Rewrite nodes come first, as in the executed form
        let mut nodes = rewritten.map_or_else(Vec::new, |r| r.nodes.clone());
        let mut read = 0;
        for p in &pats {
            if let Some(d) = p.seeded.as_ref().map(|s| s.0).or(p.plain) {
                let how = if p.seeded.is_some() {
                    "join"
                } else {
                    "constants"
                };
                read += p.reads() as u64;
                nodes.push(node(d, &pattern_text(&p.t), how, None, p.choice.as_ref()));
            }
        }
        for &d in &path_demands {
            let dec = path_decision(d);
            read += dec.as_ref().is_some_and(|d| d.choice == Choice::Read) as u64;
            nodes.push(node(
                d,
                "property path step",
                "constants",
                None,
                dec.as_ref(),
            ));
        }
        for &(_, _, d) in &scans {
            nodes.push(node(d, "DESCRIBE", "resource", None, None));
        }
        ctx.reasoning = Some(Arc::new(Applied {
            label,
            profile,
            report: Report::default(),
            nodes,
            rdfs_skipped,
            millis: t0.elapsed().as_secs_f64() * 1000.0,
            auto,
            materialization,
            read,
            describes: !scans.is_empty(),
        }));
        return Ok(());
    }
    // ---- round 0: the demands with constants alone
    let mut view = Overlay::new(ctx.snap.clone());
    let mut first: Vec<(usize, Vec<u64>)> = Vec::new();
    for p in &pats {
        if p.seeded.is_none()
            && !p.reads()
            && let Some(d) = p.plain
            && !first.iter().any(|(x, _)| *x == d)
        {
            first.push((d, Vec::new()));
        }
    }
    let mut path_decisions: Vec<Option<Decision>> = Vec::new();
    for &d in &path_demands {
        let dec = path_decision(d);
        let read = dec.as_ref().is_some_and(|x| x.choice == Choice::Read);
        path_decisions.push(dec);
        if !read && !first.iter().any(|(x, _)| *x == d) {
            first.push((d, Vec::new()));
        }
    }
    if !first.is_empty() {
        let out = session.derive(first)?;
        view.add(ctx, out)?;
    }
    // ---- seeded patterns, in the order of their groups
    let mut used_plain: Vec<usize> = Vec::new();
    for k in 0..pats.len() {
        let Some((d, var)) = pats[k].seeded.clone() else {
            continue;
        };
        // under `auto`, a pattern that reads needs no seeds
        if pats[k].reads() {
            continue;
        }
        // the earlier patterns of the group that connect to the variable
        let group = pats[k].group;
        let earlier: Vec<&TriplePattern> = pats[..k]
            .iter()
            .filter(|q| q.group == group)
            .map(|q| &q.t)
            .collect();
        let mut reach: Vec<Variable> = vec![var.clone()];
        let mut chosen: Vec<TriplePattern> = Vec::new();
        let mut taken = vec![false; earlier.len()];
        loop {
            let mut grew = false;
            for (i, t) in earlier.iter().enumerate() {
                if taken[i] {
                    continue;
                }
                let vs = pattern_vars(t);
                if vs.iter().any(|v| reach.contains(v)) {
                    taken[i] = true;
                    grew = true;
                    chosen.push(with_vars(t));
                    for v in vs {
                        if !reach.contains(&v) {
                            reach.push(v);
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
        let seeds = seed_values(ctx, &view, &chosen, &var, opts, dataset, base)?;
        match seeds.and_then(|s| view.reasoner_ids(&s)) {
            Some(ids) => {
                let out = session.derive(vec![(d, ids)])?;
                view.add(ctx, out)?;
            }
            None => {
                pats[k].fell_to_plain = true;
                pats[k].fell_for_call = super::propertyext::has_calls(ctx, &chosen);
                let plain = pats[k]
                    .plain
                    .expect("an intensional pattern has a plain demand");
                if !used_plain.contains(&plain) {
                    used_plain.push(plain);
                    let out = session.derive(vec![(plain, Vec::new())])?;
                    view.add(ctx, out)?;
                }
            }
        }
    }
    let report = session.report();
    let mut nodes = rewritten.map_or_else(Vec::new, |r| r.nodes.clone());
    let mut read = 0;
    for p in &pats {
        let chosen = match (&p.seeded, p.plain) {
            (Some((d, _)), Some(pl)) => {
                if p.fell_for_call {
                    Some((pl, "constants (a registered call binds the seeds)"))
                } else if p.fell_to_plain {
                    Some((pl, "constants (too many seeds)"))
                } else {
                    Some((*d, "join"))
                }
            }
            (None, Some(pl)) => Some((pl, "constants")),
            _ => None,
        };
        if let Some((d, how)) = chosen {
            read += p.reads() as u64;
            nodes.push(node(
                d,
                &pattern_text(&p.t),
                how,
                report.demands.get(d),
                p.choice.as_ref(),
            ));
        }
    }
    for (i, &d) in path_demands.iter().enumerate() {
        let dec = path_decisions.get(i).and_then(|x| x.as_ref());
        read += dec.is_some_and(|x| x.choice == Choice::Read) as u64;
        nodes.push(node(
            d,
            "property path step",
            "constants",
            report.demands.get(d),
            dec,
        ));
    }
    for w in &report.warnings {
        ctx.warn(super::ctx::PlanWarning {
            code: "reasoning",
            message: w.clone(),
        });
    }
    ctx.local_facts = view.has_locals();
    ctx.reasoning_memory.append(&mut view.leases);
    let describes = !scans.is_empty();
    if scans.is_empty() {
        ctx.snap = view.finish();
    } else {
        ctx.snap = view.current();
        ctx.description = Some(Box::new(Description {
            active: parking_lot::Mutex::new(Some(DescriptionSession {
                session,
                view,
                scans,
                millis: 0.0,
            })),
            completed: Default::default(),
        }));
    }
    ctx.reasoning = Some(Arc::new(Applied {
        label,
        profile,
        report,
        nodes,
        rdfs_skipped,
        millis: t0.elapsed().as_secs_f64() * 1000.0,
        auto,
        materialization,
        read,
        describes,
    }));
    Ok(())
}

/// Under `auto`, what the planner chose for one intensional pattern (spec F17 §2.4).
#[derive(Clone, Debug)]
struct Decision {
    choice: Choice,
    /// the estimated cost of reading the inferred graph, in the planner's row units
    read: f64,
    /// the estimated cost of deriving
    derive: f64,
    reason: String,
}

/// Why `auto` chose as it did for a pattern.
fn decision_reason(c: &Choice, variable_predicate: bool) -> String {
    match c {
        Choice::Derive => "backward rules in the cone, which the materialization lacks".to_string(),
        Choice::Read if variable_predicate => {
            "the materialization holds the facts, and a variable predicate demands the whole \
             program"
                .to_string()
        }
        Choice::Read => {
            "the materialization holds the facts, and deriving them would add to reading them"
                .to_string()
        }
    }
}

/// Take the graphs of `opts.default_graph_extra`, the inferred graph, out of the
/// query's default graph: under `auto`, when the materialization cannot answer (spec F17
/// §4.2).
fn drop_extra_graphs(ctx: &mut Ctx, extra: &[String]) {
    if extra.is_empty() {
        return;
    }
    let ids: Vec<Id> = extra.iter().map(|i| ctx.graph_id(i)).collect();
    if let Some(d) = &mut ctx.dataset.default {
        d.retain(|g| !ids.contains(g));
        if d.as_slice() == [Id::DEFAULT_GRAPH] && !ctx.snap.union_default_graph {
            ctx.dataset.default = None;
        }
    }
}

/// [`stored_count`] of a demand's constants.
fn stored_count_of(ctx: &Ctx, d: &Demand) -> u64 {
    let term = |x: &DemandTerm| match x {
        DemandTerm::Const(Term::NamedNode(n)) => TermPattern::NamedNode(n.clone()),
        DemandTerm::Const(Term::Literal(l)) => TermPattern::Literal(l.clone()),
        _ => TermPattern::Variable(Variable::new_unchecked("x")),
    };
    let t = TriplePattern {
        subject: term(&d.s),
        predicate: match &d.p {
            DemandTerm::Const(Term::NamedNode(n)) => NamedNodePattern::NamedNode(n.clone()),
            _ => NamedNodePattern::Variable(Variable::new_unchecked("p")),
        },
        object: term(&d.o),
    };
    match stored_count(ctx, &t) {
        u64::MAX => 0,
        n => n,
    }
}

/// The stored facts that match the constants of `t`, in all graphs, as the index counts
/// them (`u64::MAX` when it has none).
fn stored_count(ctx: &Ctx, t: &TriplePattern) -> u64 {
    let snap = &ctx.snap;
    let id = |x: Option<Term>| x.map(|t| snap.lookup_term(&t).map(|i| i.0));
    let (s, p, o) = (
        id(const_term(&t.subject)),
        id(const_pred(&t.predicate)),
        id(const_term(&t.object)),
    );
    if [s, p, o].iter().any(|x| matches!(x, Some(None))) {
        return 0;
    }
    let (s, p, o) = (s.flatten(), p.flatten(), o.flatten());
    let (perm, prefix) = match (s, p, o) {
        (Some(s), Some(p), Some(o)) => (Perm::Spo, vec![s, p, o]),
        (Some(s), Some(p), None) => (Perm::Spo, vec![s, p]),
        (Some(s), None, Some(o)) => (Perm::Sop, vec![s, o]),
        (None, Some(p), Some(o)) => (Perm::Pos, vec![p, o]),
        (Some(s), None, None) => (Perm::Spo, vec![s]),
        (None, Some(p), None) => (Perm::Pso, vec![p]),
        (None, None, Some(o)) => (Perm::Osp, vec![o]),
        (None, None, None) => return u64::MAX,
    };
    snap.count_checked(perm, &prefix, &|| ctx.check())
        .unwrap_or(u64::MAX)
}

/// The distinct values of `var` over the patterns `chosen`, read from the view with the
/// facts derived so far, or `None` when there are more than [`MAX_SEEDS`] or a chosen
/// pattern calls a registered property function. Such a call runs only in the query
/// itself, so the seeded pattern falls back to its demand with constants.
fn seed_values(
    ctx: &Ctx,
    view: &Overlay,
    chosen: &[TriplePattern],
    var: &Variable,
    opts: &QueryOptions,
    dataset: Option<&QueryDataset>,
    base: Option<&oxiri::Iri<String>>,
) -> Result<Option<Vec<Id>>> {
    if super::propertyext::has_calls(ctx, chosen) {
        return Ok(None);
    }
    let gp = GraphPattern::Slice {
        inner: Box::new(GraphPattern::Distinct {
            inner: Box::new(GraphPattern::Project {
                inner: Box::new(GraphPattern::Bgp {
                    patterns: chosen.to_vec(),
                }),
                variables: vec![var.clone()],
            }),
        }),
        start: 0,
        length: Some(MAX_SEEDS + 1),
    };
    let sub_opts = QueryOptions {
        reasoning: None,
        rdfs: None,
        default_graph_extra: Vec::new(),
        graphs: None,
        initial_bindings: Vec::new(),
        no_cache: true,
        telemetry: None,
        ..opts.clone()
    };
    let mut sub = make_ctx(ctx.snap.clone(), &sub_opts, dataset, base)?;
    sub.dataset = ctx.dataset.clone();
    sub.graphs = ctx.graphs.clone();
    sub.snap = view.current();
    sub.share_local(ctx);
    sub.local_facts = view.has_locals();
    let sub = Arc::new(sub);
    sub.attach_owner();
    let mut planner = Planner::new(&sub);
    let node = planner.plan(&gp, &ActiveGraph::Default, Vec::new())?;
    let (input, _) = cursor::collect_plan(&sub, &node)?;
    let table = &input.table;
    let v = sub.var(var.as_str());
    let Some(c) = table.col_of(v) else {
        return Ok(Some(Vec::new()));
    };
    if table.len > MAX_SEEDS {
        return Ok(None);
    }
    Ok(Some(
        table.cols[c]
            .iter()
            .copied()
            .filter(|id| *id != Id::UNDEF)
            .collect(),
    ))
}

/// The cursor shares a single session across batches. Release it once the
/// final resource is described, keeping just the final report on the result.
pub(super) struct Description {
    active: parking_lot::Mutex<Option<DescriptionSession>>,
    pub(super) completed: std::sync::OnceLock<Arc<Applied>>,
}

impl Description {
    pub(super) fn scan(&self, ctx: &Ctx, perm: Perm, prefix: &[u64]) -> Result<Arc<Snapshot>> {
        let mut guard = self.active.lock();
        let active = guard
            .as_mut()
            .ok_or_else(|| Error::invalid("description already finished"))?;
        let start = Instant::now();
        let snapshot = active.scan(ctx, perm, prefix)?;
        active.millis += start.elapsed().as_secs_f64() * 1000.0;
        Ok(snapshot)
    }

    pub(super) fn finish(&self, ctx: &Ctx) {
        let Some(active) = self.active.lock().take() else {
            return;
        };
        let mut result = ctx
            .reasoning
            .as_deref()
            .expect("active demand session")
            .clone();
        let report = active.session.report();
        for warning in &report.warnings {
            if !result.report.warnings.contains(warning) {
                ctx.warn(super::ctx::PlanWarning {
                    code: "reasoning",
                    message: warning.clone(),
                });
            }
        }
        for (incoming, _, d) in active.scans {
            if let Some(r) = report.demands.get(d).filter(|r| r.used) {
                result.nodes.push(PlanInfo {
                    operator: "Derive".into(),
                    description: if incoming {
                        "DESCRIBE incoming"
                    } else {
                        "DESCRIBE outgoing"
                    }
                    .into(),
                    actual_rows: r.derived as i64,
                    cached: r.cached,
                    ..Default::default()
                });
            }
        }
        result.report = report;
        result.millis += active.millis;
        let _ = self.completed.set(Arc::new(result));
    }
}

struct DescriptionSession {
    millis: f64,
    session: Box<dyn ReasoningSession>,
    view: Overlay,
    scans: Vec<(bool, Option<Id>, usize)>,
}

impl DescriptionSession {
    /// Seed the exact scan the description is about to perform. The overlay
    /// stays private to the traversal so later cursor batches see the same WHERE.
    pub(super) fn scan(&mut self, ctx: &Ctx, perm: Perm, prefix: &[u64]) -> Result<Arc<Snapshot>> {
        let (incoming, target, predicate) = match (perm, prefix) {
            (Perm::Spo, [s, rest @ ..]) => (false, Id(*s), rest.first().copied().map(Id)),
            (Perm::Osp, [o]) => (true, Id(*o), None),
            (Perm::Pos, [p, o]) => (true, Id(*o), Some(Id(*p))),
            _ => return Ok(self.view.current()),
        };
        if let Some(&(_, _, d)) = self
            .scans
            .iter()
            .find(|&&(rev, p, _)| rev == incoming && p == predicate)
        {
            let seeds = match self.view.reasoner_ids(&[target]) {
                Some(ids) => ids,
                None => {
                    let Some(term) = ctx.term_checked(target)? else {
                        return Ok(self.view.current());
                    };
                    let Some(id) = self.session.description_seed(&term)? else {
                        return Ok(self.view.current());
                    };
                    vec![id]
                }
            };
            let facts = self.session.derive(vec![(d, seeds)])?;
            self.view.add(ctx, facts)?;
        }
        Ok(self.view.current())
    }
}

/// The view of the caller's snapshot with the derived facts in its default graph, and
/// the ids the derived terms have in the query.
struct Overlay {
    snap: Arc<Snapshot>,
    /// the query's id of each local term of the session, and the reverse
    to_query: FxHashMap<u64, Id>,
    to_session: FxHashMap<Id, u64>,
    /// the memory charged for the overlay's facts, held while the query runs
    leases: Vec<super::query_memory::QueryMemoryLease>,
    /// weak handles to `SharedOverlay`s already attached to `snap` (ABA-safe identity)
    attached_overlays: Vec<std::sync::Weak<crate::store::SharedOverlay>>,
}

/// Query-ledger-backed [`crate::budgeted::Control`] for transient RDF-star vocabulary
/// key decodes during overlay application. Keeps the live memory lease pinned across the
/// decode until this guard drops and wires query cancellation/deadline into `read_limit`
/// so contended delta-vocabulary lock waits stop promptly.
struct OverlayLedgerControl<'a> {
    ctx: &'a Ctx,
    opts: crate::history::HistoryOptions,
    held: std::cell::RefCell<Option<super::query_memory::QueryMemoryLease>>,
}

impl<'a> OverlayLedgerControl<'a> {
    fn new(ctx: &'a Ctx) -> Self {
        Self {
            ctx,
            opts: crate::history::HistoryOptions {
                cancel: Some(ctx.cancel.clone()),
                deadline: ctx.deadline,
            },
            held: std::cell::RefCell::new(None),
        }
    }
}

impl crate::budgeted::Control for OverlayLedgerControl<'_> {
    const CHECKS: bool = true;
    const ACCOUNTS: bool = true;

    fn check(&self, bytes: u64) -> Result<()> {
        self.ctx.check()?;
        let mut slot = self.held.borrow_mut();
        let current = slot.as_ref().map_or(0, |l| l.bytes);
        if bytes > current {
            let extra = self.ctx.output_lease(bytes - current)?;
            if let Some(existing) = slot.as_mut() {
                existing.merge(&mut Some(extra))?;
            } else {
                *slot = Some(extra);
            }
        }
        Ok(())
    }

    fn remaining(&self) -> u64 {
        self.ctx.memory_room()
    }

    fn read_limit(&self) -> crate::history::ReadLimit<'_> {
        let room = self.ctx.memory_room();
        crate::history::ReadLimit {
            options: &self.opts,
            memory: (room < u64::MAX / 2).then_some(room),
            held: 0,
        }
    }
}

/// The bytes one derived quad holds in the overlay: a 32-byte key in each of the seven
/// permutations of the delta, with the node overhead of the persistent sets.
const OVERLAY_QUAD_BYTES: u64 = 7 * 64;

impl Overlay {
    fn new(snap: Arc<Snapshot>) -> Overlay {
        Overlay {
            snap,
            to_query: FxHashMap::default(),
            to_session: FxHashMap::default(),
            leases: Vec::new(),
            attached_overlays: Vec::new(),
        }
    }

    fn add(&mut self, ctx: &Ctx, mut d: Derived) -> Result<()> {
        for (id, t) in &d.locals {
            let q = match t {
                LocalTerm::Key(k) => ctx.intern_key(k),
                LocalTerm::BNode => ctx.fresh_bnode(),
            };
            self.to_query.insert(*id, q);
            self.to_session.insert(q, *id);
        }
        if !d.shared.is_empty() {
            // Attach the largest shared overlay first so an empty snapshot delta takes it
            // in O(1) and only smaller overlays need to be merged.
            if d.shared.len() > 1 {
                d.shared
                    .sort_unstable_by_key(|a| std::cmp::Reverse(a.overlay.len()));
            }
            for st in d.shared {
                if st.overlay.is_empty() {
                    continue;
                }
                if self.attached_overlays.iter().any(|w| {
                    w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(&st.overlay))
                }) {
                    continue;
                }
                let effective_absent = d.absent_from_default && !self.snap.restored_base;
                let pinned = if effective_absent
                    && (self.snap.delta.is_empty()
                        || self
                            .snap
                            .delta
                            .inserts()
                            .saturating_add(self.snap.delta.deletes())
                            < st.overlay.len())
                {
                    st.overlay.delta_bytes()
                } else {
                    0
                };
                let mut lease = if pinned > 0 {
                    Some(ctx.output_lease(pinned)?)
                } else {
                    ctx.check()?;
                    None
                };
                let mut charged_cow = 0u64;
                let mut charge = |cow_bytes: u64| -> Result<()> {
                    if cow_bytes > charged_cow {
                        let extra = ctx.output_lease(cow_bytes - charged_cow)?;
                        if let Some(existing) = lease.as_mut() {
                            existing.merge(&mut Some(extra))?;
                        } else {
                            lease = Some(extra);
                        }
                        charged_cow = cow_bytes;
                    }
                    Ok(())
                };
                let control = OverlayLedgerControl::new(ctx);
                let mut check = || ctx.check();
                let snap = self.snap.with_shared_overlay_with(
                    &st.overlay,
                    d.absent_from_default,
                    st.hold,
                    &control,
                    &mut check,
                    &mut charge,
                )?;
                if let Some(lease) = lease {
                    self.leases.push(lease);
                }
                self.attached_overlays.push(Arc::downgrade(&st.overlay));
                self.snap = Arc::new(snap);
            }
        }
        if d.facts.is_empty() {
            return Ok(());
        }
        let map = |x: u64| -> Id {
            if Id(x).tag() == Tag::Local {
                self.to_query.get(&x).copied().unwrap_or(Id::UNDEF)
            } else {
                Id(x)
            }
        };
        let quads: Vec<[Id; 4]> = d
            .facts
            .iter()
            .map(|t| [map(t[0]), map(t[1]), map(t[2]), Id::DEFAULT_GRAPH])
            .filter(|q| !q[..3].contains(&Id::UNDEF))
            .collect();
        // The facts come from the session's tables, which a cache hit shares without a
        // charge, so the overlay's growth is charged here (Codex review F17-P1 #4). Tables
        // of several demands can hold the same facts, which the overlay keeps once. The
        // facts the overlay does not hold yet are reserved before it grows, and the
        // reservation then shrinks to the keys it grew by, which leaves out those the
        // base index holds.
        let spo = Perm::Spo.index();
        let held = &self.snap.delta.ins[spo];
        let mut seen: rustc_hash::FxHashSet<_> = rustc_hash::FxHashSet::default();
        let upper = quads
            .iter()
            .filter(|q| {
                let k = Perm::Spo.to_key(q);
                !held.contains(&k) && seen.insert(k)
            })
            .count();
        drop(seen);
        let bytes = |n: usize| (n as u64).saturating_mul(OVERLAY_QUAD_BYTES);
        let mut lease = ctx.output_lease(bytes(upper))?;
        let control = OverlayLedgerControl::new(ctx);
        let before = held.len();
        let snap = self
            .snap
            .with_overlay_with(&quads, d.absent_from_default, &control)?;
        let grown = snap.delta.ins[spo].len().saturating_sub(before);
        if grown < upper {
            drop(lease);
            lease = ctx.output_lease(bytes(grown))?;
        }
        self.leases.push(lease);
        self.snap = Arc::new(snap);
        Ok(())
    }

    /// The session's ids of query ids: the same for stored terms, the session's own for
    /// derived terms. `None` when an id is neither.
    fn reasoner_ids(&self, ids: &[Id]) -> Option<Vec<u64>> {
        ids.iter()
            .map(|id| {
                let minted = id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0;
                if id.tag() == Tag::Local || minted {
                    self.to_session.get(id).copied()
                } else {
                    Some(id.0)
                }
            })
            .collect()
    }

    fn current(&self) -> Arc<Snapshot> {
        self.snap.clone()
    }

    fn has_locals(&self) -> bool {
        self.to_query.values().any(|q| q.tag() == Tag::Local)
    }

    fn finish(self) -> Arc<Snapshot> {
        self.snap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(estimate: f64, materialized: bool, cached: bool) -> DemandInfo {
        DemandInfo {
            adornment: "p^bf".into(),
            rules: vec!["r".into()],
            estimate,
            materialized,
            cached,
        }
    }

    /// A pattern reads whenever the materialization holds its facts, since its
    /// derivation would add to the read, and derives when a backward rule lies in its
    /// cone. EXPLAIN's costs say so (spec F17 §4.3 as built).
    #[test]
    fn auto_reads_what_the_materialization_holds() {
        for rows in [0, 100, 1_000_000_000] {
            for estimate in [0.0, 10.0, 1e9] {
                for cached in [false, true] {
                    let (c, read, derive) = choose(&info(estimate, true, cached), rows);
                    assert_eq!(c, Choice::Read, "{rows} {estimate} {cached}");
                    assert!(read < derive, "{read} {derive}");
                }
            }
        }
        // a cached table costs less to copy than a derivation
        let (_, _, cached) = choose(&info(10.0, true, true), 100);
        let (_, _, fresh) = choose(&info(10.0, true, false), 100);
        assert!(cached < fresh);
        assert_eq!(
            choose(&info(10.0, false, false), 1).0,
            Choice::Derive,
            "backward rules in the cone"
        );
        assert!(decision_reason(&Choice::Derive, false).contains("backward"));
        assert!(decision_reason(&Choice::Read, true).contains("variable"));
    }

    /// The header is present under `demand` always and under `auto` only when a pattern
    /// was derived.
    #[test]
    fn the_header_names_the_mode_and_is_left_out_when_auto_read_everything() {
        let mut a = Applied::default();
        assert_eq!(
            a.header().as_deref(),
            Some("demand; derived=0; tables=0; cached=0")
        );
        a.auto = true;
        a.materialization = Materialization::Fresh;
        assert_eq!(a.header(), None);
        assert!(a.reads_inferred());
        a.report.tables = 2;
        a.report.derived = 7;
        assert_eq!(
            a.header().as_deref(),
            Some("auto; derived=7; tables=2; cached=0")
        );
        a.materialization = Materialization::Derive {
            reason: "stale".into(),
        };
        assert!(!a.reads_inferred());
        a.materialization = Materialization::StaleRead {
            reason: "stale".into(),
        };
        assert!(a.reads_inferred());
    }

    #[test]
    fn memory_parent_is_lazy_on_reads_all_and_populated_on_rewrite_and_start() {
        use crate::sparql::pool::QueryPool;
        use crate::sparql::{QueryOptions, query};
        use crate::store::{Store, StoreOptions};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ProbeSession;
        impl ReasoningSession for ProbeSession {
            fn intensional(
                &self,
                _s: Option<&Term>,
                _p: Option<&Term>,
                _o: Option<&Term>,
            ) -> Result<bool> {
                Ok(false)
            }
            fn prepare(
                &mut self,
                _demands: &[Demand],
                _estimates: bool,
            ) -> Result<Vec<DemandInfo>> {
                Ok(Vec::new())
            }
            fn derive(&mut self, _seeds: Vec<(usize, Vec<u64>)>) -> Result<Derived> {
                Ok(Derived::default())
            }
            fn report(&self) -> Report {
                Report::default()
            }
        }

        struct ProbeProvider {
            auto: bool,
            reads_all: bool,
            rewrites: bool,
            expected_domain: sparkles_budget::DomainId,
            rewrite_calls: AtomicUsize,
            start_calls: AtomicUsize,
        }

        impl ReasoningProvider for ProbeProvider {
            fn label(&self) -> String {
                "probe".into()
            }
            fn auto(&self) -> bool {
                self.auto
            }
            fn reads_all(&self, req: &SessionRequest) -> Option<Materialization> {
                assert!(
                    req.memory_parent.is_none(),
                    "reads_all must not eagerly construct ctx.memory_parent()"
                );
                self.reads_all.then_some(Materialization::Fresh)
            }
            fn rewrites(&self) -> bool {
                self.rewrites
            }
            fn rewrite(
                &self,
                _query: &spargebra::Query,
                _bound: &[(String, Term)],
                req: &SessionRequest,
            ) -> Result<Option<Rewritten>> {
                self.rewrite_calls.fetch_add(1, Ordering::SeqCst);
                let parent = req
                    .memory_parent
                    .as_ref()
                    .expect("rewrite must receive ctx.memory_parent()");
                assert_eq!(parent.domain(), self.expected_domain);
                Ok(None)
            }
            fn start(&self, req: SessionRequest) -> Result<Box<dyn ReasoningSession>> {
                self.start_calls.fetch_add(1, Ordering::SeqCst);
                let parent = req
                    .memory_parent
                    .as_ref()
                    .expect("start must receive ctx.memory_parent()");
                assert_eq!(parent.domain(), self.expected_domain);
                Ok(Box::new(ProbeSession))
            }
        }

        let store = Store::in_memory(StoreOptions::default());
        let pool = QueryPool::new(16 << 20);

        // 1. auto + reads_all + !rewrites: neither rewrite nor start is called.
        let p_auto = Arc::new(ProbeProvider {
            auto: true,
            reads_all: true,
            rewrites: false,
            expected_domain: pool.domain(),
            rewrite_calls: AtomicUsize::new(0),
            start_calls: AtomicUsize::new(0),
        });
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            reasoning: Some(p_auto.clone()),
            ..Default::default()
        };
        query(store.snapshot(), "SELECT * WHERE { ?s ?p ?o }", &opts).unwrap();
        assert_eq!(p_auto.rewrite_calls.load(Ordering::SeqCst), 0);
        assert_eq!(p_auto.start_calls.load(Ordering::SeqCst), 0);
        assert_eq!(pool.granted(), 0);

        // 2. demand + rewrites: both rewrite and start receive a parent in pool.domain().
        let p_ql = Arc::new(ProbeProvider {
            auto: false,
            reads_all: false,
            rewrites: true,
            expected_domain: pool.domain(),
            rewrite_calls: AtomicUsize::new(0),
            start_calls: AtomicUsize::new(0),
        });
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            reasoning: Some(p_ql.clone()),
            ..Default::default()
        };
        query(store.snapshot(), "SELECT * WHERE { ?s ?p ?o }", &opts).unwrap();
        assert_eq!(p_ql.rewrite_calls.load(Ordering::SeqCst), 1);
        assert_eq!(p_ql.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(pool.granted(), 0);

        // 3. Custom provider overriding `rewrite` without overriding `rewrites()` still runs.
        struct CustomRewriteProvider {
            expected_domain: sparkles_budget::DomainId,
            rewrite_calls: AtomicUsize,
        }
        impl ReasoningProvider for CustomRewriteProvider {
            fn label(&self) -> String {
                "custom-rewrite".into()
            }
            fn rewrite(
                &self,
                query: &spargebra::Query,
                _bound: &[(String, Term)],
                req: &SessionRequest,
            ) -> Result<Option<Rewritten>> {
                self.rewrite_calls.fetch_add(1, Ordering::SeqCst);
                let parent = req
                    .memory_parent
                    .as_ref()
                    .expect("custom rewrite must receive ctx.memory_parent()");
                assert_eq!(parent.domain(), self.expected_domain);
                Ok(Some(Rewritten {
                    query: query.clone(),
                    derive: Vec::new(),
                    nodes: Vec::new(),
                    warnings: Vec::new(),
                    inputs: Vec::new(),
                }))
            }
            fn start(&self, _req: SessionRequest) -> Result<Box<dyn ReasoningSession>> {
                Ok(Box::new(ProbeSession))
            }
        }
        let custom = Arc::new(CustomRewriteProvider {
            expected_domain: pool.domain(),
            rewrite_calls: AtomicUsize::new(0),
        });
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            reasoning: Some(custom.clone()),
            ..Default::default()
        };
        query(store.snapshot(), "SELECT * WHERE { ?s ?p ?o }", &opts).unwrap();
        assert_eq!(custom.rewrite_calls.load(Ordering::SeqCst), 1);
        assert_eq!(pool.granted(), 0);
    }
}
