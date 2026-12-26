//! Forward-chaining reasoning for Sparkles (Jena `GenericRuleReasoner` FORWARD mode /
//! `infer` equivalent).
//!
//! The reasoner loads its input graphs into memory as id-level triples, runs a rule set
//! to a fixpoint with semi-naive evaluation, and writes every derived triple that is not
//! already asserted into the named graph [`INFERRED_GRAPH`]. The input graphs are the
//! **default graph** unless [`ReasonOptions::inputs`] names others, plus the graphs their
//! `owl:imports` lead to (see [`inputs`]). Queries see the entailments by adding that
//! graph to their default graph (`QueryOptions::default_graph_extra`).
//!
//! Rule sets: [`Profile::Rdfs`] (full RDFS entailment), [`Profile::RdfsSimple`]
//! (subClassOf / subPropertyOf / domain / range), [`Profile::OwlRl`] (an OWL 2 RL subset
//! comparable to Jena's OWL Mini) or any Jena rule text ([`Profile::Rules`]).
//!
//! [`materialize_incremental`] updates a previous materialization from the changes to
//! the input graphs since its commit, with the same result as a full run.

#[cfg(test)]
mod alloc_probe;
pub mod analysis;
mod budget;
mod builtins;
pub mod chasebench;
mod closure;
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub use closure::set_batch as set_closure_batch;
pub mod contract;
pub mod datavalue;
mod demand;
pub mod diagnostics;
mod engine;
mod equiv;
pub mod explain;
pub mod extras;
mod facts;
pub mod fixpoint;
mod graph;
#[cfg(test)]
mod hierarchy_tests;
mod incremental;
pub mod inputs;
mod ir;
mod layer;
mod lookups;
#[doc(hidden)]
pub use layer::Equality;
pub use layer::Storage;
mod maintain;
pub mod parser;
mod pool;
mod predicate_components;
pub mod qlrewrite;
pub mod query;
mod reuse;
pub mod router;
pub mod shacl_af;
mod specialize;
mod swrl;
pub mod tables;
mod terms;
mod tier;
#[cfg(all(test, unix))]
mod unreadable_tests;
pub mod whynot;
mod witness;

pub use budget::MemoryExceeded as MemoryLimitExceeded;
pub use equiv::{CompressedClosure, SameAsConflict};
pub use extras::{Extras, UnknownVocabulary, Vocabulary};
pub use inputs::{
    Fetched, GraphRef, Import, ImportMode, Inputs, LocationMapping, Resolved, fetch_imports,
};
pub use maintain::{
    Cache, DEFAULT_CACHE_BYTES, DEFAULT_CACHE_TRIPLES, FactDerivation, FactWitnesses,
    literal_typings, literal_typings_controlled, literal_typings_controlled_guarded,
};
pub use parser::{
    BuiltinCall, Clause, Direction, Node, RelationAtom, Rule, RuleParseError, TriplePattern,
    owl_program, parse_rules, rules_text, uses_program,
};
pub use predicate_components::DerivedCounts;
pub use router::{
    ProfileRequest, ROUTER_VERSION, RouteCoverage, RouteDecision, RouteIntent, RouteOptions,
    RouteRow, effective_program_digest, parse_promotion_ceiling,
};
pub use sparkles_budget::ParentHandle;

use anyhow::Context as _;
use budget::{Budget, Held, WorkingWarnings};
use incremental::Fallback;
use oxrdf::{NamedNode, NamedOrBlankNode, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::access::triples::support::PublicationResult;
use sparkles_core::builder::{
    DEFAULT_MAX_BLOCK_ROWS, DEFAULT_MAX_MERGE_FAN_IN, DEFAULT_MAX_RUN_QUADS,
    DEFAULT_MERGE_IO_BUF_BYTES, QuadRunOptions, SortedQuadRuns, SortedQuadSpooler,
    compaction_working_set_bytes,
};
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::store::{GraphReplacePath, Snapshot, Store};
use std::fmt;
use std::mem::size_of;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use terms::{LocalTerm, Terms};

pub use sparkles_core::INFERRED_GRAPH;
pub use witness::{DEFAULT_MAX_WITNESSES, MAX_WITNESSES_LIMIT, WitnessReport};

/// Full RDFS entailment (Jena `etc/rdfs.rules`, W3C RDF 1.1 Semantics rules).
pub const RDFS_RULES: &str = include_str!("../rules/rdfs.rules");
/// RDFS subset: subClassOf / subPropertyOf closure and inheritance, domain, range.
pub const RDFS_SIMPLE_RULES: &str = include_str!("../rules/rdfs-simple.rules");
/// OWL 2 RL subset (comparable to Jena OWL Mini/Micro).
pub const OWL_RL_RULES: &str = include_str!("../rules/owl-rl.rules");
/// The rules of OWL 2 RL that [`OWL_RL_RULES`] covers only up to a size, one per line:
/// the rule, the largest size covered and what the size counts. Lines that start with
/// `#` are comments.
pub const OWL_RL_GAPS: &str = include_str!("../rules/owl-rl.gaps");

/// Which rules to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Profile {
    Rdfs,
    RdfsSimple,
    OwlRl,
    /// OWL 2 RL subset with reflexive `owl:sameAs` for every RDF resource.
    OwlRlReflexive,
    /// OWL 2 QL query rewriting (spec F17 §7): queries are rewritten against the OWL 2 QL
    /// axioms of the input graphs, and a pattern the rewriting does not cover is derived
    /// with the rules of [`Profile::OwlRl`]. Only query-time reasoning takes it; a
    /// materialization refuses it.
    OwlQl,
    /// Jena rule text
    Rules(String),
    /// SHACL Advanced Features rules, and SPIN rules, read from a shapes graph
    /// ([`shacl_af`]); a materialization runs them, and nothing else does
    ShaclAf(shacl_af::ShaclAf),
}

const OWL_RL_REFLEXIVE_RULES: &str = concat!(
    include_str!("../rules/owl-rl.rules"),
    "
[eq-ref-s: (?s ?p ?o) -> (?s owl:sameAs ?s)]
[eq-ref-p: (?s ?p ?o) -> (?p owl:sameAs ?p)]
[eq-ref-o: (?s ?p ?o), notLiteral(?o) -> (?o owl:sameAs ?o)]
"
);

impl Profile {
    /// The RL rules with reflexive equality for every RDF resource.
    /// The ordinary profile retains the historical sparse diagonal.
    pub fn owl_rl_reflexive() -> Self {
        Self::OwlRlReflexive
    }

    fn representative_rules(&self) -> bool {
        matches!(self, Self::OwlRl | Self::OwlRlReflexive)
    }

    pub fn name(&self) -> &str {
        match self {
            Profile::Rdfs => "rdfs",
            Profile::RdfsSimple => "rdfs-simple",
            Profile::OwlRl => "owl-rl",
            Profile::OwlRlReflexive => "owl-rl-reflexive",
            Profile::OwlQl => "owl-ql",
            Profile::Rules(_) => "rules",
            Profile::ShaclAf(_) => "shacl-af",
        }
    }

    /// The rule text of this profile.
    pub fn text(&self) -> &str {
        match self {
            Profile::Rdfs => RDFS_RULES,
            Profile::RdfsSimple => RDFS_SIMPLE_RULES,
            Profile::OwlRl | Profile::OwlQl => OWL_RL_RULES,
            Profile::OwlRlReflexive => OWL_RL_REFLEXIVE_RULES,
            Profile::Rules(t) => t,
            Profile::ShaclAf(_) => "",
        }
    }

    pub fn rules(&self) -> Result<Vec<Rule>, RuleParseError> {
        if let Profile::ShaclAf(_) = self {
            return Err(RuleParseError {
                line: 0,
                column: 0,
                message: "the shacl-af profile reads its rules from a shapes graph, and only \
                          a materialization runs them"
                    .into(),
            });
        }
        parse_rules(self.text())
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "unknown reasoning profile '{0}' (expected rdfs, rdfs-simple, owl-rl, owl, owl-ql or shacl-af)"
)]
pub struct UnknownProfile(pub String);

impl FromStr for Profile {
    type Err = UnknownProfile;
    fn from_str(s: &str) -> Result<Profile, UnknownProfile> {
        let (name, params) = s.trim().split_once('?').unwrap_or((s.trim(), ""));
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "shacl-af" | "shaclaf" | "shacl-rules"
        ) {
            return shacl_af::ShaclAf::parse_params(params)
                .map(Profile::ShaclAf)
                .map_err(|e| UnknownProfile(format!("{s}: {e}")));
        }
        match s.trim().to_ascii_lowercase().as_str() {
            "rdfs" | "rdfs-full" => Ok(Profile::Rdfs),
            "rdfs-simple" | "rdfssimple" | "simple" => Ok(Profile::RdfsSimple),
            "owl-rl" | "owlrl" | "owl" | "owl-mini" | "owlmini" | "owl-micro" | "owlmicro" => {
                Ok(Profile::OwlRl)
            }
            "owl-rl-reflexive" => Ok(Profile::owl_rl_reflexive()),
            "owl-ql" | "owlql" | "owl2ql" | "ql" => Ok(Profile::OwlQl),
            _ => Err(UnknownProfile(s.to_string())),
        }
    }
}

/// Progress callback: (fraction done in `[0, 1]`, message).
pub use sparkles_core::task::ProgressFn;

/// The default of [`ReasonOptions::max_inferred`]: 50 million derived triples.
pub const DEFAULT_MAX_INFERRED: usize = 50_000_000;

/// A run stopped because it derived, or was about to derive, more triples than
/// [`ReasonOptions::max_inferred`] allows. The run changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "reasoning exceeded the limit of {limit} inferred triples{context}; raise the limit with \
     --max-inferred (sparkles infer), --reason-max-inferred or maxInferred (the server), or \
     max_inferred (the library and bindings)"
)]
pub struct InferredLimitExceeded {
    /// the limit the run had
    pub limit: usize,
    /// the rule that produced the most candidates in the last iteration, for the message
    /// (with a leading space), or empty
    pub context: String,
}

/// How existential rules (TGDs) evaluate triggers during materialization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ChaseMode {
    /// Restricted (standard) chase (spec C24 §6.5, ChaseBench single-TGD-parallel):
    /// fire a trigger only when no single assignment to all existential variables
    /// simultaneously satisfies every head atom of the rule.
    #[default]
    Restricted,
    /// Semi-oblivious chase: fire for each distinct frontier tuple without checking head
    /// satisfaction, keying fresh deterministic blank nodes by
    /// `(rule_id, existential_slot, frontier_tuple)`.
    SemiOblivious,
}

/// Reasoning limits, cancellation and progress reporting.
#[derive(Clone)]
pub struct ReasonOptions {
    /// Return the inferred graph change through the store's dry-run result.
    pub dry_run: bool,
    /// What a dry run lists and the limits of that listing. It is read only when
    /// [`dry_run`](Self::dry_run) is set.
    pub preview: sparkles_core::preview::DryRun,
    /// Store inferred triples in the ordinary graph or a disposable canonical layer.
    pub storage: Storage,
    /// Request-local controls for isolated entailment analyses. Ordinary runs leave this absent.
    pub analysis: Option<Arc<analysis::AnalysisContext>>,
    /// Maximum number of semi-naive iterations before giving up.
    pub max_iterations: usize,
    /// Maximum number of derived triples before giving up, [`DEFAULT_MAX_INFERRED`] by
    /// default. A run that passes it fails with [`InferredLimitExceeded`]. `usize::MAX`
    /// sets no limit.
    pub max_inferred: usize,
    /// Set to `true` to cancel.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Called with (fraction done in `[0, 1]`, message).
    pub progress: Option<ProgressFn>,
    /// The graphs the rules read (the default graph and its imports by default).
    pub inputs: Inputs,
    /// The estimated heap a run may use at any time, in bytes, before it fails. It
    /// covers the derived facts and their indexes, the local terms the rules make, the
    /// candidates and caches of rule evaluation, the previous closure of an incremental
    /// run with its maintenance state, the buffers that write the inferred graph and the
    /// closure kept for the next run. Each is charged before it grows. The store's block
    /// cache is not counted.
    ///
    /// When `None`, behavior depends on [`memory_parent`](Self::memory_parent) and the
    /// environment. If `memory_parent` is `Some`, no separate local ceiling is added and
    /// the parent budget governs. If both are `None` and `SPARKLES_REASONER_MAX_MEMORY`
    /// parses as a `usize`, a positive value sets that local limit in bytes and `0` opts
    /// out of any local ceiling. Otherwise Sparkles applies an automatic local ceiling
    /// of 70% of physical capacity or the tightest visible cgroup limit, whichever
    /// is smaller. Unknown capacity uses an estimate of 512 MiB.
    pub max_memory: Option<usize>,
    /// Parent memory handle that the run's budget reserves from in chunks (`None`: unpooled).
    pub memory_parent: Option<ParentHandle>,
    /// Threads for rule evaluation: at most the size of [`pool`](Self::pool) when there
    /// is one. Without a configured pool, the default is a shared
    /// pool of half the available cores (at least one). An explicit zero selects
    /// global rayon. The default also respects a smaller caller pool on rayon.
    pub threads: Option<usize>,
    /// The reasoning pool runs evaluate on and are admitted to (the server's), see
    /// [`ReasoningPool`].
    pub pool: Option<Arc<ReasoningPool>>,
    /// Evaluate transitive and equivalence rules with closure operators, which reach the
    /// same closure in fewer iterations. `true` by default. `false` evaluates them as
    /// ordinary rules, for differential tests and measurements.
    #[doc(hidden)]
    pub closure_operators: bool,
    /// Compress `owl:sameAs` equivalence classes with Union-Find canonical rewriting
    /// during semi-naive fixpoint evaluation, avoiding quadratic clique materialization
    /// in the derived tier. `true` by default (active when [`closure_operators`](Self::closure_operators)
    /// is also `true`). `false` evaluates `owl:sameAs` explicitly, for differential tests
    /// and measurements.
    #[doc(hidden)]
    pub same_as_compression: bool,
    /// Keep eligible OWL 2 RL symmetric+transitive object properties as compact
    /// union-find equivalence components rather than materializing quadratic cliques in
    /// the derived tier. `true` by default (active only on the built-in OWL-RL profile
    /// when [`closure_operators`](Self::closure_operators) is `true` and no custom rules,
    /// extras, demand, or witnesses are active). `false` falls back to explicit Wave C
    /// equivalence closure, for differential tests and measurements.
    #[cfg(any(test, feature = "bench-internals"))]
    #[doc(hidden)]
    pub compact_sym_trans: bool,
    /// Order the bodies of rules with three or more atoms from sampled bindings where
    /// the sample makes an order at least twice as cheap as the greedy planner's
    /// (spec F23, roadmap item 939). `true` by default. `false` keeps the greedy
    /// planner's order of every body, for differential tests and measurements. A run
    /// derives the same facts either way.
    #[cfg(any(test, feature = "bench-internals"))]
    #[doc(hidden)]
    pub sampled_planning: bool,
    /// Evaluate stratifiable Jena `noValue` against complete lower strata.
    /// The default preserves forward firing order. Native negated atoms always
    /// use strata. Unstratifiable Jena programs keep forward firing order.
    pub stratified_negation: bool,
    /// Keep up to this many witnesses per fact of the closure (spec F18 §7.1): sets of
    /// input quads from which the rules derive the fact, kept with the provenance
    /// algebra of F13 and maintained by incremental runs. They live with the closure a
    /// [`Cache`] keeps, where [`Cache::witnesses`] reads them. `None`, the default, keeps
    /// none, and a run then does no work for them. A protection that shows inferences
    /// by their support turns them on.
    pub witnesses: Option<usize>,
    /// Report the change of [`INFERRED_GRAPH`] that an incremental run commits, as
    /// [`ReasonReport::inferred_change`]. Off by default, since the change is held in
    /// memory until the report is read.
    pub inferred_change: bool,
    /// Called once with the state the run reads, while the run holds the writer lock and
    /// before it derives anything, after a progress report. The warnings it returns join
    /// the report's, so that a check of the input graphs sees exactly what the rules
    /// read. An error fails the run, and a long check observes [`cancel`](Self::cancel)
    /// itself.
    pub inspect: Option<InspectFn>,
    /// Called once under the writer lock with the snapshot and resolved inputs before
    /// deriving, to resolve an automatic profile selection against the exact snapshot the
    /// rules read. When `None`, `ProfileRequest::Auto` runs the built-in router directly.
    pub resolve_profile: Option<ResolveProfileFn>,
    /// Optional ceiling bounding upward profile promotion for `ProfileRequest::Auto`
    /// materializations (for example, keeping scheduled reruns at or below the previous
    /// resolved profile). Demotion is never blocked.
    pub promotion_ceiling: Option<Profile>,
    /// How existential rules (TGDs) evaluate triggers: [`ChaseMode::Restricted`] by
    /// default (spec C24 §6.5) or [`ChaseMode::SemiOblivious`].
    pub chase_mode: ChaseMode,
    /// Require existential rule programs to pass the static weak-acyclicity check
    /// (spec C24 §6.5). `true` by default; set to `false` to run non-weakly-acyclic TGD
    /// programs under `max_iterations`, `max_inferred`, memory, and cancellation limits.
    pub require_weakly_acyclic: bool,
}

/// A check of the state a run reads ([`ReasonOptions::inspect`]).
pub type InspectFn =
    Arc<dyn Fn(&Arc<sparkles_core::store::Snapshot>) -> anyhow::Result<Vec<String>> + Send + Sync>;

/// A profile resolver hook run under the writer lock ([`ReasonOptions::resolve_profile`]).
pub type ResolveProfileFn = Arc<
    dyn Fn(&Arc<sparkles_core::store::Snapshot>, &inputs::Resolved) -> anyhow::Result<RouteDecision>
        + Send
        + Sync,
>;

impl Default for ReasonOptions {
    fn default() -> Self {
        ReasonOptions {
            dry_run: false,
            preview: Default::default(),
            storage: Storage::Graph,
            analysis: None,
            max_iterations: 10_000,
            max_inferred: DEFAULT_MAX_INFERRED,
            cancel: None,
            progress: None,
            inputs: Inputs::default(),
            max_memory: None,
            memory_parent: None,
            threads: None,
            pool: None,
            closure_operators: true,
            same_as_compression: true,
            #[cfg(any(test, feature = "bench-internals"))]
            compact_sym_trans: true,
            #[cfg(any(test, feature = "bench-internals"))]
            sampled_planning: true,
            stratified_negation: false,
            witnesses: None,
            inferred_change: false,
            inspect: None,
            resolve_profile: None,
            promotion_ceiling: None,
            chase_mode: ChaseMode::Restricted,
            require_weakly_acyclic: true,
        }
    }
}

impl ReasonOptions {
    #[inline]
    fn compact_sym_trans_enabled(&self) -> bool {
        #[cfg(any(test, feature = "bench-internals"))]
        {
            self.compact_sym_trans
        }
        #[cfg(not(any(test, feature = "bench-internals")))]
        {
            true
        }
    }

    #[inline]
    fn sampled_planning_enabled(&self) -> bool {
        #[cfg(any(test, feature = "bench-internals"))]
        {
            self.sampled_planning
        }
        #[cfg(not(any(test, feature = "bench-internals")))]
        {
            true
        }
    }
}

impl fmt::Debug for ReasonOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReasonOptions")
            .field("dry_run", &self.dry_run)
            .field("storage", &self.storage)
            .field("analysis", &self.analysis.as_ref().map(|_| "…"))
            .field("max_iterations", &self.max_iterations)
            .field("max_inferred", &self.max_inferred)
            .field("cancel", &self.cancel)
            .field("progress", &self.progress.as_ref().map(|_| "…"))
            .field("inputs", &self.inputs)
            .field("max_memory", &self.max_memory)
            .field("memory_parent", &self.memory_parent.as_ref().map(|_| "…"))
            .field("threads", &self.threads)
            .field("pool", &self.pool.as_ref().map(|p| p.threads()))
            .field("closure_operators", &self.closure_operators)
            .field("same_as_compression", &self.same_as_compression)
            .field("compact_sym_trans", &self.compact_sym_trans_enabled())
            .field("sampled_planning", &self.sampled_planning_enabled())
            .field("stratified_negation", &self.stratified_negation)
            .field("witnesses", &self.witnesses)
            .field("inferred_change", &self.inferred_change)
            .field("inspect", &self.inspect.as_ref().map(|_| "…"))
            .field(
                "resolve_profile",
                &self.resolve_profile.as_ref().map(|_| "…"),
            )
            .field("promotion_ceiling", &self.promotion_ceiling)
            .field("chase_mode", &self.chase_mode)
            .field("require_weakly_acyclic", &self.require_weakly_acyclic)
            .finish()
    }
}

/// Outcome of a reasoning run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReasonReport {
    /// Legacy profile name: always equal to the **resolved** executable profile.
    pub profile: String,
    /// Requested profile selector (`"auto"` or explicit profile name).
    pub requested_profile: Option<String>,
    /// Resolved executable profile name (matches [`profile`](Self::profile)).
    pub resolved_profile: Option<String>,
    /// Router version used when [`requested_profile`](Self::requested_profile) is `"auto"`.
    pub router_version: Option<u32>,
    /// Canonical sorted route reasons when automatic routing ran.
    pub route_reasons: Vec<String>,
    /// Base snapshot commit (`seq`) inspected and read before committing output.
    pub source_commit: Option<u64>,
    /// Hex digest of the effective resolved program, extras, and input policy.
    pub program_digest: Option<String>,
    /// Exact count of validated OWL axioms outside the RL envelope, when inspected.
    pub outside_rl_axioms: Option<usize>,
    /// Previous resolved profile when an incremental run fell back due to a route/program change.
    pub previous_profile: Option<String>,
    /// number of rules that were run (after flattening nested rules and skipping
    /// unsupported ones)
    pub rules: usize,
    pub iterations: usize,
    /// triples in [`INFERRED_GRAPH`] after the run
    pub inferred: u64,
    pub millis: u64,
    pub warnings: Vec<String>,
    /// the commit that wrote the inferences, or the unchanged head (at which the data
    /// was read) when the run changed nothing; `None` for [`infer`] (a dry run)
    pub receipt: Option<sparkles_core::commit::Receipt>,
    /// how the run materialized
    pub method: Method,
    /// why a run asked to update a previous materialization ran in full
    pub fallback: Option<String>,
    /// what an incremental run changed
    pub changes: Option<Changes>,
    /// triples the run added to [`INFERRED_GRAPH`]
    pub inferred_added: u64,
    /// triples the run removed from [`INFERRED_GRAPH`]
    pub inferred_removed: u64,
    /// With [`ReasonOptions::inferred_change`], the change an incremental run committed
    /// to [`INFERRED_GRAPH`]: each triple it added with weight `+1` and each it removed
    /// with weight `-1`, once each, in the ids of the snapshot that
    /// [`receipt`](Self::receipt) names. `None` for a full run, a run that fell back to
    /// one, and a run without the option, which tells a reader of the change to read the
    /// inferred graph again.
    pub inferred_change: Option<Vec<([Id; 3], i64)>>,
    /// the graphs the run read, with its imports
    pub inputs: Option<Resolved>,
    /// the largest estimated heap the run used at any time, within
    /// [`ReasonOptions::max_memory`] when the run succeeds
    pub peak_bytes: u64,
    /// index scans of the input graphs the run issued: rule evaluation and the GeoSPARQL
    /// default geometries. A read that the answers a kept closure remembers serve counts
    /// as the scan it saves.
    pub base_scans: u64,
    /// threads the rules were evaluated on
    pub threads: usize,
    /// the witnesses the run built or updated, when [`ReasonOptions::witnesses`] asks
    /// for them
    pub witnesses: Option<WitnessReport>,
    /// the round cap of a `shacl-af` run ([`shacl_af::ShaclAf::max_rounds`])
    pub max_rounds: Option<usize>,
    /// the groups of rules of a `shacl-af` run, in the order they ran, with their rounds
    pub rule_groups: Vec<shacl_af::RuleGroup>,
}

/// How a run materialized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Method {
    /// every rule over the whole default graph
    #[default]
    Full,
    /// the previous closure, updated with the changes since its commit
    Incremental,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Full => "full",
            Method::Incremental => "incremental",
        }
    }
}

/// What an incremental run changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// triples added to the input graphs since the previous run (to their union)
    pub base_added: u64,
    /// triples removed from the input graphs since the previous run (from their union)
    pub base_removed: u64,
    /// derived facts whose other proofs were searched for
    pub checked: u64,
    /// facts that left the closure (some came back with the added triples)
    pub removed: u64,
    /// facts that joined the closure
    pub derived: u64,
    /// where the previous closure came from: `memory` or `store`
    pub source: String,
}

/// The wall time of a run's phases in microseconds, for the trace event that [`finish`]
/// writes with the target `sparkles_reasoner::timing`.
struct Laps {
    last: Instant,
    laps: Vec<(&'static str, u64)>,
}

impl Laps {
    fn new(start: Instant) -> Laps {
        Laps {
            last: start,
            laps: Vec::new(),
        }
    }

    /// The time since the lap before is the time of `phase`.
    fn lap(&mut self, phase: &'static str) {
        let now = Instant::now();
        self.add(phase, now.duration_since(self.last).as_micros() as u64);
        self.last = now;
    }

    /// A phase timed by its own code, which lies inside the next lap.
    fn add(&mut self, phase: &'static str, micros: u64) {
        self.laps.push((phase, micros));
    }
}

impl fmt::Display for Laps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (phase, micros)) in self.laps.iter().enumerate() {
            let sep = if i == 0 { "" } else { " " };
            write!(f, "{sep}{phase}={micros}")?;
        }
        Ok(())
    }
}

fn progress(opts: &ReasonOptions, f: f32, msg: &str) {
    if let Some(p) = &opts.progress {
        p(f, msg);
    }
}

/// In-memory reasoning result (before writing): the derived facts, with the input graphs
/// as the graph's base tier.
struct Derivation {
    graph: graph::Graph,
    terms: Terms,
    rules: usize,
    iterations: usize,
    warnings: WorkingWarnings,
    /// the GeoSPARQL default geometries the run added as facts, sorted, and their charge
    defaults: Option<(Vec<[u64; 3]>, Held)>,
    base_scans: u64,
    threads: usize,
    /// the relation part of the built-in OWL rule set's program (item 517), which a
    /// closure expanded from `owl:sameAs` compression runs again for its relation facts
    relation_part: Option<Box<ir::Program>>,
    /// the run's memory: declared last so every payload and `Held` drops before parent credit returns
    budget: Arc<Budget>,
}

pub use pool::ReasoningPool;

/// Test hook: the threads of the own pools of reasoning runs that are working now. It
/// drops before a run gives its workers back, so it never exceeds the capacity of the
/// reasoning pool the runs are admitted to.
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub fn run_pool_threads() -> usize {
    pool::run_pool_threads()
}

/// A reasoning pool of `threads` threads, for [`ReasonOptions::pool`].
pub fn thread_pool(threads: usize) -> anyhow::Result<Arc<ReasoningPool>> {
    Ok(Arc::new(ReasoningPool::new(threads)?))
}

/// Run `f` off rayon, admitted to the threads the options ask for (see [`pool`]).
fn admitted<T: Send>(
    opts: &ReasonOptions,
    f: impl FnOnce(&pool::Exec) -> anyhow::Result<T> + Send,
) -> anyhow::Result<T> {
    let workers = pool::for_run(opts)?;
    pool::off_rayon(|| with_permit(opts, workers.as_ref(), f))
}

/// Call on the native thread which owns and releases the reasoning permit.
fn with_permit<T>(
    opts: &ReasonOptions,
    workers: Option<&Arc<ReasoningPool>>,
    f: impl FnOnce(&pool::Exec) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let threads = if opts.pool.is_none() && opts.threads.is_none() {
        pool::caller_threads()
    } else {
        opts.threads
    };
    let exec = pool::Exec::admit(threads, workers, opts.cancel.as_deref())?;
    f(&exec)
}

fn derive(
    exec: &pool::Exec,
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    graphs: &[Id],
    opts: &ReasonOptions,
) -> anyhow::Result<Derivation> {
    let budget = Budget::for_run(opts.max_memory, opts.memory_parent.clone());
    derive_with_budget(exec, snap, profile, extras, graphs, opts, budget)
}

fn derive_with_budget(
    exec: &pool::Exec,
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    graphs: &[Id],
    opts: &ReasonOptions,
    budget: Arc<Budget>,
) -> anyhow::Result<Derivation> {
    exec.install(|| derive_here(snap, profile, extras, graphs, opts, budget, false, false))
}

#[allow(clippy::too_many_arguments)]
fn derive_here(
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    graphs: &[Id],
    opts: &ReasonOptions,
    budget: Arc<Budget>,
    keep_records: bool,
    independent: bool,
) -> anyhow::Result<Derivation> {
    let mut rules = profile_rules(profile, extras)?;
    progress(opts, 0.0, "reading the input graphs");
    let base = Arc::new(facts::Base::new(snap.clone(), graphs)?);
    let mut g = graph::Graph::with_base_in(base.clone(), &budget)?;
    let mut terms = Terms::new_in(snap, &budget)?;
    if let Some(context) = &opts.analysis {
        terms.set_analysis(context.clone())?;
    }
    let _swrl = if *profile == Profile::OwlRl {
        let (additional, held) =
            swrl::read_rules(&base, &terms, &budget, &|| check_run_controls(opts))?;
        rules.extend(additional);
        Some(held)
    } else {
        None
    };
    let mut defaults = None;
    if extras.geo_default_geometry {
        let d = default_geometries_for_run(&base, &terms, &budget, opts)?;
        g.try_add_batch(d.0.iter().copied())?;
        defaults = Some(d);
    }
    let mut warnings = WorkingWarnings::new(&budget);
    let stratify = stratify_jena(&rules, opts.stratified_negation);
    if stratify || (parser::uses_program(&rules) && !parser::owl_program(&rules)) {
        // a rule program (item 839): its strata run in order, and it reads lists again
        // when their cells arrive, so it needs neither the closure operators nor a restart
        let mut info = engine::frontend::compile_with_acyclicity(
            &rules,
            &terms,
            &mut warnings,
            false,
            opts.require_weakly_acyclic,
        )?;
        info.program.stratify_jena = stratify && info.program.strata.stratified.is_ok();
        if let Some(context) = &opts.analysis {
            context.check()?;
        }
        let limits = engine::Limits {
            max_iterations: opts.max_iterations,
            max_inferred: opts.max_inferred,
            cancel: opts.cancel.clone(),
            deadline: None,
            progress: opts.progress.clone(),
            budget: budget.clone(),
            closures: false,
            magic: None,
            sampled_planning: opts.sampled_planning_enabled(),
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: opts.chase_mode,
        };
        progress(opts, 0.1, "reasoning");
        let out = engine::run_program_retained(
            &mut g,
            &info.program,
            &terms,
            &limits,
            &mut warnings,
            keep_records,
        )?;
        budget.check_peak()?;
        return Ok(Derivation {
            graph: g,
            terms,
            rules: info.program.rules.len(),
            iterations: out.iterations,
            warnings,
            budget,
            defaults,
            base_scans: base.scans(),
            threads: rayon::current_num_threads(),
            relation_part: None,
        });
    }
    // Jena rules, or the built-in OWL rule set with its relations (item 517), which runs
    // as Jena rules do: one stratum, with the closure operators, `owl:sameAs`
    // compression and the restarts they need
    let mut compiled = RunRules::new(&rules, &terms, &mut warnings)?;
    if independent {
        layer::omit_replacement(&mut compiled)?;
    }
    let keep_records = keep_records && compiled.blocker(&terms).is_none();
    let relations = compiled.has_relations();
    if relations {
        g.set_relations();
    }
    if let Some(context) = &opts.analysis {
        context.check()?;
    }
    let mut limits = engine::Limits {
        max_iterations: opts.max_iterations,
        max_inferred: opts.max_inferred,
        cancel: opts.cancel.clone(),
        deadline: None,
        progress: opts.progress.clone(),
        budget: budget.clone(),
        closures: opts.closure_operators && opts.analysis.is_none(),
        magic: None,
        sampled_planning: opts.sampled_planning_enabled(),
        relations: crate::engine::RelationRows::Bounded,
        chase_mode: opts.chase_mode,
    };
    let mut same_as_compression = opts.same_as_compression && limits.closures;
    let mut compact_sym_trans = matches!(profile, Profile::OwlRl)
        && extras.is_empty()
        && limits.closures
        && opts.storage == Storage::Graph
        && opts.compact_sym_trans_enabled()
        && opts.analysis.is_none()
        && opts.witnesses.is_none();
    let mut disabled_compact_preds: FxHashSet<u64> = FxHashSet::default();
    let mut compact_fallbacks: Vec<(u64, &'static str)> = Vec::new();
    let mut compact_restart_held = Held::new(&budget);
    progress(opts, 0.1, "reasoning");
    let out = loop {
        if opts.storage == Storage::Layer
            && !keep_records
            && !relations
            && engine::agenda::eligible(&compiled, &limits)
        {
            progress(opts, 0.1, "propagating single-atom rules");
            break engine::agenda::run(&mut g, &compiled, &limits)?;
        }
        if keep_records {
            g.enable_records(compiled.iter())?;
        }
        let origin = engine::Origin {
            same_as_compression: Some(same_as_compression),
            compact_sym_trans: compact_sym_trans.then_some(engine::CompactSymTrans {
                disabled: &disabled_compact_preds,
                prior_fallbacks: &compact_fallbacks,
            }),
            ..engine::Origin::default()
        };
        match engine::run_from(&mut g, &compiled, &terms, &limits, None, None, origin) {
            Err(e) if limits.closures && e.is::<closure::Restart>() => {
                // the run derived list structure that its rules read: it starts again
                // with the rules evaluated as joins, so that their order of derivation
                // decides what the list builtins see
                tracing::debug!("{e}");
                limits.closures = false;
                same_as_compression = false;
                compact_sym_trans = false;
                drop(g);
                g = graph::Graph::with_base_in(base.clone(), &budget)?;
                if relations {
                    g.set_relations();
                }
                if let Some(d) = &defaults {
                    g.try_add_batch(d.0.iter().copied())?;
                }
            }
            Err(e) if same_as_compression && e.is::<equiv::RestartSameAs>() => {
                tracing::debug!("{e}");
                same_as_compression = false;
                drop(g);
                g = graph::Graph::with_base_in(base.clone(), &budget)?;
                if relations {
                    g.set_relations();
                }
                if let Some(d) = &defaults {
                    g.try_add_batch(d.0.iter().copied())?;
                }
            }
            Err(e)
                if compact_sym_trans
                    && e.is::<predicate_components::RestartPredicateComponent>() =>
            {
                let restart = e
                    .downcast_ref::<predicate_components::RestartPredicateComponent>()
                    .expect("checked type");
                tracing::debug!("{restart}");
                if predicate_components::set_insert_charged(
                    &mut disabled_compact_preds,
                    restart.predicate,
                    &mut compact_restart_held,
                )? {
                    predicate_components::push_charged(
                        &mut compact_fallbacks,
                        (restart.predicate, restart.reason),
                        &mut compact_restart_held,
                    )?;
                } else {
                    // Defensive bound against any unexpected repeat restart on the same predicate.
                    compact_sym_trans = false;
                }
                drop(g);
                g = graph::Graph::with_base_in(base.clone(), &budget)?;
                if relations {
                    g.set_relations();
                }
                if let Some(d) = &defaults {
                    g.try_add_batch(d.0.iter().copied())?;
                }
            }
            r => break r?,
        }
    };
    drop(disabled_compact_preds);
    drop(compact_fallbacks);
    drop(compact_restart_held);
    budget.check_peak()?;
    let rules = compiled.len();
    let relation_part = compiled.into_part();
    Ok(Derivation {
        graph: g,
        terms,
        rules,
        iterations: out.iterations,
        warnings,
        budget,
        defaults,
        base_scans: base.scans(),
        threads: rayon::current_num_threads(),
        relation_part,
    })
}

const GEO: &str = "http://www.opengis.net/ont/geosparql#";

/// The ids of `geo:hasGeometry` and `geo:hasDefaultGeometry`.
fn geo_ids(terms: &Terms) -> Result<(u64, u64), budget::BudgetFailure> {
    let iri = |l: &str| {
        terms.id_for(&Term::NamedNode(NamedNode::new_unchecked(format!(
            "{GEO}{l}"
        ))))
    };
    Ok((iri("hasGeometry")?, iri("hasDefaultGeometry")?))
}

/// Controlled [`geo_ids`], admitting vocabulary lookup scratch and polling live controls.
pub(crate) fn geo_ids_controlled(
    terms: &Terms,
    mut check: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(u64, u64)> {
    let has = terms.try_id_for_controlled(
        &Term::NamedNode(NamedNode::new_unchecked(format!("{GEO}hasGeometry"))),
        &mut check,
    )?;
    let default = terms.try_id_for_controlled(
        &Term::NamedNode(NamedNode::new_unchecked(format!("{GEO}hasDefaultGeometry"))),
        &mut check,
    )?;
    Ok((has, default))
}

/// Room in `held` for one more key of a table of capacity `cap` with `len` keys of
/// `elem` bytes (with their values): the table it grows to is charged beside the old
/// one. The old table stays charged until the caller has made the insertion or reserve
/// that resizes it and passes the returned [`Resized`] to [`Resized::release`], so that
/// the old buffer's bytes go back to a shared pool only after the resize has freed them.
fn room_for_key(
    held: &mut Held,
    cap: usize,
    len: usize,
    elem: usize,
) -> Result<Resized, budget::BudgetFailure> {
    let to = budget::table_grown(cap, len, 1);
    if to == cap {
        return Ok(Resized::NONE);
    }
    held.try_grow(budget::table_bytes(to, elem))?;
    Ok(Resized(budget::table_bytes(cap, elem)))
}

/// The charge of a table that [`room_for_key`] grew from, released once the table has
/// been resized.
#[must_use = "the old table's charge is released after the resize"]
#[derive(Debug, Default)]
struct Resized(usize);

impl Resized {
    /// No resize: nothing to release.
    const NONE: Resized = Resized(0);

    /// Release the old table's charge from `held`, after the resize.
    fn release(self, held: &mut Held) {
        if self.0 != 0 {
            held.shrink(self.0);
        }
    }
}

/// Fail when the run was cancelled or its analysis context refuses to go on.
fn check_run_controls(opts: &ReasonOptions) -> anyhow::Result<()> {
    if let Some(context) = &opts.analysis {
        context.check()?;
    }
    if opts
        .cancel
        .as_ref()
        .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    {
        anyhow::bail!("reasoning cancelled");
    }
    Ok(())
}

fn default_geometries_for_run(
    base: &facts::Base,
    terms: &Terms,
    budget: &Arc<Budget>,
    opts: &ReasonOptions,
) -> anyhow::Result<(Vec<[u64; 3]>, Held)> {
    let mut entered = false;
    let mut reported = false;
    default_geometries_controlled(base, terms, budget, || {
        if !entered {
            entered = true;
        } else if !reported {
            reported = true;
            progress(opts, 0.0, "finding default geometries");
        }
        check_run_controls(opts)
    })
}

#[cfg(test)]
thread_local! {
    static GEO_SCAN_RAW_ROWS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
struct GeoScanProgressGuard;

#[cfg(test)]
impl Drop for GeoScanProgressGuard {
    fn drop(&mut self) {
        GEO_SCAN_RAW_ROWS.with(|cell| cell.set(None));
    }
}

#[cfg(test)]
fn track_geo_scan_raw_rows() -> GeoScanProgressGuard {
    GEO_SCAN_RAW_ROWS.with(|cell| cell.set(Some(0)));
    GeoScanProgressGuard
}

#[cfg(test)]
fn read_geo_scan_raw_rows() -> usize {
    GEO_SCAN_RAW_ROWS.with(|cell| cell.get().unwrap_or(0))
}

#[cfg(test)]
fn default_geometries(
    base: &facts::Base,
    terms: &Terms,
    budget: &Arc<Budget>,
) -> anyhow::Result<(Vec<[u64; 3]>, Held)> {
    default_geometries_controlled(base, terms, budget, || Ok(()))
}

/// `F geo:hasDefaultGeometry G` for every `F` of the input graphs with exactly one
/// `geo:hasGeometry` (`G`) and no `geo:hasDefaultGeometry` (Jena's
/// `applyDefaultGeometry`), sorted, with their charge to `budget`. Two scans of the
/// input graphs, one per property.
fn default_geometries_controlled(
    base: &facts::Base,
    terms: &Terms,
    budget: &Arc<Budget>,
    mut check: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<[u64; 3]>, Held)> {
    check()?;
    let (has, default) = geo_ids_controlled(terms, &mut check)?;
    let mut held = Held::new(budget);
    let mut refused = None;
    // feature → its only geometry (`None` once it has a second)
    let mut one: FxHashMap<u64, Option<u64>> = FxHashMap::default();
    let entry = size_of::<(u64, Option<u64>)>();
    base.for_each_metered(
        None,
        Some(has),
        None,
        &mut |rows| {
            #[cfg(test)]
            GEO_SCAN_RAW_ROWS.with(|cell| {
                if let Some(seen) = cell.get() {
                    cell.set(Some(seen + rows as usize));
                }
            });
            let _ = rows;
            check()
        },
        |t| {
            let grown = if one.contains_key(&t[0]) {
                Resized::NONE
            } else {
                match room_for_key(&mut held, one.capacity(), one.len(), entry) {
                    Ok(g) => g,
                    Err(e) => {
                        refused = Some(e);
                        return false;
                    }
                }
            };
            one.entry(t[0])
                .and_modify(|x| {
                    if *x != Some(t[2]) {
                        *x = None;
                    }
                })
                .or_insert(Some(t[2]));
            grown.release(&mut held);
            true
        },
    )?;
    let mut with_default: FxHashSet<u64> = FxHashSet::default();
    if refused.is_none() {
        base.for_each_metered(None, Some(default), None, &mut |_| check(), |t| {
            if one.contains_key(&t[0]) && !with_default.contains(&t[0]) {
                let grown = match room_for_key(
                    &mut held,
                    with_default.capacity(),
                    with_default.len(),
                    size_of::<u64>(),
                ) {
                    Ok(g) => g,
                    Err(e) => {
                        refused = Some(e);
                        return false;
                    }
                };
                with_default.insert(t[0]);
                grown.release(&mut held);
            }
            true
        })?;
    }
    if let Some(e) = refused {
        return Err(e
            .with_context(" (finding the GeoSPARQL default geometries)".into())
            .into());
    }
    let mut n = 0;
    for (feature, geometry) in &one {
        check()?;
        if geometry.is_some() && !with_default.contains(feature) {
            n += 1;
        }
    }
    let tables = budget::table_bytes(one.capacity(), entry)
        + budget::table_bytes(with_default.capacity(), size_of::<u64>());
    held.try_grow(n * size_of::<[u64; 3]>())?;
    let mut out: Vec<[u64; 3]> = Vec::with_capacity(n);
    for (feature, geometry) in one {
        check()?;
        if !with_default.contains(&feature)
            && let Some(geometry) = geometry
        {
            out.push([feature, default, geometry]);
        }
    }
    drop(with_default);
    held.shrink(tables);
    radix_sort_triples_by_subject(
        &mut out,
        &mut held,
        " (finding the GeoSPARQL default geometries)",
        check,
    )?;
    Ok((out, held))
}

fn budget_overflow(budget: &Budget, context: &str) -> budget::BudgetFailure {
    if budget.parent().is_some() {
        budget::BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow)
            .with_context(context.into())
    } else {
        budget::BudgetFailure::local(
            budget.used().saturating_add(budget.available()),
            context.into(),
        )
    }
}

fn push_admitted<T>(
    vec: &mut Vec<T>,
    item: T,
    held: &mut Held,
    context: &str,
) -> Result<(), budget::BudgetFailure> {
    if vec.len() == vec.capacity() {
        let elem = size_of::<T>();
        let old = vec.capacity();
        let next = sparkles_budget::sizes::vec_grown(old, vec.len(), 1, elem);
        let grow = next
            .checked_mul(elem)
            .ok_or_else(|| budget_overflow(held.budget(), context))?;
        held.try_grow(grow)
            .map_err(|e| e.with_context(context.into()))?;
        vec.reserve_exact(next - vec.len());
        held.shrink(old * elem);
    }
    vec.push(item);
    Ok(())
}

/// What a reconciliation did before a cancellation stopped it, for tests.
#[cfg(test)]
#[derive(Clone, Copy, Default, Debug)]
struct ReconcileCancelProgress {
    radix_u64_copyback_rows: usize,
    radix_triple_copyback_rows: usize,
    flag_merge_skipped: usize,
    withdrawal_scan_rows: usize,
    in_withdrawal_scan: bool,
}

#[cfg(test)]
thread_local! {
    static RECONCILE_CANCEL_PROGRESS: std::cell::Cell<Option<ReconcileCancelProgress>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
#[inline]
fn bump_reconcile_cancel(f: impl FnOnce(&mut ReconcileCancelProgress)) {
    RECONCILE_CANCEL_PROGRESS.with(|cell| {
        if let Some(mut progress) = cell.get() {
            f(&mut progress);
            cell.set(Some(progress));
        }
    });
}

#[cfg(test)]
struct ReconcileCancelProgressGuard;

#[cfg(test)]
impl Drop for ReconcileCancelProgressGuard {
    fn drop(&mut self) {
        RECONCILE_CANCEL_PROGRESS.with(|cell| cell.set(None));
    }
}

#[cfg(test)]
fn track_reconcile_cancel_progress() -> ReconcileCancelProgressGuard {
    RECONCILE_CANCEL_PROGRESS.with(|cell| cell.set(Some(ReconcileCancelProgress::default())));
    ReconcileCancelProgressGuard
}

#[cfg(test)]
fn read_reconcile_cancel_progress() -> ReconcileCancelProgress {
    RECONCILE_CANCEL_PROGRESS.with(|cell| cell.get().unwrap_or_default())
}

struct ShrinkGuard<'a> {
    held: &'a mut Held,
    bytes: usize,
}

impl Drop for ShrinkGuard<'_> {
    fn drop(&mut self) {
        self.held.shrink(self.bytes);
    }
}

/// Sort `values` ascending in `O(values.len())` time using bounded-pass 8-bit LSD radix
/// sort (skipping uniform byte lanes), charging the single scratch buffer against `held`
/// and polling `check` each pass.
fn radix_sort_u64(
    values: &mut Vec<u64>,
    held: &mut Held,
    context: &str,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    check()?;
    let n = values.len();
    if n <= 64 {
        values.sort_unstable();
        return Ok(());
    }
    let first = values[0];
    let mut diff_mask = 0u64;
    for (i, &v) in values[1..].iter().enumerate() {
        if i > 0 && i & 0xFFF == 0 {
            check()?;
        }
        diff_mask |= v ^ first;
    }
    if diff_mask == 0 {
        return Ok(());
    }
    let tmp_bytes = n
        .checked_mul(size_of::<u64>())
        .ok_or_else(|| budget_overflow(held.budget(), context))?;
    held.try_grow(tmp_bytes)
        .map_err(|e| e.with_context(context.into()))?;
    // Declared before `tmp` so `tmp` always drops before `held.shrink(tmp_bytes)` on
    // both normal return and cancellation/error.
    let _shrink = ShrinkGuard {
        held,
        bytes: tmp_bytes,
    };
    let mut tmp = vec![0u64; n];
    let mut src_is_values = true;
    for shift in (0..64).step_by(8) {
        check()?;
        if ((diff_mask >> shift) & 0xff) == 0 {
            continue;
        }
        let mut counts = [0usize; 256];
        let (src, dst) = if src_is_values {
            (values.as_slice(), tmp.as_mut_slice())
        } else {
            (tmp.as_slice(), values.as_mut_slice())
        };
        for (i, &v) in src.iter().enumerate() {
            if i > 0 && i & 0xFFF == 0 {
                check()?;
            }
            counts[((v >> shift) & 0xff) as usize] += 1;
        }
        let mut sum = 0usize;
        for c in &mut counts {
            let count = *c;
            *c = sum;
            sum += count;
        }
        for (i, &v) in src.iter().enumerate() {
            if i & 0xFFF == 0 {
                check()?;
            }
            let b = ((v >> shift) & 0xff) as usize;
            dst[counts[b]] = v;
            counts[b] += 1;
        }
        src_is_values = !src_is_values;
    }
    if !src_is_values {
        for (dst_chunk, src_chunk) in values.chunks_mut(4096).zip(tmp.chunks(4096)) {
            check()?;
            dst_chunk.copy_from_slice(src_chunk);
            #[cfg(test)]
            bump_reconcile_cancel(|p| p.radix_u64_copyback_rows += dst_chunk.len());
        }
    }
    Ok(())
}

/// Sort `triples` ascending by `t[0]` in `O(triples.len())` time using bounded-pass 8-bit
/// LSD radix sort (skipping uniform byte lanes), charging the single scratch buffer against
/// `held` and polling `check` throughout each pass. When all `t[0]` values are distinct,
/// this matches lexicographical `[u64; 3]` order.
fn radix_sort_triples_by_subject(
    triples: &mut Vec<[u64; 3]>,
    held: &mut Held,
    context: &str,
    mut check: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    check()?;
    let n = triples.len();
    if n <= 64 {
        triples.sort_unstable();
        return Ok(());
    }
    let first = triples[0][0];
    let mut diff_mask = 0u64;
    for (i, t) in triples[1..].iter().enumerate() {
        if i > 0 && i & 0xFFF == 0 {
            check()?;
        }
        diff_mask |= t[0] ^ first;
    }
    if diff_mask == 0 {
        return Ok(());
    }
    let tmp_bytes = n
        .checked_mul(size_of::<[u64; 3]>())
        .ok_or_else(|| budget_overflow(held.budget(), context))?;
    held.try_grow(tmp_bytes)
        .map_err(|e| e.with_context(context.into()))?;
    let _shrink = ShrinkGuard {
        held,
        bytes: tmp_bytes,
    };
    let mut tmp = vec![[0u64; 3]; n];
    let mut src_is_triples = true;
    for shift in (0..64).step_by(8) {
        if ((diff_mask >> shift) & 0xff) == 0 {
            continue;
        }
        check()?;
        let mut counts = [0usize; 256];
        let (src, dst) = if src_is_triples {
            (triples.as_slice(), tmp.as_mut_slice())
        } else {
            (tmp.as_slice(), triples.as_mut_slice())
        };
        for (i, t) in src.iter().enumerate() {
            if i > 0 && i & 0xFFF == 0 {
                check()?;
            }
            counts[((t[0] >> shift) & 0xff) as usize] += 1;
        }
        let mut sum = 0usize;
        for c in &mut counts {
            let count = *c;
            *c = sum;
            sum += count;
        }
        for (i, &t) in src.iter().enumerate() {
            if i & 0xFFF == 0 {
                check()?;
            }
            let b = ((t[0] >> shift) & 0xff) as usize;
            dst[counts[b]] = t;
            counts[b] += 1;
        }
        src_is_triples = !src_is_triples;
    }
    if !src_is_triples {
        for (dst_chunk, src_chunk) in triples.chunks_mut(4096).zip(tmp.chunks(4096)) {
            check()?;
            dst_chunk.copy_from_slice(src_chunk);
            #[cfg(test)]
            bump_reconcile_cancel(|p| p.radix_triple_copyback_rows += dst_chunk.len());
        }
    }
    Ok(())
}

/// Exact triple-identity index over a change vector's `geo:hasDefaultGeometry` entries,
/// matching linear `.position(...)` + `swap_remove` cancellation order in `O(1)` expected
/// time per triple even when the input contains duplicate triples.
///
/// Each key in `gone` or `new` is distinct and queried at most once. Because `swap_remove(i)`
/// only ever moves the tail element to a lower index `i < last_idx`, maintaining the earliest
/// live index per uncancelled key (`*pos = (*pos).min(i)`) preserves exact first-occurrence
/// parity for both unique and duplicate entries without storing full occurrence lists.
struct CancelIndex {
    pred: u64,
    by_triple: FxHashMap<[u64; 3], usize>,
    table_bytes: usize,
}

impl CancelIndex {
    fn empty(pred: u64) -> Self {
        Self {
            pred,
            by_triple: FxHashMap::default(),
            table_bytes: 0,
        }
    }

    fn build(
        vec: &[[u64; 3]],
        pred: u64,
        held: &mut Held,
        context: &str,
        check: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let mut count = 0usize;
        for (i, t) in vec.iter().enumerate() {
            if i & 0x3FF == 0 {
                #[cfg(test)]
                bump_reconcile_cancel(|p| {
                    if p.in_withdrawal_scan {
                        p.withdrawal_scan_rows = i;
                    }
                });
                check()?;
            }
            if t[1] == pred {
                count += 1;
            }
        }
        #[cfg(test)]
        bump_reconcile_cancel(|p| {
            if p.in_withdrawal_scan {
                p.withdrawal_scan_rows = vec.len();
            }
        });
        if count == 0 {
            return Ok(Self::empty(pred));
        }
        let cap = budget::table_capacity(count);
        let table_bytes = budget::table_bytes(cap, size_of::<([u64; 3], usize)>());
        held.try_grow(table_bytes)
            .map_err(|e| e.with_context(context.into()))?;
        let mut by_triple: FxHashMap<[u64; 3], usize> =
            FxHashMap::with_capacity_and_hasher(count, Default::default());
        for (i, &t) in vec.iter().enumerate() {
            if i & 0x3FF == 0 {
                check()?;
            }
            if t[1] == pred {
                by_triple.entry(t).or_insert(i);
            }
        }
        Ok(Self {
            pred,
            by_triple,
            table_bytes,
        })
    }

    fn contains(&self, triple: &[u64; 3]) -> bool {
        self.by_triple.contains_key(triple)
    }

    /// Cancel the earliest occurrence of `triple` in `vec` via `swap_remove`, updating
    /// the moved tail element's earliest tracked index if it remains uncancelled.
    fn swap_remove(&mut self, vec: &mut Vec<[u64; 3]>, triple: &[u64; 3]) -> bool {
        let Some(i) = self.by_triple.remove(triple) else {
            return false;
        };
        let last_idx = vec.len() - 1;
        vec.swap_remove(i);
        if i != last_idx {
            let moved = vec[i];
            if moved[1] == self.pred
                && let Some(pos) = self.by_triple.get_mut(&moved)
            {
                *pos = (*pos).min(i);
            }
        }
        true
    }

    fn release(self, held: &mut Held) {
        let total = self.table_bytes;
        drop(self.by_triple);
        held.shrink(total);
    }
}

/// Bring the default geometries of `closure` up to date with the changes `ch` of the
/// input graphs, and add their changes to `ch`: a default geometry is added as an
/// explicit fact, and one that no longer holds is removed as one. Returns the default
/// geometries that changed, which the inferred graph may have to follow even when the
/// explicit facts do not change.
///
/// Only the features whose `geo:hasGeometry` or `geo:hasDefaultGeometry` facts changed
/// can change, and each is read with two probes of the input graphs bound to the feature
/// and the property. The previous default geometries are the closure's when it knows
/// them (it came from the run before, kept in memory). A closure read from the store
/// does not know them: they are then the default geometries now, from two scans of the
/// input graphs, except for the changed features, whose facts then are their facts now
/// without the added ones and with the removed ones. Those are flagged explicit in the
/// closure, as a run that knows them has them.
///
/// Complexity bounds (for `|A|` added and `|R|` removed input triples, `F` changed
/// features, `D` total default geometries, and `W` missing cancelled withdrawals):
/// - Delta processing: `O(|A| + |R| + F)` expected time for collecting and radix-sorting
///   changed feature ids, building the restored delta indexes, reconciling `CancelIndex`
///   cancellations, and updating `closure.defaults` (plus `O(D)` when a restored closure
///   scans `default_geometries` and flags unchanged defaults). Warm-map rebuilds allocate
///   growth headroom so repeated small delete+insert updates amortize to `O(1)` copies.
/// - Store probes: `2F` bound base-tier probes for the changed features (plus two full
///   property scans on a restored closure), each proportional to the feature's incident
///   geometry facts.
/// - Derived-tier batch indexing: missing cancelled withdrawals enter `closure.graph` in
///   a single `try_add_batch` call, producing at most one new run per order instead of
///   `W` single-triple runs.
fn default_geometry_changes(
    base: &facts::Base,
    closure: &mut incremental::Closure,
    ch: &mut maintain::Changes,
    budget: &Arc<Budget>,
    opts: &ReasonOptions,
) -> anyhow::Result<(Vec<[u64; 3]>, Held)> {
    default_geometry_changes_controlled(base, closure, ch, budget, || check_run_controls(opts))
}

fn default_geometry_changes_controlled(
    base: &facts::Base,
    closure: &mut incremental::Closure,
    ch: &mut maintain::Changes,
    budget: &Arc<Budget>,
    mut check: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<[u64; 3]>, Held)> {
    const CTX: &str = " (reconciling the GeoSPARQL default geometries)";
    check()?;
    let (has, default) = geo_ids_controlled(&closure.terms, &mut check)?;
    let geo = |t: &[u64; 3]| t[1] == has || t[1] == default;

    let mut geo_added_count = 0usize;
    for (i, t) in ch.base_added.iter().enumerate() {
        if i & 0x3FF == 0 {
            check()?;
        }
        if geo(t) {
            geo_added_count += 1;
        }
    }
    let mut geo_removed_count = 0usize;
    for (i, t) in ch.base_removed.iter().enumerate() {
        if i & 0x3FF == 0 {
            check()?;
        }
        if geo(t) {
            geo_removed_count += 1;
        }
    }
    let changed_cap = geo_added_count
        .checked_add(geo_removed_count)
        .ok_or_else(|| budget_overflow(budget, CTX))?;

    let mut scratch_held = Held::new(budget);
    let changed_bytes = changed_cap
        .checked_mul(size_of::<u64>())
        .ok_or_else(|| budget_overflow(budget, CTX))?;
    scratch_held
        .try_grow(changed_bytes)
        .map_err(|e| e.with_context(CTX.into()))?;
    let mut changed: Vec<u64> = Vec::with_capacity(changed_cap);
    for (i, t) in ch.base_added.iter().chain(&ch.base_removed).enumerate() {
        if i & 0x3FF == 0 {
            check()?;
        }
        if geo(t) {
            changed.push(t[0]);
        }
    }
    radix_sort_u64(&mut changed, &mut scratch_held, CTX, &mut check)?;
    let mut write = 0usize;
    for read in 0..changed.len() {
        if read & 0x3FF == 0 {
            check()?;
        }
        if write == 0 || changed[read] != changed[write - 1] {
            changed[write] = changed[read];
            write += 1;
        }
    }
    changed.truncate(write);

    // the default geometry of a feature, given its facts of the two properties
    let of = |f: u64,
              facts: &[[u64; 3]],
              check: &mut dyn FnMut() -> anyhow::Result<()>|
     -> anyhow::Result<Option<[u64; 3]>> {
        let mut first: Option<u64> = None;
        let mut multiple = false;
        for (i, t) in facts.iter().enumerate() {
            if i & 0x3FF == 0 {
                check()?;
            }
            if t[1] == default {
                return Ok(None);
            }
            if t[1] == has {
                match first {
                    None => first = Some(t[2]),
                    Some(g) if g != t[2] => multiple = true,
                    Some(_) => {}
                }
            }
        }
        Ok(if multiple {
            None
        } else {
            first.map(|g| [f, default, g])
        })
    };

    let unknown = closure.defaults.is_none();

    // For a restored closure, index added geometry facts in an O(1) hash set and removed
    // geometry facts by subject in a flat intrusive index so each changed feature only
    // inspects its own deltas without sorting or binary searching.
    let mut added_set: FxHashSet<[u64; 3]> = FxHashSet::default();
    let mut added_set_bytes = 0usize;
    let mut removed_head: FxHashMap<u64, usize> = FxHashMap::default();
    let mut removed_triples: Vec<[u64; 3]> = Vec::new();
    let mut removed_next: Vec<usize> = Vec::new();
    let mut removed_index_bytes = 0usize;
    if unknown && !changed.is_empty() {
        if geo_added_count > 0 {
            let cap = budget::table_capacity(geo_added_count);
            added_set_bytes = budget::table_bytes(cap, size_of::<[u64; 3]>());
            scratch_held
                .try_grow(added_set_bytes)
                .map_err(|e| e.with_context(CTX.into()))?;
            added_set = FxHashSet::with_capacity_and_hasher(geo_added_count, Default::default());
            for (i, &t) in ch.base_added.iter().enumerate() {
                if i & 0x3FF == 0 {
                    check()?;
                }
                if geo(&t) {
                    added_set.insert(t);
                }
            }
        }
        if geo_removed_count > 0 {
            let head_entries = geo_removed_count.min(changed.len());
            let head_cap = budget::table_capacity(head_entries);
            let head_bytes = budget::table_bytes(head_cap, size_of::<(u64, usize)>());
            let triples_bytes = geo_removed_count
                .checked_mul(size_of::<[u64; 3]>())
                .ok_or_else(|| budget_overflow(budget, CTX))?;
            let next_bytes = geo_removed_count
                .checked_mul(size_of::<usize>())
                .ok_or_else(|| budget_overflow(budget, CTX))?;
            removed_index_bytes = head_bytes
                .checked_add(triples_bytes)
                .and_then(|n| n.checked_add(next_bytes))
                .ok_or_else(|| budget_overflow(budget, CTX))?;
            scratch_held
                .try_grow(removed_index_bytes)
                .map_err(|e| e.with_context(CTX.into()))?;
            removed_head = FxHashMap::with_capacity_and_hasher(head_entries, Default::default());
            removed_triples.reserve_exact(geo_removed_count);
            removed_next.reserve_exact(geo_removed_count);
            for (i, &t) in ch.base_removed.iter().enumerate() {
                if i & 0x3FF == 0 {
                    check()?;
                }
                if geo(&t) {
                    let idx = removed_triples.len();
                    removed_triples.push(t);
                    let prev = removed_head.insert(t[0], idx).unwrap_or(usize::MAX);
                    removed_next.push(prev);
                }
            }
        }
    }

    let mut gone: Vec<[u64; 3]> = Vec::new();
    let mut new: Vec<[u64; 3]> = Vec::new();
    let mut then_of: Vec<[u64; 3]> = Vec::new();
    let mut facts: Vec<[u64; 3]> = Vec::new();
    for &f in &changed {
        check()?;
        facts.clear();
        let mut refused = None;
        for p in [has, default] {
            if refused.is_some() {
                break;
            }
            base.for_each_metered(Some(f), Some(p), None, &mut |_| check(), |t| {
                if let Err(e) = push_admitted(&mut facts, t, &mut scratch_held, CTX) {
                    refused = Some(e);
                    return false;
                }
                true
            })?;
        }
        if let Some(e) = refused {
            return Err(e.into());
        }
        let after = of(f, &facts, &mut check)?;
        let then = if unknown {
            if !added_set.is_empty() {
                let mut write = 0usize;
                for read in 0..facts.len() {
                    if read & 0x3FF == 0 {
                        check()?;
                    }
                    let t = facts[read];
                    if !added_set.contains(&t) {
                        facts[write] = t;
                        write += 1;
                    }
                }
                facts.truncate(write);
            }
            let mut cur = removed_head.get(&f).copied().unwrap_or(usize::MAX);
            let mut replay_ticks = 0usize;
            while cur != usize::MAX {
                if replay_ticks & 0x3FF == 0 {
                    check()?;
                }
                replay_ticks += 1;
                push_admitted(&mut facts, removed_triples[cur], &mut scratch_held, CTX)?;
                cur = removed_next[cur];
            }
            of(f, &facts, &mut check)?
        } else {
            closure
                .defaults
                .as_ref()
                .expect("checked unknown")
                .of
                .get(&f)
                .map(|g| [f, default, *g])
        };
        if unknown && let Some(t) = then {
            push_admitted(&mut then_of, t, &mut scratch_held, CTX)?;
        }
        if then != after {
            if let Some(t) = then {
                push_admitted(&mut gone, t, &mut scratch_held, CTX)?;
            }
            if let Some(t) = after {
                push_admitted(&mut new, t, &mut scratch_held, CTX)?;
            }
        }
    }

    let facts_bytes = facts.capacity() * size_of::<[u64; 3]>();
    drop(facts);
    drop(added_set);
    drop(removed_head);
    drop(removed_triples);
    drop(removed_next);
    scratch_held.shrink(facts_bytes + added_set_bytes + removed_index_bytes);

    // Stage all `defaults` mutations and restored-closure flag updates without modifying
    // `closure.defaults`, `closure.graph`, or `ch` so any budget refusal or cancellation
    // leaves the closure and change vectors intact for retry.
    enum StagedDefaults {
        Replace(incremental::Defaults, Held),
        InPlace {
            removes: Vec<u64>,
            updates: Vec<(u64, u64)>,
            inserts: Vec<(u64, u64)>,
        },
    }

    let defaults_entry = size_of::<(u64, u64)>();
    let mut restore_flag_rows: Vec<u32> = Vec::new();
    let mut max_restore_flag_row: Option<u32> = None;
    let staged_defaults = match closure.defaults.as_ref() {
        None => {
            let (now, now_held) =
                default_geometries_controlled(base, &closure.terms, budget, &mut check)?;
            // Record prior synthetic default rows in `closure.graph` to flag on commit:
            // unchanged features from the sorted-stream merge of `now` and `changed`,
            // plus `then_of`.
            let mut ci = 0usize;
            for (i, d) in now.iter().enumerate() {
                if i & 0x3FF == 0 {
                    check()?;
                }
                let mut skipped = 0usize;
                while ci < changed.len() && changed[ci] < d[0] {
                    if skipped > 0 && skipped & 0x3FF == 0 {
                        check()?;
                    }
                    skipped += 1;
                    ci += 1;
                    #[cfg(test)]
                    bump_reconcile_cancel(|p| p.flag_merge_skipped += 1);
                }
                if (ci == changed.len() || changed[ci] != d[0])
                    && let Some(r) = closure.graph.position(d)
                    && !closure.flagged(r)
                {
                    push_admitted(&mut restore_flag_rows, r, &mut scratch_held, CTX)?;
                    max_restore_flag_row = Some(max_restore_flag_row.map_or(r, |m| m.max(r)));
                }
            }
            for (i, d) in then_of.iter().enumerate() {
                if i & 0x3FF == 0 {
                    check()?;
                }
                if let Some(r) = closure.graph.position(d)
                    && !closure.flagged(r)
                {
                    push_admitted(&mut restore_flag_rows, r, &mut scratch_held, CTX)?;
                    max_restore_flag_row = Some(max_restore_flag_row.map_or(r, |m| m.max(r)));
                }
            }
            let then_of_bytes = then_of.capacity() * size_of::<[u64; 3]>();
            drop(then_of);
            drop(changed);
            scratch_held.shrink(then_of_bytes + changed_bytes);

            let table_cap = budget::table_capacity(now.len());
            let mut new_held = Held::new(budget);
            new_held
                .try_grow(budget::table_bytes(table_cap, defaults_entry))
                .map_err(|e| e.with_context(CTX.into()))?;
            let mut of_map = FxHashMap::with_capacity_and_hasher(now.len(), Default::default());
            for (i, t) in now.iter().enumerate() {
                if i & 0x3FF == 0 {
                    check()?;
                }
                of_map.insert(t[0], t[2]);
            }
            drop(now);
            drop(now_held);
            let next_defaults = incremental::Defaults::new(default, of_map);
            new_held
                .try_set(next_defaults.heap_bytes())
                .map_err(|e| e.with_context(CTX.into()))?;
            StagedDefaults::Replace(next_defaults, new_held)
        }
        Some(cur_defaults) => {
            drop(then_of);
            drop(changed);
            scratch_held.shrink(changed_bytes);

            // Both `gone` and `new` ascend strictly by feature id. Plan overwrites,
            // removals, and genuinely new inserts read-only so `closure.defaults` is
            // untouched if rebuilding, cancellation, or later admissions fail.
            let mut gi = 0usize;
            let mut ni = 0usize;
            let mut removes: Vec<u64> = Vec::new();
            let mut updates: Vec<(u64, u64)> = Vec::new();
            let mut inserts: Vec<(u64, u64)> = Vec::new();
            let mut merge_ticks = 0usize;
            while gi < gone.len() || ni < new.len() {
                if merge_ticks & 0x3FF == 0 {
                    check()?;
                }
                merge_ticks += 1;
                match (gone.get(gi), new.get(ni)) {
                    (Some(g), Some(n)) if g[0] == n[0] => {
                        if cur_defaults.of.contains_key(&n[0]) {
                            push_admitted(&mut updates, (n[0], n[2]), &mut scratch_held, CTX)?;
                        } else {
                            push_admitted(&mut inserts, (n[0], n[2]), &mut scratch_held, CTX)?;
                        }
                        gi += 1;
                        ni += 1;
                    }
                    (Some(g), None) => {
                        if cur_defaults.of.contains_key(&g[0]) {
                            push_admitted(&mut removes, g[0], &mut scratch_held, CTX)?;
                        }
                        gi += 1;
                    }
                    (Some(g), Some(n)) if g[0] < n[0] => {
                        if cur_defaults.of.contains_key(&g[0]) {
                            push_admitted(&mut removes, g[0], &mut scratch_held, CTX)?;
                        }
                        gi += 1;
                    }
                    (_, Some(n)) => {
                        if cur_defaults.of.contains_key(&n[0]) {
                            push_admitted(&mut updates, (n[0], n[2]), &mut scratch_held, CTX)?;
                        } else {
                            push_admitted(&mut inserts, (n[0], n[2]), &mut scratch_held, CTX)?;
                        }
                        ni += 1;
                    }
                    (None, None) => break,
                }
            }
            // In hashbrown, `capacity() - len()` is the exact `growth_left` remaining
            // before any rehash or reallocation, and `remove` never decreases it.
            let growth_left = cur_defaults
                .of
                .capacity()
                .saturating_sub(cur_defaults.of.len());
            if inserts.len() <= growth_left {
                StagedDefaults::InPlace {
                    removes,
                    updates,
                    inserts,
                }
            } else {
                let final_len = cur_defaults
                    .of
                    .len()
                    .saturating_sub(removes.len())
                    .checked_add(inserts.len())
                    .ok_or_else(|| budget_overflow(budget, CTX))?;
                let target_items = final_len
                    .checked_add((final_len / 2).max(8))
                    .ok_or_else(|| budget_overflow(budget, CTX))?;
                let new_cap = budget::table_capacity(target_items);
                let new_bytes = budget::table_bytes(new_cap, defaults_entry);
                let mut new_held = Held::new(budget);
                new_held
                    .try_grow(new_bytes)
                    .map_err(|e| e.with_context(CTX.into()))?;
                let mut remove_set: FxHashSet<u64> = FxHashSet::default();
                let mut remove_set_bytes = 0usize;
                if !removes.is_empty() {
                    let rcap = budget::table_capacity(removes.len());
                    remove_set_bytes = budget::table_bytes(rcap, size_of::<u64>());
                    scratch_held
                        .try_grow(remove_set_bytes)
                        .map_err(|e| e.with_context(CTX.into()))?;
                    remove_set =
                        FxHashSet::with_capacity_and_hasher(removes.len(), Default::default());
                    for (i, &f) in removes.iter().enumerate() {
                        if i & 0x3FF == 0 {
                            check()?;
                        }
                        remove_set.insert(f);
                    }
                }
                let mut rebuilt =
                    FxHashMap::with_capacity_and_hasher(target_items, Default::default());
                if remove_set.is_empty() {
                    for (i, (&f, &g)) in cur_defaults.of.iter().enumerate() {
                        if i & 0x3FF == 0 {
                            check()?;
                        }
                        rebuilt.insert(f, g);
                    }
                } else {
                    for (i, (&f, &g)) in cur_defaults.of.iter().enumerate() {
                        if i & 0x3FF == 0 {
                            check()?;
                        }
                        if !remove_set.contains(&f) {
                            rebuilt.insert(f, g);
                        }
                    }
                }
                drop(remove_set);
                scratch_held.shrink(remove_set_bytes);
                for (i, &(f, g)) in updates.iter().enumerate() {
                    if i & 0x3FF == 0 {
                        check()?;
                    }
                    rebuilt.insert(f, g);
                }
                for (i, &(f, g)) in inserts.iter().enumerate() {
                    if i & 0x3FF == 0 {
                        check()?;
                    }
                    rebuilt.insert(f, g);
                }
                let staged_vec_bytes = removes.capacity() * size_of::<u64>()
                    + (updates.capacity() + inserts.capacity()) * size_of::<(u64, u64)>();
                drop(removes);
                drop(updates);
                drop(inserts);
                scratch_held.shrink(staged_vec_bytes);
                #[cfg_attr(not(test), allow(unused_mut))]
                let mut next_defaults = incremental::Defaults::new(default, rebuilt);
                #[cfg(test)]
                {
                    next_defaults.rebuilds = cur_defaults.rebuilds + 1;
                }
                new_held
                    .try_set(next_defaults.heap_bytes())
                    .map_err(|e| e.with_context(CTX.into()))?;
                StagedDefaults::Replace(next_defaults, new_held)
            }
        }
    };

    // Admit `touched`, cancellation indexes, change-vector growth, derived-tier batch
    // indexing, and bitmap capacity BEFORE mutating `closure` or `ch`.
    let mut out_held = Held::new(budget);
    let touched_len = gone.len() + new.len();
    let touched_bytes = touched_len
        .checked_mul(size_of::<[u64; 3]>())
        .ok_or_else(|| budget_overflow(budget, CTX))?;
    out_held
        .try_grow(touched_bytes)
        .map_err(|e| e.with_context(CTX.into()))?;
    let mut touched: Vec<[u64; 3]> = Vec::with_capacity(touched_len);
    touched.extend_from_slice(&gone);
    touched.extend_from_slice(&new);

    let mut added_idx = if !gone.is_empty() {
        CancelIndex::build(&ch.base_added, default, &mut scratch_held, CTX, &mut check)?
    } else {
        CancelIndex::empty(default)
    };
    let mut removed_idx = if !new.is_empty() {
        #[cfg(test)]
        struct WithdrawalScanGuard;
        #[cfg(test)]
        impl Drop for WithdrawalScanGuard {
            fn drop(&mut self) {
                bump_reconcile_cancel(|p| p.in_withdrawal_scan = false);
            }
        }
        #[cfg(test)]
        let _withdrawal_guard = {
            bump_reconcile_cancel(|p| p.in_withdrawal_scan = true);
            WithdrawalScanGuard
        };
        CancelIndex::build(
            &ch.base_removed,
            default,
            &mut scratch_held,
            CTX,
            &mut check,
        )?
    } else {
        CancelIndex::empty(default)
    };

    let mut gone_cancel_count = 0usize;
    let mut max_kill: Option<u32> = None;
    for (i, d) in gone.iter().enumerate() {
        if i & 0x3FF == 0 {
            check()?;
        }
        if added_idx.contains(d) {
            gone_cancel_count += 1;
            if let Some(r) = closure.graph.position(d) {
                max_kill = Some(max_kill.map_or(r, |m| m.max(r)));
            }
        }
    }
    let gone_push_count = gone.len() - gone_cancel_count;

    let mut new_cancel_count = 0usize;
    let mut max_flag_row: Option<u32> = max_restore_flag_row;
    let mut to_add: Vec<[u64; 3]> = Vec::new();
    for (i, d) in new.iter().enumerate() {
        if i & 0x3FF == 0 {
            check()?;
        }
        if removed_idx.contains(d) {
            new_cancel_count += 1;
            if let Some(r) = closure.graph.position(d) {
                max_flag_row = Some(max_flag_row.map_or(r, |m| m.max(r)));
            } else {
                push_admitted(&mut to_add, *d, &mut scratch_held, CTX)?;
            }
        }
    }
    let new_push_count = new.len() - new_cancel_count;

    // Pre-admit any capacity growth of `ch.base_removed` (for uncancelled `gone`) and
    // `ch.base_added` (for uncancelled `new` after `gone_cancel_count` removals).
    let triple_size = size_of::<[u64; 3]>();
    let rem_old_cap = ch.base_removed.capacity();
    let rem_needed = ch
        .base_removed
        .len()
        .checked_add(gone_push_count)
        .ok_or_else(|| budget_overflow(budget, CTX))?;
    let rem_next_cap = if rem_needed > rem_old_cap {
        sparkles_budget::sizes::vec_grown(
            rem_old_cap,
            ch.base_removed.len(),
            gone_push_count,
            triple_size,
        )
    } else {
        rem_old_cap
    };
    let rem_grow_bytes = if rem_next_cap > rem_old_cap {
        rem_next_cap
            .checked_mul(triple_size)
            .ok_or_else(|| budget_overflow(budget, CTX))?
    } else {
        0
    };

    let add_old_cap = ch.base_added.capacity();
    let add_after_cancel = ch.base_added.len() - gone_cancel_count;
    let add_needed = add_after_cancel
        .checked_add(new_push_count)
        .ok_or_else(|| budget_overflow(budget, CTX))?;
    let add_next_cap = if add_needed > add_old_cap {
        sparkles_budget::sizes::vec_grown(
            add_old_cap,
            add_after_cancel,
            new_push_count,
            triple_size,
        )
    } else {
        add_old_cap
    };
    let add_grow_bytes = if add_next_cap > add_old_cap {
        add_next_cap
            .checked_mul(triple_size)
            .ok_or_else(|| budget_overflow(budget, CTX))?
    } else {
        0
    };
    let ch_grow_bytes = rem_grow_bytes
        .checked_add(add_grow_bytes)
        .ok_or_else(|| budget_overflow(budget, CTX))?;
    out_held
        .try_grow(ch_grow_bytes)
        .map_err(|e| e.with_context(CTX.into()))?;

    // Settle existing closure charges and prepare all derived-tier batch insertions,
    // order compactions/runs, shard replacements, and dead/flag bitmap capacities
    // read-only before mutating `closure` or `ch`.
    closure
        .try_settle()
        .map_err(|e| e.with_context(CTX.into()))?;
    let prepared_graph =
        closure
            .graph
            .prepare_batch(&to_add, max_kill, max_flag_row, CTX, &mut check)?;

    // Final cancellation and budget check immediately before infallible publication.
    budget.check()?;
    check()?;

    // All fallible admissions and cancellation checks have succeeded. Publish graph rows,
    // indexes, pre-admitted bitmap capacities, flags, kills, change-vector mutations, and
    // defaults infallibly without releasing admitted credit back to a parent budget first.
    closure.graph.commit_batch(&to_add, prepared_graph);

    for r in &restore_flag_rows {
        closure.graph.set_flag_admitted(*r, true);
    }
    let restore_flag_bytes = restore_flag_rows.capacity() * size_of::<u32>();
    drop(restore_flag_rows);
    scratch_held.shrink(restore_flag_bytes);

    if rem_next_cap > rem_old_cap {
        ch.base_removed
            .reserve_exact(rem_next_cap - ch.base_removed.len());
        out_held.shrink(rem_old_cap * triple_size);
    }

    // a default geometry that is also stated, or no longer stated, does not change. It
    // only moves between the tiers: a stated one is in the base tier, and the derived
    // tier holds the others, flagged explicit
    for d in &gone {
        if added_idx.swap_remove(&mut ch.base_added, d) {
            if let Some(r) = closure.graph.position(d) {
                closure.graph.kill_admitted(d);
                closure.graph.set_flag_admitted(r, false);
            }
        } else {
            ch.base_removed.push(*d);
        }
    }
    added_idx.release(&mut scratch_held);

    if add_next_cap > add_old_cap {
        ch.base_added
            .reserve_exact(add_next_cap - ch.base_added.len());
        out_held.shrink(add_old_cap * triple_size);
    }

    for d in &new {
        if removed_idx.swap_remove(&mut ch.base_removed, d) {
            if let Some(r) = closure.graph.position(d) {
                closure.graph.set_flag_admitted(r, true);
            }
        } else {
            ch.base_added.push(*d);
        }
    }
    removed_idx.release(&mut scratch_held);
    let to_add_bytes = to_add.capacity() * triple_size;
    drop(to_add);
    scratch_held.shrink(to_add_bytes);

    match staged_defaults {
        StagedDefaults::Replace(next_defaults, new_held) => {
            closure.commit_defaults(next_defaults, new_held);
        }
        StagedDefaults::InPlace {
            removes,
            updates,
            inserts,
        } => {
            let defaults = closure
                .defaults
                .as_mut()
                .expect("warm closure keeps defaults");
            for &(f, g) in &updates {
                if let Some(slot) = defaults.of.get_mut(&f) {
                    *slot = g;
                }
            }
            for &f in &removes {
                defaults.of.remove(&f);
            }
            for &(f, g) in &inserts {
                defaults.of.insert(f, g);
            }
            defaults.observe_capacity();
        }
    }

    drop(gone);
    drop(new);
    drop(scratch_held);

    Ok((touched, out_held))
}

impl Derivation {
    /// The derived triples, without the facts of declared relations (item 839), which
    /// are rows of the derived tier but no RDF. Note: when `owl:sameAs` compression is
    /// active, use [`stream_derived`](Self::stream_derived) to iterate expanded triples.
    #[cfg_attr(not(test), allow(dead_code))]
    fn derived(&self) -> impl Iterator<Item = [u64; 3]> + '_ {
        self.graph.live_facts().filter(|t| !ir::lower::is_key(t[1]))
    }

    /// Stream every derived triple (expanding `owl:sameAs` equivalence classes on the fly
    /// when Union-Find compression is active) with `O(1)` extra memory.
    fn stream_derived(
        &self,
        cancel: Option<&AtomicBool>,
        sink: impl FnMut([u64; 3]) -> anyhow::Result<bool>,
    ) -> anyhow::Result<u64> {
        equiv::stream_derived_ids(&self.graph, cancel, sink)
    }

    /// Is this (possibly generalized) triple valid RDF?
    fn valid(&self, t: &[u64; 3]) -> bool {
        self.terms.valid(t)
    }

    /// Exact raw and valid-RDF derived counts without expanding compact components.
    fn exact_derived_counts(&self, cancel: Option<&AtomicBool>) -> anyhow::Result<DerivedCounts> {
        equiv::exact_derived_counts(&self.graph, &self.terms, cancel)
    }

    /// Upper bound on the number of derived facts (expanded when compressed).
    fn closure_len(&self) -> usize {
        if self.graph.equiv().is_some_and(|e| !e.is_empty()) || self.graph.has_active_components() {
            equiv::derived_count_upper_bound(&self.graph)
        } else {
            self.graph.derived_len()
        }
    }

    /// The closure, for incremental runs: the derivation's graph as it is, the input
    /// graphs as its base tier and the derived facts in memory, with the default
    /// geometries flagged explicit. When `owl:sameAs` compression is active and non-empty,
    /// the expanded derived facts are materialized into the explicit closure graph so
    /// backward/forward incremental maintenance and witness tracking work unchanged.
    fn into_closure(
        self,
        max_inferred: Option<usize>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> anyhow::Result<incremental::Closure> {
        self.into_closure_inner(max_inferred, None, cancel)?
            .ok_or_else(|| anyhow::anyhow!("closure exceeded cache limit"))
    }

    /// Like [`into_closure`](Self::into_closure), but stops immediately and returns
    /// `Ok(None)` if the expanded derived fact count exceeds `cache_limit`, counting the
    /// relation facts the closure rebuilds after an `owl:sameAs` expansion, or if
    /// `cancel` stops that rebuild.
    fn into_closure_bounded(
        self,
        cache_limit: usize,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> anyhow::Result<Option<incremental::Closure>> {
        self.into_closure_inner(None, Some(cache_limit), cancel)
    }

    fn into_closure_inner(
        self,
        max_inferred: Option<usize>,
        cache_limit: Option<usize>,
        cancel_flag: Option<&Arc<AtomicBool>>,
    ) -> anyhow::Result<Option<incremental::Closure>> {
        let cancel = cancel_flag.map(|c| &**c);
        let Derivation {
            mut graph,
            terms,
            budget,
            defaults,
            relation_part,
            ..
        } = self;
        let Some(base) = graph.base_arc() else {
            anyhow::bail!("a derivation without a base tier");
        };
        if graph.equiv().is_some_and(|e| !e.is_empty()) || graph.has_active_components() {
            // This branch replaces the whole graph. Both counting and
            // streaming need only live rows, the base and equality probes.
            graph.prepare_terminal_export()?;
            let counts = equiv::exact_derived_counts(&graph, &terms, cancel)?;
            if let Some(limit) = max_inferred
                && counts.raw > limit as u128
            {
                return Err(InferredLimitExceeded {
                    limit,
                    context: " (expanding compressed equivalence classes)".into(),
                }
                .into());
            }
            if let Some(cap) = cache_limit
                && counts.raw > cap as u128
            {
                return Ok(None);
            }
            let offset = graph::BASE_IDS;
            let max_derived_rows = u32::MAX as u128 - offset as u128;
            let expanded_bytes =
                predicate_components::checked_vec_layout_bytes(counts.raw, size_of::<[u64; 3]>());
            if counts.raw > max_derived_rows || expanded_bytes.is_none() {
                if cache_limit.is_some() {
                    return Ok(None);
                }
                if counts.raw > max_derived_rows {
                    anyhow::bail!(
                        "derived tier row id space exhausted: {} + {} exceeds u32::MAX",
                        offset,
                        counts.raw
                    );
                }
                anyhow::bail!(
                    "derived closure staging buffer layout overflow for {} triples",
                    counts.raw
                );
            }
            budget
                .check_fit_after(0, expanded_bytes.expect("checked above"))
                .map_err(|e| e.with_context(" (expanding compressed closure)".into()))?;
            // The exact preflight already checked the row address space
            // and allocation layout. Avoid doubling a large expansion while
            // the compact graph is still live.
            let exp_held = Held::try_new_exact(&budget, expanded_bytes.expect("checked above"))?;
            let mut expanded: Vec<[u64; 3]> = Vec::with_capacity(counts.raw as usize);
            let mut over_cache = false;
            equiv::stream_derived_ids(&graph, cancel, |t| {
                let next_len = expanded.len() + 1;
                if let Some(limit) = max_inferred
                    && next_len > limit
                {
                    return Err(InferredLimitExceeded {
                        limit,
                        context: " (expanding compressed equivalence classes)".into(),
                    }
                    .into());
                }
                if let Some(cap) = cache_limit
                    && next_len > cap
                {
                    over_cache = true;
                    return Ok(false);
                }
                anyhow::ensure!(
                    next_len <= counts.raw as usize,
                    "compressed closure exceeded its exact count"
                );
                expanded.push(t);
                Ok(true)
            })?;
            if over_cache {
                return Ok(None);
            }
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                anyhow::bail!("reasoning cancelled");
            }
            anyhow::ensure!(
                expanded.len() == counts.raw as usize,
                "compressed closure fell short of its exact count"
            );
            let relations = graph.is_hidden(ir::lower::key(ir::RelId(0)));
            drop(graph);
            let expanded_len = expanded.len();
            let mut explicit = graph::Graph::try_with_base_capacity(base, expanded.len(), &budget)?;
            if relations {
                explicit.set_relations();
            }
            if !expanded.is_empty() {
                explicit.merge(vec![expanded], exp_held)?;
            } else {
                drop(exp_held);
            }
            // the expansion streams triples alone, and the relation facts of the
            // compressed run hold only representatives: the relation part derives them
            // again over the expanded closure, as a closure read back from the dataset
            // does (item 517)
            if let Some(part) = &relation_part
                && !rebuild_expanded_relations(
                    &mut explicit,
                    part,
                    &terms,
                    &budget,
                    cancel_flag,
                    RebuildAllowance::of(max_inferred, cache_limit, expanded_len),
                )?
            {
                return Ok(None);
            }
            graph = explicit;
        } else {
            if let Some(cap) = cache_limit
                && graph.derived_len() > cap
            {
                return Ok(None);
            }
            graph.take_equiv();
            graph.take_components();
        }
        let mut c = incremental::Closure::new(graph, terms)?;
        if let Some((d, _held)) = defaults {
            let (_, pred) = geo_ids(&c.terms)?;
            let d = incremental::Defaults::new(pred, d.iter().map(|t| (t[0], t[2])).collect());
            for t in d.facts() {
                if let Some(r) = c.graph.position(&t) {
                    c.set_flag_with(r, true, true)?;
                }
            }
            c.defaults = Some(d);
            c.try_settle()?;
        }
        budget.check_peak()?;
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        Ok(Some(c))
    }
}

/// What the relation rebuild after an `owl:sameAs` expansion may add
/// ([`Derivation::into_closure_inner`]).
#[derive(Clone, Copy, Debug)]
enum RebuildAllowance {
    /// a closure for a run with this limit of inferred triples: the relation part derives
    /// no triples, and its relation rows have the run's bound
    /// ([`graph::relation_row_bound`]), so an overrun or a cancel fails the run
    Run(usize),
    /// a cache candidate with this many facts left of the cache's limit after the
    /// expanded triples, which the rebuilt relation rows count against as the cache
    /// counts every live fact. The rebuild never holds more than that: it does not start
    /// when nothing is left, and an iteration that would pass it stops before it merges
    /// ([`engine::RelationRows::Exact`]). A candidate that passes it or is cancelled is
    /// dropped
    Cache(usize),
}

impl RebuildAllowance {
    fn of(max_inferred: Option<usize>, cache_limit: Option<usize>, expanded: usize) -> Self {
        match (max_inferred, cache_limit) {
            (_, Some(cap)) => RebuildAllowance::Cache(cap.saturating_sub(expanded)),
            (Some(limit), None) => RebuildAllowance::Run(limit),
            (None, None) => RebuildAllowance::Run(usize::MAX),
        }
    }
}

/// Derive the relation facts of `part` again over `explicit`, the expanded closure of a
/// compressed run, under the run's cancel flag and `allowance`. Returns `false` when a
/// cache candidate is dropped: the rebuild was cancelled, or its relation rows passed
/// what the cache's limit left.
fn rebuild_expanded_relations(
    explicit: &mut graph::Graph,
    part: &ir::Program,
    terms: &Terms,
    budget: &Arc<Budget>,
    cancel: Option<&Arc<AtomicBool>>,
    allowance: RebuildAllowance,
) -> anyhow::Result<bool> {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let (max_inferred, cache_left, relations) = match allowance {
        RebuildAllowance::Run(limit) => (limit, None, engine::RelationRows::Bounded),
        // nothing of the cache's limit is left for the rows the rebuild would add
        RebuildAllowance::Cache(0) => {
            tracing::debug!("no room in the cache's limit for the rebuilt relations");
            return Ok(false);
        }
        // the facts the rebuild adds count against exactly what is left, each iteration's
        // before it merges them
        RebuildAllowance::Cache(left) => (left, Some(left), engine::RelationRows::Exact),
    };
    let start = explicit.len();
    let limits = engine::Limits {
        max_iterations: usize::MAX,
        max_inferred,
        cancel: cancel.cloned(),
        deadline: None,
        progress: None,
        budget: budget.clone(),
        closures: false,
        magic: None,
        sampled_planning: false,
        relations,
        chase_mode: ChaseMode::Restricted,
    };
    match ir::rebuild::rebuild_relations(explicit, part, terms, &limits) {
        Ok(_) => {}
        Err(e) if cache_left.is_some() && (cancelled() || e.is::<InferredLimitExceeded>()) => {
            tracing::debug!("dropping the cache candidate while rebuilding its relations: {e:#}");
            return Ok(false);
        }
        Err(e) => return Err(e),
    }
    if cancelled() {
        if cache_left.is_some() {
            return Ok(false);
        }
        anyhow::bail!("reasoning cancelled");
    }
    if let Some(left) = cache_left
        && explicit.facts_since(start) > left
    {
        tracing::debug!(left, "the rebuilt relations pass the cache's limit");
        return Ok(false);
    }
    Ok(true)
}

/// The profile or vocabulary each rule of [`profile_rules`] comes from, by its name.
pub(crate) fn rule_sources(profile: &Profile, extras: &Extras) -> anyhow::Result<Vec<String>> {
    let mut out = vec![profile.name().to_string(); profile.rules()?.len()];
    for v in &extras.vocabularies {
        out.extend(std::iter::repeat_n(v.name().to_string(), v.rules()?.len()));
    }
    Ok(out)
}

/// The rules of a profile with the axioms of the vocabularies of `extras`.
pub(crate) fn profile_rules(profile: &Profile, extras: &Extras) -> anyhow::Result<Vec<Rule>> {
    let mut rules = profile
        .rules()
        .with_context(|| format!("parsing rules for profile '{}'", profile.name()))?;
    for v in &extras.vocabularies {
        rules.extend(
            v.rules()
                .with_context(|| format!("parsing the {v} vocabulary"))?,
        );
    }
    Ok(rules)
}

/// The compiled rules that a materialization, incremental update, or witness pass evaluates,
/// unifying plain Jena rules and lowered IR rule programs (item 839) behind one representation.
pub(crate) struct RunRules {
    rules: Vec<engine::CRule>,
    /// Whether the compiled program uses n-ary relations and needs relation storage on `Graph`.
    uses_relations: bool,
    /// The relation part of a rule program, rebuilt when a persisted closure lacks relation facts.
    part: Option<Box<ir::Program>>,
    /// Exclusive ends in the flattened rules for stratified negation (empty for single-stratum).
    ends: Vec<usize>,
    _held: Held,
    _program: Option<Box<(ir::lower::Lowered, engine::frontend::ProgramInfo)>>,
}

impl std::ops::Deref for RunRules {
    type Target = [engine::CRule];
    fn deref(&self) -> &[engine::CRule] {
        &self.rules
    }
}

fn stratify_jena(rules: &[Rule], enabled: bool) -> bool {
    // The forward compiler flattens each nested head with its outer body.
    fn reads_no_value(r: &Rule) -> bool {
        r.body
            .iter()
            .any(|c| matches!(c, Clause::Builtin(b) if b.name == "noValue"))
            || r.head
                .iter()
                .any(|c| matches!(c, Clause::Rule(inner) if reads_no_value(inner)))
    }
    enabled && !parser::uses_program(rules) && rules.iter().any(reads_no_value)
}

impl RunRules {
    /// Compile `rules` over `terms`, through the frontend when they are a rule program.
    fn new(
        rules: &[Rule],
        terms: &Terms,
        warnings: &mut WorkingWarnings,
    ) -> anyhow::Result<RunRules> {
        Self::for_update(rules, terms, warnings, false)
    }

    fn for_update(
        rules: &[Rule],
        terms: &Terms,
        warnings: &mut WorkingWarnings,
        stratified: bool,
    ) -> anyhow::Result<RunRules> {
        let stratify = stratify_jena(rules, stratified);
        if !stratify && !parser::uses_program(rules) {
            let (compiled, held) = engine::compile(rules, terms, warnings)?.into_parts();
            return Ok(RunRules {
                rules: compiled,
                uses_relations: false,
                part: None,
                ends: Vec::new(),
                _held: held,
                _program: None,
            });
        }
        let budget = terms.budget();
        let mut info = engine::frontend::compile(rules, terms, warnings, false)?;
        info.program.stratify_jena = stratify && info.program.strata.stratified.is_ok();
        let mut lowered = info
            .program
            .lower_without_existentials(&budget)
            .map_err(ir::lower::LowerError::into_anyhow)?;
        let mut held = Held::new(&budget);
        let mut ends = Vec::new();
        if lowered.shape == ir::lower::Shape::Strata {
            held.try_grow(lowered.strata.len() * size_of::<usize>())?;
            ends.reserve_exact(lowered.strata.len());
            let mut end = 0;
            for stratum in &lowered.strata {
                end += stratum.len();
                ends.push(end);
            }
        }
        let part = info
            .program
            .relation_part(&ir::Vocab::of(terms), &budget)
            .map_err(|e| match e {
                ir::ProgramError::Memory(m) => anyhow::Error::from(m),
                e => anyhow::anyhow!("{e}"),
            })?;
        let (flat, _infos) =
            explain::flat_rules(&info.program, &mut lowered, &mut held, &info.lines)?;
        Ok(RunRules {
            rules: flat,
            uses_relations: true,
            part: part.map(Box::new),
            ends,
            _held: held,
            _program: Some(Box::new((lowered, info))),
        })
    }

    fn has_relations(&self) -> bool {
        self.uses_relations
    }

    /// The relation part of a rule program.
    fn part(&self) -> Option<&ir::Program> {
        self.part.as_deref()
    }

    fn into_part(self) -> Option<Box<ir::Program>> {
        self.part
    }

    fn strata_ends(&self) -> Option<&[usize]> {
        (!self.ends.is_empty()).then_some(self.ends.as_slice())
    }

    pub(crate) fn rules_mut(&mut self) -> &mut Vec<engine::CRule> {
        &mut self.rules
    }

    /// Why the closure of these rules is not maintained incrementally, if it is not.
    fn blocker(&self, terms: &Terms) -> Option<String> {
        if !self.ends.is_empty() {
            return self
                .iter()
                .find_map(|r| engine::maintenance_blocker(r, terms, true));
        }
        self.iter()
            .find_map(|r| engine::incremental_blocker(r, terms))
    }
}

/// The most rule sets that [`incremental_rules`] keeps.
const KEPT_RULE_SETS: usize = 8;

/// The most bytes of parsed rules, as [`rules_bytes`] estimates them, that the kept rule
/// sets hold in all. A larger rule set is not kept, and its runs parse it every time.
const KEPT_RULE_BYTES: usize = 4 << 20;

/// The parsed rule sets of the incremental runs made last, oldest first, by their digest
/// ([`rules_digest`]). They stay with the process and no run's budget counts them, so
/// their number and their size are bounded.
struct KeptRuleSets {
    sets: Vec<KeptRules>,
    /// the bytes of `sets`
    bytes: usize,
}

/// A kept rule set: its digest, the estimate of its bytes, its rules, and why they cannot
/// be maintained incrementally, if they cannot.
struct KeptRules {
    digest: u64,
    bytes: usize,
    rules: Arc<Vec<Rule>>,
    blocker: Option<String>,
}

impl KeptRuleSets {
    const fn new() -> KeptRuleSets {
        KeptRuleSets {
            sets: Vec::new(),
            bytes: 0,
        }
    }

    fn get(&self, digest: u64) -> Option<(Arc<Vec<Rule>>, Option<String>)> {
        self.sets
            .iter()
            .find(|k| k.digest == digest)
            .map(|k| (k.rules.clone(), k.blocker.clone()))
    }

    /// Keep `set` within `max_sets` sets and `max_bytes` bytes in all, in place of the
    /// oldest sets. A set over `max_bytes` by itself is not kept.
    fn keep(&mut self, set: KeptRules, max_sets: usize, max_bytes: usize) {
        if set.bytes > max_bytes || max_sets == 0 || self.get(set.digest).is_some() {
            return;
        }
        while self.sets.len() == max_sets || self.bytes + set.bytes > max_bytes {
            self.bytes -= self.sets.remove(0).bytes;
        }
        self.bytes += set.bytes;
        self.sets.push(set);
    }
}

static INCREMENTAL_RULES: std::sync::Mutex<KeptRuleSets> =
    std::sync::Mutex::new(KeptRuleSets::new());

/// An estimate of the memory of parsed rules: their clauses and nodes with the text of
/// their names, variables and constants. A rule that an `@include` or a prefix expands
/// counts at its parsed size, which the length of the rule text does not bound.
fn rules_bytes(rules: &[Rule]) -> usize {
    fn node(n: &Node) -> usize {
        size_of::<Node>()
            + match n {
                Node::Var(v) => v.len(),
                Node::Const(t) => t.to_string().len(),
                Node::Any => 0,
                Node::Functor(name, args) => name.len() + args.iter().map(node).sum::<usize>(),
            }
    }
    fn clause(c: &Clause) -> usize {
        size_of::<Clause>()
            + match c {
                Clause::Triple(t) => node(&t.subject) + node(&t.predicate) + node(&t.object),
                Clause::Builtin(b) => b.name.len() + b.args.iter().map(node).sum::<usize>(),
                Clause::Rule(r) => rule(r),
                Clause::Relation(a) => a.name.len() + a.args.iter().map(node).sum::<usize>(),
                Clause::Not(c) => clause(c),
            }
    }
    fn rule(r: &Rule) -> usize {
        size_of::<Rule>()
            + r.name.as_ref().map_or(0, |n| n.len())
            + r.existentials
                .iter()
                .map(|v| size_of::<String>() + v.len())
                .sum::<usize>()
            + r.body.iter().chain(&r.head).map(clause).sum::<usize>()
    }
    rules.iter().map(rule).sum()
}

/// The parsed rules of a profile and its extras for an incremental run, and why they
/// keep a materialization from being maintained incrementally, if they do
/// ([`engine::incremental_blocker`]). Both follow from the rule text alone, which the
/// digest covers, so they are kept for the next runs with the same digest: a run after
/// each small write would otherwise parse the profile and compile it for the check
/// every time, about a tenth of the time of a change of 100 triples. The kept sets cost
/// memory that outlives the runs, at most [`KEPT_RULE_SETS`] sets of
/// [`KEPT_RULE_BYTES`] bytes in all.
fn incremental_rules(
    profile: &Profile,
    extras: &Extras,
    digest: u64,
    snap: &Arc<Snapshot>,
    budget: &Arc<Budget>,
    stratified: bool,
) -> anyhow::Result<(Arc<Vec<Rule>>, Option<String>)> {
    let kept = INCREMENTAL_RULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(digest);
    if let Some(found) = kept {
        return Ok(found);
    }
    let rules = Arc::new(profile_rules(profile, extras)?);
    let terms = Terms::new_in(snap.clone(), budget)?;
    let mut w = WorkingWarnings::new(budget);
    // a rule program that cannot be lowered, such as one with an existential head, has
    // its error reported by the full run; transient memory or core refusals must propagate
    // without poisoning the digest's cached incremental capability.
    let blocker = match RunRules::for_update(&rules, &terms, &mut w, stratified) {
        Ok(compiled) => compiled.blocker(&terms),
        Err(e)
            if budget::BudgetFailure::from_anyhow(&e).is_some()
                || e.downcast_ref::<sparkles_core::Error>().is_some() =>
        {
            return Err(e);
        }
        Err(e) if parser::uses_program(&rules) => Some(format!("{e:#}")),
        Err(e) => return Err(e),
    };
    let set = KeptRules {
        digest,
        bytes: rules_bytes(&rules),
        rules: rules.clone(),
        blocker: blocker.clone(),
    };
    INCREMENTAL_RULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keep(set, KEPT_RULE_SETS, KEPT_RULE_BYTES);
    Ok((rules, blocker))
}

/// Why the materialization of a program is not a function of its input graphs that an
/// incremental run can maintain, if it is not. A program without a reason derives the
/// same triples in every run over the same quads: it creates no blank nodes, reads no
/// clock and negates nothing. `snap` resolves the constants of the rules.
#[doc(hidden)]
pub fn maintenance_blocker(
    profile: &Profile,
    extras: &Extras,
    snap: &Arc<Snapshot>,
    max_memory: Option<usize>,
    parent: Option<ParentHandle>,
) -> anyhow::Result<Option<String>> {
    if matches!(profile, Profile::ShaclAf(_)) {
        return Ok(Some("SHACL rules have their own maintenance".into()));
    }
    let budget = Budget::for_run(max_memory, parent);
    let digest = maintenance_digest(profile, extras, false);
    Ok(incremental_rules(profile, extras, digest, snap, &budget, false)?.1)
}

/// A digest of everything that determines a materialization besides the data: the rule
/// text of the profile and its vocabularies, and the switches of `extras`. An incremental
/// run needs the previous run's digest to be the same.
pub fn rules_digest(profile: &Profile, extras: &Extras) -> u64 {
    use maintain::{FNV_START, fnv};
    let mut h = fnv(b"sparkles-reasoner closure 1\0", FNV_START);
    h = fnv(profile.name().as_bytes(), h);
    h = fnv(b"\0", h);
    h = match profile {
        Profile::ShaclAf(c) => fnv(c.text().as_bytes(), h),
        // A pre-SWRL closure cannot certify the extended OWL RL program.
        Profile::OwlRl => fnv(b"\0swrl-1", fnv(profile.text().as_bytes(), h)),
        _ => fnv(profile.text().as_bytes(), h),
    };
    for v in &extras.vocabularies {
        h = fnv(b"\0", h);
        h = fnv(v.text().as_bytes(), h);
    }
    fnv(&[extras.geo_default_geometry as u8], h)
}

fn maintenance_digest(profile: &Profile, extras: &Extras, stratified: bool) -> u64 {
    let digest = rules_digest(profile, extras);
    if stratified
        && matches!(profile, Profile::Rules(text) if text.contains("noValue") || text.contains("@include"))
    {
        maintain::fnv(b"stratified-noValue", digest)
    } else {
        digest
    }
}

/// What an incremental run asks for.
#[derive(Clone, Copy, Default)]
pub struct Incremental<'a> {
    /// The commit of the materialization to update: the one its recorded status names,
    /// when that status belongs to this dataset. `None` materializes in full.
    pub since: Option<u64>,
    /// The closure kept in memory between runs. Without it, a run reads the previous
    /// closure from the dataset (persistent datasets only).
    pub cache: Option<&'a Cache>,
}

/// [`materialize`] with the vocabularies and switches of `extras` added to the profile.
///
/// A vocabulary's axioms join the rules (their triples, and what the rules derive from
/// them, land in [`INFERRED_GRAPH`] like the RDFS axiomatic triples); the GeoSPARQL
/// default geometries are derived before the rules run, so the rules see them, and are
/// written with the other derived triples (a re-run or [`clear`] keeps them consistent).
///
/// The first progress report comes after the store's writer lock is taken. The cancel
/// flag is checked during the rule iterations and once more before the commit, and a
/// cancelled run changes nothing.
pub fn materialize_with(
    store: &Store,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
) -> anyhow::Result<ReasonReport> {
    materialize_incremental(store, profile, extras, Incremental::default(), opts)
}

/// [`materialize_with`], updating the materialization of commit `inc.since`
/// incrementally when it can.
///
/// An incremental run takes the explicit triples added to and removed from the default
/// graph since that commit (the commit diff), and maintains the previous closure with the
/// backward/forward algorithm: it deletes the consequences of removed triples that have
/// no other proof, then derives the consequences of added ones semi-naively. The
/// inferred graph it writes is the one a full run would write.
///
/// It needs the previous closure, from `inc.cache` or saved with a persistent dataset,
/// the same rules (see [`rules_digest`]), and a commit the diff still reaches. Rules
/// that are not monotonic, or that create blank nodes, need a full run, and so do
/// derived RDF lists while the rules read lists. The run then materializes in full and
/// says why in [`ReasonReport::fallback`].
///
/// A run is admitted to [`ReasonOptions::pool`] before it takes the writer lock, and a
/// run called on a rayon worker thread runs on a native thread while the worker waits
/// (see [`ReasoningPool`]).
pub fn materialize_incremental(
    store: &Store,
    profile: &Profile,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
) -> anyhow::Result<ReasonReport> {
    materialize_incremental_prepared(store, profile, extras, inc, opts, |_, _| Ok(()))
}

/// Admit the facade's reasoning record while the materialization can still roll back.
#[doc(hidden)]
pub fn materialize_incremental_prepared(
    store: &Store,
    profile: &Profile,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    prepare: impl FnOnce(&Resolved, &[String]) -> anyhow::Result<()> + Send,
) -> anyhow::Result<ReasonReport> {
    materialize_incremental_prepared_with_memory(
        store,
        profile,
        extras,
        inc,
        opts,
        |resolved, warnings, _| prepare(resolved, warnings),
    )
}

#[doc(hidden)]
pub use budget::PreparationMemory;

/// Prepare facade metadata with the same live allowance as the inference transaction.
#[doc(hidden)]
pub fn materialize_incremental_prepared_with_memory(
    store: &Store,
    profile: &Profile,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    prepare: impl FnOnce(&Resolved, &[String], &mut PreparationMemory<'_>) -> anyhow::Result<()> + Send,
) -> anyhow::Result<ReasonReport> {
    let request = ProfileRequest::Explicit(profile.clone());
    materialize_request_prepared_with_memory(store, &request, extras, inc, opts, prepare)
}

/// [`materialize_incremental`] for a [`ProfileRequest`] (`Auto` or explicit [`Profile`]),
/// resolving `Auto` inside the writer lock against the exact snapshot the rules read.
pub fn materialize_request_incremental(
    store: &Store,
    request: &ProfileRequest,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
) -> anyhow::Result<ReasonReport> {
    materialize_request_prepared_with_memory(store, request, extras, inc, opts, |_, _, _| Ok(()))
}

/// [`materialize_incremental_prepared_with_memory`] for a [`ProfileRequest`].
#[doc(hidden)]
pub fn materialize_request_prepared_with_memory(
    store: &Store,
    request: &ProfileRequest,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    prepare: impl FnOnce(&Resolved, &[String], &mut PreparationMemory<'_>) -> anyhow::Result<()> + Send,
) -> anyhow::Result<ReasonReport> {
    extras.validate()?;
    opts.inputs.validate()?;
    if let Some(p) = request.explicit() {
        refuse_query_only(p)?;
    }
    let t0 = Instant::now();
    run_materialization(opts, |exec| {
        materialize_admitted(
            exec,
            store,
            request,
            extras,
            inc,
            opts,
            &contract::ContractControls::default(),
            t0,
            prepare,
        )
        .map(|o| o.report)
    })
}

#[cfg(test)]
pub(crate) fn materialize_contract(
    store: &Store,
    profile: &Profile,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    controls: &contract::ContractControls,
) -> anyhow::Result<contract::MaterializeOutcome> {
    let request = ProfileRequest::Explicit(profile.clone());
    materialize_request_contract(store, &request, extras, inc, opts, controls)
}

pub(crate) fn materialize_request_contract(
    store: &Store,
    request: &ProfileRequest,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    controls: &contract::ContractControls,
) -> anyhow::Result<contract::MaterializeOutcome> {
    extras.validate()?;
    opts.inputs.validate()?;
    if let Some(p) = request.explicit() {
        refuse_query_only(p)?;
    }
    let t0 = Instant::now();
    run_materialization(opts, |exec| {
        materialize_admitted(
            exec,
            store,
            request,
            extras,
            inc,
            opts,
            controls,
            t0,
            |_, _, _| Ok(()),
        )
    })
}

fn run_materialization<T: Send>(
    opts: &ReasonOptions,
    materialize: impl FnOnce(&pool::Exec) -> anyhow::Result<T> + Send,
) -> anyhow::Result<T> {
    let workers = pool::for_run(opts)?;
    pool::off_rayon(|| {
        // A rejected preparation can release a copy lease under both the
        // import journal and RDF writer. Drain callbacks on their owning
        // thread after rollback (or commit) and reasoning permit release.
        let report = sparkles_core::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            with_permit(opts, workers.as_ref(), materialize)
        })?;
        if let Some(callback) = &opts.progress {
            // Only an explicitly configured pool forbids reentry after
            // release. Default callers can start the next run from "done".
            pool::report_done(opts.pool.as_ref(), callback);
        }
        Ok(report)
    })
}

pub(crate) fn materialize_with_exec(
    exec: &pool::Exec,
    store: &Store,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
) -> anyhow::Result<ReasonReport> {
    extras.validate()?;
    opts.inputs.validate()?;
    refuse_query_only(profile)?;
    let t0 = Instant::now();
    let request = ProfileRequest::Explicit(profile.clone());
    materialize_admitted(
        exec,
        store,
        &request,
        extras,
        Incremental::default(),
        opts,
        &contract::ContractControls::default(),
        t0,
        |_, _, _| Ok(()),
    )
    .map(|o| o.report)
}

/// Telemetry from an incremental closure update surfaced to [`contract::MaterializeOutcome`].
#[derive(Default)]
struct UpdateTelemetry {
    base_added: u64,
    base_removed: u64,
    base_moved: u64,
    checked_facts: u64,
    deletion_visits: u64,
    deletion_visit_limit: Option<u64>,
    deletion_peak_held_bytes: u64,
    deletion_held_limit_bytes: Option<u64>,
    delete_micros: u64,
    insert_micros: u64,
    peak_bytes: u64,
}

#[allow(clippy::too_many_arguments)]
fn materialize_admitted(
    exec: &pool::Exec,
    store: &Store,
    request: &ProfileRequest,
    extras: &Extras,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    controls: &contract::ContractControls,
    t0: Instant,
    prepare: impl FnOnce(&Resolved, &[String], &mut PreparationMemory<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<contract::MaterializeOutcome> {
    let mut laps = Laps::new(t0);
    let staging = Budget::for_run(opts.max_memory, opts.memory_parent.clone());
    let inc_for_lock = if matches!(
        controls.mode,
        contract::MaintenanceMode::PinnedFullRecompute
    ) {
        Incremental {
            since: None,
            cache: inc.cache,
        }
    } else {
        inc
    };
    let mut fallback_reason: Option<contract::FallbackReason> = None;
    let mut attempted_telemetry = UpdateTelemetry::default();
    let (mut txn, raw, resolved, pre_lock_touches, resolved_memory) = match lock_with_changes(
        store,
        inc_for_lock,
        opts,
        &staging,
        controls.prior_state.as_ref(),
        &mut laps,
    ) {
        Ok(locked) => locked,
        Err(e) => {
            if controls.handle_memory_fallback
                && let Some(me) = e.downcast_ref::<budget::MemoryExceeded>()
            {
                let peak = staging.peak();
                let reason = contract::FallbackReason::MemoryBoundExceeded {
                    held_bytes: peak.max(me.limit.saturating_add(1)),
                    limit_bytes: me.limit,
                };
                if controls.mode == contract::MaintenanceMode::IncrementalOnly {
                    return Err(contract::FallbackRefused(reason).into());
                }
                tracing::info!(reason = %reason, code = reason.code(), "materializing in full");
                fallback_reason = Some(reason);
                attempted_telemetry.peak_bytes = peak as u64;
                let txn = begin_run(store, opts)?;
                let (resolved, memory) = resolve_inputs(txn.base(), opts, &staging)?;
                laps.lap("lock");
                (txn, None, resolved, None, memory)
            } else {
                return Err(e);
            }
        }
    };
    drop(staging);
    // The budgets of the later phases start without the charge of the inputs, which stay
    // in memory until the run ends. An ordinary run's limit does not cover them.
    let phase_memory = if opts.dry_run {
        opts.max_memory
            .map(|limit| limit.saturating_sub(resolved_memory.bytes()))
    } else {
        opts.max_memory
    };
    let phase_budget = || Budget::for_run(phase_memory, opts.memory_parent.clone());
    let snap = txn.worker_snapshot();
    let touches_footprint = match pre_lock_touches {
        Some(t) => Some(t),
        None => controls.prior_state.as_ref().and_then(|prev| {
            if snap.dataset_id != prev.epoch.dataset_id
                || store.branch_id() != prev.epoch.branch_id
                || snap.commit < prev.epoch.commit
                || snap.union_default_graph != prev.epoch.union_default_graph
                || snap.generation.uid != prev.epoch.generation_uid
            {
                return None;
            }
            if snap.commit == prev.epoch.commit {
                return Some(false);
            }
            if prev.program.also_read.is_empty()
                && prev.program.inputs == resolved.graph_set()
                && let Some(Ok(r)) = &raw
            {
                return Some(r.base_added() > 0 || r.base_removed() > 0 || r.base_moved() > 0);
            }
            None
        }),
    };
    let delta_source = match &raw {
        Some(Ok(r)) => r.source(),
        Some(Err(reason)) => contract::DeltaSource::Unavailable {
            reason: reason.clone(),
        },
        None => contract::DeltaSource::None,
    };
    let raw_base_added = raw
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map_or(0, |r| r.base_added() as u64);
    let raw_base_removed = raw
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map_or(0, |r| r.base_removed() as u64);
    let raw_base_moved = raw
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map_or(0, |r| r.base_moved() as u64);
    // Resolve the profile request under the writer lock against the exact snapshot the
    // rules will read (Fable steer #1).
    let (resolved_profile_owned, route_decision) = if let Some(resolver) = &opts.resolve_profile {
        progress(opts, 0.03, "selecting reasoning profile");
        let decision = resolver(&snap, &resolved)?;
        let p = decision.resolved_profile.clone();
        (p, Some(decision))
    } else if request.is_auto() {
        progress(opts, 0.03, "selecting reasoning profile");
        let route_budget = phase_budget();
        let cancel = opts.cancel.clone();
        let stop = move || -> anyhow::Result<()> {
            if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };
        let ids = resolved.try_ids(&snap)?;
        let decision = router::route_request(
            &snap,
            &resolved,
            &ids,
            request,
            RouteIntent::Materialize,
            &RouteOptions {
                promotion_ceiling: opts.promotion_ceiling.clone(),
            },
            &route_budget,
            &stop,
        )?;
        let p = decision.resolved_profile.clone();
        (p, Some(decision))
    } else {
        let p = request
            .explicit()
            .expect("non-auto request carries explicit profile")
            .clone();
        (p, None)
    };
    refuse_query_only(&resolved_profile_owned)?;
    let profile = &resolved_profile_owned;
    let route_meta = RouteMeta::of(
        request,
        profile,
        extras,
        &opts.inputs,
        snap.commit,
        route_decision.as_ref(),
        controls.prior_state.as_ref(),
    );
    let mut inspected = match &opts.inspect {
        Some(f) => {
            // the first progress report says the run holds the lock, so that a waiting
            // write can supersede it during the check
            progress(opts, 0.05, "checking the input axioms");
            f(&snap)?
        }
        None => Vec::new(),
    };
    if let Some(decision) = &route_decision {
        inspected.extend(decision.warnings.iter().cloned());
    }
    if opts.storage == Storage::Layer {
        anyhow::ensure!(
            !matches!(profile, Profile::ShaclAf(_))
                && !extras.geo_default_geometry
                && opts.analysis.is_none()
                && !opts.inferred_change
                && controls
                    .parity
                    .as_ref()
                    .is_none_or(|p| p.mode == contract::ParityMode::Off),
            "layer storage requires an RDF rule profile without synthetic defaults, analysis or signed change capture"
        );
    } else {
        anyhow::ensure!(
            snap.derived_layer().is_none(),
            "clear the derived layer before switching to graph storage"
        );
    }
    let layer_budget = if opts.storage == Storage::Layer {
        Some(
            raw.as_ref()
                .and_then(|r| r.as_ref().ok())
                .map(maintain::RawChanges::budget)
                .unwrap_or_else(phase_budget),
        )
    } else {
        None
    };
    let independent = if let Some(budget) = &layer_budget
        && opts.witnesses.is_none()
        && *profile == Profile::OwlRl
        && extras.is_empty()
        && opts.same_as_compression
        && opts.closure_operators
    {
        let base = facts::Base::new(snap.clone(), &resolved.try_ids(&snap)?)?;
        layer::independent(&base, opts, budget)?
    } else {
        None
    };
    let digest = maintenance_digest(profile, extras, opts.stratified_negation)
        ^ if independent.is_some() {
            0x62e3_b477_4172_b731
        } else {
            0
        }
        ^ if opts.storage == Storage::Layer {
            0x5d77_333e_56e1_2f16
        } else {
            0
        };
    if let Profile::ShaclAf(cfg) = profile {
        if !extras.vocabularies.is_empty() || extras.geo_default_geometry {
            anyhow::bail!("the shacl-af profile takes no vocabularies or default geometries");
        }
        let ids = resolved.try_ids(&snap)?;
        let graphs = resolved.graph_set();
        let mut maintained: Option<MaintainedShaclAf> = None;
        // the kept state a strict run left whole, put back on any abort before the commit
        let mut shacl_guard = CacheRestoreGuard::new(inc.cache);
        let mut deletion = shacl_af::DeletionWork::default();
        // the peak of a maintained run whose write's preparation fell back, whose budget
        // goes with it
        let mut attempted_peak = attempted_telemetry.peak_bytes;
        let capture_parity = controls
            .parity
            .as_ref()
            .is_some_and(|p| p.mode == contract::ParityMode::CompareAgainstBoundedFull);
        match controls.mode {
            contract::MaintenanceMode::PinnedFullRecompute => {
                fallback_reason = Some(contract::FallbackReason::ForcedFullRecompute);
            }
            contract::MaintenanceMode::IncrementalOnly if inc.since.is_none() => {
                return Err(
                    contract::FallbackRefused(contract::FallbackReason::NoPriorEpoch).into(),
                );
            }
            _ => {
                if let (Some(since), Some(raw)) = (inc.since, raw) {
                    let strict = controls.mode == contract::MaintenanceMode::IncrementalOnly;
                    let bounds = shacl_af::DeletionBounds {
                        visits: controls.max_deletion_visits,
                        held_bytes: controls.max_deletion_held_bytes,
                    };
                    let attempt = maintain_shacl_af(
                        store,
                        &mut txn,
                        &snap,
                        cfg,
                        since,
                        digest,
                        &graphs,
                        &ids,
                        inc.cache,
                        raw,
                        opts,
                        phase_memory,
                        strict,
                        bounds,
                        &mut deletion,
                    )
                    // the write's preparation is part of the attempt, so that a refusal
                    // of its memory takes the same fallback as one of the rules
                    .and_then(|r| match r {
                        Ok(mut m) => {
                            shacl_guard.shacl = m.backup.take();
                            if let Err(e) = prepare_maintained_shacl_af(
                                exec,
                                &txn,
                                &snap,
                                &mut m,
                                opts,
                                capture_parity,
                            ) {
                                attempted_peak = attempted_peak.max(m.d.budget.peak() as u64);
                                return Err(e);
                            }
                            Ok(Ok(m))
                        }
                        Err(reason) => Ok(Err(reason)),
                    });
                    let reason = match attempt {
                        Ok(Ok(m)) => {
                            maintained = Some(m);
                            None
                        }
                        Ok(Err(reason)) => Some(reason),
                        Err(e) => {
                            let memory = e
                                .downcast_ref::<budget::MemoryExceeded>()
                                .filter(|_| controls.handle_memory_fallback)
                                .map(|me| contract::FallbackReason::MemoryBoundExceeded {
                                    held_bytes: usize::try_from(attempted_peak)
                                        .unwrap_or(usize::MAX)
                                        .max(me.limit.saturating_add(1)),
                                    limit_bytes: me.limit,
                                });
                            if memory.is_none() {
                                if let Err(r) = txn.discard_terms() {
                                    tracing::error!(
                                        "a failed shacl-af run could not remove its terms: {r}"
                                    );
                                }
                                return Err(e);
                            }
                            memory
                        }
                    };
                    if let Some(reason) = reason {
                        // the maintained run interned the terms its rules computed, which a
                        // full run interns again
                        txn.discard_terms()?;
                        if strict {
                            return Err(contract::FallbackRefused(reason).into());
                        }
                        tracing::info!(reason = %reason, code = reason.code(), "materializing in full");
                        fallback_reason = Some(reason);
                    }
                }
            }
        }
        // the run interns the terms its rules compute in the transaction: a run that
        // fails, is cancelled or passes its budget before the commit removes them again
        let run = (|| -> anyhow::Result<_> {
            let (d, groups, state, method, changes, prepared) = match maintained {
                Some(MaintainedShaclAf {
                    d,
                    groups,
                    kept,
                    changes: ch,
                    held,
                    changed,
                    changed_held,
                    prepared,
                    ..
                }) => {
                    laps.lap("derive");
                    progress(opts, 0.8, "writing inferred graph (incremental)");
                    let derived = changed.keys().filter(|t| kept.infers(t)).count() as u64;
                    let changes = Changes {
                        base_added: ch.base_added.len() as u64,
                        base_removed: ch.base_removed.len() as u64,
                        checked: 0,
                        removed: changed.len() as u64 - derived,
                        derived,
                        source: "memory".to_string(),
                    };
                    drop(changed);
                    drop(changed_held);
                    drop(ch);
                    drop(held);
                    (
                        d,
                        groups,
                        Some(maintain::ShaclState::Kept(Box::new(kept))),
                        Method::Incremental,
                        Some(changes),
                        prepared,
                    )
                }
                None => {
                    let (d, groups, kept, blocker) = shacl_af::derive_for_cache(
                        &mut txn,
                        snap.clone(),
                        cfg,
                        &ids,
                        opts,
                        phase_budget(),
                        inc.cache.is_some(),
                    )?;
                    laps.lap("derive");
                    progress(opts, 0.8, "writing inferred graph");
                    let state = match (kept, blocker) {
                        (Some(k), _) => Some(maintain::ShaclState::Kept(Box::new(k))),
                        (None, Some(r)) => Some(maintain::ShaclState::Blocked(r)),
                        (None, None) => None,
                    };
                    (d, groups, state, Method::Full, None, None)
                }
            };
            let mut warnings = WorkingWarnings::try_clone_from(d.warnings.as_slice(), &d.budget)?;
            warnings.extend_borrowed(&inspected)?;
            if wanted_witnesses(opts)?.is_some() {
                warnings.push_fmt(format_args!(
                    "the shacl-af profile keeps no witnesses of its inferences"
                ))?;
            }
            let w = match prepared {
                Some(p) => apply_changes_of(&mut txn, &snap, &d.terms, p)?,
                None => write_full_admitted(Some(exec), &mut txn, &snap, &d, opts, None)?,
            };
            laps.lap("write");
            Ok((d, groups, state, method, changes, warnings, w))
        })();
        let (d, groups, state, method, changes, warnings, w) = match run {
            Ok(r) => r,
            Err(e) => {
                if let Err(r) = txn.discard_terms() {
                    tracing::error!("a failed shacl-af run could not remove its terms: {r}");
                }
                return Err(e);
            }
        };
        // the shapes graphs the rules came from make the inferences stale as well
        let mut resolved = resolved.clone();
        for g in &cfg.shapes {
            let g = if g == sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI {
                GraphRef::Default
            } else {
                GraphRef::Named(g.clone())
            };
            if !resolved.graphs.contains(&g) && !resolved.also_read.contains(&g) {
                resolved.also_read.push(g);
            }
        }
        let Derivation {
            graph,
            terms,
            rules,
            iterations,
            budget,
            base_scans,
            threads,
            ..
        } = d;
        drop(graph);
        let done = Done {
            rule_groups: groups,
            rules,
            iterations,
            generalized_held: Held::new(&budget),
            budget,
            base_scans,
            threads,
            closure: state.map(|s| ClosureState::ShaclAf(Box::new(s), terms)),
            witnesses: None,
            generalized: FxHashSet::default(),
            generalized_saved: None,
            written: w,
            warnings,
            final_warnings: None,
            method,
            fallback: fallback_reason.as_ref().map(ToString::to_string),
            changes,
        };
        let mut finished = finish(
            exec,
            store,
            txn,
            &snap,
            profile,
            extras,
            digest,
            &resolved,
            inc,
            opts,
            controls,
            t0,
            done,
            laps,
            Some(&mut shacl_guard),
            prepare,
        )?;
        route_meta.apply(&mut finished.report);
        finished.report.peak_bytes = finished.report.peak_bytes.max(attempted_peak);
        return Ok(contract::MaterializeOutcome {
            report: finished.report,
            resolved_profile: profile.clone(),
            committed_epoch: finished.committed_epoch,
            fallback_reason,
            delta_source,
            touches_footprint,
            base_added: raw_base_added,
            base_removed: raw_base_removed,
            base_moved: raw_base_moved,
            checked_facts: 0,
            deletion_visits: deletion.visits,
            deletion_visit_limit: deletion.visit_limit,
            deletion_peak_held_bytes: deletion.peak_held_bytes,
            deletion_held_limit_bytes: deletion.held_limit_bytes,
            delete_micros: 0,
            insert_micros: 0,
            attempted_peak_bytes: attempted_peak,
            parity: finished.parity,
            zset_unavailable_reason: finished.zset_unavailable_reason,
        });
    }
    // RAII guard ensures any taken prior cache entry is restored on EVERY error or
    // pre-commit abort path (including warning allocation errors, fallbacks, or observer
    // rejections) and is disarmed only after `commit_with_snapshot()` succeeds.
    let mut cache_guard = CacheRestoreGuard::new(inc.cache);
    match controls.mode {
        contract::MaintenanceMode::PinnedFullRecompute => {
            fallback_reason = Some(contract::FallbackReason::ForcedFullRecompute);
        }
        contract::MaintenanceMode::IncrementalOnly if inc.since.is_none() => {
            return Err(contract::FallbackRefused(contract::FallbackReason::NoPriorEpoch).into());
        }
        _ => {
            if let (Some(since), Some(raw)) = (inc.since, raw) {
                let mut attempted = incremental::AttemptedWork::default();
                // Keep the attempt budget visible even when preparation returns
                // before advance, including rule blockers and the ratio precheck.
                let budget = raw
                    .as_ref()
                    .map_or_else(|_| phase_budget(), maintain::RawChanges::budget);
                let result = update_closure(
                    budget.clone(),
                    exec,
                    store,
                    &mut txn,
                    &snap,
                    profile,
                    extras,
                    since,
                    digest,
                    &resolved,
                    inc,
                    raw,
                    &inspected,
                    opts,
                    controls,
                    &mut laps,
                    &mut attempted,
                    &mut cache_guard.receipt,
                    independent.as_ref(),
                );
                attempted.peak_bytes = attempted.peak_bytes.max(budget.peak() as u64);
                drop(budget);
                match result {
                    Ok((done, telemetry)) => {
                        let mut finished = finish(
                            exec,
                            store,
                            txn,
                            &snap,
                            profile,
                            extras,
                            digest,
                            &resolved,
                            inc,
                            opts,
                            controls,
                            t0,
                            done,
                            laps,
                            Some(&mut cache_guard),
                            prepare,
                        )?;
                        route_meta.apply(&mut finished.report);
                        return Ok(contract::MaterializeOutcome {
                            report: finished.report,
                            resolved_profile: profile.clone(),
                            committed_epoch: finished.committed_epoch,
                            fallback_reason: None,
                            delta_source,
                            touches_footprint,
                            base_added: telemetry.base_added,
                            base_removed: telemetry.base_removed,
                            base_moved: telemetry.base_moved,
                            checked_facts: telemetry.checked_facts,
                            deletion_visits: telemetry.deletion_visits,
                            deletion_visit_limit: telemetry.deletion_visit_limit,
                            deletion_peak_held_bytes: telemetry.deletion_peak_held_bytes,
                            deletion_held_limit_bytes: telemetry.deletion_held_limit_bytes,
                            delete_micros: telemetry.delete_micros,
                            insert_micros: telemetry.insert_micros,
                            attempted_peak_bytes: telemetry.peak_bytes,
                            parity: finished.parity,
                            zset_unavailable_reason: finished.zset_unavailable_reason,
                        });
                    }
                    Err(e) => {
                        let reason = match e.downcast::<Fallback>() {
                            Ok(f) => f.0,
                            Err(other) => {
                                if controls.handle_memory_fallback
                                    && let Some(me) = other.downcast_ref::<budget::MemoryExceeded>()
                                {
                                    contract::FallbackReason::MemoryBoundExceeded {
                                        held_bytes: (attempted.peak_bytes as usize)
                                            .max(me.limit.saturating_add(1)),
                                        limit_bytes: me.limit,
                                    }
                                } else {
                                    return Err(other);
                                }
                            }
                        };
                        if controls.mode == contract::MaintenanceMode::IncrementalOnly {
                            return Err(contract::FallbackRefused(reason).into());
                        }
                        tracing::info!(reason = %reason, code = reason.code(), "materializing in full");
                        fallback_reason = Some(reason);
                        attempted_telemetry = UpdateTelemetry {
                            base_added: raw_base_added,
                            base_removed: raw_base_removed,
                            base_moved: raw_base_moved,
                            checked_facts: attempted.checked,
                            deletion_visits: attempted.visited,
                            deletion_visit_limit: attempted.max_visits,
                            deletion_peak_held_bytes: attempted.held_beside as u64,
                            deletion_held_limit_bytes: attempted.max_held.map(|b| b as u64),
                            delete_micros: attempted.delete_micros,
                            insert_micros: attempted.insert_micros,
                            peak_bytes: attempted.peak_bytes,
                        };
                    }
                }
            }
        }
    }
    // Return the detached entry to its retained budget before a full
    // fallback starts with a fresh work budget.
    drop(cache_guard);
    let budget = layer_budget.unwrap_or_else(phase_budget);
    let keep_records = inc.cache.is_some_and(|cache| cache.limit() > 0);
    let mut d = exec.install(|| {
        let derive = |capture| {
            derive_here(
                snap.clone(),
                profile,
                extras,
                &resolved.try_ids(&snap)?,
                opts,
                budget.clone(),
                capture,
                independent.is_some(),
            )
        };
        // Records are optional. A local admission failure before writing
        // anything can retry without capture on the same peak ledger.
        match derive(keep_records) {
            Err(e) if keep_records && e.is::<budget::MemoryExceeded>() => {
                check_run_controls(opts)?;
                derive(false)
            }
            result => result,
        }
    })?;
    laps.lap("derive");
    // Validate witness options before staging or interning any terms into `txn`.
    let wanted_witness_cap = wanted_witnesses(opts)?;
    // Only the terminal graph export can give up its lookup orders.
    // A cache limit can change before publication, even if it is zero now.
    if opts.storage == Storage::Graph
        && inc.cache.is_none()
        && wanted_witness_cap.is_none()
        && opts.analysis.is_none()
        && controls.parity.is_none()
    {
        d.graph.prepare_terminal_export()?;
    }
    progress(opts, 0.8, "writing inferred graph");
    let done = {
        let staged = (|| -> anyhow::Result<Done> {
            let mut warnings = WorkingWarnings::try_clone_from(d.warnings.as_slice(), &d.budget)?;
            warnings.extend_borrowed(&inspected)?;
            let mut generalized: FxHashSet<[u64; 3]> = FxHashSet::default();
            let mut generalized_held = Held::new(&d.budget);
            let w = if opts.storage == Storage::Layer {
                layer::stage(
                    &mut txn,
                    &d.graph,
                    &d.terms,
                    opts,
                    independent.as_ref(),
                    &mut generalized,
                    &mut generalized_held,
                )?
            } else {
                write_full_admitted(
                    Some(exec),
                    &mut txn,
                    &snap,
                    &d,
                    opts,
                    Some((&mut generalized, &mut generalized_held)),
                )?
            };
            laps.lap("write");
            if w.generalized > 0 {
                warnings.push_fmt(format_args!(
                    "{} derived generalized triples (literal subjects or non-IRI predicates) were not written",
                    w.generalized
                ))?;
            }
            let (rules, iterations, budget) = (d.rules, d.iterations, d.budget.clone());
            let (mut base_scans, threads) = (d.base_scans, d.threads);
            let (closure, witnesses) = match wanted_witness_cap {
                Some(max) => {
                    progress(opts, 0.9, "recording witnesses");
                    let mut c = d.into_closure(Some(opts.max_inferred), opts.cancel.as_ref())?;
                    let w = exec
                        .install(|| build_witnesses(&mut c, profile, extras, max, &budget, opts))?;
                    // the witness pass reads the input graphs too
                    if let Some(b) = c.graph.base() {
                        base_scans = base_scans.max(b.scans());
                    }
                    (ClosureState::Ready(c), Some(w))
                }
                None => (ClosureState::Derived(d), None),
            };
            Ok(Done {
                rule_groups: Vec::new(),
                rules,
                iterations,
                budget,
                base_scans,
                threads,
                closure: Some(closure),
                witnesses,
                generalized,
                generalized_held,
                generalized_saved: None,
                written: w,
                warnings,
                final_warnings: None,
                method: Method::Full,
                fallback: fallback_reason.as_ref().map(ToString::to_string),
                changes: None,
            })
        })();
        match staged {
            Ok(done) => done,
            Err(e) => {
                if let Err(r) = txn.discard_terms() {
                    tracing::error!(
                        "a failed full materialization could not remove its terms: {r}"
                    );
                }
                return Err(e);
            }
        }
    };
    let mut finished = finish(
        exec, store, txn, &snap, profile, extras, digest, &resolved, inc, opts, controls, t0, done,
        laps, None, prepare,
    )?;
    route_meta.apply(&mut finished.report);
    // The discarded update and the full run used separate budgets in sequence.
    finished.report.peak_bytes = finished
        .report
        .peak_bytes
        .max(attempted_telemetry.peak_bytes);
    Ok(contract::MaterializeOutcome {
        report: finished.report,
        resolved_profile: profile.clone(),
        committed_epoch: finished.committed_epoch,
        fallback_reason,
        delta_source,
        touches_footprint,
        base_added: attempted_telemetry.base_added,
        base_removed: attempted_telemetry.base_removed,
        base_moved: attempted_telemetry.base_moved,
        checked_facts: attempted_telemetry.checked_facts,
        deletion_visits: attempted_telemetry.deletion_visits,
        deletion_visit_limit: attempted_telemetry.deletion_visit_limit,
        deletion_peak_held_bytes: attempted_telemetry.deletion_peak_held_bytes,
        deletion_held_limit_bytes: attempted_telemetry.deletion_held_limit_bytes,
        delete_micros: attempted_telemetry.delete_micros,
        insert_micros: attempted_telemetry.insert_micros,
        attempted_peak_bytes: attempted_telemetry.peak_bytes,
        parity: finished.parity,
        zset_unavailable_reason: finished.zset_unavailable_reason,
    })
}

type LockedChanges<'s> = (
    sparkles_core::store::WriteTxn<'s>,
    Option<Result<maintain::RawChanges, String>>,
    Resolved,
    Option<bool>,
    // what `Resolved` keeps, charged to the budget of a dry run
    Held,
);

/// A maintained `shacl-af` run before its write.
struct MaintainedShaclAf {
    d: Derivation,
    groups: Vec<shacl_af::RuleGroup>,
    kept: shacl_af::Kept,
    /// the changes of the input graphs and of the inferred graph since the kept state
    changes: maintain::Changes,
    /// the charge of `changes`
    held: Held,
    /// the inferred triples whose presence the run changed, with whether the rules
    /// inferred each before it, once the write is prepared
    changed: FxHashMap<[u64; 3], bool>,
    /// the charge of `changed`, moved out of the state's charge
    changed_held: Option<Held>,
    /// the write of the inferred graph, once it is prepared
    prepared: Option<PreparedChanges>,
    /// the state a strict run left as it was, which goes back to the cache unless the
    /// run commits
    backup: Option<maintain::TakenShacl>,
}

thread_local! {
    static SHACL_WRITE_PREPARATION_FAULT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make the preparations of the write of a maintained `shacl-af` run on this thread pass
/// their memory limit while `on` is set, after the rules ran. For tests.
#[doc(hidden)]
pub fn test_set_shacl_write_preparation_fault(on: bool) {
    SHACL_WRITE_PREPARATION_FAULT.with(|c| c.set(on));
}

/// Prepare the write of the inferred graph of a maintained `shacl-af` run. The inferred
/// graph changes only where the presence of an inferred triple, of an input triple or of
/// a triple of the graph itself changed, and holds a candidate when the rules infer it
/// and the input graphs do not, which the run checks for the candidates alone.
fn prepare_maintained_shacl_af(
    exec: &pool::Exec,
    txn: &sparkles_core::store::WriteTxn<'_>,
    snap: &Arc<Snapshot>,
    m: &mut MaintainedShaclAf,
    opts: &ReasonOptions,
    capture_parity: bool,
) -> anyhow::Result<()> {
    if SHACL_WRITE_PREPARATION_FAULT.with(std::cell::Cell::get) {
        return Err(budget::MemoryExceeded {
            limit: 0,
            context: " (writing the inferred graph)".into(),
        }
        .into());
    }
    // the table of changes stays charged while the write is prepared and made
    (m.changed, m.changed_held) = m.kept.take_changed_charged();
    let (changed, ch, kept, d) = (&m.changed, &m.changes, &m.kept, &m.d);
    let candidates = || {
        changed
            .keys()
            .chain(&ch.base_added)
            .chain(&ch.base_removed)
            .chain(&ch.inferred_added)
            .chain(&ch.inferred_removed)
    };
    let base = d
        .graph
        .base()
        .ok_or_else(|| anyhow::anyhow!("a maintained run reads no input graphs"))?;
    let mut wanted: FxHashSet<[u64; 3]> = FxHashSet::default();
    let mut wanted_held = Held::new(&d.budget);
    for t in candidates() {
        if !wanted.contains(t) && kept.infers(t) && !base.contains(t)? {
            let grown = room_for_key(
                &mut wanted_held,
                wanted.capacity(),
                wanted.len(),
                size_of::<[u64; 3]>(),
            )?;
            wanted.insert(*t);
            grown.release(&mut wanted_held);
        }
    }
    let want = |t: &[u64; 3]| wanted.contains(t);
    let prepared = prepare_changes_by(
        exec,
        txn,
        snap,
        &d.terms,
        &want,
        candidates(),
        &d.budget,
        opts.max_inferred,
        opts.inferred_change,
        opts.inferred_change || capture_parity,
    )?;
    drop(wanted);
    drop(wanted_held);
    m.prepared = Some(prepared);
    Ok(())
}

/// Maintain the inferences of the `shacl-af` run of commit `since`, which `cache` keeps,
/// over `snap`, whose input graphs are `graphs` (`ids` in `snap`), with the `raw` changes
/// since. `Ok(Err)` says why the run must be a full one. The checks that need no change
/// of the state run first, and a run they refuse puts the state back when it is strict.
/// A strict run then maintains a copy of the state, so that the state it took stays
/// whole until the run commits, and goes back to the cache when the run refuses, fails
/// or aborts before that.
#[allow(clippy::too_many_arguments)]
fn maintain_shacl_af(
    store: &Store,
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Arc<Snapshot>,
    cfg: &shacl_af::ShaclAf,
    since: u64,
    digest: u64,
    graphs: &[GraphRef],
    ids: &[Id],
    cache: Option<&Cache>,
    raw: Result<maintain::RawChanges, String>,
    opts: &ReasonOptions,
    max_memory: Option<usize>,
    strict: bool,
    bounds: shacl_af::DeletionBounds,
    deletion: &mut shacl_af::DeletionWork,
) -> anyhow::Result<Result<MaintainedShaclAf, contract::FallbackReason>> {
    use contract::FallbackReason as Reason;
    if since > snap.commit {
        return Ok(Err(Reason::EpochMovedBackwards {
            since,
            head: snap.commit,
        }));
    }
    let taken = match maintain::take_shacl(store, cache, snap, since, digest, graphs, strict) {
        maintain::ShaclTaken::None => {
            return Ok(Err(Reason::NoPriorState {
                since,
                detail: "no state of the previous shacl-af run is kept in memory".into(),
            }));
        }
        maintain::ShaclTaken::RulesChanged => return Ok(Err(Reason::ProgramChanged)),
        maintain::ShaclTaken::InputsChanged => return Ok(Err(Reason::InputsChanged)),
        maintain::ShaclTaken::Blocked(detail) => return Ok(Err(Reason::RuleBlocker { detail })),
        maintain::ShaclTaken::Kept(t) => *t,
    };
    // the state is unchanged until the rules run: a strict run puts it back
    let unchanged = |taken: maintain::TakenShacl| {
        if strict {
            maintain::restore_shacl(cache, taken);
        }
    };
    let raw = match raw {
        Ok(r) => r,
        Err(reason) => {
            unchanged(taken);
            return Ok(Err(Reason::DeltaUnavailable { reason }));
        }
    };
    let (mut changes, held) = match raw.resolve_in(snap, ids) {
        Ok(c) => c,
        Err(e) => {
            unchanged(taken);
            return match e.downcast::<Fallback>() {
                Ok(f) => Ok(Err(f.0)),
                Err(e) => Err(e),
            };
        }
    };
    let local = |t: &[u64; 3]| t.iter().any(|&x| Id(x).tag() == Tag::Local);
    if changes
        .base_added
        .iter()
        .chain(&changes.base_removed)
        .chain(&changes.inferred_added)
        .chain(&changes.inferred_removed)
        .any(local)
    {
        unchanged(taken);
        return Ok(Err(Reason::Other(
            "a changed triple names a term the store does not hold".into(),
        )));
    }
    let mut base = shacl_af::BaseChanges {
        reset: !changes.base_moved.is_empty(),
        added: std::mem::take(&mut changes.base_added),
        removed: std::mem::take(&mut changes.base_removed),
    };
    // sorted in place, so the maintained run looks them up without tables of its own
    base.added.sort_unstable();
    base.added.dedup();
    base.removed.sort_unstable();
    base.removed.dedup();
    // the options, the shapes, the class hierarchy and the blank nodes of the changes
    // the check's scratch is admitted beside the resolved changes, on their budget
    match shacl_af::check(taken.kept(), snap, cfg, ids, &mut base, opts, held.budget()) {
        Ok(None) => {}
        Ok(Some(f)) => {
            unchanged(taken);
            return Ok(Err(f.reason()));
        }
        Err(e) => {
            unchanged(taken);
            return Err(e);
        }
    }
    let (kept, backup, admitted) = if strict {
        // the copy is admitted to the run's budget before it is made, and the run takes
        // the charge over; the copy shares the parsed shapes
        let budget = Budget::for_run(max_memory, opts.memory_parent.clone());
        let held = match Held::try_new(&budget, taken.kept().copy_bytes()) {
            Ok(h) => h,
            Err(e) => {
                unchanged(taken);
                return Err(e.into());
            }
        };
        let copy = match taken.kept().duplicate() {
            Ok(k) => k,
            Err(e) => {
                unchanged(taken);
                return Err(e);
            }
        };
        (copy, Some(taken), Some(shacl_af::Admitted { budget, held }))
    } else {
        (taken.into_kept(), None, None)
    };
    let restore = |backup: Option<maintain::TakenShacl>| {
        if let Some(b) = backup {
            maintain::restore_shacl(cache, b);
        }
    };
    let r = match shacl_af::maintain_checked(
        txn,
        snap.clone(),
        kept,
        cfg,
        ids,
        &base,
        opts,
        bounds,
        admitted,
        deletion,
    ) {
        Ok(r) => r,
        Err(e) => {
            restore(backup);
            return Err(e);
        }
    };
    changes.base_added = base.added;
    changes.base_removed = base.removed;
    Ok(match r {
        Ok((d, groups, kept, _)) => Ok(MaintainedShaclAf {
            d,
            groups,
            kept,
            changes,
            held,
            changed: FxHashMap::default(),
            changed_held: None,
            prepared: None,
            backup,
        }),
        Err(f) => {
            restore(backup);
            Err(f.reason())
        }
    })
}

fn reason_write_options(opts: &ReasonOptions) -> sparkles_core::guard::WriteOptions {
    sparkles_core::guard::WriteOptions {
        dry_run: opts.dry_run.then(|| opts.preview.clone()),
        cancel: opts.cancel.clone(),
        ..Default::default()
    }
}

/// Open the write of a run. A dry run answers a request that may stop at any time, so it
/// stops waiting for the writer lock once it is cancelled.
fn begin_run<'s>(
    store: &'s Store,
    opts: &ReasonOptions,
) -> sparkles_core::Result<sparkles_core::store::WriteTxn<'s>> {
    let kind = sparkles_core::commit::CommitKind::Reason;
    let write = reason_write_options(opts);
    if opts.dry_run {
        store.try_write_with(kind, write)
    } else {
        store.write_admitted(kind, write)
    }
}

/// Resolve the input graphs of a run in `snap`, stopping when the run does. A dry run
/// also keeps the resolution within its memory limit. An ordinary run's limit covers its
/// derivation alone (see [`ReasonOptions::max_memory`]).
fn resolve_inputs(
    snap: &sparkles_core::store::Snapshot,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
) -> anyhow::Result<(Resolved, Held)> {
    let check = || check_run_controls(opts);
    if opts.dry_run {
        inputs::resolve_run(snap, &opts.inputs, budget, &check)
    } else {
        inputs::resolve_run(snap, &opts.inputs, &Budget::unlimited(), &check)
    }
}

/// Take the writer lock, with the input graphs resolved in the state it locks, and the
/// changes since `inc.since` up to that state.
///
/// The commit diff takes the writer lock itself, so the changes are read before. A commit
/// that lands in between makes them stale. A closure kept in memory then gives the
/// changes from its deltas, under the lock; otherwise the lock is released and they are
/// read again, up to three times. The changes are those of the input graphs that the
/// state before the lock resolves; when the locked state resolves others, the run is a
/// full one.
fn lock_with_changes<'s>(
    store: &'s Store,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
    prior_state: Option<&contract::DerivationStateId>,
    laps: &mut Laps,
) -> anyhow::Result<LockedChanges<'s>> {
    let locked = || -> anyhow::Result<_> {
        let txn = begin_run(store, opts)?;
        let (r, memory) = resolve_inputs(txn.base(), opts, budget)?;
        Ok((txn, r, memory))
    };
    let Some(since) = inc.since else {
        let (txn, r, memory) = locked()?;
        laps.lap("lock");
        return Ok((txn, None, r, None, memory));
    };
    for _ in 0..3 {
        let live = store.snapshot();
        let (live_inputs, _live_memory) = resolve_inputs(&live, opts, budget)?;
        let graphs = live_inputs.graph_set();
        let raw = maintain::changes(
            store,
            since,
            &live,
            inc.cache,
            &graphs,
            budget,
            opts.cancel.as_ref(),
        )?;
        let touches = prior_state
            .and_then(|prev| contract::evaluate_footprint_intersection(store, prev, &live));
        laps.lap("changes");
        let (txn, r, memory) = locked()?;
        laps.lap("lock");
        let (raw, touches) = if r.graph_set() != graphs {
            (
                Err("the input graphs changed while the changes were read".into()),
                None,
            )
        } else if txn.base().commit == live.commit
            && Arc::ptr_eq(&txn.base().generation, &live.generation)
        {
            (raw, touches)
        } else if let Some(raw) = maintain::kept_changes(
            store,
            since,
            txn.base(),
            inc.cache,
            &graphs,
            budget,
            opts.cancel.as_ref(),
        )? {
            (raw, None)
        } else {
            continue;
        };
        return Ok((txn, Some(raw), r, touches, memory));
    }
    let (txn, r, memory) = locked()?;
    laps.lap("lock");
    Ok((
        txn,
        Some(Err(
            "commits kept arriving while the changes were read".into()
        )),
        r,
        None,
        memory,
    ))
}

/// The closure a run ends with, for the next incremental run.
enum ClosureState {
    /// an incremental run's
    Ready(incremental::Closure),
    /// a full run's derived facts over the input graphs
    Derived(Derivation),
    /// terms only, after releasing a full derivation's graph that will not be cached
    TermsOnly(Terms),
    /// what a `shacl-af` run keeps for the next one, with the run's terms
    ShaclAf(Box<maintain::ShaclState>, Terms),
}

impl ClosureState {
    fn terms(&self) -> &Terms {
        match self {
            ClosureState::Ready(c) => &c.terms,
            ClosureState::Derived(d) => &d.terms,
            ClosureState::TermsOnly(t) | ClosureState::ShaclAf(_, t) => t,
        }
    }

    /// The closure in memory, when a cache would keep it.
    fn for_cache(
        self,
        cache: &Cache,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Option<incremental::Closure> {
        let limit = cache.limit();
        match self {
            ClosureState::Ready(c) if c.graph.live() <= limit => Some(c),
            ClosureState::Ready(_) => None,
            ClosureState::Derived(d) if d.closure_len() <= limit => d
                .into_closure_bounded(limit, cancel)
                .map_err(|e| tracing::warn!("keeping the closure for incremental runs: {e:#}"))
                .ok()
                .flatten(),
            ClosureState::Derived(_) | ClosureState::TermsOnly(_) | ClosureState::ShaclAf(..) => {
                None
            }
        }
    }
}

/// Release a full derivation's in-memory graph before commit when no incremental cache
/// is configured, keeping `Terms` for metadata persistence (`maintain::save`).
fn maybe_release_derived_graph(closure: &mut Option<ClosureState>, cache: Option<&Cache>) -> bool {
    if cache.is_some() || !matches!(closure.as_ref(), Some(ClosureState::Derived(_))) {
        return false;
    }
    if let Some(ClosureState::Derived(d)) = closure.take() {
        let Derivation {
            graph,
            terms,
            defaults,
            warnings,
            budget,
            ..
        } = d;
        drop(graph);
        drop(defaults);
        drop(warnings);
        drop(budget);
        *closure = Some(ClosureState::TermsOnly(terms));
        return true;
    }
    false
}

/// The bound of witnesses a run keeps, checked: none for an entailment analysis.
fn wanted_witnesses(opts: &ReasonOptions) -> anyhow::Result<Option<usize>> {
    match opts.witnesses {
        Some(max) if opts.analysis.is_none() => {
            witness::Witnesses::check_max(max)?;
            Ok(Some(max))
        }
        _ => Ok(None),
    }
}

/// The limits of the witness passes of a run.
fn witness_limits(budget: &Arc<Budget>, opts: &ReasonOptions) -> engine::Limits {
    engine::Limits {
        max_iterations: opts.max_iterations,
        max_inferred: opts.max_inferred,
        cancel: opts.cancel.clone(),
        deadline: None,
        progress: None,
        budget: budget.clone(),
        closures: false,
        magic: None,
        sampled_planning: false,
        relations: crate::engine::RelationRows::Bounded,
        chase_mode: opts.chase_mode,
    }
}

/// Build the witnesses of a closure.
fn build_witnesses(
    c: &mut incremental::Closure,
    profile: &Profile,
    extras: &Extras,
    max: usize,
    budget: &Arc<Budget>,
    opts: &ReasonOptions,
) -> anyhow::Result<witness::Witnesses> {
    let mut rules = profile_rules(profile, extras)?;
    let _swrl = if *profile == Profile::OwlRl
        && let Some(base) = c.graph.base()
    {
        let (additional, held) =
            swrl::read_rules(base, &c.terms, budget, &|| check_run_controls(opts))?;
        rules.extend(additional);
        Some(held)
    } else {
        None
    };
    let mut warnings = WorkingWarnings::new(budget);
    let compiled = RunRules::for_update(&rules, &c.terms, &mut warnings, opts.stratified_negation)?;
    witness::Witnesses::build(c, &compiled, max, &witness_limits(budget, opts))
}

/// RAII guard that restores a taken in-memory cache entry on any pre-commit abort,
/// refusal, or error, and is disarmed only after `commit_with_snapshot()` succeeds.
struct CacheRestoreGuard<'a> {
    cache: Option<&'a Cache>,
    receipt: Option<maintain::PriorCacheReceipt>,
    /// the kept `shacl-af` state a strict run left unchanged while it maintained a copy
    shacl: Option<maintain::TakenShacl>,
}

impl<'a> CacheRestoreGuard<'a> {
    fn new(cache: Option<&'a Cache>) -> Self {
        Self {
            cache,
            receipt: None,
            shacl: None,
        }
    }

    /// The run committed: the prior state is not restored, and its charges are released
    /// before the run keeps its own.
    fn disarm(&mut self) {
        self.receipt = None;
        self.shacl = None;
    }
}

impl Drop for CacheRestoreGuard<'_> {
    fn drop(&mut self) {
        if let Some(r) = self.receipt.take() {
            maintain::restore_prior(self.cache, r);
        }
        if let Some(t) = self.shacl.take() {
            maintain::restore_shacl(self.cache, t);
        }
    }
}

/// A run's result before its commit.
struct Done {
    /// the groups of a `shacl-af` run
    rule_groups: Vec<shacl_af::RuleGroup>,
    /// the closure, for the next incremental run
    closure: Option<ClosureState>,
    /// the witnesses of the closure's facts, when the run keeps them
    witnesses: Option<witness::Witnesses>,
    /// the run's memory, whose peak the report gives
    budget: Arc<Budget>,
    base_scans: u64,
    threads: usize,
    generalized: FxHashSet<[u64; 3]>,
    /// budget guard for `generalized`
    generalized_held: Held,
    /// the saved generalized facts the run started from, and its changes to them
    generalized_saved: Option<(Arc<maintain::SavedMeta>, maintain::GeneralizedChanges)>,
    written: Written,
    rules: usize,
    iterations: usize,
    warnings: WorkingWarnings,
    /// Pre-admitted final report warnings (`resolved.warnings` + `warnings`) when already
    /// admitted inside the incremental pass before mutating `txn`.
    final_warnings: Option<WorkingWarnings>,
    method: Method,
    fallback: Option<String>,
    changes: Option<Changes>,
}

/// What a run wrote to the inferred graph.
#[derive(Default)]
pub(crate) struct Written {
    added: u64,
    removed: u64,
    /// triples in the inferred graph after the run
    inferred: u64,
    /// derived triples that are not valid RDF, not written
    generalized: u64,
    /// local ids the run stored, with their store ids
    stored: FxHashMap<u64, Id>,
    /// the change written, when the run reports it ([`ReasonOptions::inferred_change`]),
    /// with its charge
    change: Option<(InferredChange, Held)>,
    /// decoded signed triple deltas for an incremental write, captured for pre-commit
    /// parity and post-commit generation-change Z-set translation, with its charge
    change_triples: Option<(Vec<(Triple, i64)>, Held)>,
    /// budget guard keeping bulk-staged quads or sorted runs charged until
    /// `txn.commit_with_snapshot()` finishes
    staging_held: Option<Held>,
}

/// Captured spooling metrics for deterministic unit tests of [`write_full_admitted`].
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct TestWriteFullSpoolStats {
    pub(crate) spilled: bool,
    pub(crate) run_count: usize,
    pub(crate) max_block_rows: usize,
    pub(crate) codec_working_set_bytes: usize,
    pub(crate) replay_working_set_bytes: usize,
    pub(crate) staging_held_bytes: usize,
    pub(crate) staged_bulk_runs: bool,
    pub(crate) disk_bytes: u64,
    pub(crate) peak_disk_bytes: u64,
    pub(crate) temp_dir_path: Option<std::path::PathBuf>,
    pub(crate) replace_path: Option<GraphReplacePath>,
}

/// Fault modes for post-translation published Z-set ID validation tests.
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestPostTranslationZSetFault {
    /// Corrupt the first emitted Z-set entry's subject ID after publication so validation
    /// detects a mismatch.
    CorruptId,
    /// Inject a simulated storage probe error during post-publication validation.
    StorageError,
}

thread_local! {
    #[cfg(any(test, feature = "failpoints"))]
    static TEST_POST_COMMIT_HOOK: std::cell::RefCell<Option<Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
    #[cfg(any(test, feature = "failpoints"))]
    static TEST_POST_TRANSLATION_ZSET_FAULT: std::cell::Cell<Option<TestPostTranslationZSetFault>> =
        const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static TEST_WRITE_FULL_RUN_OPTIONS: std::cell::RefCell<Option<QuadRunOptions>> =
        const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static TEST_WRITE_FULL_SPOOL_STATS: std::cell::RefCell<Option<TestWriteFullSpoolStats>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn test_set_write_full_run_options(opts: Option<QuadRunOptions>) {
    TEST_WRITE_FULL_RUN_OPTIONS.with(|slot| {
        *slot.borrow_mut() = opts;
    });
}

#[cfg(test)]
pub(crate) fn test_take_write_full_spool_stats() -> Option<TestWriteFullSpoolStats> {
    TEST_WRITE_FULL_SPOOL_STATS.with(|slot| slot.borrow_mut().take())
}

/// Install a thread-local callback invoked immediately after `commit_with_snapshot()` and
/// before post-commit epoch capture. For deterministic concurrency tests.
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub fn test_set_post_commit_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    TEST_POST_COMMIT_HOOK.with(|slot| {
        *slot.borrow_mut() = hook;
    });
}

/// Install a thread-local post-translation Z-set validation fault. For tests.
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub fn test_set_post_translation_zset_fault(fault: Option<TestPostTranslationZSetFault>) {
    TEST_POST_TRANSLATION_ZSET_FAULT.with(|slot| slot.set(fault));
}

/// A change of [`INFERRED_GRAPH`]: triples with weights `+1` and `-1`.
type InferredChange = Vec<([Id; 3], i64)>;

/// Result of [`finish`], pinning the exact committed epoch and pre-commit parity report.
struct FinishOutcome {
    report: ReasonReport,
    committed_epoch: contract::DerivationEpoch,
    parity: Option<contract::ParityReport>,
    zset_unavailable_reason: Option<String>,
}

/// Decode a single store/transaction term without copying delta-vocabulary keys into a
/// temporary `Vec<u8>` and with base-vocabulary reconstruction scratch charged to
/// `decode_scratch` (already pre-admitted in [`prepare_changes`]).
fn decode_txn_term(
    decode_snap: &Snapshot,
    id: Id,
    decode_scratch: &mut Held,
) -> anyhow::Result<Option<Term>> {
    match id.tag() {
        Tag::Vocab => {
            let scratch = std::cell::RefCell::new(decode_scratch);
            decode_snap.generation.vocab.get_with_controlled_capacity(
                decode_snap.generation.vocab.rank_or_end(id),
                |old, new| -> anyhow::Result<()> {
                    let need = old.saturating_add(new);
                    let mut held = scratch.borrow_mut();
                    let cur = held.bytes();
                    if need > cur {
                        held.try_grow(need - cur)?;
                    }
                    Ok(())
                },
                |capacity| -> anyhow::Result<()> {
                    let mut held = scratch.borrow_mut();
                    let cur = held.bytes();
                    if capacity > cur {
                        held.try_grow(capacity - cur)?;
                    }
                    Ok(())
                },
                |key| Ok(sparkles_core::id::key_to_term(key)),
            )
        }
        Tag::Delta => Ok(decode_snap
            .generation
            .dvocab
            .with(|vocab| vocab.get(id.payload()).map(sparkles_core::id::key_to_term))),
        Tag::Undef | Tag::Special | Tag::Local => Ok(None),
        _ => Ok(decode_snap.term(id)),
    }
}

/// Decode a triple of store/transaction IDs using borrowed delta keys and pre-admitted
/// base-vocabulary reconstruction scratch.
fn decode_txn_triple(
    decode_snap: &Snapshot,
    ids: [Id; 3],
    decode_scratch: &mut Held,
) -> anyhow::Result<Triple> {
    let s = decode_txn_term(decode_snap, ids[0], decode_scratch)?.ok_or_else(|| {
        anyhow::anyhow!("staged subject id {:?} missing from transaction", ids[0])
    })?;
    let p = decode_txn_term(decode_snap, ids[1], decode_scratch)?.ok_or_else(|| {
        anyhow::anyhow!("staged predicate id {:?} missing from transaction", ids[1])
    })?;
    let o = decode_txn_term(decode_snap, ids[2], decode_scratch)?
        .ok_or_else(|| anyhow::anyhow!("staged object id {:?} missing from transaction", ids[2]))?;
    let s = match s {
        Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
        other => anyhow::bail!("staged triple has non-subject term {other}"),
    };
    let Term::NamedNode(p) = p else {
        anyhow::bail!("staged triple has non-IRI predicate {p}");
    };
    Ok(Triple::new(s, p, o))
}

struct RouteMeta {
    requested_profile: String,
    resolved_profile: String,
    router_version: Option<u32>,
    route_reasons: Vec<String>,
    source_commit: u64,
    program_digest: String,
    outside_rl_axioms: Option<usize>,
    previous_profile: Option<String>,
}

impl RouteMeta {
    fn of(
        request: &ProfileRequest,
        profile: &Profile,
        extras: &Extras,
        inputs: &Inputs,
        source_commit: u64,
        decision: Option<&RouteDecision>,
        prior_state: Option<&contract::DerivationStateId>,
    ) -> Self {
        let resolved_profile = match profile {
            Profile::ShaclAf(c) => c.text(),
            _ => profile.name().to_string(),
        };
        let previous_profile = prior_state
            .map(|s| s.program.profile.clone())
            // ProgramIdentity keeps the bare profile family. The digest covers its options.
            .filter(|prev| prev != profile.name());
        let (requested_profile, router_version, route_reasons, outside_rl_axioms) = match decision {
            Some(d) => (
                d.requested_profile.clone(),
                Some(d.router_version),
                d.route_reasons.clone(),
                (d.coverage.outside_rl_axioms > 0).then_some(d.coverage.outside_rl_axioms),
            ),
            None => (request.persisted_name(), None, Vec::new(), None),
        };
        RouteMeta {
            requested_profile,
            resolved_profile,
            router_version,
            route_reasons,
            source_commit,
            program_digest: router::effective_program_digest(profile, extras, inputs),
            outside_rl_axioms,
            previous_profile,
        }
    }

    fn apply(&self, report: &mut ReasonReport) {
        report.profile.clone_from(&self.resolved_profile);
        report.requested_profile = Some(self.requested_profile.clone());
        report.resolved_profile = Some(self.resolved_profile.clone());
        report.router_version = self.router_version;
        report.route_reasons = self.route_reasons.clone();
        report.source_commit = Some(self.source_commit);
        report.program_digest = Some(self.program_digest.clone());
        report.outside_rl_axioms = self.outside_rl_axioms;
        report.previous_profile = self.previous_profile.clone();
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    exec: &pool::Exec,
    store: &Store,
    txn: sparkles_core::store::WriteTxn<'_>,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    digest: u64,
    resolved: &Resolved,
    inc: Incremental<'_>,
    opts: &ReasonOptions,
    controls: &contract::ContractControls,
    t0: Instant,
    mut done: Done,
    mut laps: Laps,
    cache_guard: Option<&mut CacheRestoreGuard<'_>>,
    prepare: impl FnOnce(&Resolved, &[String], &mut PreparationMemory<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<FinishOutcome> {
    let mut txn = txn;
    let mut preparation = PreparationMemory::new(&done.budget);
    let checked = (|| -> anyhow::Result<(WorkingWarnings, Option<contract::ParityReport>)> {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            anyhow::bail!("reasoning cancelled");
        }
        // a run that went over its limit fails before its commit, also when its charges
        // are back under it now
        done.budget.check_peak()?;
        if let Some(context) = &opts.analysis {
            if store.is_persistent() {
                anyhow::bail!("analysis witnesses cannot be persisted");
            }
            if let Some(closure) = &done.closure
                && !matches!(closure, ClosureState::ShaclAf(..))
            {
                context.capture_typings(closure.terms(), &done.generalized)?;
            } else {
                anyhow::bail!("analysis closure was unavailable before diagnostics capture");
            }
        }
        // Required report storage must be admitted while the transaction can still
        // roll back. Keep the complete warning owner alive through commit/transfer.
        let warnings = match done.final_warnings.take() {
            Some(pre_admitted) => {
                done.budget.check_peak()?;
                pre_admitted
            }
            None => {
                let mut warnings =
                    WorkingWarnings::try_clone_from(&resolved.warnings, &done.budget)?;
                warnings.extend_borrowed(done.warnings.as_slice())?;
                done.budget.check_peak()?;
                warnings
            }
        };
        done.warnings = WorkingWarnings::new(&done.budget);

        // Atomic pre-commit parity verification: runs while holding the writer lock
        // against the exact locked `snap` and the independently read staged `txn` graph
        // (including buffered bulk quads), so any mismatch, reference budget error, or
        // observer error aborts before `txn.commit_with_snapshot()`.
        let parity = if let Some(parity_cfg) = &controls.parity
            && parity_cfg.mode == contract::ParityMode::CompareAgainstBoundedFull
        {
            let report = contract::verify_precommit_parity(
                exec,
                store,
                &txn,
                snap,
                profile,
                extras,
                &opts.inputs,
                opts.stratified_negation,
                done.written.inferred,
                done.method,
                done.written
                    .change_triples
                    .as_ref()
                    .map(|(v, _)| v.as_slice()),
                done.written.change.as_ref().map(|(c, _)| c.as_slice()),
                parity_cfg,
            )?;
            if let Some(hook) = &parity_cfg.hook {
                hook(&report)?;
            }
            if parity_cfg.fail_on_mismatch && !report.passed {
                return Err(contract::ParityViolation {
                    report: Box::new(report),
                }
                .into());
            }
            Some(report)
        } else {
            None
        };
        prepare(resolved, warnings.as_slice(), &mut preparation)?;
        // Release the in-memory derivation graph before commit (which may rebuild the
        // storage index generation) when witnesses, analysis, pre-commit parity, and
        // incremental closure caching are all inactive.
        if done.witnesses.is_none()
            && opts.analysis.is_none()
            && parity.is_none()
            && controls
                .parity
                .as_ref()
                .is_none_or(|p| p.mode != contract::ParityMode::CompareAgainstBoundedFull)
            && maybe_release_derived_graph(&mut done.closure, inc.cache)
        {
            // `done.written.stored` is only consumed when retaining the closure in `inc.cache`.
            done.written.stored = FxHashMap::default();
        }
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            anyhow::bail!("reasoning cancelled");
        }
        Ok((warnings, parity))
    })();
    let (warnings, parity) = match checked {
        Ok(ok) => ok,
        Err(e) => {
            // Roll back any terms interned during the uncommitted run so failed runs
            // never leave orphan IRIs or blank-node ids in the delta vocabulary.
            if (opts.storage == Storage::Layer
                || !done.rule_groups.is_empty()
                || done.method == Method::Full)
                && let Err(r) = txn.discard_terms()
            {
                tracing::error!("a failed reasoning run could not remove its terms: {r}");
            }
            return Err(e);
        }
    };
    laps.lap("checks");
    // Identical inferred RDF need not advance the commit. Reserve writer
    // order before releasing the lock, but retire proofs only on success.
    let order = txn.reserve_proof_publication();
    let (receipt, committed_snap) = txn.commit_with_snapshot()?;
    #[cfg(any(test, feature = "failpoints"))]
    if let Some(hook) = TEST_POST_COMMIT_HOOK.with(|slot| slot.borrow().clone()) {
        hook();
    }
    let (registration, cache, closure) = match order.publish(&committed_snap) {
        PublicationResult::Current(registration) => (registration, inc.cache, done.closure),
        // Do not save, replace or clear the newer writer's closure.
        PublicationResult::Superseded => (None, None, None),
    };
    drop(done.written.staging_held.take());
    if let Some(guard) = cache_guard {
        guard.disarm();
    }
    laps.lap("commit");
    let committed_epoch = contract::DerivationEpoch::from_store(store, &committed_snap);
    // If a bulk insert rebuilt the storage generation on commit, translate emitted Z-set
    // IDs into the new generation (or report unavailability if removed terms disappeared).
    let mut zset_unavailable_reason: Option<String> = None;
    let mut inferred_change = if let Some((orig, _held)) = done.written.change {
        if committed_snap.generation.uid == snap.generation.uid {
            Some(orig)
        } else if let Some((change_triples, _)) = &done.written.change_triples {
            let mut translated = Vec::with_capacity(change_triples.len());
            let mut ok = true;
            for (t, w) in change_triples {
                let s_term: Term = t.subject.clone().into();
                let p_term: Term = t.predicate.clone().into();
                if let (Some(s), Some(p), Some(o)) = (
                    committed_snap.lookup_term(&s_term),
                    committed_snap.lookup_term(&p_term),
                    committed_snap.lookup_term(&t.object),
                ) {
                    translated.push(([s, p, o], *w));
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                Some(translated)
            } else {
                zset_unavailable_reason = Some(
                    "storage generation rebuilt during commit; one or more removed terms are absent from the new generation vocabulary".into(),
                );
                None
            }
        } else {
            zset_unavailable_reason = Some(
                "storage generation rebuilt during commit; pre-commit IDs could not be translated"
                    .into(),
            );
            None
        }
    } else {
        None
    };

    // Validate emitted Z-set IDs directly against the published generation `committed_snap`.
    // The graph is already durably committed, so any post-publication ID mismatch or probe
    // error MUST withhold the offending Z-set with an explicit `zset_unavailable_reason`
    // and preserve the committed outcome rather than turning a durable commit into an
    // apparent atomic refusal.
    if let Some(parity_cfg) = &controls.parity
        && parity_cfg.mode == contract::ParityMode::CompareAgainstBoundedFull
        && parity_cfg.verify_zset
        && let Some(zset) = inferred_change.take()
    {
        #[cfg(any(test, feature = "failpoints"))]
        let fault = TEST_POST_TRANSLATION_ZSET_FAULT.with(|slot| slot.get());
        #[cfg(any(test, feature = "failpoints"))]
        let zset = {
            let mut zset = zset;
            if matches!(fault, Some(TestPostTranslationZSetFault::CorruptId))
                && let Some((ids, _)) = zset.first_mut()
            {
                ids[0] = Id::UNDEF;
            }
            zset
        };
        let validation = match &done.written.change_triples {
            #[cfg(any(test, feature = "failpoints"))]
            _ if matches!(fault, Some(TestPostTranslationZSetFault::StorageError)) => Err(
                anyhow::anyhow!("injected post-publication membership probe storage error"),
            ),
            Some((change_triples, _)) => {
                let post_budget = Budget::new(parity_cfg.limits.max_memory_bytes);
                contract::validate_emitted_zset_in_snapshot_budgeted(
                    &committed_snap,
                    &zset,
                    change_triples,
                    Some(&post_budget),
                )
            }
            None => Ok(None),
        };
        match validation {
            Ok(None) => {
                inferred_change = Some(zset);
            }
            Ok(Some(err_msg)) => {
                zset_unavailable_reason = Some(format!(
                    "post-publication emitted Z-set ID validation failed: {err_msg}"
                ));
            }
            Err(err) => {
                zset_unavailable_reason = Some(format!(
                    "post-publication emitted Z-set ID validation errored: {err:#}"
                ));
            }
        }
    }

    let graphs = resolved.graph_set();
    let mut kept = false;
    let witness_report = done.witnesses.as_ref().map(|w| w.report.clone());
    if let Some(ClosureState::ShaclAf(state, _)) = closure {
        kept = maintain::keep_shacl(
            store,
            cache,
            &receipt,
            snap,
            &committed_snap,
            digest,
            &graphs,
            *state,
        );
        laps.lap("keep");
    } else if let Some(state) = closure {
        let saved = if opts.storage == Storage::Layer {
            // Graph reconstruction must never mistake an absent cache for an empty closure.
            maintain::remove_saved(store);
            None
        } else {
            maintain::save(
                store,
                &receipt,
                digest,
                &graphs,
                state.terms(),
                &done.generalized,
                done.generalized_saved
                    .as_ref()
                    .map(|(m, c)| (m.as_ref(), c)),
            )
            .unwrap_or_else(|e| {
                tracing::warn!("saving the closure state for incremental runs: {e:#}");
                None
            })
        };
        laps.lap("save");
        // keeping the closure after the commit is charged strictly: a closure that does
        // not fit is not kept, and the run still succeeds
        if let Some(cache) = cache
            && (opts.storage == Storage::Layer
                || done
                    .written
                    .inferred
                    .saturating_add(done.written.generalized)
                    <= cache.limit() as u64)
            && let Some(closure) = state.for_cache(cache, opts.cancel.as_ref())
        {
            match maintain::keep(
                store,
                registration,
                Some(cache),
                &receipt,
                snap,
                &committed_snap,
                digest,
                &graphs,
                closure,
                done.witnesses,
                done.generalized,
                &mut done.generalized_held,
                &done.written.stored,
                saved,
            ) {
                Ok(k) => kept = k,
                Err(e) => tracing::warn!("keeping the closure for incremental runs: {e:#}"),
            }
        }
    }
    if !kept && let Some(c) = cache {
        c.clear();
    }
    laps.lap("keep");
    let report = ReasonReport {
        profile: profile.name().to_string(),
        rules: done.rules,
        iterations: done.iterations,
        inferred: done.written.inferred,
        millis: t0.elapsed().as_millis() as u64,
        warnings: warnings.into_legacy_report(),
        receipt: Some(receipt),
        method: done.method,
        fallback: done.fallback,
        changes: done.changes,
        inferred_added: done.written.added,
        inferred_removed: done.written.removed,
        inferred_change,
        inputs: Some(resolved.clone()),
        peak_bytes: done.budget.peak() as u64,
        base_scans: done.base_scans,
        threads: done.threads,
        witnesses: witness_report,
        max_rounds: match profile {
            Profile::ShaclAf(c) => Some(c.max_rounds),
            _ => None,
        },
        rule_groups: done.rule_groups,
        ..Default::default()
    };
    tracing::info!(
        profile = %report.profile,
        method = report.method.as_str(),
        rules = report.rules,
        iterations = report.iterations,
        inferred = report.inferred,
        added = report.inferred_added,
        removed = report.inferred_removed,
        millis = report.millis,
        "materialized inferences"
    );
    tracing::trace!(
        target: "sparkles_reasoner::timing",
        method = report.method.as_str(),
        micros = t0.elapsed().as_micros() as u64,
        phases = %laps,
        "run phases"
    );
    Ok(FinishOutcome {
        report,
        committed_epoch,
        parity,
        zset_unavailable_reason,
    })
}

/// Map a derived triple's local ids to store ids, interning the terms.
fn store_ids(
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    terms: &Terms,
    stored: &mut FxHashMap<u64, Id>,
    t: &[u64; 3],
) -> anyhow::Result<[Id; 3]> {
    let mut ids = [Id::UNDEF; 3];
    for (i, &x) in t.iter().enumerate() {
        ids[i] = if Id(x).tag() == Tag::Local {
            match stored.get(&x) {
                Some(&id) => id,
                None => {
                    let id = if let Some(k) = terms.local_key(x) {
                        txn.intern_key(k)?
                    } else {
                        match terms.local(x) {
                            Some(LocalTerm::Key(k)) => txn.intern_key(&k)?,
                            Some(
                                LocalTerm::BNode
                                | LocalTerm::KeyedBNode(_)
                                | LocalTerm::RuleBNode(_),
                            ) => txn.new_bnode(),
                            Some(LocalTerm::Tail(_)) => {
                                anyhow::bail!("a relation tail {x:#x} reached the store")
                            }
                            None => anyhow::bail!("dangling local term id {x:#x}"),
                        }
                    };
                    stored.insert(x, id);
                    id
                }
            }
        } else {
            Id(x)
        };
    }
    Ok(ids)
}

/// Peak heap bytes needed to accumulate up to `upper` quads purely in memory (including
/// transient reallocation doubling before [`SortedQuadSpooler::finish`]).
fn in_memory_peak_quad_bytes(upper: u128) -> usize {
    const QUAD_BYTES: usize = size_of::<[Id; 4]>();
    let Ok(u) = usize::try_from(upper) else {
        return usize::MAX;
    };
    let in_mem_cap = u.saturating_add(1);
    if in_mem_cap <= 1024 {
        in_mem_cap.saturating_mul(QUAD_BYTES)
    } else {
        // Largest power of two strictly less than `in_mem_cap` (at least 1024), matching
        // `buf_cap`'s doubling steps prior to reaching `in_mem_cap`.
        let prev_pow2 = 1usize << (usize::BITS - 1 - (in_mem_cap - 1).leading_zeros());
        prev_pow2
            .max(1024)
            .saturating_add(in_mem_cap)
            .saturating_mul(QUAD_BYTES)
    }
}

/// Compute bounded [`QuadRunOptions`] for [`write_full_admitted`] from the remaining budget,
/// accounting for the full spill, compaction, and replay codec working set.
///
/// Returns `(options, is_fixed)` where `is_fixed` is `true` only when a test override
/// explicitly pinned the spooler options.
fn write_full_run_options(budget: &Budget, exact_upper: Option<u128>) -> (QuadRunOptions, bool) {
    #[cfg(test)]
    if let Some(overridden) = TEST_WRITE_FULL_RUN_OPTIONS.with(|slot| slot.borrow().clone()) {
        return (overridden, true);
    }
    const QUAD_BYTES: usize = size_of::<[Id; 4]>();

    // Parent-only budget (`memory_parent` set, `max_memory` unset): `budget.available()`
    // is effectively `usize::MAX`, so we cannot size against a local ceiling ahead of
    // time. Keep small graphs purely in memory and dynamically flush/cap/step down codec
    // parameters if the parent refuses buffer growth or spill admission.
    if budget.local_limit().is_none() && budget.has_parent() {
        let mut max_run_quads = DEFAULT_MAX_RUN_QUADS;
        if let Some(upper) = exact_upper
            && let Ok(u) = usize::try_from(upper)
        {
            max_run_quads = max_run_quads.min(u.saturating_add(1)).max(1);
        }
        return (
            QuadRunOptions {
                max_run_quads,
                max_block_rows: DEFAULT_MAX_BLOCK_ROWS,
                max_merge_fan_in: DEFAULT_MAX_MERGE_FAN_IN,
                merge_io_buf_bytes: DEFAULT_MERGE_IO_BUF_BYTES,
                max_disk_bytes: None,
                temp_dir: None,
            },
            false,
        );
    }

    let avail = budget.available();

    // If the entire output fits purely in memory without spilling (including transient
    // doubling during `Vec::reserve_exact`), avoid sizing down to spill needlessly.
    if let Some(upper) = exact_upper
        && let Ok(u) = usize::try_from(upper)
    {
        let in_mem_cap = u.saturating_add(1);
        let peak_in_mem = in_memory_peak_quad_bytes(upper);
        if in_mem_cap <= DEFAULT_MAX_RUN_QUADS && peak_in_mem <= avail {
            return (
                QuadRunOptions {
                    max_run_quads: in_mem_cap.max(1),
                    max_block_rows: DEFAULT_MAX_BLOCK_ROWS,
                    max_merge_fan_in: DEFAULT_MAX_MERGE_FAN_IN,
                    merge_io_buf_bytes: DEFAULT_MERGE_IO_BUF_BYTES,
                    max_disk_bytes: None,
                    temp_dir: None,
                },
                false,
            );
        }
    }

    // Reserve at most half of `avail` for the full compaction/spill/replay codec working
    // set so the remaining budget covers the in-memory sort buffer alongside it.
    let codec_target = avail / 2;
    let mut max_merge_fan_in = 2usize;
    let mut merge_io_buf_bytes = DEFAULT_MERGE_IO_BUF_BYTES;
    let mut max_block_rows = DEFAULT_MAX_BLOCK_ROWS;

    if compaction_working_set_bytes(DEFAULT_MAX_BLOCK_ROWS, 2, DEFAULT_MERGE_IO_BUF_BYTES)
        <= codec_target
    {
        let mut fan = 2usize;
        while fan < DEFAULT_MAX_MERGE_FAN_IN {
            let next = fan + 1;
            if compaction_working_set_bytes(
                DEFAULT_MAX_BLOCK_ROWS,
                next,
                DEFAULT_MERGE_IO_BUF_BYTES,
            ) <= codec_target
            {
                fan = next;
            } else {
                break;
            }
        }
        max_merge_fan_in = fan;
    } else {
        // Shrink I/O buffer size and block row bound so the full codec working set fits
        // inside `codec_target` (or falls back to the minimum legal configuration, which
        // `try_grow` will cleanly refuse if `avail` cannot cover even the minimum).
        merge_io_buf_bytes = (avail / 64).clamp(4096, DEFAULT_MERGE_IO_BUF_BYTES);
        let fit_block_rows = |io_buf: usize| -> usize {
            if compaction_working_set_bytes(1, 2, io_buf) > codec_target {
                return 1;
            }
            let mut lo = 1usize;
            let mut hi = DEFAULT_MAX_BLOCK_ROWS;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if compaction_working_set_bytes(mid, 2, io_buf) <= codec_target {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        max_block_rows = fit_block_rows(merge_io_buf_bytes);
        if compaction_working_set_bytes(max_block_rows, 2, merge_io_buf_bytes) > codec_target
            && merge_io_buf_bytes > 4096
        {
            merge_io_buf_bytes = 4096;
            max_block_rows = fit_block_rows(merge_io_buf_bytes);
        }
    }

    let codec_ws =
        compaction_working_set_bytes(max_block_rows, max_merge_fan_in, merge_io_buf_bytes);
    let buf_budget = avail.saturating_sub(codec_ws);
    // Keep both `buf + codec_ws <= avail` and the `Vec` doubling peak `<= avail`.
    let max_buf_bytes = buf_budget
        .min(avail / 2)
        .min(DEFAULT_MAX_RUN_QUADS.saturating_mul(QUAD_BYTES));
    let mut max_run_quads = (max_buf_bytes / QUAD_BYTES).max(1);
    // Round down to a power of two above 1024 so buffer doubling finishes before the
    // final quad that triggers the first spill, avoiding transient overlap between
    // `old_buf_bytes` and `codec_ws`.
    if max_run_quads > 1024 && !max_run_quads.is_power_of_two() {
        max_run_quads = (max_run_quads.next_power_of_two() / 2).max(1024);
    }
    if let Some(upper) = exact_upper
        && let Ok(u) = usize::try_from(upper)
        && u.saturating_add(1) < max_run_quads
    {
        max_run_quads = u.saturating_add(1).max(1);
    }
    (
        QuadRunOptions {
            max_run_quads,
            max_block_rows,
            max_merge_fan_in,
            merge_io_buf_bytes,
            max_disk_bytes: None,
            temp_dir: None,
        },
        false,
    )
}

/// Admit the full spill/compaction/replay codec working set into `held` BEFORE the first
/// spill allocates any writer or decoder buffers.
///
/// When options are not pinned by a test override (such as under a parent-only memory
/// budget whose ceiling is discovered on refusal), progressively step down fan-in, I/O
/// buffer size, and block row bound before failing.
fn admit_spill_codec_working_set(
    held: &mut Held,
    spill_reserve: &mut Option<Held>,
    spooler: &mut SortedQuadSpooler,
    run_opts: &mut QuadRunOptions,
    max_run_quads: usize,
    run_opts_fixed: bool,
) -> Result<usize, budget::BudgetFailure> {
    let try_admit = |held: &mut Held,
                     spill_reserve: &mut Option<Held>,
                     ws: usize|
     -> Result<(), budget::BudgetFailure> {
        let pre = spill_reserve.as_ref().map_or(0, Held::bytes);
        if ws > pre {
            held.try_grow(ws - pre)?;
        }
        if let Some(mut reserve) = spill_reserve.take() {
            if pre > ws {
                reserve.shrink(pre - ws);
            }
            held.absorb(reserve);
        }
        Ok(())
    };
    let initial_ws = run_opts.codec_working_set_bytes();
    match try_admit(held, spill_reserve, initial_ws) {
        Ok(()) => {
            spooler
                .set_spill_params(
                    max_run_quads,
                    run_opts.max_block_rows,
                    run_opts.max_merge_fan_in,
                    run_opts.merge_io_buf_bytes,
                )
                .expect("spooler codec params only change before first spill");
            Ok(initial_ws)
        }
        Err(first_err) if run_opts_fixed => Err(first_err),
        Err(first_err) => {
            let mut last_err = first_err;
            // First try lowering fan-in while retaining block size and I/O buffers.
            for &fan_in in &[16usize, 8, 4, 2] {
                if fan_in >= run_opts.max_merge_fan_in {
                    continue;
                }
                let ws = compaction_working_set_bytes(
                    run_opts.max_block_rows,
                    fan_in,
                    run_opts.merge_io_buf_bytes,
                );
                match try_admit(held, spill_reserve, ws) {
                    Ok(()) => {
                        run_opts.max_merge_fan_in = fan_in;
                        spooler
                            .set_spill_params(
                                max_run_quads,
                                run_opts.max_block_rows,
                                run_opts.max_merge_fan_in,
                                run_opts.merge_io_buf_bytes,
                            )
                            .expect("spooler codec params only change before first spill");
                        return Ok(ws);
                    }
                    Err(e) => last_err = e,
                }
            }
            // Next try fan-in = 2 with smaller I/O buffers and block row bounds.
            let io_candidates = [run_opts.merge_io_buf_bytes.max(4096), 16 * 1024, 4096];
            for (idx, &io) in io_candidates.iter().enumerate() {
                if idx > 0 && io >= io_candidates[idx - 1] {
                    continue;
                }
                let mut block_rows = run_opts.max_block_rows.clamp(1, DEFAULT_MAX_BLOCK_ROWS);
                loop {
                    let ws = compaction_working_set_bytes(block_rows, 2, io);
                    match try_admit(held, spill_reserve, ws) {
                        Ok(()) => {
                            run_opts.max_merge_fan_in = 2;
                            run_opts.merge_io_buf_bytes = io;
                            run_opts.max_block_rows = block_rows;
                            spooler
                                .set_spill_params(
                                    max_run_quads,
                                    run_opts.max_block_rows,
                                    run_opts.max_merge_fan_in,
                                    run_opts.merge_io_buf_bytes,
                                )
                                .expect("spooler codec params only change before first spill");
                            return Ok(ws);
                        }
                        Err(e) => last_err = e,
                    }
                    if block_rows == 1 {
                        break;
                    }
                    block_rows = (block_rows / 2).max(1);
                }
            }
            Err(last_err)
        }
    }
}

/// Translate core storage errors from spooling or graph replacement into reasoner errors,
/// preserving the `"reasoning cancelled"` message expected by callers.
fn map_write_error(err: sparkles_core::Error) -> anyhow::Error {
    match err {
        sparkles_core::Error::Cancelled => anyhow::anyhow!("reasoning cancelled"),
        other => other.into(),
    }
}

/// Only the transaction thread can intern new terms. Workers prepare
/// store-native triples directly and keep local ids in first-use order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExportRow {
    Generalized([u64; 3]),
    Local([u64; 3]),
    Stored([Id; 3]),
}

impl ExportRow {
    fn prepare(t: [u64; 3], terms: &Terms) -> Self {
        if !terms.valid(&t) {
            Self::Generalized(t)
        } else {
            Self::valid(t)
        }
    }

    fn valid(t: [u64; 3]) -> Self {
        if t.iter().any(|&x| Id(x).tag() == Tag::Local) {
            Self::Local(t)
        } else {
            Self::Stored(t.map(Id))
        }
    }
}

fn export_rows(
    exec: Option<&pool::Exec>,
    d: &Derivation,
    cancel: Option<&AtomicBool>,
    mut emit: impl FnMut(ExportRow) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let graph = &d.graph;
    let terms = &d.terms;
    if let Some(components) = graph.components().filter(|c| !c.is_empty()) {
        equiv::stream_non_component_derived_ids(graph, cancel, |t| {
            emit(ExportRow::prepare(t, terms))?;
            Ok(true)
        })?;
        // Admission checked the predicate and both endpoints on ingress.
        // Every pair is valid RDF, including local terms that still need
        // interning in the transaction's original stream order.
        let (preds, _held) = components.try_admitted_predicates(graph.budget())?;
        for p in preds {
            let component = components.get(p).expect("admitted predicate");
            component.stream_derived_ids(graph.base(), graph.budget(), cancel, &mut |t| {
                emit(ExportRow::valid(t))?;
                Ok(true)
            })?;
        }
        return Ok(());
    }
    let Some(exec) = exec.filter(|_| {
        d.threads > 1 && graph.derived_len() >= 65536 && graph.equiv().is_none_or(|e| e.is_empty())
    }) else {
        d.stream_derived(cancel, |t| {
            emit(ExportRow::prepare(t, terms))?;
            Ok(true)
        })?;
        return Ok(());
    };
    // Bound the staging area independently of graph size. The spooler
    // remains the sole owner of the charged, spillable output buffer.
    const WINDOW: usize = 4096;
    let mut rows = [None; WINDOW];
    for start in (graph.offset()..graph.len()).step_by(WINDOW) {
        let n = WINDOW.min((graph.len() - start) as usize);
        exec.install(|| {
            use rayon::prelude::*;
            rows[..n]
                .par_iter_mut()
                .with_min_len(128)
                .enumerate()
                .try_for_each(|(i, row)| -> anyhow::Result<()> {
                    if i.is_multiple_of(128) && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        anyhow::bail!("reasoning cancelled");
                    }
                    let id = start + i as u32;
                    *row = graph
                        .alive(id)
                        .then(|| graph.triple(id))
                        .filter(|t| !ir::lower::is_key(t[1]))
                        .map(|t| ExportRow::prepare(t, terms));
                    Ok(())
                })
        })?;
        for &row in rows[..n].iter().flatten() {
            emit(row)?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn write_full(
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    d: &Derivation,
    opts: &ReasonOptions,
    generalized_out: Option<(&mut FxHashSet<[u64; 3]>, &mut Held)>,
) -> anyhow::Result<Written> {
    write_full_admitted(None, txn, snap, d, opts, generalized_out)
}

/// Replace the inferred graph with the valid derived triples of a full run using bounded
/// memory via [`SortedQuadSpooler`] and [`WriteTxn::replace_graph_runs`](sparkles_core::store::WriteTxn::replace_graph_runs).
fn write_full_admitted(
    exec: Option<&pool::Exec>,
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    d: &Derivation,
    opts: &ReasonOptions,
    generalized_out: Option<(&mut FxHashSet<[u64; 3]>, &mut Held)>,
) -> anyhow::Result<Written> {
    let res = write_full_inner(exec, txn, snap, d, opts, generalized_out);
    if res.is_err()
        && let Err(r) = txn.discard_terms()
    {
        tracing::error!("a failed full materialization could not remove its terms: {r}");
    }
    res
}

fn write_full_inner(
    exec: Option<&pool::Exec>,
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    d: &Derivation,
    opts: &ReasonOptions,
    mut generalized_out: Option<(&mut FxHashSet<[u64; 3]>, &mut Held)>,
) -> anyhow::Result<Written> {
    const QUAD_BYTES: usize = size_of::<[Id; 4]>();
    let mut w = Written::default();
    let compressed_non_empty =
        d.graph.equiv().is_some_and(|e| !e.is_empty()) || d.graph.has_active_components();
    let old_graph = snap.lookup_iri(INFERRED_GRAPH);

    let is_cancelled = || {
        opts.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    };
    let check_core_cancel = || -> sparkles_core::Result<()> {
        if is_cancelled() {
            Err(sparkles_core::Error::Cancelled)
        } else {
            Ok(())
        }
    };
    if is_cancelled() {
        anyhow::bail!("reasoning cancelled");
    }

    // Preflight exact derived counts for compressed graphs (`owl:sameAs` union-find or
    // compact symmetric+transitive equivalence components) so `max_inferred` rejects
    // immediately without spooling or interning `INFERRED_GRAPH`. Total output size need
    // not fit in RAM because `SortedQuadSpooler` spills sorted runs within `d.budget`.
    let exact_upper: Option<u128> = if compressed_non_empty {
        let counts = d.exact_derived_counts(opts.cancel.as_deref())?;
        if counts.raw > opts.max_inferred as u128 {
            return Err(InferredLimitExceeded {
                limit: opts.max_inferred,
                context: " (expanding compressed equivalence classes)".into(),
            }
            .into());
        }
        Some(counts.valid_rdf)
    } else {
        Some(d.graph.derived_len() as u128)
    };

    let (mut run_opts, run_opts_fixed) = write_full_run_options(&d.budget, exact_upper);
    let mut max_run_quads = run_opts.max_run_quads.max(1);

    let mut held = Held::new(&d.budget);
    // Under a parent-only budget (`memory_parent` set, `max_memory` unset), reserve the
    // minimum spill codec working set up front whenever the output might not fit purely in
    // memory within that same budget. That prevents an initial 1,024-quad (32 KiB) buffer
    // allocation from consuming a tight parent grant before spilling becomes necessary.
    let min_codec_ws = compaction_working_set_bytes(1, 2, 4096);
    let may_need_spill = exact_upper.is_none_or(|u| in_memory_peak_quad_bytes(u) > min_codec_ws);
    let mut spill_reserve = if !run_opts_fixed
        && d.budget.local_limit().is_none()
        && d.budget.has_parent()
        && may_need_spill
    {
        Held::try_new_exact(&d.budget, min_codec_ws).ok()
    } else {
        None
    };
    // Declared after `held` and `spill_reserve` so any early exit drops the spooler (and
    // its buffer / temporary run files) before releasing budget charges.
    let mut spooler = SortedQuadSpooler::new(run_opts.clone());
    let mut buf_cap = 0usize;
    let mut spill_charged = false;
    let mut admitted_codec_ws = 0usize;
    let mut target_graph = old_graph;
    let mut streamed = 0usize;

    // Stream both explicit derived triples and implicitly represented equivalence
    // components (`owl:sameAs` union-find + compact symmetric+transitive components)
    // directly into the bounded spooler without materializing `Vec<[Id; 4]>`.
    export_rows(exec, d, opts.cancel.as_deref(), |row| {
        streamed += 1;
        if streamed > opts.max_inferred {
            return Err(InferredLimitExceeded {
                limit: opts.max_inferred,
                context: " (expanding compressed equivalence classes)".into(),
            }
            .into());
        }
        if let ExportRow::Generalized(t) = row {
            w.generalized += 1;
            if let Some((gen_out, gen_held)) = generalized_out.as_mut()
                && !gen_out.contains(&t)
            {
                let next_bytes = budget::table_bytes(
                    budget::table_capacity(gen_out.len() + 1),
                    size_of::<[u64; 3]>(),
                );
                let old_bytes = gen_held.bytes();
                if next_bytes > old_bytes {
                    // Pre-admit old + new table bytes transiently so hashbrown rehash peak
                    // is admitted before allocation, then settle back to `next_bytes`.
                    let peak_bytes = old_bytes.saturating_add(next_bytes);
                    gen_held
                        .try_set(peak_bytes)
                        .map_err(|e| e.with_context(" (writing the inferred graph)".into()))?;
                    gen_out.insert(t);
                    gen_held
                        .set(next_bytes)
                        .map_err(|e| e.with_context(" (writing the inferred graph)".into()))?;
                } else {
                    gen_out.insert(t);
                }
            }
            return Ok(());
        }
        let mut cur_len = spooler.buffered_quads();
        let mut old_buf_bytes = 0usize;
        if cur_len >= buf_cap {
            let next_cap = buf_cap.saturating_mul(2).max(1024).min(max_run_quads);
            if next_cap > buf_cap {
                let try_old = buf_cap
                    .checked_mul(QUAD_BYTES)
                    .ok_or_else(|| d.budget.overflow())?;
                let new_bytes = next_cap
                    .checked_mul(QUAD_BYTES)
                    .ok_or_else(|| d.budget.overflow())?;
                // Pre-admit old + new buffer bytes transiently so reallocation peak is
                // charged before `SortedQuadSpooler::push_checked` grows its buffer.
                match held.try_grow(new_bytes) {
                    Ok(()) => {
                        old_buf_bytes = try_old;
                        buf_cap = next_cap;
                    }
                    Err(grow_err) => {
                        if !run_opts_fixed && cur_len > 0 {
                            // Growth was refused (e.g. parent-only budget ceiling) while
                            // the spooler already holds buffered quads. Deduplicate in
                            // place first; if still more than half full, cap
                            // `max_run_quads` to the admitted chunk size, admit the full
                            // codec working set, and flush the current run to disk.
                            cur_len = spooler.compact_buf_in_place().map_err(map_write_error)?;
                            if cur_len > buf_cap / 2 || buf_cap <= 2 {
                                max_run_quads = buf_cap.max(1);
                                if !spill_charged {
                                    admitted_codec_ws = admit_spill_codec_working_set(
                                        &mut held,
                                        &mut spill_reserve,
                                        &mut spooler,
                                        &mut run_opts,
                                        max_run_quads,
                                        run_opts_fixed,
                                    )
                                    .map_err(|e| {
                                        e.with_context(" (writing the inferred graph)".into())
                                    })?;
                                    spill_charged = true;
                                } else {
                                    spooler
                                        .set_max_run_quads(max_run_quads)
                                        .map_err(map_write_error)?;
                                }
                                spooler
                                    .spill_buf_checked(check_core_cancel)
                                    .map_err(map_write_error)?;
                                cur_len = spooler.buffered_quads();
                            }
                        } else if !run_opts_fixed && buf_cap == 0 {
                            // Step down the initial buffer chunk under a tight parent-only
                            // grant while keeping any pre-reserved minimum spill codec
                            // headroom intact. Only if even a 1-quad buffer cannot fit
                            // beside `spill_reserve` do we release `spill_reserve` and retry
                            // so inputs whose actual distinct quads fit purely in memory
                            // can still succeed.
                            let try_step_down = |held: &mut Held,
                                                 start_cap: usize,
                                                 leave_headroom: bool|
                             -> Result<usize, budget::BudgetFailure> {
                                let mut cap = start_cap;
                                let mut last_err = grow_err.clone();
                                while cap >= 1 {
                                    let bytes = cap
                                        .checked_mul(QUAD_BYTES)
                                        .ok_or_else(|| d.budget.overflow())?;
                                    match Held::try_new_exact(&d.budget, bytes) {
                                        Ok(probe) => {
                                            // When stepping down under a tight parent-only
                                            // grant, keep half of the admitted chunk when
                                            // `cap >= 2` so concurrent streaming scratch
                                            // (such as compressed component expansion) still
                                            // has headroom alongside the spill buffer.
                                            if leave_headroom && cap >= 2 {
                                                drop(probe);
                                                let kept = cap / 2;
                                                let kept_bytes = kept
                                                    .checked_mul(QUAD_BYTES)
                                                    .ok_or_else(|| d.budget.overflow())?;
                                                let exact =
                                                    Held::try_new_exact(&d.budget, kept_bytes)?;
                                                held.absorb(exact);
                                                return Ok(kept);
                                            }
                                            held.absorb(probe);
                                            return Ok(cap);
                                        }
                                        Err(e) => last_err = e,
                                    }
                                    if cap == 1 {
                                        break;
                                    }
                                    cap /= 2;
                                }
                                Err(last_err)
                            };
                            let admitted_cap = if next_cap > 1 {
                                match try_step_down(&mut held, next_cap / 2, true) {
                                    Ok(cap) => cap,
                                    Err(err) => {
                                        if spill_reserve.take().is_some() {
                                            try_step_down(&mut held, next_cap, false).map_err(
                                                |e| {
                                                    e.with_context(
                                                        " (writing the inferred graph)".into(),
                                                    )
                                                },
                                            )?
                                        } else {
                                            return Err(err
                                                .with_context(
                                                    " (writing the inferred graph)".into(),
                                                )
                                                .into());
                                        }
                                    }
                                }
                            } else if spill_reserve.take().is_some() {
                                try_step_down(&mut held, 1, false).map_err(|e| {
                                    e.with_context(" (writing the inferred graph)".into())
                                })?
                            } else {
                                return Err(grow_err
                                    .with_context(" (writing the inferred graph)".into())
                                    .into());
                            };
                            max_run_quads = admitted_cap;
                            spooler
                                .set_max_run_quads(max_run_quads)
                                .map_err(map_write_error)?;
                            buf_cap = admitted_cap;
                        } else {
                            return Err(grow_err
                                .with_context(" (writing the inferred graph)".into())
                                .into());
                        }
                    }
                }
            }
        }
        if !spill_charged && cur_len.saturating_add(1) >= max_run_quads {
            admitted_codec_ws = admit_spill_codec_working_set(
                &mut held,
                &mut spill_reserve,
                &mut spooler,
                &mut run_opts,
                max_run_quads,
                run_opts_fixed,
            )
            .map_err(|e| e.with_context(" (writing the inferred graph)".into()))?;
            spill_charged = true;
        }
        let g = match target_graph {
            Some(g) => g,
            None => {
                let g = txn.intern(&Term::NamedNode(NamedNode::new_unchecked(INFERRED_GRAPH)))?;
                target_graph = Some(g);
                g
            }
        };
        let ids = match row {
            ExportRow::Stored(ids) => ids,
            ExportRow::Local(t) => store_ids(txn, &d.terms, &mut w.stored, &t)?,
            ExportRow::Generalized(_) => unreachable!(),
        };
        spooler
            .push_checked([ids[0], ids[1], ids[2], g], check_core_cancel)
            .map_err(map_write_error)?;
        if old_buf_bytes > 0 {
            held.shrink(old_buf_bytes);
        }
        Ok(())
    })?;

    if is_cancelled() {
        anyhow::bail!("reasoning cancelled");
    }

    // If `INFERRED_GRAPH` did not exist before and nothing valid was derived, leave the
    // vocabulary untouched (do not intern an unused `INFERRED_GRAPH` IRI).
    let Some(g) = target_graph else {
        drop(spooler);
        drop(spill_reserve);
        drop(held);
        return Ok(w);
    };

    // Release any unused pre-reserved spill headroom before finalizing an in-memory run.
    drop(spill_reserve);

    let runs = spooler
        .finish_checked(check_core_cancel)
        .map_err(map_write_error)?;

    // Reconcile `held` with the finalized `SortedQuadRuns` replay working set: `spooler`
    // has been consumed and all scoped spill/compaction encoders and decoders have already
    // been dropped, so spilled runs retain only the replay working set (open cursors plus
    // one scoped decoder during iteration) and in-memory runs retain their key buffer.
    let retained_bytes = runs.replay_working_set_bytes();
    let cur_held = held.bytes();
    if cur_held > retained_bytes {
        held.shrink(cur_held - retained_bytes);
    } else if retained_bytes > cur_held {
        held.try_grow(retained_bytes - cur_held)
            .map_err(|e| e.with_context(" (writing the inferred graph)".into()))?;
    }

    #[cfg(test)]
    let mut stats = TestWriteFullSpoolStats {
        spilled: runs.is_spilled(),
        run_count: runs.run_count(),
        max_block_rows: runs.max_block_rows(),
        codec_working_set_bytes: admitted_codec_ws,
        replay_working_set_bytes: retained_bytes,
        staging_held_bytes: 0,
        staged_bulk_runs: false,
        disk_bytes: runs.disk_bytes(),
        peak_disk_bytes: runs.peak_disk_bytes(),
        temp_dir_path: runs.temp_dir_path().map(std::path::Path::to_path_buf),
        replace_path: None,
    };
    #[cfg(not(test))]
    let _ = admitted_codec_ws;

    let outcome = txn.replace_graph_runs(g, runs).map_err(map_write_error)?;
    tracing::trace!(
        inferred = outcome.new_count,
        added = outcome.added,
        removed = outcome.removed,
        has_local_bnodes = d.terms.has_local_blank_nodes(),
        path = ?outcome.path,
        "replaced inferred graph via bounded sorted runs"
    );
    w.added = outcome.added;
    w.removed = outcome.removed;
    w.inferred = outcome.new_count;
    let staged_runs = outcome.path == GraphReplacePath::BulkRebuild && txn.has_staged_bulk_runs();
    if staged_runs {
        #[cfg(test)]
        {
            stats.staging_held_bytes = held.bytes();
            stats.staged_bulk_runs = true;
        }
        w.staging_held = Some(held);
    } else {
        drop(held);
    }
    #[cfg(test)]
    {
        stats.replace_path = Some(outcome.path);
        TEST_WRITE_FULL_SPOOL_STATS.with(|slot| *slot.borrow_mut() = Some(stats));
    }
    Ok(w)
}

/// Update the closure of the materialization at `since` to the store's state now, and
/// write the changes of the inferred graph.
#[allow(clippy::too_many_arguments)]
fn update_closure(
    budget: Arc<Budget>,
    exec: &pool::Exec,
    store: &Store,
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    since: u64,
    digest: u64,
    resolved: &Resolved,
    inc: Incremental<'_>,
    raw: Result<maintain::RawChanges, String>,
    inspected: &[String],
    opts: &ReasonOptions,
    controls: &contract::ContractControls,
    laps: &mut Laps,
    attempted_out: &mut incremental::AttemptedWork,
    prior_receipt_out: &mut Option<maintain::PriorCacheReceipt>,
    independent: Option<&equiv::EquivTable>,
) -> anyhow::Result<(Done, UpdateTelemetry)> {
    if since > snap.commit {
        return Err(Fallback(contract::FallbackReason::EpochMovedBackwards {
            since,
            head: snap.commit,
        })
        .into());
    }
    let (rules, blocker) = incremental_rules(
        profile,
        extras,
        digest,
        snap,
        &budget,
        opts.stratified_negation,
    )?;
    if let Some(why) = blocker {
        return Err(Fallback(contract::FallbackReason::RuleBlocker { detail: why }).into());
    }
    let graphs = resolved.graph_set();
    if let (Ok(r), Some(denom)) = (&raw, controls.large_deletion_ratio_denom) {
        let removed = r.base_removed() as u64;
        let mut explicit = removed;
        for g in resolved.try_ids(snap)? {
            explicit += snap.count(Perm::Gspo, &[g.0])?;
        }
        if explicit >= controls.large_deletion_min_explicit
            && removed.saturating_mul(denom) > explicit
        {
            return Err(Fallback(contract::FallbackReason::LargeDeletionRatio {
                removed,
                explicit,
                max_ratio_denom: denom,
            })
            .into());
        }
    }
    laps.lap("rules");
    progress(opts, 0.0, "reading the previous closure");
    // on the run's threads: this thread may stand in for a parked worker of the pool
    // that called, so its parallel work must not go to that pool
    let run_ids = resolved.try_ids(snap)?;
    let wanted = wanted_witnesses(opts)?;
    // Cancellation or a refused witness allocation can stop an update
    // after it mutates the detached closure. Keep the receipt and proof
    // registration even when the caller wants the memory error returned.
    let preserve_cache = opts.cancel.is_some()
        || (wanted.is_some() && (budget.local_limit().is_some() || budget.has_parent()))
        || controls.handle_memory_fallback
        || controls.mode == contract::MaintenanceMode::IncrementalOnly
        || controls
            .parity
            .as_ref()
            .is_some_and(|p| p.mode != contract::ParityMode::Off || p.hook.is_some());
    let mut prev = exec.install(|| {
        maintain::previous(
            store,
            snap,
            since,
            digest,
            &graphs,
            &run_ids,
            inc.cache,
            raw,
            &budget,
            wanted,
            preserve_cache,
            opts,
        )
    })?;
    *prior_receipt_out = prev.prior_receipt.take();
    laps.lap("closure");
    let mut closure = prev.closure;
    let mut ch = prev.changes;
    // the input graphs now, the closure's base tier, whose scans the run reports
    let Some(base) = closure.graph.base_arc() else {
        anyhow::bail!("a closure without a base tier");
    };
    if *profile == Profile::OwlRl
        && swrl::program_in_update(&base, &closure.terms, &ch.base_removed, opts)?
    {
        return Err(Fallback(contract::FallbackReason::RuleBlocker {
            detail: "the SWRL program depends on the input graphs".into(),
        })
        .into());
    }
    // the default geometries count as explicit facts, so that the update keeps the facts
    // derived from them; those of the changed features change with the explicit ones
    let (touched, _touched_held) = if extras.geo_default_geometry {
        exec.install(|| default_geometry_changes(&base, &mut closure, &mut ch, &budget, opts))?
    } else {
        (Vec::new(), Held::new(&budget))
    };
    let mut warnings = WorkingWarnings::new(&budget);
    let mut compiled = RunRules::for_update(
        &rules,
        &closure.terms,
        &mut warnings,
        opts.stratified_negation,
    )?;
    if independent.is_some() {
        layer::omit_replacement(&mut compiled)?;
    }
    let stratified = compiled.strata_ends().is_some();
    if stratified && extras.geo_default_geometry {
        return Err(Fallback(contract::FallbackReason::RuleBlocker {
            detail: "stratified negation with synthetic default geometries".into(),
        })
        .into());
    }
    // Only the persistent representation omits internal relation facts.
    let rebuild = (prev.source != "memory").then(|| compiled.part()).flatten();
    let limits = engine::Limits {
        max_iterations: opts.max_iterations,
        max_inferred: opts.max_inferred,
        cancel: opts.cancel.clone(),
        deadline: None,
        progress: opts.progress.clone(),
        budget: budget.clone(),
        closures: !stratified,
        magic: None,
        sampled_planning: opts.sampled_planning_enabled(),
        relations: crate::engine::RelationRows::Bounded,
        chase_mode: opts.chase_mode,
    };
    let ch = &ch;
    // the witnesses of the previous closure, when the run keeps witnesses with the same
    // bound; otherwise they are built again after the update. With default geometries the
    // change set no longer shows which input quads went away, since a removed default can
    // come back as a synthetic one, so the witnesses are built again
    let mut prior = match (wanted, prev.witnesses) {
        (Some(max), Some(w)) if w.max() == max && !extras.geo_default_geometry => Some(w),
        _ => None,
    };
    let wl = witness_limits(&budget, opts);
    let mut prepared: Option<witness::Prepared> = None;
    laps.lap("compile");
    progress(opts, 0.1, "updating the closure");
    let (up, threads) = exec.install(|| {
        if let Some(ends) = compiled.strata_ends() {
            // A negated premise can invalidate witnesses without removing any
            // positive premise. Rebuild requested antichains after saturation.
            prior = None;
            let up = engine::stratified::update(
                &mut closure,
                &compiled,
                ends,
                &limits,
                &ch.base_added,
                &ch.base_removed,
                &ch.base_moved,
                rebuild.is_some(),
                controls,
                attempted_out,
            );
            return (up, rayon::current_num_threads());
        }
        let has = prior.is_some();
        let mut hook = |c: &mut incremental::Closure,
                        bound: &incremental::Bound|
         -> anyhow::Result<()> {
            if let Some(w) = prior.as_mut() {
                prepared =
                    Some(w.prepare(c, &compiled, &wl, &ch.base_removed, &ch.base_moved, bound)?);
            }
            Ok(())
        };
        let hook: Option<incremental::BeforeDelete<'_>> = if has { Some(&mut hook) } else { None };
        let up = incremental::update_with_bounds(
            &mut closure,
            &compiled,
            &limits,
            &ch.base_added,
            &ch.base_removed,
            &ch.base_moved,
            graphs.len() > 1,
            hook,
            rebuild,
            controls.max_deletion_visits,
            controls.max_deletion_held_bytes,
            Some(attempted_out),
        );
        (up, rayon::current_num_threads())
    });
    let up = up?;
    // Immediately preserve completed `advance` counters and budget peak in `attempted_out`
    // so any later memory admission failure (witnesses, inferred-graph write, or warnings)
    // retains the work already performed during fallback telemetry reporting.
    attempted_out.checked = attempted_out.checked.max(up.checked);
    attempted_out.visited = attempted_out.visited.max(up.visited);
    if up.max_visits.is_some() {
        attempted_out.max_visits = up.max_visits;
    }
    attempted_out.held_beside = attempted_out.held_beside.max(up.held_beside);
    if up.max_held.is_some() {
        attempted_out.max_held = up.max_held;
    }
    attempted_out.delete_micros = attempted_out.delete_micros.max(up.delete_micros);
    attempted_out.insert_micros = attempted_out.insert_micros.max(up.insert_micros);
    attempted_out.peak_bytes = attempted_out.peak_bytes.max(budget.peak() as u64);

    let post_advance = (|| -> anyhow::Result<(Done, UpdateTelemetry)> {
        laps.add("delete", up.delete_micros);
        laps.add("insert", up.insert_micros);
        laps.lap("update");
        let mut base_scans = base.scans();
        drop(base);
        let mut generalized_held = prev.generalized_held;
        let mut generalized = prev.generalized;
        let mut gen_changes = maintain::GeneralizedChanges::default();
        for t in &up.deleted {
            if closure.graph.position(t).is_none() && generalized.remove(t) {
                gen_changes.removed.push(*t);
            }
        }
        let _added_held = Held::try_new(
            &budget,
            (closure.graph.len() - up.added_from) as usize * size_of::<[u64; 3]>(),
        )?;
        let added: Vec<[u64; 3]> = up.added(&closure).collect();
        for t in &added {
            if !closure.explicit_held(t)
                && !closure.terms.valid(t)
                && !ir::lower::is_key(t[1])
                && maintain::insert_generalized(&mut generalized, &mut generalized_held, *t)?
            {
                gen_changes.added.push(*t);
            }
        }
        let witnesses = match wanted {
            None => None,
            Some(max) => {
                progress(opts, 0.75, "updating witnesses");
                let updated = match (prior, prepared) {
                    (Some(mut w), Some(p)) => {
                        let ok = exec.install(|| {
                            w.update(
                                &mut closure,
                                &compiled,
                                &wl,
                                p,
                                &ch.base_added,
                                &ch.base_removed,
                                &up.deleted,
                                &added,
                                &touched,
                            )
                        })?;
                        ok.then_some(w)
                    }
                    _ => None,
                };
                match updated {
                    Some(w) => Some(w),
                    None => Some(exec.install(|| {
                        witness::Witnesses::build(&mut closure, &compiled, max, &wl)
                    })?),
                }
            }
        };
        // the witness pass reads the input graphs too
        if witnesses.is_some()
            && let Some(b) = closure.graph.base()
        {
            base_scans = base_scans.max(b.scans());
        }
        laps.lap("witnesses");
        progress(opts, 0.8, "writing inferred graph (incremental)");
        let candidates = up
            .deleted
            .iter()
            .chain(&added)
            .chain(&ch.base_added)
            .chain(&ch.base_removed)
            .chain(&ch.inferred_added)
            .chain(&ch.inferred_removed)
            .chain(&touched);
        let capture_parity = controls
            .parity
            .as_ref()
            .is_some_and(|p| p.mode == contract::ParityMode::CompareAgainstBoundedFull);
        // Prepare and admit all write buffers, decoded delta triples, `max_inferred`,
        // and final report warnings BEFORE mutating `txn`, so any memory refusal or
        // limit failure leaves `txn` completely clean for bounded full fallback while
        // preserving attempted incremental telemetry.
        let prepared = if opts.storage == Storage::Layer {
            None
        } else {
            Some(prepare_changes(
                exec,
                txn,
                snap,
                &closure,
                candidates,
                &budget,
                opts.max_inferred,
                opts.inferred_change,
                opts.inferred_change || capture_parity,
            )?)
        };
        if !generalized.is_empty() {
            warnings.push_fmt(format_args!(
                "{} derived generalized triples (literal subjects or non-IRI predicates) were not written",
                generalized.len()
            ))?;
        }
        warnings.extend_borrowed(inspected)?;
        let mut final_warnings = WorkingWarnings::try_clone_from(&resolved.warnings, &budget)?;
        final_warnings.extend_borrowed(warnings.as_slice())?;
        budget.check_peak()?;

        let written = if let Some(prepared) = prepared {
            apply_changes(txn, snap, &closure, prepared)?
        } else {
            let repacked = if independent.is_none()
                && profile.representative_rules()
                && extras.is_empty()
                && opts.same_as_compression
            {
                layer::repack(&closure.graph, &closure.terms, opts)?
            } else {
                None
            };
            layer::stage(
                txn,
                &closure.graph,
                &closure.terms,
                opts,
                independent.or(repacked.as_ref()),
                &mut generalized,
                &mut generalized_held,
            )?
        };
        laps.lap("write");
        let changes = Changes {
            base_added: ch.base_added.len() as u64,
            base_removed: ch.base_removed.len() as u64,
            checked: up.checked,
            removed: up.deleted.len() as u64,
            derived: added.len() as u64,
            source: prev.source.to_string(),
        };
        tracing::debug!(
            ?changes,
            visited = up.visited,
            held_beside = up.held_beside,
            "incremental update"
        );
        let telemetry = UpdateTelemetry {
            base_added: ch.base_added.len() as u64,
            base_removed: ch.base_removed.len() as u64,
            base_moved: ch.base_moved.len() as u64,
            checked_facts: up.checked,
            deletion_visits: up.visited,
            deletion_visit_limit: up.max_visits,
            deletion_peak_held_bytes: up.held_beside as u64,
            deletion_held_limit_bytes: up.max_held.map(|b| b as u64),
            delete_micros: up.delete_micros,
            insert_micros: up.insert_micros,
            peak_bytes: budget.peak() as u64,
        };
        Ok((
            Done {
                rule_groups: Vec::new(),
                budget: budget.clone(),
                base_scans,
                threads,
                closure: Some(ClosureState::Ready(closure)),
                witnesses,
                generalized_saved: prev.saved.map(|m| (m, gen_changes)),
                generalized,
                generalized_held,
                written,
                rules: compiled.len(),
                iterations: up.iterations,
                warnings,
                final_warnings: Some(final_warnings),
                method: Method::Incremental,
                fallback: None,
                changes: Some(changes),
            },
            telemetry,
        ))
    })();
    if post_advance.is_err() && opts.storage == Storage::Layer {
        // A full retry may reuse this transaction. It must start at the
        // original vocabulary and blank-node mark even after partial staging.
        txn.discard_terms()?;
    }
    attempted_out.peak_bytes = attempted_out.peak_bytes.max(budget.peak() as u64);
    post_advance
}

/// Candidates of [`prepare_changes`] from which their probes of the inferred graph run in
/// parallel.
const PAR_PROBES: usize = 256;

/// Prepared, fully memory-admitted write plan for [`INFERRED_GRAPH`], computed without
/// mutating `txn` so any budget refusal before [`apply_changes`] leaves `txn` clean.
pub(crate) struct PreparedChanges {
    graph: Option<Id>,
    before: u64,
    insert: Vec<[u64; 3]>,
    delete: Vec<[u64; 3]>,
    report_change: bool,
    capture_change_triples: bool,
    _held: Held,
    change_held: Option<Held>,
    change_triples_held: Option<Held>,
    decode_scratch_held: Option<Held>,
}

/// Prepare the incremental changes to [`INFERRED_GRAPH`] and admit all required write,
/// Z-set, decoded-delta, and overlapping base-vocabulary scratch buffers under `budget`
/// without mutating `txn`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_changes<'a>(
    exec: &pool::Exec,
    txn: &sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    c: &incremental::Closure,
    candidates: impl Iterator<Item = &'a [u64; 3]>,
    budget: &Arc<Budget>,
    max_inferred: usize,
    report_change: bool,
    capture_change_triples: bool,
) -> anyhow::Result<PreparedChanges> {
    let defaults = c.defaults.as_ref();
    // the default geometries are flagged explicit in the closure but belong to the
    // inferred graph
    let want = |t: &[u64; 3]| {
        c.graph
            .position(t)
            .is_some_and(|r| !c.flagged(r) || defaults.is_some_and(|d| d.contains(t)))
    };
    prepare_changes_by(
        exec,
        txn,
        snap,
        &c.terms,
        &want,
        candidates,
        budget,
        max_inferred,
        report_change,
        capture_change_triples,
    )
}

/// [`prepare_changes`] for the triples of `terms` that `want` says the inferred graph
/// holds (and that are valid RDF): a candidate the graph should hold and does not is
/// inserted, and one it holds and should not is deleted.
#[allow(clippy::too_many_arguments)]
fn prepare_changes_by<'a>(
    exec: &pool::Exec,
    txn: &sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    terms: &Terms,
    want: &dyn Fn(&[u64; 3]) -> bool,
    candidates: impl Iterator<Item = &'a [u64; 3]>,
    budget: &Arc<Budget>,
    max_inferred: usize,
    report_change: bool,
    capture_change_triples: bool,
) -> anyhow::Result<PreparedChanges> {
    let graph = snap.lookup_iri(INFERRED_GRAPH);
    let fact = size_of::<[u64; 3]>();
    let context = || " (writing the inferred graph)".to_string();
    let mut held = Held::new(budget);
    let mut seen: FxHashSet<[u64; 3]> = FxHashSet::default();
    // the distinct candidates, with whether the inferred graph should hold them
    let mut cands: Vec<([u64; 3], bool)> = Vec::new();
    for t in candidates {
        let grown = if seen.contains(t) {
            Resized::NONE
        } else {
            room_for_key(&mut held, seen.capacity(), seen.len(), fact)
                .map_err(|e| e.with_context(context()))?
        };
        let fresh = seen.insert(*t);
        grown.release(&mut held);
        if !fresh {
            continue;
        }
        let want = want(t) && terms.valid(t);
        if cands.len() == cands.capacity() {
            let old = cands.capacity();
            let new = (old * 2).max(4);
            held.try_grow(new * size_of::<([u64; 3], bool)>())
                .map_err(|e| e.with_context(context()))?;
            cands.reserve_exact(new - cands.len());
            held.shrink(old * size_of::<([u64; 3], bool)>());
        }
        cands.push((*t, want));
    }
    drop(seen);
    let quad = |t: &[u64; 3], g: Id| [Id(t[0]), Id(t[1]), Id(t[2]), g];
    let stored = |t: &[u64; 3]| t.iter().all(|&x| Id(x).tag() != Tag::Local);
    held.try_grow(cands.len())
        .map_err(|e| e.with_context(context()))?;
    let have: Vec<bool> = match graph {
        None => vec![false; cands.len()],
        Some(g) if !txn.is_dirty() && cands.len() >= PAR_PROBES => {
            use rayon::prelude::*;
            let parts: Vec<anyhow::Result<Vec<bool>>> = exec.install(|| {
                let chunk = cands
                    .len()
                    .div_ceil(rayon::current_num_threads() * 4)
                    .max(PAR_PROBES / 4);
                cands
                    .par_chunks(chunk)
                    .map(|ch| {
                        ch.iter()
                            .map(|(t, _)| Ok(stored(t) && snap.contains(&quad(t, g))?))
                            .collect()
                    })
                    .collect()
            });
            let mut have = Vec::with_capacity(cands.len());
            for p in parts {
                have.extend(p?);
            }
            have
        }
        Some(g) => {
            let mut have = Vec::with_capacity(cands.len());
            for (t, _) in &cands {
                have.push(stored(t) && txn.contains(&quad(t, g))?);
            }
            have
        }
    };
    let mut insert: Vec<[u64; 3]> = Vec::new();
    let mut delete: Vec<[u64; 3]> = Vec::new();
    for ((t, want), have) in cands.iter().zip(have) {
        if *want && !have {
            if insert.len() == insert.capacity() {
                let old = insert.capacity();
                let new = (old * 2).max(4);
                held.try_grow(new * fact)
                    .map_err(|e| e.with_context(context()))?;
                insert.reserve_exact(new - insert.len());
                held.shrink(old * fact);
            }
            insert.push(*t);
        } else if !want && have {
            if delete.len() == delete.capacity() {
                let old = delete.capacity();
                let new = (old * 2).max(4);
                held.try_grow(new * fact)
                    .map_err(|e| e.with_context(context()))?;
                delete.reserve_exact(new - delete.len());
                held.shrink(old * fact);
            }
            delete.push(*t);
        }
    }
    drop(cands);
    let before = match graph {
        Some(g) => snap.count(Perm::Gspo, &[g.0])?,
        None => 0,
    };
    let inferred = before + insert.len() as u64 - delete.len() as u64;
    if inferred as usize > max_inferred {
        return Err(InferredLimitExceeded {
            limit: max_inferred,
            context: format!(" ({inferred} inferred after incremental update)"),
        }
        .into());
    }
    if !insert.is_empty() {
        let quads_bytes = insert
            .len()
            .checked_mul(size_of::<[Id; 4]>())
            .ok_or_else(|| anyhow::anyhow!("quad buffer allocation overflow"))?;
        held.try_grow(quads_bytes)
            .map_err(|e| e.with_context(context()))?;
    }
    let total_changes = insert.len().saturating_add(delete.len());
    let collect_change = report_change || capture_change_triples;
    let change_held = if collect_change {
        let bytes = total_changes
            .checked_mul(size_of::<([Id; 3], i64)>())
            .ok_or_else(|| anyhow::anyhow!("inferred change buffer overflow"))?;
        Some(Held::try_new(budget, bytes).map_err(|e| e.with_context(context()))?)
    } else {
        None
    };
    let (change_triples_held, decode_scratch_held) = if capture_change_triples {
        let mut ct_held = Held::try_new(
            budget,
            total_changes
                .checked_mul(size_of::<(Triple, i64)>())
                .ok_or_else(|| anyhow::anyhow!("decoded change buffer overflow"))?,
        )
        .map_err(|e| e.with_context(context()))?;
        let wrap_ctx = |e: anyhow::Error| -> anyhow::Error {
            if let Some(bf) = budget::BudgetFailure::from_anyhow(&e) {
                bf.with_context(context()).into()
            } else {
                e
            }
        };
        let mut max_vocab_scratch = 0usize;
        for t in delete.iter().chain(&insert) {
            let s = terms
                .term_decode_bytes_admitted(t[0], budget)
                .map_err(wrap_ctx)?;
            let p = terms
                .term_decode_bytes_admitted(t[1], budget)
                .map_err(wrap_ctx)?;
            let o = terms
                .term_decode_bytes_admitted(t[2], budget)
                .map_err(wrap_ctx)?;
            if let (Some((sb, ss)), Some((pb, ps)), Some((ob, os))) = (s, p, o) {
                if !matches!(terms.kind(t[0]), terms::Kind::Iri | terms::Kind::BNode) {
                    anyhow::bail!("staged triple has non-subject term");
                }
                if terms.kind(t[1]) != terms::Kind::Iri {
                    anyhow::bail!("staged triple has non-IRI predicate");
                }
                max_vocab_scratch = max_vocab_scratch.max(ss).max(ps).max(os);
                let triple_bytes = size_of::<Triple>()
                    .saturating_add(sb)
                    .saturating_add(pb)
                    .saturating_add(ob)
                    .saturating_add(32);
                ct_held
                    .try_grow(triple_bytes)
                    .map_err(|e| e.with_context(context()))?;
            }
        }
        // Admit the overlapping base-vocabulary decode scratch WHILE all output credit in
        // `ct_held` is live and BEFORE `apply_changes` mutates `txn`, so any refusal leaves
        // `txn` clean for automatic fallback.
        let decode_scratch =
            Held::try_new(budget, max_vocab_scratch).map_err(|e| e.with_context(context()))?;
        (Some(ct_held), Some(decode_scratch))
    } else {
        (None, None)
    };
    Ok(PreparedChanges {
        graph,
        before,
        insert,
        delete,
        report_change,
        capture_change_triples,
        _held: held,
        change_held,
        change_triples_held,
        decode_scratch_held,
    })
}

/// Apply an already memory-admitted [`PreparedChanges`] plan to `txn`.
pub(crate) fn apply_changes(
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    c: &incremental::Closure,
    prepared: PreparedChanges,
) -> anyhow::Result<Written> {
    apply_changes_of(txn, snap, &c.terms, prepared)
}

/// [`apply_changes`] for triples of `terms`.
fn apply_changes_of(
    txn: &mut sparkles_core::store::WriteTxn<'_>,
    snap: &Snapshot,
    terms: &Terms,
    prepared: PreparedChanges,
) -> anyhow::Result<Written> {
    let PreparedChanges {
        graph,
        before,
        insert,
        delete,
        report_change,
        capture_change_triples,
        _held,
        change_held,
        change_triples_held,
        decode_scratch_held,
    } = prepared;
    let mut w = Written::default();
    let total_changes = insert.len() + delete.len();
    let mut change: Option<(InferredChange, Held)> =
        change_held.map(|h| (Vec::with_capacity(total_changes), h));
    for t in &delete {
        let g = graph.expect("present");
        txn.delete([Id(t[0]), Id(t[1]), Id(t[2]), g])?;
        w.removed += 1;
        if let Some((v, _)) = change.as_mut() {
            v.push(([Id(t[0]), Id(t[1]), Id(t[2])], -1));
        }
    }
    if !insert.is_empty() {
        let g = match graph {
            Some(g) => g,
            None => txn.intern(&Term::NamedNode(NamedNode::new_unchecked(INFERRED_GRAPH)))?,
        };
        let mut quads = Vec::with_capacity(insert.len());
        for t in &insert {
            let ids = store_ids(txn, terms, &mut w.stored, t)?;
            if let Some((v, _)) = change.as_mut() {
                v.push((ids, 1));
            }
            quads.push([ids[0], ids[1], ids[2], g]);
        }
        w.added = quads.len() as u64;
        txn.insert_bulk(quads)?;
    }
    w.inferred = before + w.added - w.removed;
    if capture_change_triples
        && let Some((entries, _)) = &change
        && let Some(ct_held) = change_triples_held
        && let Some(mut decode_scratch) = decode_scratch_held
    {
        let mut decoded = Vec::with_capacity(entries.len());
        for &(ids, weight) in entries {
            decoded.push((decode_txn_triple(snap, ids, &mut decode_scratch)?, weight));
        }
        drop(decode_scratch);
        w.change_triples = Some((decoded, ct_held));
    }
    w.change = if report_change { change } else { None };
    Ok(w)
}

/// Clear [`INFERRED_GRAPH`], run the rules over the input graphs, and write every derived
/// triple that is not already in one of them into [`INFERRED_GRAPH`] in one write
/// transaction.
///
/// The store's writer lock is held for the whole run, so the entailments are exactly
/// those of the committed default graph at the start.
pub fn materialize(
    store: &Store,
    profile: &Profile,
    opts: &ReasonOptions,
) -> anyhow::Result<ReasonReport> {
    materialize_with(store, profile, &Extras::default(), opts)
}

/// An error for a profile that only query-time reasoning runs: `owl-ql` answers queries
/// by rewriting them, and its materialization would be that of `owl-rl` under another
/// name, which `reasoning=auto` could not tell apart.
pub fn refuse_query_only(profile: &Profile) -> anyhow::Result<()> {
    if let Profile::OwlQl = profile {
        anyhow::bail!(
            "the owl-ql profile answers queries by rewriting them and is not materialized; \
             set it as the query-time profile, or materialize with owl-rl"
        );
    }
    Ok(())
}

/// Remove [`INFERRED_GRAPH`]. Returns the number of triples removed.
pub fn clear(store: &Store) -> anyhow::Result<u64> {
    Ok(clear_prepared(store, || ())?.0)
}

/// Capture the facade's clear order under the same writer as materialization
/// preparation, even if the inferred graph has never existed.
#[doc(hidden)]
pub fn clear_prepared<T>(store: &Store, prepare: impl FnOnce() -> T) -> anyhow::Result<(u64, T)> {
    let mut txn = store.write_admitted(
        sparkles_core::commit::CommitKind::ReasonClear,
        Default::default(),
    )?;
    maintain::remove_saved(store);
    let prepared = prepare();
    if txn.base().derived_layer().is_some() {
        let removed = txn.clear_derived()?;
        txn.commit()?;
        return Ok((removed, prepared));
    }
    let snap = txn.base().clone();
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return Ok((0, prepared));
    };
    let outcome = txn.replace_graph_runs(g, SortedQuadRuns::empty())?;
    txn.commit()?;
    Ok((outcome.removed, prepared))
}

/// How many facts of the closure of `snap`'s default graph DRed would delete first if
/// the triples `removed` were removed from it: the facts with a derivation that uses one
/// of them, transitively. Backward/forward deletes only those without another proof. For
/// measurements.
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub fn dred_overdeletion(
    snap: Arc<Snapshot>,
    profile: &Profile,
    removed: &[Triple],
) -> anyhow::Result<usize> {
    let opts = ReasonOptions::default();
    let d = admitted(&opts, |exec| {
        derive(
            exec,
            snap,
            profile,
            &Extras::default(),
            &[Id::DEFAULT_GRAPH],
            &opts,
        )
    })?;
    let mut warnings = WorkingWarnings::new(&d.budget);
    let parsed = profile_rules(profile, &Extras::default())?;
    if parser::uses_program(&parsed) && !parser::owl_program(&parsed) {
        anyhow::bail!("the over-deletion measurement takes Jena rules, not a rule program");
    }
    let rules = RunRules::new(&parsed, &d.terms, &mut warnings)?;
    let removed: Vec<[u64; 3]> = removed
        .iter()
        .map(|t| {
            Ok([
                d.terms.id_for(&t.subject.clone().into())?,
                d.terms.id_for(&t.predicate.clone().into())?,
                d.terms.id_for(&t.object)?,
            ])
        })
        .collect::<Result<Vec<_>, budget::BudgetFailure>>()?;
    let limits = engine::Limits {
        max_iterations: usize::MAX,
        max_inferred: usize::MAX,
        cancel: None,
        deadline: None,
        progress: None,
        budget: d.budget.clone(),
        closures: false,
        magic: None,
        sampled_planning: false,
        relations: crate::engine::RelationRows::Bounded,
        chase_mode: ChaseMode::Restricted,
    };
    let mut c = d.into_closure(None, None)?;
    incremental::dred_overdeletion(&mut c, &rules, &limits, &removed)
}

/// Run the rules over a snapshot's input graphs ([`ReasonOptions::inputs`]) and return
/// the derived triples that are valid RDF, without writing anything (dry run / testing).
/// Blank nodes created by `makeTemp` / `makeSkolem` get labels `r<hex>`.
pub fn infer(
    snap: Arc<Snapshot>,
    profile: &Profile,
    opts: &ReasonOptions,
) -> anyhow::Result<(Vec<Triple>, ReasonReport)> {
    infer_with_extras(snap, profile, &Extras::default(), opts)
}

pub(crate) fn infer_with_extras(
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
) -> anyhow::Result<(Vec<Triple>, ReasonReport)> {
    admitted(opts, |exec| {
        infer_with_exec(exec, snap, profile, extras, opts)
    })
}

pub(crate) fn infer_with_exec(
    exec: &pool::Exec,
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
) -> anyhow::Result<(Vec<Triple>, ReasonReport)> {
    let t0 = Instant::now();
    refuse_query_only(profile)?;
    if let Profile::ShaclAf(_) = profile {
        anyhow::bail!(
            "the shacl-af profile runs only in a materialization, whose write transaction \
             holds the terms its rules compute"
        );
    }
    opts.inputs.validate()?;
    let resolved = inputs::try_resolve(&snap, &opts.inputs, &|| check_run_controls(opts))?;
    let ids = resolved.try_ids(&snap)?;
    let d = derive(exec, snap, profile, extras, &ids, opts)?;
    if d.graph.equiv().is_some_and(|e| !e.is_empty()) || d.graph.has_active_components() {
        let counts = d.exact_derived_counts(opts.cancel.as_deref())?;
        if counts.raw > opts.max_inferred as u128 {
            return Err(InferredLimitExceeded {
                limit: opts.max_inferred,
                context: " (expanding compressed equivalence classes)".into(),
            }
            .into());
        }
        let Some(min_bytes) =
            predicate_components::checked_vec_layout_bytes(counts.valid_rdf, size_of::<Triple>())
        else {
            anyhow::bail!(
                "derived triple vector layout overflow for {} triples",
                counts.valid_rdf
            );
        };
        d.budget
            .check_fit_after(0, min_bytes)
            .map_err(|e| e.with_context(" (collecting derived triples)".into()))?;
    }
    let mut out = Vec::new();
    let mut out_held = Held::new(&d.budget);
    let mut streamed = 0usize;
    d.stream_derived(opts.cancel.as_deref(), |t| {
        streamed += 1;
        if streamed > opts.max_inferred {
            return Err(InferredLimitExceeded {
                limit: opts.max_inferred,
                context: " (expanding owl:sameAs equivalence classes)".into(),
            }
            .into());
        }
        if !d.valid(&t) {
            return Ok(true);
        }
        let _ =
            equiv::push_decoded_triple_charged(&d.terms, &d.budget, &mut out, &mut out_held, t)?;
        Ok(true)
    })?;
    d.budget.check_peak()?;
    let report = ReasonReport {
        profile: profile.name().to_string(),
        rules: d.rules,
        iterations: d.iterations,
        inferred: out.len() as u64,
        millis: t0.elapsed().as_millis() as u64,
        warnings: d.warnings.into_legacy_report(),
        receipt: None,
        inputs: Some(resolved),
        peak_bytes: d.budget.peak() as u64,
        base_scans: d.base_scans,
        threads: d.threads,
        ..Default::default()
    };
    drop(out_held);
    Ok((out, report))
}

pub(crate) fn infer_set_with_extras(
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
) -> anyhow::Result<(std::collections::HashSet<Triple>, Held, ReasonReport)> {
    admitted(opts, |exec| {
        infer_set_with_exec(exec, snap, profile, extras, opts, budget)
    })
}

/// Run the rules over `snap` under a shared `budget`, streaming decoded valid triples
/// directly into a budgeted [`HashSet<Triple>`] while the derivation closure is live and
/// returning the [`Held`] guard so the set stays charged after the closure drops.
pub(crate) fn infer_set_with_exec(
    exec: &pool::Exec,
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
) -> anyhow::Result<(std::collections::HashSet<Triple>, Held, ReasonReport)> {
    let t0 = Instant::now();
    refuse_query_only(profile)?;
    if let Profile::ShaclAf(_) = profile {
        anyhow::bail!(
            "the shacl-af profile runs only in a materialization, whose write transaction \
             holds the terms its rules compute"
        );
    }
    opts.inputs.validate()?;
    let resolved = inputs::try_resolve(&snap, &opts.inputs, &|| check_run_controls(opts))?;
    let ids = resolved.try_ids(&snap)?;
    let d = derive_with_budget(exec, snap, profile, extras, &ids, opts, budget.clone())?;
    if d.graph.equiv().is_some_and(|e| !e.is_empty()) || d.graph.has_active_components() {
        let counts = d.exact_derived_counts(opts.cancel.as_deref())?;
        if counts.raw > opts.max_inferred as u128 {
            return Err(InferredLimitExceeded {
                limit: opts.max_inferred,
                context: " (expanding compressed equivalence classes)".into(),
            }
            .into());
        }
        let Some(min_bytes) =
            predicate_components::checked_set_layout_bytes(counts.valid_rdf, size_of::<Triple>())
        else {
            anyhow::bail!(
                "derived triple set layout overflow for {} triples",
                counts.valid_rdf
            );
        };
        budget
            .check_fit_after(0, min_bytes)
            .map_err(|e| e.with_context(" (collecting derived triples)".into()))?;
    }
    let mut out = std::collections::HashSet::new();
    let mut set_held = Held::new(budget);
    let mut streamed = 0usize;
    d.stream_derived(opts.cancel.as_deref(), |t| {
        streamed += 1;
        if streamed > opts.max_inferred {
            return Err(InferredLimitExceeded {
                limit: opts.max_inferred,
                context: " (expanding owl:sameAs equivalence classes)".into(),
            }
            .into());
        }
        if !d.valid(&t) {
            return Ok(true);
        }
        let (Some(s), mut s_held) = d.terms.term_admitted(t[0], budget)? else {
            return Ok(true);
        };
        let (Some(Term::NamedNode(p)), mut p_held) = d.terms.term_admitted(t[1], budget)? else {
            return Ok(true);
        };
        let (Some(o), mut o_held) = d.terms.term_admitted(t[2], budget)? else {
            return Ok(true);
        };
        let s = match s {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            Term::Literal(_) | Term::Triple(_) => return Ok(true),
        };
        let triple = Triple::new(s, p, o);
        if !out.contains(&triple) {
            let grown = room_for_key(
                &mut set_held,
                out.capacity(),
                out.len(),
                size_of::<Triple>(),
            )?;
            let target = contract::triple_approx_bytes(&triple);
            let before = set_held.bytes();
            set_held.try_merge(&mut s_held)?;
            set_held.try_merge(&mut p_held)?;
            set_held.try_merge(&mut o_held)?;
            let merged = set_held.bytes() - before;
            if target > merged {
                set_held.try_grow(target - merged)?;
            } else if merged > target {
                set_held.shrink(merged - target);
            }
            out.insert(triple);
            grown.release(&mut set_held);
        }
        Ok(true)
    })?;
    budget.check_peak()?;
    let Derivation {
        rules,
        iterations,
        warnings,
        base_scans,
        threads,
        ..
    } = d;
    let report = ReasonReport {
        profile: profile.name().to_string(),
        rules,
        iterations,
        inferred: out.len() as u64,
        millis: t0.elapsed().as_millis() as u64,
        warnings: warnings.into_legacy_report(),
        receipt: None,
        inputs: Some(resolved),
        peak_bytes: budget.peak() as u64,
        base_scans,
        threads,
        ..Default::default()
    };
    Ok((out, set_held, report))
}

/// The rule plans of this process that took an order from sampled bindings
/// ([`ReasonOptions::sampled_planning`]) so far. For tests.
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub fn bench_sampled_plans() -> u64 {
    engine::sampled::changed_plans()
}

/// Sample and search every rule body of three atoms or more in the runs of this process
/// (`ReasonOptions::sampled_planning`), whatever its plan costs. Tests on small inputs
/// set it, since small plans keep the greedy planner's order without a sample.
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub fn bench_sampled_search_all(on: bool) {
    engine::sampled::search_all(on);
}

/// Turn the plan probe on or off for the runs of this process: a diagnostic that times
/// every atom order of each rule plan and prints one line per plan to the standard
/// error. It exists only with the `plan-probe` feature, and it perturbs the runs it
/// measures: they build both orders over the whole tier and take far longer. For
/// measurements.
#[cfg(feature = "plan-probe")]
#[doc(hidden)]
pub fn bench_plan_probe(on: bool) {
    engine::planprobe::set(on);
}

/// Run the rules over a snapshot's input graphs with Union-Find `owl:sameAs` canonical
/// equivalence compression and return a [`CompressedClosure`] without materializing
/// quadratic `owl:sameAs` cliques into memory.
///
/// [`ReasonOptions::max_inferred`] bounds the canonical derived tier during fixpoint
/// evaluation (`CompressedClosure::report().inferred` reports the live canonical derived
/// count), and is retained on the returned closure to bound full expansion in
/// [`CompressedClosure::expand_derived`].
pub fn infer_compressed(
    snap: Arc<Snapshot>,
    profile: &Profile,
    opts: &ReasonOptions,
) -> anyhow::Result<CompressedClosure> {
    infer_compressed_with(snap, profile, &Extras::default(), opts)
}

/// [`infer_compressed`] with the vocabularies and switches of `extras`.
pub fn infer_compressed_with(
    snap: Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    opts: &ReasonOptions,
) -> anyhow::Result<CompressedClosure> {
    let request = ProfileRequest::Explicit(profile.clone());
    infer_compressed_request_with(snap, &request, extras, opts)
}

/// [`infer_compressed_with`] for a [`ProfileRequest`] (`Auto` or explicit [`Profile`]).
pub fn infer_compressed_request_with(
    snap: Arc<Snapshot>,
    request: &ProfileRequest,
    extras: &Extras,
    opts: &ReasonOptions,
) -> anyhow::Result<CompressedClosure> {
    admitted(opts, |exec| {
        let t0 = Instant::now();
        opts.inputs.validate()?;
        let resolved = inputs::try_resolve(&snap, &opts.inputs, &|| check_run_controls(opts))?;
        let ids = resolved.try_ids(&snap)?;
        let (profile_owned, decision) = if let Some(resolver) = &opts.resolve_profile {
            let d = resolver(&snap, &resolved)?;
            (d.resolved_profile.clone(), Some(d))
        } else if request.is_auto() {
            let route_budget = Budget::for_run(opts.max_memory, opts.memory_parent.clone());
            let cancel = opts.cancel.clone();
            let stop = move || -> anyhow::Result<()> {
                if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            let d = router::route_request(
                &snap,
                &resolved,
                &ids,
                request,
                RouteIntent::Materialize,
                &RouteOptions {
                    promotion_ceiling: opts.promotion_ceiling.clone(),
                },
                &route_budget,
                &stop,
            )?;
            (d.resolved_profile.clone(), Some(d))
        } else {
            (
                request
                    .explicit()
                    .expect("non-auto request carries explicit profile")
                    .clone(),
                None,
            )
        };
        let profile = &profile_owned;
        refuse_query_only(profile)?;
        if let Profile::ShaclAf(_) = profile {
            anyhow::bail!(
                "the shacl-af profile runs only in a materialization, whose write transaction \
                 holds the terms its rules compute"
            );
        }
        let source_commit = snap.commit;
        let d = derive(exec, snap, profile, extras, &ids, opts)?;
        let same_as_id = d.terms.id_for(&Term::NamedNode(NamedNode::new_unchecked(
            equiv::OWL_SAME_AS,
        )))?;
        let mut warnings = d.warnings.into_legacy_report();
        if let Some(dec) = &decision {
            warnings.extend(dec.warnings.iter().cloned());
        }
        let report = ReasonReport {
            profile: profile.name().to_string(),
            requested_profile: Some(
                decision
                    .as_ref()
                    .map(|dec| dec.requested_profile.clone())
                    .unwrap_or_else(|| request.persisted_name()),
            ),
            resolved_profile: Some(profile.name().to_string()),
            router_version: decision.as_ref().map(|dec| dec.router_version),
            route_reasons: decision
                .as_ref()
                .map(|dec| dec.route_reasons.clone())
                .unwrap_or_default(),
            source_commit: Some(source_commit),
            program_digest: Some(router::effective_program_digest(
                profile,
                extras,
                &opts.inputs,
            )),
            outside_rl_axioms: decision.as_ref().and_then(|dec| {
                (dec.coverage.outside_rl_axioms > 0).then_some(dec.coverage.outside_rl_axioms)
            }),
            rules: d.rules,
            iterations: d.iterations,
            inferred: d.graph.live_triples() as u64,
            millis: t0.elapsed().as_millis() as u64,
            warnings,
            receipt: None,
            inputs: Some(resolved),
            peak_bytes: d.budget.peak() as u64,
            base_scans: d.base_scans,
            threads: d.threads,
            ..Default::default()
        };
        Ok(CompressedClosure {
            graph: d.graph,
            terms: d.terms,
            report,
            same_as_id,
            max_inferred: opts.max_inferred,
            cancel: opts.cancel.clone(),
            cached_counts: std::sync::OnceLock::new(),
            _budget: d.budget,
        })
    })
}

/// Run the rules over a snapshot's input graphs and return the number of derived facts
/// (generalized ones included), the iterations, a digest of the derived facts that does
/// not depend on their order or ids, and one that depends on their order but not their
/// ids. `derived` is called when the rules are done, before the digests are worked out.
/// For benchmarks.
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub fn bench_derive(
    snap: Arc<Snapshot>,
    profile: &Profile,
    opts: &ReasonOptions,
    derived: &dyn Fn(),
) -> anyhow::Result<(usize, usize, u64, u64)> {
    opts.inputs.validate()?;
    let resolved = inputs::try_resolve(&snap, &opts.inputs, &|| check_run_controls(opts))?;
    let ids = resolved.try_ids(&snap)?;
    let d = admitted(opts, |exec| {
        derive(exec, snap, profile, &Extras::default(), &ids, opts)
    })?;
    derived();
    let (mut count, mut set, mut seq) = (0usize, 0u64, maintain::FNV_START);
    d.stream_derived(opts.cancel.as_deref(), |t| {
        count += 1;
        let mut h = maintain::FNV_START;
        for x in &t {
            let s = d.terms.term(*x).map_or(String::new(), |t| t.to_string());
            h = maintain::fnv(s.as_bytes(), h);
            h = maintain::fnv(b"\0", h);
        }
        set = set.wrapping_add(h.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        seq = maintain::fnv(&h.to_le_bytes(), seq);
        Ok(true)
    })?;
    Ok((count, d.iterations, set, seq))
}

#[cfg(test)]
mod derivation_tests {
    use super::*;

    /// Relation rows are not derived triples, so the write path neither writes them nor
    /// counts them as generalized triples.
    #[test]
    fn relation_rows_are_no_derived_triples() {
        let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let iri = |l: &str| {
            let n = oxrdf::NamedNode::new_unchecked(format!("http://ex.org/{l}"));
            terms.id_for(&n.into()).unwrap()
        };
        let mut graph = graph::Graph::default();
        let triple = [iri("a"), iri("p"), iri("b")];
        graph.add(triple);
        graph.add([iri("a"), ir::lower::key(ir::RelId(0)), iri("b")]);
        let budget = Budget::unlimited();
        let d = Derivation {
            graph,
            terms,
            rules: 0,
            iterations: 0,
            warnings: WorkingWarnings::new(&budget),
            budget,
            defaults: None,
            base_scans: 0,
            threads: 1,
            relation_part: None,
        };
        assert_eq!(d.derived().collect::<Vec<_>>(), vec![triple]);
        assert_eq!(d.derived().filter(|t| !d.valid(t)).count(), 0);
    }

    #[test]
    fn parallel_export_keeps_generalized_local_and_store_rows_in_serial_order() {
        let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
        store
            .load(&[sparkles_core::io::Source::from_bytes(
                b"<http://example.org/s> <http://example.org/p> <http://example.org/o> .".to_vec(),
                sparkles_core::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let p = snap.lookup_iri("http://example.org/p").unwrap().0;
        let terms = Terms::new(snap);
        let q = terms
            .id_for(&NamedNode::new_unchecked("urn:q").into())
            .unwrap();
        let budget = Budget::unlimited();
        let mut graph = graph::Graph::try_with_capacity(0, &budget).unwrap();
        let rows: Vec<_> = (0..65539)
            .map(|i| {
                let t = Id::new(Tag::BNode, i).0;
                match i % 4 {
                    0 => [t, p, t],
                    1 => [t, q, t],
                    2 => [Id::new(Tag::Int, i).0, p, t],
                    _ => [t, ir::lower::key(ir::RelId(0)), t],
                }
            })
            .collect();
        graph
            .append_unique_unindexed(&rows, Held::new(&budget))
            .unwrap();
        graph.index_pending().unwrap();
        graph.kill(&rows[9]).unwrap();
        graph.prepare_terminal_export().unwrap();
        let d = Derivation {
            graph,
            terms,
            rules: 0,
            iterations: 0,
            warnings: WorkingWarnings::new(&budget),
            budget,
            defaults: None,
            base_scans: 0,
            threads: 2,
            relation_part: None,
        };
        let exec = pool::Exec::admit(Some(2), None, None).unwrap();
        let mut want = d.derived().map(|t| ExportRow::prepare(t, &d.terms));
        export_rows(Some(&exec), &d, None, |row| {
            assert_eq!(want.next(), Some(row));
            Ok(())
        })
        .unwrap();
        assert_eq!(want.next(), None);
        assert!(export_rows(Some(&exec), &d, Some(&AtomicBool::new(true)), |_| panic!()).is_err());
    }

    /// An `owl-rl` derivation with `owl:sameAs` compression, whose closure for the cache
    /// expands the merged terms and rebuilds the relation facts, the datatype tables and
    /// a chain's cells among them.
    fn compressed_owl_rl() -> Derivation {
        let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
        store
            .load(&[sparkles_core::io::Source::from_bytes(
                b"@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
                  ex:c owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ) .
                  ex:a owl:sameAs ex:b . ex:b ex:p1 ex:x1 . ex:x1 ex:p2 ex:x2 .
                  ex:x2 ex:p3 ex:x3 . ex:x3 ex:p4 ex:x4 ."
                    .to_vec(),
                sparkles_core::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let opts = ReasonOptions {
            threads: Some(1),
            ..ReasonOptions::default()
        };
        let resolved = inputs::resolve(&snap, &opts.inputs);
        let ids = resolved.ids(&snap);
        let d = admitted(&opts, |exec| {
            derive(exec, snap, &Profile::OwlRl, &Extras::default(), &ids, &opts)
        })
        .unwrap();
        assert!(d.graph.equiv().is_some_and(|e| !e.is_empty()));
        assert!(d.relation_part.is_some());
        d
    }

    /// An `owl-rl` derivation of `ttl` with `owl:sameAs` compression, on one thread,
    /// under `max_inferred`.
    fn owl_rl_derivation(ttl: &str, max_inferred: usize) -> anyhow::Result<Derivation> {
        let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
        store
            .load(&[sparkles_core::io::Source::from_bytes(
                format!(
                    "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
                     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {ttl}"
                )
                .into_bytes(),
                sparkles_core::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let opts = ReasonOptions {
            threads: Some(1),
            max_inferred,
            ..ReasonOptions::default()
        };
        let resolved = inputs::resolve(&snap, &opts.inputs);
        let ids = resolved.ids(&snap);
        admitted(&opts, |exec| {
            derive(exec, snap, &Profile::OwlRl, &Extras::default(), &ids, &opts)
        })
    }

    #[test]
    fn datatype_ranges_skip_literal_subjects_before_writing() {
        let d = owl_rl_derivation(
            r#"@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
               ex:p rdfs:range xsd:byte .
               ex:x ex:p "5"^^xsd:byte, ex:resource ."#,
            10000,
        )
        .unwrap();
        let id = |iri: &str| {
            d.terms
                .id_for(&oxrdf::NamedNode::new_unchecked(iri).into())
                .unwrap()
        };
        let ty = id(oxrdf::vocab::rdf::TYPE.as_str());
        let resource = id("http://ex.org/resource");
        let decimal = id("http://www.w3.org/2001/XMLSchema#decimal");
        assert!(d.derived().any(|t| t == [resource, ty, decimal]));
        assert!(!d.derived().any(|t| t[1] == ty && !d.valid(&t)));
    }

    /// Late `owl:sameAs` merges of the individuals that chain cells name: the merges
    /// rewrite the cells, and a later batch compacts the dead cells out of the indexes.
    fn late_merges_of_chain_cells() -> String {
        let mut ttl = String::from(
            "ex:c owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ) .
             ex:g owl:propertyChainAxiom ( ex:q1 ex:q2 ex:q3 ) .
             ex:g rdfs:subPropertyOf ex:f . ex:f a owl:FunctionalProperty .
             ex:hub ex:q1 ex:m1 . ex:m1 ex:q2 ex:m2 .\n",
        );
        for i in 0..64 {
            ttl.push_str(&format!(
                "ex:s{i} ex:p1 ex:a{i} . ex:a{i} ex:p2 ex:b{i} . ex:b{i} ex:p3 ex:d{i} .
                 ex:d{i} ex:p4 ex:e{i} . ex:m2 ex:q3 ex:a{i} . ex:m2 ex:q3 ex:b{i} .\n"
            ));
        }
        ttl
    }

    /// The relation rows that `owl:sameAs` merges kill and a compaction drops from the
    /// indexes still count as relation rows and never as inferred triples, so a run whose
    /// triples meet its limit exactly passes, and one a triple short fails.
    #[test]
    fn compacted_relation_rows_never_count_against_the_limit_of_inferred_triples() {
        let ttl = late_merges_of_chain_cells();
        let d = owl_rl_derivation(&ttl, usize::MAX).unwrap_or_else(|e| panic!("{e:#}"));
        let g = &d.graph;
        let (lo, len) = (g.offset(), g.len());
        assert!(
            g.equiv().is_some_and(|e| !e.is_empty()),
            "the merges happen"
        );
        // the relation rows that the relations' lists of ids still hold
        let mut listed = 0;
        g.predicates_since(lo, |p| {
            if ir::lower::is_key(p) {
                listed += g.count_p(p, lo, len);
            }
        });
        let rows = g.relation_rows(lo);
        // the triples, counted from the rows themselves
        let triples = (lo..len)
            .filter(|&i| !ir::lower::is_key(g.triple(i)[1]))
            .count();
        assert!(
            listed < rows,
            "a compaction dropped dead relation rows: {listed} of {rows}"
        );
        assert_eq!(g.inferred_since(lo), triples);
        assert_eq!(rows + triples, (len - lo) as usize);
        drop(d);
        owl_rl_derivation(&ttl, triples).unwrap_or_else(|e| panic!("{e:#}"));
        let e = owl_rl_derivation(&ttl, triples - 1)
            .err()
            .expect("one triple short");
        assert!(e.is::<InferredLimitExceeded>(), "{e:#}");
    }

    /// The cache's limit counts the relation facts that the rebuild after the expansion
    /// adds: a limit that holds the expanded triples but not those rows drops the
    /// candidate, and one that holds both keeps it.
    #[test]
    fn the_relation_rebuild_of_a_cache_candidate_keeps_to_the_cache_limit() {
        let whole = compressed_owl_rl()
            .into_closure_bounded(usize::MAX, None)
            .unwrap()
            .expect("an unbounded candidate is kept");
        let live = whole.graph.live();
        let rows = whole.graph.relation_rows(0);
        assert!(rows > 0, "the rebuild derives relation rows");
        assert!(live > rows);
        drop(whole);
        // the expanded triples fit, and the rebuilt rows pass what is left
        assert!(
            compressed_owl_rl()
                .into_closure_bounded(live - rows, None)
                .unwrap()
                .is_none()
        );
        assert!(
            compressed_owl_rl()
                .into_closure_bounded(live - 1, None)
                .unwrap()
                .is_none()
        );
        let kept = compressed_owl_rl()
            .into_closure_bounded(live, None)
            .unwrap()
            .expect("a candidate within the limit is kept");
        assert_eq!(kept.graph.live(), live);
    }

    /// A cache candidate's relation rebuild holds no more facts than the cache's limit
    /// leaves at any point: with nothing left it does not start, with exactly the facts it
    /// derives left it keeps the candidate, and with one fact fewer it stops before the
    /// iteration that would pass the allowance merges, so the graph never holds more.
    #[test]
    fn the_relation_rebuild_of_a_cache_candidate_keeps_to_its_exact_allowance() {
        let d = compressed_owl_rl();
        let part = d.relation_part.as_deref().unwrap();
        let base = d.graph.base_arc().unwrap();
        let fresh = || {
            let mut g = graph::Graph::try_with_base_capacity(base.clone(), 0, &d.budget).unwrap();
            g.set_relations();
            g
        };
        let rebuild = |g: &mut graph::Graph, left: usize| {
            rebuild_expanded_relations(
                g,
                part,
                &d.terms,
                &d.budget,
                None,
                RebuildAllowance::Cache(left),
            )
            .unwrap()
        };
        let mut g = fresh();
        let start = g.len();
        assert!(rebuild(&mut g, usize::MAX));
        let facts = g.facts_since(start);
        assert!(facts > 1, "the rebuild derives facts");
        assert_eq!(
            g.relation_rows(start),
            facts,
            "the rebuild derives relation rows"
        );
        // nothing left: the rebuild does not start
        let mut g = fresh();
        assert!(!rebuild(&mut g, 0));
        assert_eq!(g.len(), start, "nothing was merged");
        // exactly what it derives: the candidate is kept
        let mut g = fresh();
        assert!(rebuild(&mut g, facts));
        assert_eq!(g.facts_since(start), facts);
        // one fact fewer: dropped, and the graph never held more than was left
        let mut g = fresh();
        assert!(!rebuild(&mut g, facts - 1));
        assert!(
            g.facts_since(start) < facts,
            "{} facts",
            g.facts_since(start)
        );
        // a single fact left: no iteration that derives more merges
        let mut g = fresh();
        assert!(!rebuild(&mut g, 1));
        assert!(g.facts_since(start) <= 1, "{} facts", g.facts_since(start));
    }

    /// The rebuild reads the run's cancel flag: a cache candidate is dropped, and a run's
    /// closure fails, rather than rebuilding the relations to the end.
    #[test]
    fn the_relation_rebuild_after_an_expansion_reads_the_cancel_flag() {
        let d = compressed_owl_rl();
        let part = d.relation_part.as_deref().unwrap();
        let base = d.graph.base_arc().unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let fresh = || {
            let mut g = graph::Graph::try_with_base_capacity(base.clone(), 0, &d.budget).unwrap();
            g.set_relations();
            g
        };
        let mut g = fresh();
        let kept = rebuild_expanded_relations(
            &mut g,
            part,
            &d.terms,
            &d.budget,
            Some(&cancel),
            RebuildAllowance::Cache(usize::MAX),
        )
        .unwrap();
        assert!(!kept, "a cancelled cache candidate is dropped");
        let mut g = fresh();
        let e = rebuild_expanded_relations(
            &mut g,
            part,
            &d.terms,
            &d.budget,
            Some(&cancel),
            RebuildAllowance::Run(usize::MAX),
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("cancelled"), "{e:#}");
        // without the flag the same rebuild completes
        let mut g = fresh();
        let idle = Arc::new(AtomicBool::new(false));
        assert!(
            rebuild_expanded_relations(
                &mut g,
                part,
                &d.terms,
                &d.budget,
                Some(&idle),
                RebuildAllowance::Cache(usize::MAX),
            )
            .unwrap()
        );
        assert!(g.relation_rows(0) > 0);
    }
}

#[cfg(test)]
mod kept_rule_sets_tests {
    use super::*;

    fn set(digest: u64, bytes: usize) -> KeptRules {
        KeptRules {
            digest,
            bytes,
            rules: Arc::new(Vec::new()),
            blocker: None,
        }
    }

    fn digests(k: &KeptRuleSets) -> Vec<u64> {
        k.sets.iter().map(|s| s.digest).collect()
    }

    #[test]
    fn kept_rule_sets_are_bounded_by_number_and_bytes() {
        let mut k = KeptRuleSets::new();
        // a set over the bound by itself is not kept and evicts nothing
        k.keep(set(1, 40), 3, 100);
        k.keep(set(2, 101), 3, 100);
        assert_eq!(digests(&k), [1]);
        assert!(k.get(2).is_none());
        // the oldest sets leave until the new one fits
        k.keep(set(3, 40), 3, 100);
        k.keep(set(4, 70), 3, 100);
        assert_eq!(digests(&k), [4]);
        assert_eq!(k.bytes, 70);
        // a set that is kept already stays as it is
        k.keep(set(4, 10), 3, 100);
        assert_eq!(k.bytes, 70);
        // the number of sets
        for d in 5..9 {
            k.keep(set(d, 1), 3, 100);
        }
        assert_eq!(digests(&k), [6, 7, 8]);
        assert_eq!(k.bytes, 3);
        assert!(k.get(7).is_some() && k.get(4).is_none());
    }

    #[test]
    fn rules_bytes_count_what_includes_and_prefixes_expand() {
        let own = parse_rules("[r: (?a <urn:p> ?b) -> (?b <urn:q> ?a)]").unwrap();
        let included = parse_rules("@include <owl-rl> .").unwrap();
        let prefixed = parse_rules(&format!(
            "@prefix ex: <urn:{}> .\n[r: (?a ex:p ?b) -> (?b ex:q ?a)]",
            "x".repeat(1000)
        ))
        .unwrap();
        let small = rules_bytes(&own);
        assert!(small >= size_of::<Rule>() + 6 * size_of::<Node>());
        assert!(rules_bytes(&included) > OWL_RL_RULES.len());
        assert!(rules_bytes(&prefixed) >= small + 2000);
    }
}

#[cfg(test)]
mod geometry_analysis_control_tests {
    use super::*;
    use crate::analysis::{AnalysisContext, WitnessMap};
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::StoreOptions;

    #[test]
    fn analysis_cancel_is_returned_by_geometry_before_rule_compilation() {
        let store = Store::in_memory(StoreOptions::default());
        store.load(&[Source::from_bytes(b"<urn:a> <http://www.opengis.net/ont/geosparql#hasGeometry> <urn:g> . <urn:b> <http://www.opengis.net/ont/geosparql#hasGeometry> <urn:h> .".to_vec(),RdfFormat::Turtle,None)]).unwrap();
        let snapshot = store.snapshot();
        let terms = Terms::new(snapshot.clone());
        let base = facts::Base::new(snapshot, &[Id::DEFAULT_GRAPH]).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let context = AnalysisContext::new(
            WitnessMap::new(1, None, stopped.clone(), None),
            None,
            "controlled geometry unit".into(),
        )
        .unwrap();
        let flag = stopped.clone();
        let options = ReasonOptions {
            analysis: Some(context),
            cancel: None,
            progress: Some(Arc::new(move |_, message| {
                if message == "finding default geometries" {
                    flag.store(true, Ordering::Relaxed);
                }
            })),
            ..Default::default()
        };
        let error = default_geometries_for_run(&base, &terms, &Budget::unlimited(), &options)
            .expect_err(
                "the wrapper must stop while constructing defaults, before any engine check",
            );
        assert!(stopped.load(Ordering::Relaxed));
        assert!(
            error.downcast_ref::<MemoryLimitExceeded>().is_some(),
            "{error:#}"
        );
    }
}

#[cfg(test)]
mod default_geometry_changes_tests {
    use super::*;
    use sparkles_core::store::StoreOptions;

    fn nn(iri: &str) -> Term {
        Term::NamedNode(NamedNode::new_unchecked(iri))
    }

    fn intern(txn: &mut sparkles_core::store::WriteTxn<'_>, iri: &str) -> Id {
        txn.intern(&nn(iri)).unwrap()
    }

    fn geo_preds(txn: &mut sparkles_core::store::WriteTxn<'_>) -> (Id, Id) {
        (
            intern(txn, &format!("{GEO}hasGeometry")),
            intern(txn, &format!("{GEO}hasDefaultGeometry")),
        )
    }

    fn make_closure(
        snap: Arc<Snapshot>,
        budget: &Arc<Budget>,
        derived_defaults: &[[u64; 3]],
        warm: bool,
        default_pred: u64,
    ) -> incremental::Closure {
        let terms = Terms::new_in(snap.clone(), budget).unwrap();
        let base = facts::Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap();
        let mut graph = graph::Graph::with_base_in(Arc::new(base), budget).unwrap();
        if !derived_defaults.is_empty() {
            graph
                .try_add_batch(derived_defaults.iter().copied())
                .unwrap();
        }
        let mut closure = incremental::Closure::new(graph, terms).unwrap();
        if warm {
            let mut of = FxHashMap::default();
            for &t in derived_defaults {
                let r = closure.graph.position(&t).expect("inserted default");
                closure.set_flag_with(r, true, true).unwrap();
                of.insert(t[0], t[2]);
            }
            closure.defaults = Some(incremental::Defaults::new(default_pred, of));
        }
        closure.settle().unwrap();
        closure
    }

    /// Reference replay of the original linear `.position(...)` + `swap_remove` cancellation
    /// algorithm over `base_added` and `base_removed`, for exact ordered parity assertions.
    fn reference_reconcile_changes(
        base_added: &[[u64; 3]],
        base_removed: &[[u64; 3]],
        gone: &[[u64; 3]],
        new: &[[u64; 3]],
    ) -> (Vec<[u64; 3]>, Vec<[u64; 3]>) {
        let mut added = base_added.to_vec();
        let mut removed = base_removed.to_vec();
        for &d in gone {
            match added.iter().position(|t| *t == d) {
                Some(i) => {
                    added.swap_remove(i);
                }
                None => removed.push(d),
            }
        }
        for &d in new {
            match removed.iter().position(|t| *t == d) {
                Some(i) => {
                    removed.swap_remove(i);
                }
                None => added.push(d),
            }
        }
        (added, removed)
    }

    #[test]
    fn default_geometry_changes_tier_transitions_warm_and_restored() {
        for warm in [true, false] {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let f_add_same = intern(&mut txn, "http://ex.org/f_add_same").0;
            let f_withdraw_same = intern(&mut txn, "http://ex.org/f_withdraw_same").0;
            let f_add_other = intern(&mut txn, "http://ex.org/f_add_other").0;
            let f_withdraw_other = intern(&mut txn, "http://ex.org/f_withdraw_other").0;
            let f_replace = intern(&mut txn, "http://ex.org/f_replace").0;
            let f_ambiguous = intern(&mut txn, "http://ex.org/f_ambiguous").0;
            let f_unique = intern(&mut txn, "http://ex.org/f_unique").0;
            let f_unchanged = intern(&mut txn, "http://ex.org/f_unchanged").0;

            let g1 = intern(&mut txn, "http://ex.org/g1").0;
            let g2 = intern(&mut txn, "http://ex.org/g2").0;
            let g3 = intern(&mut txn, "http://ex.org/g3").0;
            let g3_alt = intern(&mut txn, "http://ex.org/g3_alt").0;
            let g4_old = intern(&mut txn, "http://ex.org/g4_old").0;
            let g4_new = intern(&mut txn, "http://ex.org/g4_new").0;
            let g5_old = intern(&mut txn, "http://ex.org/g5_old").0;
            let g5_new = intern(&mut txn, "http://ex.org/g5_new").0;
            let g6a = intern(&mut txn, "http://ex.org/g6a").0;
            let g6b = intern(&mut txn, "http://ex.org/g6b").0;
            let g7a = intern(&mut txn, "http://ex.org/g7a").0;
            let g7b = intern(&mut txn, "http://ex.org/g7b").0;
            let g_keep = intern(&mut txn, "http://ex.org/g_keep").0;
            let u_p = intern(&mut txn, "http://ex.org/other").0;
            let u1 = [f_unchanged, u_p, g1];
            let u2 = [f_unchanged, u_p, g2];
            let u3 = [f_unchanged, u_p, g3];
            let v1 = [f_unchanged, u_p, g4_old];
            let v2 = [f_unchanged, u_p, g4_new];
            let v3 = [f_unchanged, u_p, g5_old];

            // State AFTER the update in the store:
            for [s, p, o] in [
                // f_add_same: now has explicit default g1 in addition to hasGeometry g1
                [f_add_same, has.0, g1],
                [f_add_same, default.0, g1],
                // f_withdraw_same: explicit default g2 was deleted, only hasGeometry g2 remains
                [f_withdraw_same, has.0, g2],
                // f_add_other: explicit default g3_alt was added beside hasGeometry g3
                [f_add_other, has.0, g3],
                [f_add_other, default.0, g3_alt],
                // f_withdraw_other: explicit default g4_old was deleted, hasGeometry g4_new remains
                [f_withdraw_other, has.0, g4_new],
                // f_replace: hasGeometry g5_old replaced by g5_new
                [f_replace, has.0, g5_new],
                // f_ambiguous: gained second geometry g6b
                [f_ambiguous, has.0, g6a],
                [f_ambiguous, has.0, g6b],
                // f_unique: lost second geometry g7b, leaving only g7a
                [f_unique, has.0, g7a],
                // f_unchanged: still single geometry g_keep
                [f_unchanged, has.0, g_keep],
            ] {
                txn.insert([Id(s), Id(p), Id(o), Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();

            let snap = store.snapshot();
            let budget = Budget::unlimited();
            // Synthetic defaults that existed BEFORE the update:
            let prior_defaults = [
                [f_add_same, default.0, g1],
                [f_add_other, default.0, g3],
                [f_replace, default.0, g5_old],
                [f_ambiguous, default.0, g6a],
                [f_unchanged, default.0, g_keep],
            ];
            let mut closure = make_closure(snap.clone(), &budget, &prior_defaults, warm, default.0);
            let base = closure.graph.base_arc().unwrap();

            let init_added = vec![
                u1,
                [f_add_same, default.0, g1],
                u2,
                [f_add_other, default.0, g3_alt],
                [f_replace, has.0, g5_new],
                [f_ambiguous, has.0, g6b],
                u3,
            ];
            let init_removed = vec![
                v1,
                [f_withdraw_same, default.0, g2],
                v2,
                [f_withdraw_other, default.0, g4_old],
                [f_replace, has.0, g5_old],
                [f_unique, has.0, g7b],
                v3,
            ];
            let mut ch = maintain::Changes {
                base_added: init_added.clone(),
                base_removed: init_removed.clone(),
                ..Default::default()
            };

            let (touched, touched_held) = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &budget,
                &ReasonOptions::default(),
            )
            .unwrap();

            // Exact ordered parity with reference replay of the old `.position` + `swap_remove` algorithm.
            let mut ref_gone = vec![
                [f_add_same, default.0, g1],
                [f_add_other, default.0, g3],
                [f_replace, default.0, g5_old],
                [f_ambiguous, default.0, g6a],
            ];
            ref_gone.sort_unstable_by_key(|t| t[0]);
            let mut ref_new = vec![
                [f_withdraw_same, default.0, g2],
                [f_withdraw_other, default.0, g4_new],
                [f_replace, default.0, g5_new],
                [f_unique, default.0, g7a],
            ];
            ref_new.sort_unstable_by_key(|t| t[0]);
            let (ref_added, ref_removed) =
                reference_reconcile_changes(&init_added, &init_removed, &ref_gone, &ref_new);
            assert_eq!(
                ch.base_added, ref_added,
                "warm={warm}: exact base_added order"
            );
            assert_eq!(
                ch.base_removed, ref_removed,
                "warm={warm}: exact base_removed order"
            );

            // Tier transitions:
            assert!(
                closure
                    .graph
                    .position(&[f_add_same, default.0, g1])
                    .is_none(),
                "warm={warm}: explicit default added must be killed from derived tier"
            );
            let r_withdraw = closure
                .graph
                .position(&[f_withdraw_same, default.0, g2])
                .expect("withdrawn explicit default must enter derived tier");
            assert!(
                closure.flagged(r_withdraw),
                "warm={warm}: withdrawn explicit default must be flagged explicit"
            );
            let r_keep = closure
                .graph
                .position(&[f_unchanged, default.0, g_keep])
                .expect("unchanged default stays in derived tier");
            assert!(
                closure.flagged(r_keep),
                "warm={warm}: unchanged default must be flagged explicit"
            );

            // `defaults` matches exact post-update synthetic defaults.
            let defaults = closure.defaults.as_ref().expect("defaults populated");
            let mut got_defaults: Vec<_> = defaults.facts().collect();
            got_defaults.sort_unstable();
            let mut expected_defaults = vec![
                [f_withdraw_same, default.0, g2],
                [f_withdraw_other, default.0, g4_new],
                [f_replace, default.0, g5_new],
                [f_unique, default.0, g7a],
                [f_unchanged, default.0, g_keep],
            ];
            expected_defaults.sort_unstable();
            assert_eq!(got_defaults, expected_defaults, "warm={warm}");

            // `touched` is exact `gone` followed by `new` in ascending feature order.
            let mut expected_touched = ref_gone;
            expected_touched.extend(ref_new);
            assert_eq!(
                touched, expected_touched,
                "warm={warm}: exact touched order"
            );

            drop(touched_held);
            drop(base);
            drop(closure);
            assert_eq!(budget.used(), 0, "warm={warm}: no leaked budget charge");
        }
    }

    #[test]
    fn default_geometry_changes_swap_remove_order_parity_with_duplicates_and_mixed_appends() {
        for warm in [true, false] {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let f1 = intern(&mut txn, "http://ex.org/sr_f1").0;
            let f2 = intern(&mut txn, "http://ex.org/sr_f2").0;
            let f3 = intern(&mut txn, "http://ex.org/sr_f3").0;
            let f4 = intern(&mut txn, "http://ex.org/sr_f4").0;
            let f5 = intern(&mut txn, "http://ex.org/sr_f5").0;
            let g1 = intern(&mut txn, "http://ex.org/sr_g1").0;
            let g2 = intern(&mut txn, "http://ex.org/sr_g2").0;
            let g3 = intern(&mut txn, "http://ex.org/sr_g3").0;
            let g4 = intern(&mut txn, "http://ex.org/sr_g4").0;
            let g5a = intern(&mut txn, "http://ex.org/sr_g5a").0;
            let g5b = intern(&mut txn, "http://ex.org/sr_g5b").0;
            let p = intern(&mut txn, "http://ex.org/sr_p").0;
            let u1 = [f1, p, g1];
            let u2 = [f1, p, g2];
            let u3 = [f2, p, g1];
            let v1 = [f2, p, g2];
            let v2 = [f3, p, g3];

            // f1, f2: explicit defaults added (both cancel from base_added; f2 has duplicate copies
            //         and one copy sits at the tail so swap_remove(f1) moves the tail copy of f2
            //         into slot 0 before f2 cancels).
            // f3, f4: explicit defaults withdrawn (cancel from base_removed; f3 has duplicates).
            // f5: gained second geometry g5b so synthetic default g5a is appended to base_removed,
            //     and subsequent withdrawal cancellation of f3/f4 moves that appended removal into
            //     an earlier slot of base_removed!
            for [s, pred, o] in [
                [f1, has.0, g1],
                [f1, default.0, g1],
                [f2, has.0, g2],
                [f2, default.0, g2],
                [f3, has.0, g3],
                [f4, has.0, g4],
                [f5, has.0, g5a],
                [f5, has.0, g5b],
            ] {
                txn.insert([Id(s), Id(pred), Id(o), Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();

            let snap = store.snapshot();
            let budget = Budget::unlimited();
            let d_f1 = [f1, default.0, g1];
            let d_f2 = [f2, default.0, g2];
            let d_f3 = [f3, default.0, g3];
            let d_f4 = [f4, default.0, g4];
            let d_f5 = [f5, default.0, g5a];
            let mut closure =
                make_closure(snap.clone(), &budget, &[d_f1, d_f2, d_f5], warm, default.0);
            let base = closure.graph.base_arc().unwrap();

            // Place d_f1 at index 0 and duplicate d_f2 at index 2 AND the tail (last index) so
            // cancelling d_f1 moves the tail d_f2 into index 0 before d_f2 is cancelled.
            let init_added = vec![d_f1, u1, d_f2, u2, [f5, has.0, g5b], u3, d_f2];
            let init_removed = vec![v1, d_f3, v2, d_f3, d_f4];
            let mut ch = maintain::Changes {
                base_added: init_added.clone(),
                base_removed: init_removed.clone(),
                ..Default::default()
            };

            let (_touched, touched_held) = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &budget,
                &ReasonOptions::default(),
            )
            .unwrap();

            let mut ref_gone = vec![d_f1, d_f2, d_f5];
            ref_gone.sort_unstable_by_key(|t| t[0]);
            let mut ref_new = vec![d_f3, d_f4];
            ref_new.sort_unstable_by_key(|t| t[0]);
            let (ref_added, ref_removed) =
                reference_reconcile_changes(&init_added, &init_removed, &ref_gone, &ref_new);

            assert_eq!(
                ch.base_added, ref_added,
                "warm={warm}: exact swap_remove parity on base_added with tail-moved duplicates"
            );
            assert_eq!(
                ch.base_removed, ref_removed,
                "warm={warm}: exact swap_remove parity on base_removed with appended synthetic removal"
            );
            // Specifically verify the appended synthetic removal `d_f5` was moved into slot 1 by
            // `swap_remove` when `d_f3` cancelled, matching the original algorithm.
            assert_eq!(ch.base_removed[1], d_f5, "warm={warm}");
            assert!(closure.graph.position(&d_f1).is_none());
            assert!(closure.graph.position(&d_f2).is_none());
            assert!(closure.flagged(closure.graph.position(&d_f3).unwrap()));
            assert!(closure.flagged(closure.graph.position(&d_f4).unwrap()));

            drop(touched_held);
            drop(base);
            drop(closure);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn default_geometry_changes_bulk_withdrawals_batch_into_constant_runs() {
        for warm in [true, false] {
            for with_seed in [false, true] {
                let mut observed_runs = Vec::new();
                for n in [256usize, 1_024, 4_096] {
                    let store = Store::in_memory(StoreOptions::default());
                    let mut txn = store.write();
                    let (has, default) = geo_preds(&mut txn);
                    let mut seed_defaults = Vec::new();
                    if with_seed {
                        for s in 0..8 {
                            let sf = intern(&mut txn, &format!("http://ex.org/seed_f/{s}")).0;
                            let sg = intern(&mut txn, &format!("http://ex.org/seed_g/{s}")).0;
                            txn.insert([Id(sf), has, Id(sg), Id::DEFAULT_GRAPH])
                                .unwrap();
                            seed_defaults.push([sf, default.0, sg]);
                        }
                    }
                    let mut features = Vec::with_capacity(n);
                    let mut geoms = Vec::with_capacity(n);
                    for i in 0..n {
                        let f = intern(&mut txn, &format!("http://ex.org/bw_f/{i}")).0;
                        let g = intern(&mut txn, &format!("http://ex.org/bw_g/{i}")).0;
                        txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                        features.push(f);
                        geoms.push(g);
                    }
                    txn.commit().unwrap();

                    let snap = store.snapshot();
                    let budget = Budget::unlimited();
                    let mut closure =
                        make_closure(snap.clone(), &budget, &seed_defaults, warm, default.0);
                    let runs_before = closure
                        .graph
                        .tier()
                        .rel(default.0)
                        .map_or(0, |r| r.subj.runs().len());
                    let base = closure.graph.base_arc().unwrap();
                    let mut ch = maintain::Changes {
                        base_removed: (0..n).map(|i| [features[i], default.0, geoms[i]]).collect(),
                        ..Default::default()
                    };

                    let (touched, touched_held) = default_geometry_changes(
                        &base,
                        &mut closure,
                        &mut ch,
                        &budget,
                        &ReasonOptions::default(),
                    )
                    .unwrap();
                    assert_eq!(touched.len(), n);
                    assert!(ch.base_added.is_empty());
                    assert!(ch.base_removed.is_empty());

                    let rel = closure
                        .graph
                        .tier()
                        .rel(default.0)
                        .expect("default geometry relation present");
                    let subj_runs = rel.subj.runs().len();
                    let obj_runs = rel.obj.runs().len();
                    assert!(
                        subj_runs <= runs_before + 1 && obj_runs <= runs_before + 1,
                        "warm={warm} with_seed={with_seed} n={n}: expected at most {} runs (single batched insert), got subj={subj_runs} obj={obj_runs}",
                        runs_before + 1
                    );
                    observed_runs.push((subj_runs, obj_runs));

                    for i in 0..n {
                        let r = closure
                            .graph
                            .position(&[features[i], default.0, geoms[i]])
                            .expect("withdrawn default added to derived tier");
                        assert!(closure.flagged(r));
                    }

                    drop(touched_held);
                    drop(base);
                    drop(closure);
                    assert_eq!(budget.used(), 0);
                }
                // Run count must stay constant (O(1)) across 256, 1024, and 4096 withdrawals.
                assert_eq!(observed_runs[0], observed_runs[1]);
                assert_eq!(observed_runs[1], observed_runs[2]);
            }
        }
    }

    #[test]
    fn default_geometry_changes_scales_linearly_across_ten_thousand_features() {
        const N: usize = 10_000;
        for warm in [true, false] {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut features = Vec::with_capacity(N);
            let mut old_geoms = Vec::with_capacity(N);
            let mut new_geoms = Vec::with_capacity(N);
            for i in 0..N {
                let f = intern(&mut txn, &format!("http://ex.org/f/{i}")).0;
                let g_old = intern(&mut txn, &format!("http://ex.org/g_old/{i}")).0;
                let g_new = intern(&mut txn, &format!("http://ex.org/g_new/{i}")).0;
                txn.insert([Id(f), has, Id(g_new), Id::DEFAULT_GRAPH])
                    .unwrap();
                features.push(f);
                old_geoms.push(g_old);
                new_geoms.push(g_new);
            }
            txn.commit().unwrap();

            let snap = store.snapshot();
            let budget = Budget::unlimited();
            let prior_defaults: Vec<[u64; 3]> = (0..N)
                .map(|i| [features[i], default.0, old_geoms[i]])
                .collect();
            let mut closure = make_closure(snap.clone(), &budget, &prior_defaults, warm, default.0);
            let base = closure.graph.base_arc().unwrap();

            // Round 1: replace unique hasGeometry across all 10,000 features.
            let mut ch = maintain::Changes {
                base_added: (0..N).map(|i| [features[i], has.0, new_geoms[i]]).collect(),
                base_removed: (0..N).map(|i| [features[i], has.0, old_geoms[i]]).collect(),
                ..Default::default()
            };
            let (touched, touched_held) = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &budget,
                &ReasonOptions::default(),
            )
            .unwrap();
            assert_eq!(touched.len(), 2 * N, "warm={warm}");
            assert_eq!(ch.base_added.len(), 2 * N, "warm={warm}");
            assert_eq!(ch.base_removed.len(), 2 * N, "warm={warm}");
            let defaults = closure.defaults.as_ref().unwrap();
            assert_eq!(defaults.of.len(), N, "warm={warm}");
            for i in 0..N {
                assert_eq!(defaults.of.get(&features[i]), Some(&new_geoms[i]));
            }
            drop(touched_held);
            drop(base);
            drop(closure);
            assert_eq!(budget.used(), 0);

            // Round 2: cancel 5,000 explicit default additions and 5,000 explicit default withdrawals.
            let half = N / 2;
            let mut txn = store.write();
            for i in 0..half {
                txn.insert([
                    Id(features[i]),
                    default,
                    Id(new_geoms[i]),
                    Id::DEFAULT_GRAPH,
                ])
                .unwrap();
            }
            txn.commit().unwrap();
            let snap2 = store.snapshot();
            // Prior state: first half had synthetic default new_geoms[i], second half had explicit default new_geoms[i].
            let prior_round2: Vec<[u64; 3]> = (0..half)
                .map(|i| [features[i], default.0, new_geoms[i]])
                .collect();
            let mut closure2 = make_closure(snap2.clone(), &budget, &prior_round2, warm, default.0);
            let base2 = closure2.graph.base_arc().unwrap();
            let mut ch2 = maintain::Changes {
                base_added: (0..half)
                    .map(|i| [features[i], default.0, new_geoms[i]])
                    .collect(),
                base_removed: (half..N)
                    .map(|i| [features[i], default.0, new_geoms[i]])
                    .collect(),
                ..Default::default()
            };
            let (touched2, touched_held2) = default_geometry_changes(
                &base2,
                &mut closure2,
                &mut ch2,
                &budget,
                &ReasonOptions::default(),
            )
            .unwrap();
            assert_eq!(touched2.len(), N, "warm={warm}");
            assert!(
                ch2.base_added.is_empty(),
                "warm={warm}: all 5,000 explicit additions cancel"
            );
            assert!(
                ch2.base_removed.is_empty(),
                "warm={warm}: all 5,000 explicit withdrawals cancel"
            );
            let defaults2 = closure2.defaults.as_ref().unwrap();
            assert_eq!(defaults2.of.len(), half, "warm={warm}");
            for i in 0..half {
                assert!(
                    closure2
                        .graph
                        .position(&[features[i], default.0, new_geoms[i]])
                        .is_none()
                );
                assert!(!defaults2.of.contains_key(&features[i]));
            }
            for i in half..N {
                let r = closure2
                    .graph
                    .position(&[features[i], default.0, new_geoms[i]])
                    .expect("withdrawn default enters derived tier");
                assert!(closure2.flagged(r));
                assert_eq!(defaults2.of.get(&features[i]), Some(&new_geoms[i]));
            }
            drop(touched_held2);
            drop(base2);
            drop(closure2);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn materialize_incremental_geo_defaults_many_features_warm_and_restored() {
        const N: usize = 3_000;
        let profile = Profile::Rules(format!(
            "[use: (?f <{GEO}hasDefaultGeometry> ?g) -> (?f <http://ex.org/resolved> ?g)]"
        ));
        let extras = Extras {
            geo_default_geometry: true,
            ..Default::default()
        };

        let inferred_triples = |store: &Store| -> Vec<Triple> {
            let snap = store.snapshot();
            let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
                return Vec::new();
            };
            let mut out: Vec<Triple> = snap
                .scan_keys(Perm::Gspo, &[g.0])
                .unwrap()
                .into_iter()
                .map(|k| {
                    let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
                    Triple::new(q.subject, q.predicate, q.object)
                })
                .collect();
            out.sort_by_key(ToString::to_string);
            out
        };

        let full_inferred_triples = |store: &Store| -> Vec<Triple> {
            let (mut out, _) = infer_with_extras(
                store.snapshot(),
                &profile,
                &extras,
                &ReasonOptions::default(),
            )
            .unwrap();
            out.sort_by_key(ToString::to_string);
            out
        };

        let dir = tempfile::tempdir().unwrap();
        let persistent = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
        let mem = Store::in_memory(StoreOptions::default());

        for (label, store, cache) in [
            ("warm", mem, Some(Cache::new(1 << 20))),
            ("restored", persistent, None),
        ] {
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut features = Vec::with_capacity(N);
            let mut old_geoms = Vec::with_capacity(N);
            let mut new_geoms = Vec::with_capacity(N);
            for i in 0..N {
                let f = intern(&mut txn, &format!("http://ex.org/f/{i}"));
                let g_old = intern(&mut txn, &format!("http://ex.org/g_old/{i}"));
                let g_new = intern(&mut txn, &format!("http://ex.org/g_new/{i}"));
                txn.insert([f, has, g_old, Id::DEFAULT_GRAPH]).unwrap();
                features.push(f);
                old_geoms.push(g_old);
                new_geoms.push(g_new);
            }
            txn.commit().unwrap();

            let go = |since: Option<u64>| {
                materialize_incremental(
                    &store,
                    &profile,
                    &extras,
                    Incremental {
                        since,
                        cache: cache.as_ref(),
                    },
                    &ReasonOptions::default(),
                )
                .unwrap_or_else(|e| panic!("{label}: {e:#}"))
            };

            let r0 = go(None);
            assert_eq!(r0.inferred, (2 * N) as u64, "{label}");
            let mut since = r0.receipt.unwrap().commit.seq;

            // Step 1: replace unique hasGeometry across all N features (total explicit = 6,000 < 10,000).
            let mut txn = store.write();
            for i in 0..N {
                txn.delete([features[i], has, old_geoms[i], Id::DEFAULT_GRAPH])
                    .unwrap();
                txn.insert([features[i], has, new_geoms[i], Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();

            let r1 = go(Some(since));
            assert_eq!(
                r1.method,
                Method::Incremental,
                "{label} replace: {:?}",
                r1.fallback
            );
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} replace parity"
            );
            since = r1.receipt.unwrap().commit.seq;

            // Step 2: explicitly assert geo:hasDefaultGeometry for half the features.
            let half = N / 2;
            let mut txn = store.write();
            for i in 0..half {
                txn.insert([features[i], default, new_geoms[i], Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();

            let r2 = go(Some(since));
            assert_eq!(
                r2.method,
                Method::Incremental,
                "{label} add explicit: {:?}",
                r2.fallback
            );
            assert_eq!(
                r2.inferred,
                (2 * N - half) as u64,
                "{label} add explicit count"
            );
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} add explicit parity"
            );
            since = r2.receipt.unwrap().commit.seq;

            // Step 3: withdraw explicit geo:hasDefaultGeometry for those half features.
            let mut txn = store.write();
            for i in 0..half {
                txn.delete([features[i], default, new_geoms[i], Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();

            let r3 = go(Some(since));
            assert_eq!(
                r3.method,
                Method::Incremental,
                "{label} withdraw explicit: {:?}",
                r3.fallback
            );
            assert_eq!(
                r3.inferred,
                (2 * N) as u64,
                "{label} withdraw explicit count"
            );
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} withdraw explicit parity"
            );
        }
    }

    #[test]
    fn default_geometry_changes_refuses_tight_memory_budget_for_indexes() {
        const N: usize = 2_000;

        // 1. Restored closure: refuse when budget cannot admit the subject index for removed/added geo facts.
        {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut features = Vec::with_capacity(N);
            let mut old_geoms = Vec::with_capacity(N);
            let mut new_geoms = Vec::with_capacity(N);
            for i in 0..N {
                let f = intern(&mut txn, &format!("http://ex.org/rb_f/{i}")).0;
                let g_old = intern(&mut txn, &format!("http://ex.org/rb_old/{i}")).0;
                let g_new = intern(&mut txn, &format!("http://ex.org/rb_new/{i}")).0;
                txn.insert([Id(f), has, Id(g_new), Id::DEFAULT_GRAPH])
                    .unwrap();
                features.push(f);
                old_geoms.push(g_old);
                new_geoms.push(g_new);
            }
            txn.commit().unwrap();

            let snap = store.snapshot();
            let prior_defaults: Vec<[u64; 3]> = (0..N)
                .map(|i| [features[i], default.0, old_geoms[i]])
                .collect();

            // Measure unlimited peak vs baseline closure heap to place a tight limit right inside reconciliation.
            let probe_budget = Budget::unlimited();
            let mut probe_closure = make_closure(
                snap.clone(),
                &probe_budget,
                &prior_defaults,
                false,
                default.0,
            );
            let base_used = probe_budget.used();
            let probe_base = probe_closure.graph.base_arc().unwrap();
            let mut probe_ch = maintain::Changes {
                base_added: (0..N).map(|i| [features[i], has.0, new_geoms[i]]).collect(),
                base_removed: (0..N).map(|i| [features[i], has.0, old_geoms[i]]).collect(),
                ..Default::default()
            };
            let (_t, th) = default_geometry_changes(
                &probe_base,
                &mut probe_closure,
                &mut probe_ch,
                &probe_budget,
                &ReasonOptions::default(),
            )
            .unwrap();
            let peak_delta = probe_budget.peak() - base_used;
            assert!(
                peak_delta >= 2 * N * size_of::<[u64; 3]>(),
                "restored reconciliation must charge subject index bytes (delta={peak_delta})"
            );
            drop(th);
            drop(probe_base);
            drop(probe_closure);
            assert_eq!(probe_budget.used(), 0);

            // Set limit above baseline + changed_bytes, but below what the subject index requires.
            let tight_limit = base_used + 2 * N * size_of::<u64>() + 4096;
            assert!(tight_limit < base_used + peak_delta);
            let tight_budget = Budget::new(Some(tight_limit));
            let mut closure = make_closure(
                snap.clone(),
                &tight_budget,
                &prior_defaults,
                false,
                default.0,
            );
            let base = closure.graph.base_arc().unwrap();
            let mut ch = maintain::Changes {
                base_added: (0..N).map(|i| [features[i], has.0, new_geoms[i]]).collect(),
                base_removed: (0..N).map(|i| [features[i], has.0, old_geoms[i]]).collect(),
                ..Default::default()
            };
            let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
            let added_before = ch.base_added.clone();
            let removed_before = ch.base_removed.clone();
            let err = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &tight_budget,
                &ReasonOptions::default(),
            )
            .expect_err("restored reconciliation must refuse tight memory budget");
            assert!(
                err.downcast_ref::<MemoryLimitExceeded>().is_some(),
                "expected MemoryLimitExceeded, got: {err:#}"
            );
            assert!(
                closure.defaults.is_none(),
                "restored refusal must not publish partial defaults"
            );
            assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
            assert_eq!(ch.base_added, added_before);
            assert_eq!(ch.base_removed, removed_before);
            drop(base);
            drop(closure);
            assert_eq!(tight_budget.used(), 0, "no budget leak on refusal");
        }

        // 2. Warm closure: refuse when budget cannot admit the triple-identity cancellation index.
        {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut features = Vec::with_capacity(N);
            let mut geoms = Vec::with_capacity(N);
            for i in 0..N {
                let f = intern(&mut txn, &format!("http://ex.org/wb_f/{i}")).0;
                let g = intern(&mut txn, &format!("http://ex.org/wb_g/{i}")).0;
                txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                txn.insert([Id(f), default, Id(g), Id::DEFAULT_GRAPH])
                    .unwrap();
                features.push(f);
                geoms.push(g);
            }
            txn.commit().unwrap();

            let snap = store.snapshot();
            let prior_defaults: Vec<[u64; 3]> =
                (0..N).map(|i| [features[i], default.0, geoms[i]]).collect();
            let index_bytes =
                budget::table_bytes(budget::table_capacity(N), size_of::<([u64; 3], usize)>());

            let probe_budget = Budget::unlimited();
            let mut probe_closure = make_closure(
                snap.clone(),
                &probe_budget,
                &prior_defaults,
                true,
                default.0,
            );
            let base_used = probe_budget.used();
            let probe_base = probe_closure.graph.base_arc().unwrap();
            let mut probe_ch = maintain::Changes {
                base_added: (0..N).map(|i| [features[i], default.0, geoms[i]]).collect(),
                ..Default::default()
            };
            let (_t, th) = default_geometry_changes(
                &probe_base,
                &mut probe_closure,
                &mut probe_ch,
                &probe_budget,
                &ReasonOptions::default(),
            )
            .unwrap();
            let peak_delta = probe_budget.peak() - base_used;
            assert!(
                peak_delta >= index_bytes,
                "warm reconciliation must charge triple-identity index bytes (delta={peak_delta}, index={index_bytes})"
            );
            drop(th);
            drop(probe_base);
            drop(probe_closure);
            assert_eq!(probe_budget.used(), 0);

            // Allow baseline + changed + gone + touched, but refuse added_idx.
            let tight_limit = base_used + N * size_of::<[u64; 3]>() + index_bytes / 2;
            assert!(tight_limit < base_used + peak_delta);
            let tight_budget = Budget::new(Some(tight_limit));
            let mut closure = make_closure(
                snap.clone(),
                &tight_budget,
                &prior_defaults,
                true,
                default.0,
            );
            let base = closure.graph.base_arc().unwrap();
            let mut ch = maintain::Changes {
                base_added: (0..N).map(|i| [features[i], default.0, geoms[i]]).collect(),
                ..Default::default()
            };
            let defaults_before = closure.defaults.as_ref().map(|d| d.of.clone());
            let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
            let added_before = ch.base_added.clone();
            let removed_before = ch.base_removed.clone();
            let err = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &tight_budget,
                &ReasonOptions::default(),
            )
            .expect_err("warm reconciliation must refuse tight memory budget");
            let mem_err = err
                .downcast_ref::<MemoryLimitExceeded>()
                .unwrap_or_else(|| panic!("expected MemoryLimitExceeded, got: {err:#}"));
            assert!(
                mem_err
                    .context
                    .contains("reconciling the GeoSPARQL default geometries"),
                "unexpected error context: {mem_err}"
            );
            assert_eq!(
                closure.defaults.as_ref().map(|d| d.of.clone()),
                defaults_before,
                "warm added_idx refusal must preserve closure.defaults"
            );
            assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
            assert_eq!(ch.base_added, added_before);
            assert_eq!(ch.base_removed, removed_before);
            drop(base);
            drop(closure);
            assert_eq!(tight_budget.used(), 0, "no budget leak on refusal");
        }

        // 3. Warm closure: refuse when budget cannot admit the withdrawal cancellation index (`removed_idx`).
        {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut features = Vec::with_capacity(N);
            let mut geoms = Vec::with_capacity(N);
            for i in 0..N {
                let f = intern(&mut txn, &format!("http://ex.org/ww_f/{i}")).0;
                let g = intern(&mut txn, &format!("http://ex.org/ww_g/{i}")).0;
                txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                features.push(f);
                geoms.push(g);
            }
            txn.commit().unwrap();

            let snap = store.snapshot();
            let index_bytes =
                budget::table_bytes(budget::table_capacity(N), size_of::<([u64; 3], usize)>());

            let probe_budget = Budget::unlimited();
            let mut probe_closure = make_closure(snap.clone(), &probe_budget, &[], true, default.0);
            let base_used = probe_budget.used();
            let probe_base = probe_closure.graph.base_arc().unwrap();
            let mut probe_ch = maintain::Changes {
                base_removed: (0..N).map(|i| [features[i], default.0, geoms[i]]).collect(),
                ..Default::default()
            };
            let (_t, th) = default_geometry_changes(
                &probe_base,
                &mut probe_closure,
                &mut probe_ch,
                &probe_budget,
                &ReasonOptions::default(),
            )
            .unwrap();
            let peak_delta = probe_budget.peak() - base_used;
            assert!(
                peak_delta >= index_bytes,
                "warm withdrawal must charge removed_idx bytes (delta={peak_delta}, index={index_bytes})"
            );
            drop(th);
            drop(probe_base);
            drop(probe_closure);
            assert_eq!(probe_budget.used(), 0);

            let defaults_table_bytes =
                budget::table_bytes(budget::table_capacity(N), size_of::<(u64, u64)>());
            // Allow closure + defaults growth + changed + new + touched, but refuse `removed_idx`.
            let tight_limit =
                base_used + defaults_table_bytes + N * size_of::<[u64; 3]>() + index_bytes / 2;
            let tight_limit = tight_limit.min(base_used + peak_delta - 1);
            let tight_budget = Budget::new(Some(tight_limit));
            let mut closure = make_closure(snap.clone(), &tight_budget, &[], true, default.0);
            let base = closure.graph.base_arc().unwrap();
            let mut ch = maintain::Changes {
                base_removed: (0..N).map(|i| [features[i], default.0, geoms[i]]).collect(),
                ..Default::default()
            };
            let defaults_before = closure.defaults.as_ref().map(|d| d.of.clone());
            let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
            let added_before = ch.base_added.clone();
            let removed_before = ch.base_removed.clone();
            let err = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &tight_budget,
                &ReasonOptions::default(),
            )
            .expect_err("warm withdrawal reconciliation must refuse tight memory budget");
            let mem_err = err
                .downcast_ref::<MemoryLimitExceeded>()
                .unwrap_or_else(|| panic!("expected MemoryLimitExceeded, got: {err:#}"));
            assert!(
                mem_err
                    .context
                    .contains("reconciling the GeoSPARQL default geometries"),
                "unexpected error context: {mem_err}"
            );
            assert_eq!(
                closure.defaults.as_ref().map(|d| d.of.clone()),
                defaults_before,
                "warm removed_idx refusal must preserve closure.defaults"
            );
            assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
            assert_eq!(ch.base_added, added_before);
            assert_eq!(ch.base_removed, removed_before);
            drop(base);
            drop(closure);
            assert_eq!(tight_budget.used(), 0, "no budget leak on refusal");
        }

        // 4. End-to-end `materialize_incremental` refuses cleanly when `max_memory` cannot cover reconciliation.
        {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
            let mut txn = store.write();
            let (has, _default) = geo_preds(&mut txn);
            let mut features = Vec::with_capacity(N);
            let mut old_geoms = Vec::with_capacity(N);
            let mut new_geoms = Vec::with_capacity(N);
            for i in 0..N {
                let f = intern(&mut txn, &format!("http://ex.org/e2e_f/{i}"));
                let g_old = intern(&mut txn, &format!("http://ex.org/e2e_old/{i}"));
                let g_new = intern(&mut txn, &format!("http://ex.org/e2e_new/{i}"));
                txn.insert([f, has, g_old, Id::DEFAULT_GRAPH]).unwrap();
                features.push(f);
                old_geoms.push(g_old);
                new_geoms.push(g_new);
            }
            txn.commit().unwrap();

            let extras = Extras {
                geo_default_geometry: true,
                ..Default::default()
            };
            let r0 = materialize_incremental(
                &store,
                &Profile::RdfsSimple,
                &extras,
                Incremental {
                    since: None,
                    cache: None,
                },
                &ReasonOptions::default(),
            )
            .unwrap();
            let since = r0.receipt.unwrap().commit.seq;

            let mut txn = store.write();
            for i in 0..N {
                txn.delete([features[i], has, old_geoms[i], Id::DEFAULT_GRAPH])
                    .unwrap();
                txn.insert([features[i], has, new_geoms[i], Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();

            let tight_opts = ReasonOptions {
                max_memory: Some(256 << 10),
                ..Default::default()
            };
            let err = materialize_incremental(
                &store,
                &Profile::RdfsSimple,
                &extras,
                Incremental {
                    since: Some(since),
                    cache: None,
                },
                &tight_opts,
            )
            .expect_err("tight max_memory must refuse incremental geo reconciliation");
            assert!(
                err.downcast_ref::<MemoryLimitExceeded>().is_some(),
                "expected MemoryLimitExceeded, got: {err:#}"
            );
        }

        // 5. Deletion-heavy warm defaults map: tombstones reduce `capacity()` below the live
        //    64-bucket allocation (e.g. `len == capacity() <= 28`), and rebuilding into a fresh
        //    map admits the exact replacement allocation upfront while avoiding tombstone-induced
        //    over-allocation.
        {
            const INIT: usize = 56;
            const CHURN_LIMIT: usize = 256;
            for add_count in [1usize, 9] {
                let store = Store::in_memory(StoreOptions::default());
                let mut txn = store.write();
                let (has, default) = geo_preds(&mut txn);
                let mut all_features = Vec::with_capacity(INIT + CHURN_LIMIT + add_count);
                let mut all_geoms = Vec::with_capacity(INIT + CHURN_LIMIT + add_count);
                for i in 0..(INIT + CHURN_LIMIT + add_count) {
                    let f = intern(&mut txn, &format!("http://ex.org/tomb_f/{add_count}/{i}")).0;
                    let g = intern(&mut txn, &format!("http://ex.org/tomb_g/{add_count}/{i}")).0;
                    all_features.push(f);
                    all_geoms.push(g);
                }

                // Construct a 64-bucket table (nominal capacity 56), then remove dense entries
                // (refilling any freed EMPTY slot) until tombstones drive `len == capacity() <= 28`
                // while all 64 buckets remain allocated.
                let mut template_of: FxHashMap<u64, u64> =
                    FxHashMap::with_capacity_and_hasher(INIT, Default::default());
                for i in 0..INIT {
                    template_of.insert(all_features[i], all_geoms[i]);
                }
                assert_eq!(template_of.capacity(), 56);
                let mut live_indices: Vec<usize> = (0..INIT).collect();
                let mut next_idx = INIT;
                let mut cursor = 0usize;
                while template_of.capacity() > 28 && cursor < live_indices.len() {
                    let k_idx = live_indices[cursor];
                    cursor += 1;
                    template_of.remove(&all_features[k_idx]);
                    while template_of.len() < template_of.capacity() {
                        assert!(next_idx < INIT + CHURN_LIMIT);
                        template_of.insert(all_features[next_idx], all_geoms[next_idx]);
                        live_indices.push(next_idx);
                        next_idx += 1;
                    }
                }
                let tomb_len = template_of.len();
                assert_eq!(template_of.capacity(), tomb_len);
                assert!(
                    tomb_len <= 28,
                    "expected tombstones to drive capacity <= 28, got {tomb_len}"
                );

                // Populate the store with surviving features plus `add_count` brand-new features.
                let new_start = next_idx;
                for (&f, &g) in &template_of {
                    txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                }
                for i in new_start..(new_start + add_count) {
                    txn.insert([
                        Id(all_features[i]),
                        has,
                        Id(all_geoms[i]),
                        Id::DEFAULT_GRAPH,
                    ])
                    .unwrap();
                }
                txn.commit().unwrap();

                let snap = store.snapshot();
                let make_tombstoned_closure = |budget: &Arc<Budget>| {
                    let terms = Terms::new_in(snap.clone(), budget).unwrap();
                    let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
                    let graph = graph::Graph::with_base_in(Arc::new(base), budget).unwrap();
                    let mut closure = incremental::Closure::new(graph, terms).unwrap();
                    let mut of: FxHashMap<u64, u64> =
                        FxHashMap::with_capacity_and_hasher(INIT, Default::default());
                    for i in 0..INIT {
                        of.insert(all_features[i], all_geoms[i]);
                    }
                    let mut defaults = incremental::Defaults::new(default.0, of);
                    let mut live: Vec<usize> = (0..INIT).collect();
                    let mut nxt = INIT;
                    let mut cur = 0usize;
                    while defaults.of.capacity() > 28 && cur < live.len() {
                        let k_idx = live[cur];
                        cur += 1;
                        defaults.of.remove(&all_features[k_idx]);
                        while defaults.of.len() < defaults.of.capacity() {
                            defaults.of.insert(all_features[nxt], all_geoms[nxt]);
                            live.push(nxt);
                            nxt += 1;
                        }
                    }
                    assert_eq!(defaults.of.len(), tomb_len);
                    assert_eq!(defaults.of.capacity(), tomb_len);
                    assert_eq!(defaults.phys_cap(), 56);
                    closure.defaults = Some(defaults);
                    closure.settle().unwrap();
                    closure
                };

                let added_changes: Vec<[u64; 3]> = (new_start..(new_start + add_count))
                    .map(|i| [all_features[i], has.0, all_geoms[i]])
                    .collect();
                let final_len = tomb_len + add_count;
                let expected_target_items = final_len + (final_len / 2).max(8);
                let expected_new_cap = budget::table_capacity(expected_target_items);
                let expected_new_bytes =
                    budget::table_bytes(expected_new_cap, size_of::<(u64, u64)>());

                // Probe with a tiny-step budget so `used()` tracks exact live charges closely.
                let probe_budget = Budget::new(Some(1 << 20));
                let mut probe_closure = make_tombstoned_closure(&probe_budget);
                let closure_heap = probe_closure.heap_bytes();
                let base_used = probe_budget.used();
                let probe_base = probe_closure.graph.base_arc().unwrap();
                let mut probe_ch = maintain::Changes {
                    base_added: added_changes.clone(),
                    ..Default::default()
                };
                let (_t, th) = default_geometry_changes(
                    &probe_base,
                    &mut probe_closure,
                    &mut probe_ch,
                    &probe_budget,
                    &ReasonOptions::default(),
                )
                .unwrap();
                let rebuilt_defaults = probe_closure.defaults.as_ref().unwrap();
                assert_eq!(rebuilt_defaults.of.len(), final_len);
                assert_eq!(
                    rebuilt_defaults.of.capacity(),
                    expected_new_cap,
                    "rebuilt defaults map must be tombstone-free with exact nominal capacity"
                );
                let peak_delta = probe_budget.peak() - base_used;
                assert!(
                    peak_delta >= expected_new_bytes,
                    "add_count={add_count}: must admit full replacement table ({expected_new_bytes} B) overlapping old table (delta={peak_delta})"
                );
                drop(th);
                drop(probe_base);
                drop(probe_closure);
                assert_eq!(probe_budget.used(), 0);

                // Tight budget strictly below the overlapping replacement peak (with margin for
                // `Terms::new_in`'s `DateTime::now()` fractional-second string length) must
                // refuse before rebuilding.
                let tight_limit = closure_heap + expected_new_bytes - 32;
                let tight_budget = Budget::new(Some(tight_limit));
                let mut closure = make_tombstoned_closure(&tight_budget);
                assert!(
                    tight_budget.available() < expected_new_bytes,
                    "add_count={add_count}: available={} must be < expected_new_bytes={expected_new_bytes}",
                    tight_budget.available()
                );
                let base = closure.graph.base_arc().unwrap();
                let mut ch = maintain::Changes {
                    base_added: added_changes,
                    ..Default::default()
                };
                let defaults_before = closure
                    .defaults
                    .as_ref()
                    .map(|d| (d.phys_cap(), d.of.clone()));
                let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
                let added_before = ch.base_added.clone();
                let removed_before = ch.base_removed.clone();
                let err = default_geometry_changes(
                    &base,
                    &mut closure,
                    &mut ch,
                    &tight_budget,
                    &ReasonOptions::default(),
                )
                .expect_err("tight budget below tombstone replacement peak must refuse");
                let mem_err = err
                    .downcast_ref::<MemoryLimitExceeded>()
                    .unwrap_or_else(|| panic!("expected MemoryLimitExceeded, got: {err:#}"));
                assert!(
                    mem_err
                        .context
                        .contains("reconciling the GeoSPARQL default geometries"),
                    "unexpected error context: {mem_err}"
                );
                assert_eq!(
                    closure
                        .defaults
                        .as_ref()
                        .map(|d| (d.phys_cap(), d.of.clone())),
                    defaults_before,
                    "tombstone rebuild refusal must preserve closure.defaults intact"
                );
                assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
                assert_eq!(ch.base_added, added_before);
                assert_eq!(ch.base_removed, removed_before);
                drop(base);
                drop(closure);
                assert_eq!(tight_budget.used(), 0, "no budget leak on refusal");
            }
        }
    }

    #[test]
    fn default_geometry_changes_delete_only_retains_physical_charge_for_next_rebuild() {
        const INIT: usize = 56;
        const CHURN_LIMIT: usize = 256;
        let elem = size_of::<(u64, u64)>();
        let old_64_bytes = sparkles_budget::sizes::table_bytes(56, elem);
        let new_32_bytes = sparkles_budget::sizes::table_bytes(28, elem);
        assert_eq!(sparkles_budget::sizes::buckets(56), 64);
        assert_eq!(sparkles_budget::sizes::buckets(28), 32);
        assert_eq!(old_64_bytes - new_32_bytes, 32 * (elem + 1));

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let (has, default) = geo_preds(&mut txn);
        let mut features = Vec::with_capacity(INIT + CHURN_LIMIT + 1);
        let mut geoms = Vec::with_capacity(INIT + CHURN_LIMIT + 1);
        for i in 0..(INIT + CHURN_LIMIT + 1) {
            let f = intern(&mut txn, &format!("http://ex.org/delonly_f/{i}")).0;
            let g = intern(&mut txn, &format!("http://ex.org/delonly_g/{i}")).0;
            features.push(f);
            geoms.push(g);
        }

        // Build a dense 64-bucket map (`phys_cap = 56`, `old_64_bytes` live) and select a
        // sequence of tombstone-producing deletions so delete-only reconciles drive
        // `of.len() == of.capacity() <= 28` (`growth_left == 0`, understated charge
        // `<= new_32_bytes`) while keeping all 64 buckets allocated.
        let mut template_of: FxHashMap<u64, u64> =
            FxHashMap::with_capacity_and_hasher(INIT, Default::default());
        for i in 0..INIT {
            template_of.insert(features[i], geoms[i]);
        }
        assert_eq!(template_of.capacity(), 56);
        let mut live_indices: Vec<usize> = (0..INIT).collect();
        let mut next_idx = INIT;
        let mut cursor = 0usize;
        while template_of.capacity() > 40 && cursor < live_indices.len() {
            let k_idx = live_indices[cursor];
            cursor += 1;
            template_of.remove(&features[k_idx]);
            while template_of.len() < template_of.capacity() {
                assert!(next_idx < INIT + CHURN_LIMIT);
                template_of.insert(features[next_idx], geoms[next_idx]);
                live_indices.push(next_idx);
                next_idx += 1;
            }
        }
        assert_eq!(template_of.len(), template_of.capacity());

        let mut surviving_pairs: Vec<(u64, u64)> =
            template_of.iter().map(|(&f, &g)| (f, g)).collect();
        surviving_pairs.sort_unstable();

        // Pick keys whose removal leaves tombstones (`len == capacity()`), driving
        // `len == capacity()` down to `<= 16` (or as low as tombstone deletions reach <= 28)
        // so the follow-up 1-feature insert is guaranteed to hit `growth_left == 0`.
        let mut sim = template_of.clone();
        let mut to_delete = Vec::new();
        for &(f, g) in &surviving_pairs {
            if sim.len() <= 16 {
                break;
            }
            let mut probe = sim.clone();
            probe.remove(&f);
            if probe.len() == probe.capacity() {
                sim = probe;
                to_delete.push((f, g));
            }
        }
        assert!(
            !to_delete.is_empty() && sim.len() == sim.capacity() && sim.capacity() <= 28,
            "expected tombstone deletions to leave len == capacity <= 28, got len={} cap={} deleted={}",
            sim.len(),
            sim.capacity(),
            to_delete.len()
        );
        let del_len = sim.len();
        let understated_bytes = sparkles_budget::sizes::table_bytes(del_len, elem);
        assert!(
            understated_bytes <= new_32_bytes,
            "understated bytes ({understated_bytes}) must be <= new_32_bytes ({new_32_bytes})"
        );
        let final_len = del_len + 1;
        let expected_new_cap =
            sparkles_budget::sizes::table_capacity(final_len + (final_len / 2).max(8));
        let expected_new_bytes = sparkles_budget::sizes::table_bytes(expected_new_cap, elem);
        let understated_overlap = understated_bytes + expected_new_bytes;
        let actual_overlap = old_64_bytes + expected_new_bytes;
        assert!(actual_overlap > understated_overlap + 400);

        let insert_idx = next_idx;
        let insert_pair = (features[insert_idx], geoms[insert_idx]);

        // Initial snapshot holds all `surviving_pairs` (after the dense setup).
        for &(f, g) in &surviving_pairs {
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
        }
        txn.commit().unwrap();

        let make_dense_closure = |snap: Arc<Snapshot>, budget: &Arc<Budget>| {
            let terms = Terms::new_in(snap.clone(), budget).unwrap();
            let base = facts::Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap();
            let mut graph = graph::Graph::with_base_in(Arc::new(base), budget).unwrap();
            // Seed the derived tier with the surviving synthetic defaults so refusal
            // checks also verify live rows and explicit flags stay intact.
            let seeded: Vec<[u64; 3]> = surviving_pairs
                .iter()
                .map(|&(f, g)| [f, default.0, g])
                .collect();
            graph.try_add_batch(seeded.iter().copied()).unwrap();
            let mut closure = incremental::Closure::new(graph, terms).unwrap();
            for t in &seeded {
                let r = closure.graph.position(t).expect("seeded default row");
                closure.set_flag_with(r, true, true).unwrap();
            }
            let mut of: FxHashMap<u64, u64> =
                FxHashMap::with_capacity_and_hasher(INIT, Default::default());
            for i in 0..INIT {
                of.insert(features[i], geoms[i]);
            }
            let mut defaults = incremental::Defaults::new(default.0, of);
            let mut live: Vec<usize> = (0..INIT).collect();
            let mut nxt = INIT;
            let mut cur = 0usize;
            while defaults.of.capacity() > 40 && cur < live.len() {
                let k_idx = live[cur];
                cur += 1;
                defaults.of.remove(&features[k_idx]);
                while defaults.of.len() < defaults.of.capacity() {
                    defaults.of.insert(features[nxt], geoms[nxt]);
                    live.push(nxt);
                    nxt += 1;
                }
            }
            assert_eq!(defaults.phys_cap(), 56);
            assert_eq!(defaults.heap_bytes(), old_64_bytes);
            let _ = geo_ids(&closure.terms).unwrap();
            closure.defaults = Some(defaults);
            closure.settle().unwrap();
            closure
        };

        // Measure the baseline heap excluding `defaults` (so we can place a limit strictly
        // between the understated overlap and the actual overlap).
        let probe_budget = Budget::new(Some(1 << 20));
        let probe_closure = make_dense_closure(store.snapshot(), &probe_budget);
        let non_defaults_heap = probe_closure.heap_bytes() - old_64_bytes;
        drop(probe_closure);
        assert_eq!(probe_budget.used(), 0);

        type DefaultsSnapshot = Option<(u64, usize, Vec<(u64, u64)>)>;
        let snapshot_defaults = |c: &incremental::Closure| -> DefaultsSnapshot {
            c.defaults.as_ref().map(|d| {
                let mut pairs: Vec<(u64, u64)> = d.of.iter().map(|(&f, &g)| (f, g)).collect();
                pairs.sort_unstable();
                (d.pred, d.phys_cap(), pairs)
            })
        };

        // Run both: (1) tight limit strictly between understated and actual overlap ->
        // must refuse the follow-up insert while preserving `defaults`, flags, and `ch`,
        // then retry on a sufficient budget; (2) fresh run on a sufficient limit ->
        // must match the retried result identically.
        let tight_allowance = understated_overlap + 350;
        assert!(tight_allowance < actual_overlap);
        let sufficient_allowance = actual_overlap + 512;

        let mut retry_outcome = None;
        let mut fresh_outcome = None;

        for (expect_refuse, defaults_allowance) in
            [(true, tight_allowance), (false, sufficient_allowance)]
        {
            let s = Store::in_memory(StoreOptions::default());
            let mut t = s.write();
            let (s_has, s_default) = geo_preds(&mut t);
            assert_eq!(s_has, has);
            assert_eq!(s_default, default);
            for i in 0..(INIT + CHURN_LIMIT + 1) {
                let f = intern(&mut t, &format!("http://ex.org/delonly_f/{i}")).0;
                let g = intern(&mut t, &format!("http://ex.org/delonly_g/{i}")).0;
                assert_eq!(f, features[i]);
                assert_eq!(g, geoms[i]);
            }
            for &(f, g) in &surviving_pairs {
                t.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
            }
            t.commit().unwrap();

            let budget = Budget::new(Some(non_defaults_heap + defaults_allowance));
            let mut closure = make_dense_closure(s.snapshot(), &budget);
            let closure_non_defaults_heap = closure.heap_bytes() - old_64_bytes;

            // Step 1: delete-only reconciles remove `to_delete` without inserting anything.
            for &(f, g) in &to_delete {
                let mut t = s.write();
                t.delete([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                t.commit().unwrap();
                closure
                    .set_inputs(s.snapshot(), &[Id::DEFAULT_GRAPH])
                    .unwrap();
                closure.put_lookups(lookups::Lookups::new(&budget, 0));
                let base = closure.graph.base_arc().unwrap();
                let mut ch = maintain::Changes {
                    base_removed: vec![[f, has.0, g]],
                    ..Default::default()
                };
                let (_touched, th) = default_geometry_changes(
                    &base,
                    &mut closure,
                    &mut ch,
                    &budget,
                    &ReasonOptions::default(),
                )
                .expect("delete-only reconcile must succeed within budget");
                drop(th);
                drop(base);
            }

            let d_after_del = closure.defaults.as_ref().unwrap();
            assert_eq!(d_after_del.of.len(), del_len);
            assert_eq!(
                d_after_del.of.capacity(),
                del_len,
                "tombstones must leave growth_left == 0 so next insert triggers rebuild"
            );
            assert_eq!(
                sparkles_budget::sizes::table_bytes(d_after_del.of.capacity(), elem),
                understated_bytes,
                "understated charge would have dropped to <= new_32_bytes"
            );
            assert_eq!(
                d_after_del.phys_cap(),
                56,
                "physical capacity must remain 56 after delete-only reconciles"
            );
            assert_eq!(
                d_after_del.heap_bytes(),
                old_64_bytes,
                "delete-only reconciles must retain full 64-bucket charge"
            );
            assert!(
                budget.used() >= closure_non_defaults_heap + old_64_bytes,
                "budget must still charge full 64-bucket table (used={}, min={})",
                budget.used(),
                closure_non_defaults_heap + old_64_bytes
            );

            // Step 2: insert 1 new feature on the SAME retained closure & budget.
            let mut t = s.write();
            t.insert([Id(insert_pair.0), has, Id(insert_pair.1), Id::DEFAULT_GRAPH])
                .unwrap();
            t.commit().unwrap();
            closure
                .set_inputs(s.snapshot(), &[Id::DEFAULT_GRAPH])
                .unwrap();
            closure.put_lookups(lookups::Lookups::new(&budget, 0));
            let base = closure.graph.base_arc().unwrap();
            let mut ch = maintain::Changes {
                base_added: vec![[insert_pair.0, has.0, insert_pair.1]],
                ..Default::default()
            };

            let defaults_before = snapshot_defaults(&closure);
            let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
            let added_before = ch.base_added.clone();
            let removed_before = ch.base_removed.clone();

            let res = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &budget,
                &ReasonOptions::default(),
            );
            if expect_refuse {
                let err = res.expect_err(
                    "budget between understated and actual overlap must refuse rebuild",
                );
                let mem_err = err
                    .downcast_ref::<MemoryLimitExceeded>()
                    .unwrap_or_else(|| panic!("expected MemoryLimitExceeded, got: {err:#}"));
                assert!(
                    mem_err
                        .context
                        .contains("reconciling the GeoSPARQL default geometries"),
                    "unexpected error context: {mem_err}"
                );

                // Atomicity check: refusal must leave `defaults`, live flags, and `ch` intact.
                assert_eq!(
                    snapshot_defaults(&closure),
                    defaults_before,
                    "refusal must preserve closure.defaults intact"
                );
                assert_eq!(
                    closure.live().collect::<Vec<_>>(),
                    live_before,
                    "refusal must preserve closure.graph rows and explicit flags"
                );
                assert_eq!(
                    ch.base_added, added_before,
                    "refusal must preserve ch.base_added"
                );
                assert_eq!(
                    ch.base_removed, removed_before,
                    "refusal must preserve ch.base_removed"
                );

                // Retry on the SAME closure and `ch` after raising the budget; must produce
                // the identical result as a fresh run.
                drop(base);
                let retry_budget = Budget::new(Some(non_defaults_heap + sufficient_allowance));
                closure.set_budget(&retry_budget).unwrap();
                assert_eq!(
                    budget.used(),
                    0,
                    "old budget cleanly released after transfer"
                );
                let retry_base = closure.graph.base_arc().unwrap();
                let (retry_touched, retry_th) = default_geometry_changes(
                    &retry_base,
                    &mut closure,
                    &mut ch,
                    &retry_budget,
                    &ReasonOptions::default(),
                )
                .expect("retry after budget refusal must succeed");
                let d_rebuilt = closure.defaults.as_ref().unwrap();
                assert_eq!(d_rebuilt.of.len(), final_len);
                assert_eq!(d_rebuilt.of.capacity(), expected_new_cap);
                assert_eq!(d_rebuilt.phys_cap(), expected_new_cap);
                assert_eq!(d_rebuilt.heap_bytes(), expected_new_bytes);
                retry_outcome = Some((
                    retry_touched,
                    ch.base_added.clone(),
                    ch.base_removed.clone(),
                    snapshot_defaults(&closure),
                    closure.live().collect::<Vec<_>>(),
                ));
                drop(retry_th);
                drop(retry_base);
                drop(closure);
                assert_eq!(retry_budget.used(), 0, "no retry budget leak");
            } else {
                let (touched, th) = res.expect("sufficient budget must allow rebuild");
                let d_rebuilt = closure.defaults.as_ref().unwrap();
                assert_eq!(d_rebuilt.of.len(), final_len);
                assert_eq!(d_rebuilt.of.capacity(), expected_new_cap);
                assert_eq!(d_rebuilt.phys_cap(), expected_new_cap);
                assert_eq!(d_rebuilt.heap_bytes(), expected_new_bytes);
                fresh_outcome = Some((
                    touched,
                    ch.base_added.clone(),
                    ch.base_removed.clone(),
                    snapshot_defaults(&closure),
                    closure.live().collect::<Vec<_>>(),
                ));
                drop(th);
                drop(base);
                drop(closure);
                assert_eq!(budget.used(), 0, "no budget leak");
            }
        }
        assert_eq!(
            retry_outcome, fresh_outcome,
            "retry after refusal must produce the exact same state and outputs as a fresh run"
        );
    }

    #[test]
    fn default_geometry_changes_warm_rebuild_headroom_bounds_repeated_edits() {
        const PAIRS: usize = 16;
        for initial_n in [56usize, 224, 896] {
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let total_features = initial_n + 2 * PAIRS;
            let mut features = Vec::with_capacity(total_features);
            let mut geoms = Vec::with_capacity(total_features);
            for i in 0..total_features {
                let f = intern(&mut txn, &format!("http://ex.org/hr_f/{initial_n}/{i}")).0;
                let g = intern(&mut txn, &format!("http://ex.org/hr_g/{initial_n}/{i}")).0;
                if i < initial_n {
                    txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                }
                features.push(f);
                geoms.push(g);
            }
            txn.commit().unwrap();

            let budget = Budget::unlimited();
            let prior_defaults: Vec<[u64; 3]> = (0..initial_n)
                .map(|i| [features[i], default.0, geoms[i]])
                .collect();
            let mut closure =
                make_closure(store.snapshot(), &budget, &prior_defaults, true, default.0);
            assert_eq!(closure.defaults.as_ref().unwrap().of.capacity(), initial_n);
            assert_eq!(closure.defaults.as_ref().unwrap().rebuilds, 0);

            for step in 0..PAIRS {
                let del0 = 2 * step;
                let del1 = del0 + 1;
                let add0 = initial_n + 2 * step;
                let add1 = add0 + 1;
                let mut txn = store.write();
                txn.delete([Id(features[del0]), has, Id(geoms[del0]), Id::DEFAULT_GRAPH])
                    .unwrap();
                txn.delete([Id(features[del1]), has, Id(geoms[del1]), Id::DEFAULT_GRAPH])
                    .unwrap();
                txn.insert([Id(features[add0]), has, Id(geoms[add0]), Id::DEFAULT_GRAPH])
                    .unwrap();
                txn.insert([Id(features[add1]), has, Id(geoms[add1]), Id::DEFAULT_GRAPH])
                    .unwrap();
                txn.commit().unwrap();

                closure
                    .set_inputs(store.snapshot(), &[Id::DEFAULT_GRAPH])
                    .unwrap();
                let base = closure.graph.base_arc().unwrap();
                let mut ch = maintain::Changes {
                    base_added: vec![
                        [features[add0], has.0, geoms[add0]],
                        [features[add1], has.0, geoms[add1]],
                    ],
                    base_removed: vec![
                        [features[del0], has.0, geoms[del0]],
                        [features[del1], has.0, geoms[del1]],
                    ],
                    ..Default::default()
                };
                let (touched, th) = default_geometry_changes(
                    &base,
                    &mut closure,
                    &mut ch,
                    &budget,
                    &ReasonOptions::default(),
                )
                .unwrap();
                assert_eq!(touched.len(), 4);
                drop(th);
                drop(base);
            }

            let defaults = closure.defaults.as_ref().unwrap();
            assert_eq!(defaults.of.len(), initial_n);
            assert!(
                defaults.rebuilds <= 1,
                "initial_n={initial_n}: 16 repeated 2-feature delete+insert pairs triggered {} rebuilds (expected <= 1)",
                defaults.rebuilds
            );
            for i in (2 * PAIRS)..(initial_n + 2 * PAIRS) {
                assert_eq!(defaults.of.get(&features[i]), Some(&geoms[i]));
            }
            drop(closure);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn default_geometries_radix_sort_matches_lexicographical_order() {
        const N: usize = 256;
        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let (has, default) = geo_preds(&mut txn);
        let mut expected = Vec::with_capacity(N);
        for i in (0..N).rev() {
            let f = intern(&mut txn, &format!("http://ex.org/rs_f/{i}")).0;
            let g = intern(&mut txn, &format!("http://ex.org/rs_g/{i}")).0;
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
            expected.push([f, default.0, g]);
        }
        txn.commit().unwrap();
        expected.sort_unstable();

        let snap = store.snapshot();
        let terms = Terms::new(snap.clone());
        let base = facts::Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap();
        let budget = Budget::unlimited();
        let (got, held) = default_geometries(&base, &terms, &budget).unwrap();
        assert_eq!(got, expected);
        drop(held);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn materialize_incremental_geo_defaults_multi_graph_and_noop() {
        let profile = Profile::Rules(format!(
            "[use: (?f <{GEO}hasDefaultGeometry> ?g) -> (?f <http://ex.org/resolved> ?g)]"
        ));
        let extras = Extras {
            geo_default_geometry: true,
            ..Default::default()
        };
        let g_in1 = "http://ex.org/g_in1";
        let g_in2 = "http://ex.org/g_in2";
        let g_excl = "http://ex.org/g_excl";
        let opts = ReasonOptions {
            inputs: Inputs {
                data_graphs: vec![
                    GraphRef::Named(g_in1.to_string()),
                    GraphRef::Named(g_in2.to_string()),
                ],
                ..Default::default()
            },
            inferred_change: true,
            ..Default::default()
        };

        let inferred_triples = |store: &Store| -> Vec<Triple> {
            let snap = store.snapshot();
            let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
                return Vec::new();
            };
            let mut out: Vec<Triple> = snap
                .scan_keys(Perm::Gspo, &[g.0])
                .unwrap()
                .into_iter()
                .map(|k| {
                    let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
                    Triple::new(q.subject, q.predicate, q.object)
                })
                .collect();
            out.sort_by_key(ToString::to_string);
            out
        };

        let full_inferred_triples = |store: &Store| -> Vec<Triple> {
            let (mut out, _) =
                infer_with_extras(store.snapshot(), &profile, &extras, &opts).unwrap();
            out.sort_by_key(ToString::to_string);
            out
        };

        let dir = tempfile::tempdir().unwrap();
        let persistent = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
        let mem = Store::in_memory(StoreOptions::default());

        for (label, store, cache) in [
            ("warm", mem, Some(Cache::new(1 << 20))),
            ("restored", persistent, None),
        ] {
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let in1 = intern(&mut txn, g_in1);
            let in2 = intern(&mut txn, g_in2);
            let excl = intern(&mut txn, g_excl);
            let f1 = intern(&mut txn, "http://ex.org/mg_f1");
            let f2 = intern(&mut txn, "http://ex.org/mg_f2");
            let f3 = intern(&mut txn, "http://ex.org/mg_f3");
            let geom1 = intern(&mut txn, "http://ex.org/mg_geom1");
            let geom2 = intern(&mut txn, "http://ex.org/mg_geom2");
            let geom3 = intern(&mut txn, "http://ex.org/mg_geom3");

            // f1: hasGeometry in both selected graphs AND excluded graph.
            txn.insert([f1, has, geom1, in1]).unwrap();
            txn.insert([f1, has, geom1, in2]).unwrap();
            txn.insert([f1, has, geom1, excl]).unwrap();
            // f2: hasGeometry in in1, explicit hasDefaultGeometry in both selected graphs AND excluded graph.
            txn.insert([f2, has, geom2, in1]).unwrap();
            txn.insert([f2, default, geom2, in1]).unwrap();
            txn.insert([f2, default, geom2, in2]).unwrap();
            txn.insert([f2, default, geom2, excl]).unwrap();
            // f3: hasGeometry in in1 AND excluded graph.
            txn.insert([f3, has, geom3, in1]).unwrap();
            txn.insert([f3, has, geom3, excl]).unwrap();
            txn.commit().unwrap();

            let go = |since: Option<u64>| {
                materialize_incremental(
                    &store,
                    &profile,
                    &extras,
                    Incremental {
                        since,
                        cache: cache.as_ref(),
                    },
                    &opts,
                )
                .unwrap_or_else(|e| panic!("{label}: {e:#}"))
            };

            let r0 = go(None);
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} initial parity"
            );
            let mut since = r0.receipt.unwrap().commit.seq;

            // Step 1: remove copies from `g_in1` while `g_in2` still holds them (union unchanged).
            let mut txn = store.write();
            txn.delete([f1, has, geom1, in1]).unwrap();
            txn.delete([f2, default, geom2, in1]).unwrap();
            txn.commit().unwrap();

            let r1 = go(Some(since));
            assert_eq!(
                r1.method,
                Method::Incremental,
                "{label} remove duplicate copy: {:?}",
                r1.fallback
            );
            assert_eq!(r1.inferred_added, 0, "{label} duplicate copy added");
            assert_eq!(r1.inferred_removed, 0, "{label} duplicate copy removed");
            assert_eq!(
                r1.inferred_change.as_deref(),
                Some(&[][..]),
                "{label} duplicate copy zset"
            );
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} duplicate copy parity"
            );
            since = r1.receipt.unwrap().commit.seq;

            // Step 2: remove the last selected copies while `g_excl` still holds copies.
            let mut txn = store.write();
            txn.delete([f1, has, geom1, in2]).unwrap();
            txn.delete([f2, default, geom2, in2]).unwrap();
            txn.delete([f3, has, geom3, in1]).unwrap();
            txn.commit().unwrap();

            let r2 = go(Some(since));
            assert_eq!(
                r2.method,
                Method::Incremental,
                "{label} remove last selected copy: {:?}",
                r2.fallback
            );
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} excluded-graph-only parity"
            );
            // Only f2's newly synthetic default and f2's resolved triple remain.
            assert_eq!(
                r2.inferred, 2,
                "{label} only f2 synthetic default + resolved remain"
            );
            since = r2.receipt.unwrap().commit.seq;

            // Step 3: unchanged follow-up from the latest receipt reports zero inferred changes.
            let r3 = go(Some(since));
            assert_eq!(
                r3.method,
                Method::Incremental,
                "{label} noop rerun: {:?}",
                r3.fallback
            );
            assert_eq!(r3.inferred_added, 0, "{label} noop added");
            assert_eq!(r3.inferred_removed, 0, "{label} noop removed");
            assert_eq!(
                r3.inferred_change.as_deref(),
                Some(&[][..]),
                "{label} noop zset"
            );
            assert_eq!(
                inferred_triples(&store),
                full_inferred_triples(&store),
                "{label} noop parity"
            );
        }
    }

    #[test]
    fn default_geometry_changes_refuses_derived_batch_indexing_atomically_and_retries_identically()
    {
        const N: usize = 512;
        const PRE: usize = 16;
        const KILL_COUNT: usize = 8;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let (has, default) = geo_preds(&mut txn);
        let mut pre_pairs = Vec::with_capacity(PRE);
        for i in 0..PRE {
            let f = intern(&mut txn, &format!("http://ex.org/idxref_pre_f/{i}")).0;
            let g = intern(&mut txn, &format!("http://ex.org/idxref_pre_g/{i}")).0;
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
            if i < KILL_COUNT {
                // Newly stated explicit default moves these from derived tier to base tier (kills).
                txn.insert([Id(f), default, Id(g), Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            pre_pairs.push((f, g));
        }
        let mut withdrawn_pairs = Vec::with_capacity(N);
        for i in 0..N {
            let f = intern(&mut txn, &format!("http://ex.org/idxref_wd_f/{i}")).0;
            let g = intern(&mut txn, &format!("http://ex.org/idxref_wd_g/{i}")).0;
            // Explicit default was withdrawn; only geo:hasGeometry remains in base.
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
            withdrawn_pairs.push((f, g));
        }
        txn.commit().unwrap();
        let snap = store.snapshot();

        let make_warm_closure = |budget: &Arc<Budget>| {
            let terms = Terms::new_in(snap.clone(), budget).unwrap();
            let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
            let mut graph = graph::Graph::with_base_in(Arc::new(base), budget).unwrap();
            let pre_defaults: Vec<[u64; 3]> =
                pre_pairs.iter().map(|&(f, g)| [f, default.0, g]).collect();
            graph.try_add_batch(pre_defaults.iter().copied()).unwrap();
            let mut closure = incremental::Closure::new(graph, terms).unwrap();
            for t in &pre_defaults {
                let r = closure.graph.position(t).expect("seeded pre-default row");
                closure.set_flag_with(r, true, true).unwrap();
            }
            let mut of = FxHashMap::with_capacity_and_hasher(PRE, Default::default());
            for &(f, g) in &pre_pairs {
                of.insert(f, g);
            }
            closure.defaults = Some(incremental::Defaults::new(default.0, of));
            let _ = geo_ids(&closure.terms).unwrap();
            closure.put_lookups(lookups::Lookups::new(budget, 0));
            closure.settle().unwrap();
            closure
        };

        let make_changes = || maintain::Changes {
            base_added: pre_pairs[..KILL_COUNT]
                .iter()
                .map(|&(f, g)| [f, default.0, g])
                .collect(),
            base_removed: withdrawn_pairs
                .iter()
                .map(|&(f, g)| [f, default.0, g])
                .collect(),
            ..Default::default()
        };

        type DefaultsSnap = Option<(u64, usize, Vec<(u64, u64)>)>;
        let snap_defaults = |c: &incremental::Closure| -> DefaultsSnap {
            c.defaults.as_ref().map(|d| {
                let mut pairs: Vec<(u64, u64)> = d.of.iter().map(|(&f, &g)| (f, g)).collect();
                pairs.sort_unstable();
                (d.pred, d.phys_cap(), pairs)
            })
        };
        let rel_run_counts = |c: &incremental::Closure| -> Option<(usize, usize)> {
            c.graph
                .tier()
                .rel(default.0)
                .map(|r| (r.subj.runs().len(), r.obj.runs().len()))
        };
        let all_probe_pairs: Vec<(u64, u64)> = pre_pairs
            .iter()
            .chain(withdrawn_pairs.iter())
            .copied()
            .collect();
        type OrderProbes = (Vec<Vec<[u64; 3]>>, Vec<Vec<[u64; 3]>>);
        let probe_subj_and_obj = |c: &incremental::Closure| -> OrderProbes {
            let hi = c.graph.len();
            let subj_hits = all_probe_pairs
                .iter()
                .map(|&(f, _)| {
                    let mut v: Vec<[u64; 3]> = c
                        .graph
                        .cands(Some(f), Some(default.0), None, 0, hi)
                        .iter()
                        .filter(|&id| c.graph.alive(id))
                        .map(|id| c.graph.triple(id))
                        .collect();
                    v.sort_unstable();
                    v
                })
                .collect();
            let obj_hits = all_probe_pairs
                .iter()
                .map(|&(_, g)| {
                    let mut v: Vec<[u64; 3]> = c
                        .graph
                        .cands(None, Some(default.0), Some(g), 0, hi)
                        .iter()
                        .filter(|&id| c.graph.alive(id))
                        .map(|id| c.graph.triple(id))
                        .collect();
                    v.sort_unstable();
                    v
                })
                .collect();
            (subj_hits, obj_hits)
        };

        // Probe exact peak with a small-step budget and capture the clean reference outcome.
        let probe_budget = Budget::new(Some(1 << 20));
        let mut probe_closure = make_warm_closure(&probe_budget);
        let base_used = probe_budget.used();
        let probe_base = probe_closure.graph.base_arc().unwrap();
        let mut probe_ch = make_changes();
        let (fresh_touched, fresh_th) = default_geometry_changes(
            &probe_base,
            &mut probe_closure,
            &mut probe_ch,
            &probe_budget,
            &ReasonOptions::default(),
        )
        .unwrap();
        let peak_delta = probe_budget.peak() - base_used;
        let fresh_probes = probe_subj_and_obj(&probe_closure);
        let fresh_outcome = (
            fresh_touched,
            snap_defaults(&probe_closure),
            probe_closure.live().collect::<Vec<_>>(),
            probe_ch.base_added.clone(),
            probe_ch.base_removed.clone(),
            rel_run_counts(&probe_closure),
        );
        drop(fresh_th);
        drop(probe_base);
        drop(probe_closure);
        assert_eq!(probe_budget.used(), 0);

        // Pin the exact `rel_obj` order-index admission boundary inside `prepare_batch`:
        // `rel_subj` retains `run_bytes` after releasing `sort_bytes(N)`, so `rel_obj`'s
        // peak is `run_bytes` above `rel_subj`'s peak. Placing the limit `run_bytes / 2`
        // below the full peak admits all row/shard/bitmap/defaults/cancel staging AND the
        // complete `rel_subj` run, then refuses specifically on `rel_obj` order indexing.
        let run_bytes = tier::run::Run::bytes_for(N);
        let sort_bytes = tier::compact::sort_bytes(N, false);
        assert!(
            peak_delta > run_bytes * 2 + sort_bytes,
            "expected peak_delta ({peak_delta}) > 2 * run_bytes ({}) + sort_bytes ({sort_bytes})",
            run_bytes * 2
        );
        let tight_limit = base_used + peak_delta - (run_bytes / 2);
        let tight_budget = Budget::new(Some(tight_limit));
        let mut closure = make_warm_closure(&tight_budget);
        let used_before = tight_budget.used();
        let defaults_before = snap_defaults(&closure);
        let graph_len_before = closure.graph.len();
        let graph_live_before = closure.graph.live();
        let graph_heap_before = closure.graph.heap_bytes();
        let rel_runs_before = rel_run_counts(&closure);
        let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
        let probes_before = probe_subj_and_obj(&closure);
        let mut ch = make_changes();
        let added_before = ch.base_added.clone();
        let removed_before = ch.base_removed.clone();

        let base = closure.graph.base_arc().unwrap();
        let err = default_geometry_changes(
            &base,
            &mut closure,
            &mut ch,
            &tight_budget,
            &ReasonOptions::default(),
        )
        .expect_err("tight budget at rel_obj order-index boundary must refuse");
        let mem_err = err
            .downcast_ref::<MemoryLimitExceeded>()
            .unwrap_or_else(|| panic!("expected MemoryLimitExceeded, got: {err:#}"));
        assert!(
            mem_err
                .context
                .contains("reconciling the GeoSPARQL default geometries): object order"),
            "expected refusal specifically during object-order indexing, got: {mem_err}"
        );
        // Confirm execution completed `rel_subj` order indexing and refused specifically
        // at the `rel_obj` order-index admission boundary (above `peak_delta - run_bytes`,
        // allowing for step-credit rounding difference between 1 MiB and tight budgets).
        let rel_subj_floor = used_before + peak_delta - run_bytes;
        assert!(
            tight_budget.peak() >= rel_subj_floor.saturating_sub(512)
                && tight_budget.peak() <= tight_limit
                && tight_limit - tight_budget.peak() < run_bytes,
            "expected refusal pinned at rel_obj order indexing (peak={}, rel_subj_floor={rel_subj_floor}, tight_limit={tight_limit}, run_bytes={run_bytes})",
            tight_budget.peak()
        );

        // Full atomicity check: live graph, runs, subject/object probes, flags, defaults,
        // and change vectors are completely untouched.
        assert_eq!(snap_defaults(&closure), defaults_before);
        assert_eq!(closure.graph.len(), graph_len_before);
        assert_eq!(closure.graph.live(), graph_live_before);
        assert_eq!(closure.graph.heap_bytes(), graph_heap_before);
        assert_eq!(rel_run_counts(&closure), rel_runs_before);
        assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
        assert_eq!(probe_subj_and_obj(&closure), probes_before);
        assert_eq!(ch.base_added, added_before);
        assert_eq!(ch.base_removed, removed_before);
        drop(base);

        // Retry the SAME closure and change vectors on a sufficient budget and verify
        // bit-for-bit identical output and subject/object probe parity with the fresh run.
        let retry_budget = Budget::new(Some(1 << 20));
        closure.set_budget(&retry_budget).unwrap();
        assert_eq!(tight_budget.used(), 0, "no budget leak on refusal");
        closure.put_lookups(lookups::Lookups::new(&retry_budget, 0));
        let retry_base = closure.graph.base_arc().unwrap();
        let (retry_touched, retry_th) = default_geometry_changes(
            &retry_base,
            &mut closure,
            &mut ch,
            &retry_budget,
            &ReasonOptions::default(),
        )
        .expect("retry after derived-batch indexing refusal must succeed");
        let retry_outcome = (
            retry_touched,
            snap_defaults(&closure),
            closure.live().collect::<Vec<_>>(),
            ch.base_added.clone(),
            ch.base_removed.clone(),
            rel_run_counts(&closure),
        );
        assert_eq!(retry_outcome, fresh_outcome);
        assert_eq!(probe_subj_and_obj(&closure), fresh_probes);
        // Spot-check that killed pre-defaults are absent and restored defaults are present
        // in both subject and object order probes.
        for &(f, g) in &pre_pairs[..KILL_COUNT] {
            assert!(
                closure
                    .graph
                    .cands(Some(f), Some(default.0), None, 0, closure.graph.len())
                    .iter()
                    .all(|id| !closure.graph.alive(id))
            );
            assert!(
                closure
                    .graph
                    .cands(None, Some(default.0), Some(g), 0, closure.graph.len())
                    .iter()
                    .all(|id| !closure.graph.alive(id))
            );
        }
        for &(f, g) in &withdrawn_pairs {
            assert_eq!(
                closure
                    .graph
                    .cands(Some(f), Some(default.0), None, 0, closure.graph.len())
                    .iter()
                    .filter(|&id| closure.graph.alive(id))
                    .map(|id| closure.graph.triple(id))
                    .collect::<Vec<_>>(),
                vec![[f, default.0, g]]
            );
            assert_eq!(
                closure
                    .graph
                    .cands(None, Some(default.0), Some(g), 0, closure.graph.len())
                    .iter()
                    .filter(|&id| closure.graph.alive(id))
                    .map(|id| closure.graph.triple(id))
                    .collect::<Vec<_>>(),
                vec![[f, default.0, g]]
            );
        }
        drop(retry_th);
        drop(retry_base);
        drop(closure);
        assert_eq!(retry_budget.used(), 0);
    }

    #[test]
    fn default_geometry_changes_cancellation_during_preparation_preserves_state_and_retries_identically()
     {
        const N: usize = 64;
        const PRE: usize = 12;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let (has, default) = geo_preds(&mut txn);
        let mut pre_pairs = Vec::with_capacity(PRE);
        for i in 0..PRE {
            let f = intern(&mut txn, &format!("http://ex.org/cancel_pre_f/{i}")).0;
            let g = intern(&mut txn, &format!("http://ex.org/cancel_pre_g/{i}")).0;
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
            if i < 4 {
                txn.insert([Id(f), default, Id(g), Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            pre_pairs.push((f, g));
        }
        let mut wd_pairs = Vec::with_capacity(N);
        for i in 0..N {
            let f = intern(&mut txn, &format!("http://ex.org/cancel_wd_f/{i}")).0;
            let g = intern(&mut txn, &format!("http://ex.org/cancel_wd_g/{i}")).0;
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
            wd_pairs.push((f, g));
        }
        txn.commit().unwrap();
        let snap = store.snapshot();

        let make_changes = || maintain::Changes {
            base_added: pre_pairs[..4]
                .iter()
                .map(|&(f, g)| [f, default.0, g])
                .collect(),
            base_removed: wd_pairs.iter().map(|&(f, g)| [f, default.0, g]).collect(),
            ..Default::default()
        };

        type DefaultsSnap = Option<(u64, usize, Vec<(u64, u64)>)>;
        let snap_defaults = |c: &incremental::Closure| -> DefaultsSnap {
            c.defaults.as_ref().map(|d| {
                let mut pairs: Vec<(u64, u64)> = d.of.iter().map(|(&f, &g)| (f, g)).collect();
                pairs.sort_unstable();
                (d.pred, d.phys_cap(), pairs)
            })
        };

        for warm in [true, false] {
            let make_state = |budget: &Arc<Budget>| {
                let pre_defaults: Vec<[u64; 3]> =
                    pre_pairs.iter().map(|&(f, g)| [f, default.0, g]).collect();
                make_closure(snap.clone(), budget, &pre_defaults, warm, default.0)
            };

            // Measure total check polls and clean reference outcome.
            let ref_budget = Budget::new(Some(1 << 20));
            let mut ref_closure = make_state(&ref_budget);
            let ref_base = ref_closure.graph.base_arc().unwrap();
            let mut ref_ch = make_changes();
            let mut total_checks = 0usize;
            let (ref_touched, ref_th) = default_geometry_changes_controlled(
                &ref_base,
                &mut ref_closure,
                &mut ref_ch,
                &ref_budget,
                || {
                    total_checks += 1;
                    Ok(())
                },
            )
            .unwrap();
            assert!(
                total_checks > 10,
                "warm={warm}: expected multiple cancellation poll points, got {total_checks}"
            );
            let ref_outcome = (
                ref_touched,
                snap_defaults(&ref_closure),
                ref_closure.live().collect::<Vec<_>>(),
                ref_ch.base_added.clone(),
                ref_ch.base_removed.clone(),
            );
            drop(ref_th);
            drop(ref_base);
            drop(ref_closure);
            assert_eq!(ref_budget.used(), 0);

            // Cancel both mid-preparation (during probes / restored scan) and on the final
            // pre-publish poll, asserting exact working-state preservation and clean retry.
            for cancel_at in [total_checks / 2, total_checks] {
                let budget = Budget::new(Some(1 << 20));
                let mut closure = make_state(&budget);
                closure.put_lookups(lookups::Lookups::new(&budget, 0));
                let base = closure.graph.base_arc().unwrap();
                let mut ch = make_changes();

                let used_before = budget.used();
                let defaults_before = snap_defaults(&closure);
                let graph_len_before = closure.graph.len();
                let graph_live_before = closure.graph.live();
                let graph_heap_before = closure.graph.heap_bytes();
                let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
                let added_before = ch.base_added.clone();
                let removed_before = ch.base_removed.clone();

                let mut seen = 0usize;
                let err = default_geometry_changes_controlled(
                    &base,
                    &mut closure,
                    &mut ch,
                    &budget,
                    || {
                        seen += 1;
                        if seen >= cancel_at {
                            anyhow::bail!("reasoning cancelled");
                        }
                        Ok(())
                    },
                )
                .expect_err("cancellation during preparation must abort");
                assert!(
                    err.to_string().contains("reasoning cancelled"),
                    "warm={warm} cancel_at={cancel_at}: unexpected error: {err:#}"
                );
                assert_eq!(seen, cancel_at);

                // Working state before and after cancellation must match identically.
                assert_eq!(snap_defaults(&closure), defaults_before);
                assert_eq!(closure.graph.len(), graph_len_before);
                assert_eq!(closure.graph.live(), graph_live_before);
                assert_eq!(closure.graph.heap_bytes(), graph_heap_before);
                assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
                assert_eq!(ch.base_added, added_before);
                assert_eq!(ch.base_removed, removed_before);
                assert_eq!(
                    budget.used(),
                    used_before,
                    "warm={warm} cancel_at={cancel_at}: no budget leak on cancellation"
                );

                // Retry without cancellation on the SAME closure and change vectors.
                let (retry_touched, retry_th) = default_geometry_changes(
                    &base,
                    &mut closure,
                    &mut ch,
                    &budget,
                    &ReasonOptions::default(),
                )
                .expect("retry after cancellation must succeed");
                let retry_outcome = (
                    retry_touched,
                    snap_defaults(&closure),
                    closure.live().collect::<Vec<_>>(),
                    ch.base_added.clone(),
                    ch.base_removed.clone(),
                );
                assert_eq!(retry_outcome, ref_outcome);
                drop(retry_th);
                drop(base);
                drop(closure);
                assert_eq!(budget.used(), 0);
            }
        }

        // Also verify live `ReasonOptions.cancel` flag flows directly through `default_geometry_changes`.
        {
            let budget = Budget::new(Some(1 << 20));
            let pre_defaults: Vec<[u64; 3]> =
                pre_pairs.iter().map(|&(f, g)| [f, default.0, g]).collect();
            let mut closure = make_closure(snap.clone(), &budget, &pre_defaults, true, default.0);
            let base = closure.graph.base_arc().unwrap();
            let mut ch = make_changes();
            let defaults_before = snap_defaults(&closure);
            let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
            let added_before = ch.base_added.clone();
            let removed_before = ch.base_removed.clone();
            let cancel_opts = ReasonOptions {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            };
            let err = default_geometry_changes(&base, &mut closure, &mut ch, &budget, &cancel_opts)
                .expect_err("pre-cancelled ReasonOptions must abort default_geometry_changes");
            assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
            assert_eq!(snap_defaults(&closure), defaults_before);
            assert_eq!(closure.live().collect::<Vec<_>>(), live_before);
            assert_eq!(ch.base_added, added_before);
            assert_eq!(ch.base_removed, removed_before);
            drop(base);
            drop(closure);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn default_geometry_changes_shard_tombstone_reuse_preserves_physical_accounting() {
        // Reproduces hashbrown tombstone reuse across a 16/32 bucket sizing boundary:
        // on a 32-bucket shard (nominal cap 28), inserting 27 entries leaves growth_left = 1,
        // and killing 14 tombstone-producing entries drives `len = 13, capacity = 14` while
        // keeping all 32 buckets physically allocated (`allocation_size()` unchanged).
        // A non-grown `commit_batch` insert reusing a deleted slot bumps `capacity()` from
        // 14 to 15 without reallocating; physical allocation tracking must not underflow.
        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let (has, default) = geo_preds(&mut txn);
        let dummy_p = intern(&mut txn, "http://ex.org/tomb_shard/p").0;

        let mut shard0_seed: Vec<[u64; 3]> = Vec::new();
        let mut shard0_candidates: Vec<(u64, u64)> = Vec::new();
        let mut idx = 0usize;
        while shard0_seed.len() < 256 || shard0_candidates.len() < 64 {
            let s = intern(&mut txn, &format!("http://ex.org/tomb_shard/s/{idx}")).0;
            let o = intern(&mut txn, &format!("http://ex.org/tomb_shard/o/{idx}")).0;
            idx += 1;
            let t_dummy = [s, dummy_p, o];
            if shard0_seed.len() < 256 && graph::Graph::shard_of(&t_dummy) == 0 {
                shard0_seed.push(t_dummy);
            }
            let t_def = [s, default.0, o];
            if shard0_candidates.len() < 64 && graph::Graph::shard_of(&t_def) == 0 {
                shard0_candidates.push((s, o));
            }
        }
        // Populate `hasGeometry` for the candidate features so withdrawing their explicit
        // default makes them synthetic defaults entering `closure.graph` via `to_add`.
        for &(f, g) in &shard0_candidates {
            txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
        }
        txn.commit().unwrap();

        let snap = store.snapshot();
        let alloc_32 = sparkles_budget::sizes::table_bytes_for::<u32>(28);
        assert_eq!(sparkles_budget::sizes::buckets(28), 32);
        assert_eq!(sparkles_budget::sizes::buckets(14), 16);
        assert_eq!(sparkles_budget::sizes::buckets(15), 32);

        // Pick a candidate whose insertion into a 13-live / cap-14 (`growth_left == 1`)
        // 32-bucket shard reuses a DELETED tombstone slot (so `capacity()` jumps 14 -> 15
        // without reallocating).
        let mut found_boundary_jump = false;
        for &(cand_f, cand_g) in &shard0_candidates {
            let budget = Budget::new(Some(1 << 20));
            let terms = Terms::new_in(snap.clone(), &budget).unwrap();
            let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
            let mut graph = graph::Graph::with_base_in(Arc::new(base), &budget).unwrap();
            // Fill shard 0 to 27 live entries (32 buckets, growth_left = 1, capacity = 28).
            graph
                .try_add_batch(shard0_seed[..27].iter().copied())
                .unwrap();
            let (len, cap, alloc) = graph.index_shard_stats(0);
            assert_eq!(len, 27);
            assert_eq!(cap, 28);
            assert_eq!(alloc, alloc_32);

            // Churn shard 0 while keeping `growth_left == 1` (`len == cap - 1`) until
            // tombstones drive `len == 13, capacity == 14` with all 32 buckets live.
            let mut live_seed: Vec<usize> = (0..27).collect();
            let mut next_seed = 27usize;
            let mut cursor = 0usize;
            while cursor < live_seed.len() && next_seed < shard0_seed.len() {
                let (cur_len, cur_cap, cur_alloc) = graph.index_shard_stats(0);
                assert_eq!(cur_alloc, alloc_32);
                if cur_cap == 14 && cur_len == 13 {
                    break;
                }
                let kill_idx = live_seed[cursor];
                cursor += 1;
                graph.kill(&shard0_seed[kill_idx]).unwrap();
                while next_seed < shard0_seed.len() {
                    let (l, c, a) = graph.index_shard_stats(0);
                    assert_eq!(a, alloc_32);
                    if c - l <= 1 {
                        break;
                    }
                    graph.try_add_batch([shard0_seed[next_seed]]).unwrap();
                    live_seed.push(next_seed);
                    next_seed += 1;
                }
            }
            let (len_before, cap_before, alloc_before) = graph.index_shard_stats(0);
            assert_eq!(
                (len_before, cap_before, alloc_before),
                (13, 14, alloc_32),
                "expected 32-bucket shard with 13 live entries and capacity 14 (growth_left=1)"
            );

            let mut closure = incremental::Closure::new(graph, terms).unwrap();
            closure.defaults = Some(incremental::Defaults::new(default.0, FxHashMap::default()));
            closure.put_lookups(lookups::Lookups::new(&budget, 0));
            closure.settle().unwrap();
            let base = closure.graph.base_arc().unwrap();
            let mut ch = maintain::Changes {
                base_removed: vec![[cand_f, default.0, cand_g]],
                ..Default::default()
            };
            let (touched, th) = default_geometry_changes(
                &base,
                &mut closure,
                &mut ch,
                &budget,
                &ReasonOptions::default(),
            )
            .expect("tombstone reuse across 14->15 capacity boundary must not underflow");
            assert_eq!(touched, vec![[cand_f, default.0, cand_g]]);
            let (len_after, cap_after, alloc_after) = closure.graph.index_shard_stats(0);
            assert_eq!(len_after, 14);
            assert_eq!(alloc_after, alloc_32);
            closure.try_settle().unwrap();
            drop(th);
            drop(base);
            drop(closure);
            assert_eq!(budget.used(), 0);
            if cap_after == 15 {
                found_boundary_jump = true;
                break;
            }
        }
        assert!(
            found_boundary_jump,
            "expected at least one shard-0 candidate to reuse a tombstone and bump capacity 14 -> 15"
        );
    }

    #[test]
    fn default_geometry_changes_cancellation_polls_filtered_scan_and_large_preparation() {
        // 1. Filtered-out scan: thousands of rows in an excluded named graph must poll
        //    cancellation mid-scan inside the restored `hasGeometry` property scan
        //    (`Base::for_each_metered`), aborting after inspecting excluded rows while
        //    raw rows still remain.
        {
            const EXCLUDED_ROWS: usize = 3_500;
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, _default) = geo_preds(&mut txn);
            let included = intern(&mut txn, "http://ex.org/cancel_in");
            let excluded = intern(&mut txn, "http://ex.org/cancel_excl");
            for i in 0..EXCLUDED_ROWS {
                let f = intern(&mut txn, &format!("http://ex.org/excl_f/{i}"));
                let g = intern(&mut txn, &format!("http://ex.org/excl_g/{i}"));
                txn.insert([f, has, g, excluded]).unwrap();
            }
            let f_in = intern(&mut txn, "http://ex.org/incl_f");
            let g_in = intern(&mut txn, "http://ex.org/incl_g");
            txn.insert([f_in, has, g_in, included]).unwrap();
            txn.commit().unwrap();

            let snap = store.snapshot();
            let budget = Budget::new(Some(4 << 20));
            let terms = Terms::new_in(snap.clone(), &budget).unwrap();
            let base = facts::Base::new(snap.clone(), &[included]).unwrap();
            let graph = graph::Graph::with_base_in(Arc::new(base), &budget).unwrap();
            let mut closure = incremental::Closure::new(graph, terms).unwrap();
            closure.defaults = None;
            closure.put_lookups(lookups::Lookups::new(&budget, 0));
            closure.settle().unwrap();
            let base_arc = closure.graph.base_arc().unwrap();
            let mut ch = maintain::Changes {
                base_added: vec![[f_in.0, has.0, g_in.0]],
                ..Default::default()
            };
            let used_before = budget.used();
            let added_before = ch.base_added.clone();

            let _scan_guard = track_geo_scan_raw_rows();
            let err = default_geometry_changes_controlled(
                &base_arc,
                &mut closure,
                &mut ch,
                &budget,
                || {
                    if read_geo_scan_raw_rows() >= 1_024 {
                        anyhow::bail!("reasoning cancelled");
                    }
                    Ok(())
                },
            )
            .expect_err("filtered-out scan must abort mid-scan on cancellation");
            let seen = read_geo_scan_raw_rows();
            assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
            assert!(
                (1_024..EXCLUDED_ROWS).contains(&seen),
                "expected cancellation strictly inside the excluded-graph raw scan (1024 <= seen < {EXCLUDED_ROWS}), got seen={seen}"
            );
            assert!(closure.defaults.is_none());
            assert_eq!(ch.base_added, added_before);
            assert_eq!(budget.used(), used_before);
            drop(_scan_guard);
            drop(base_arc);
            drop(closure);
            assert_eq!(budget.used(), 0);
        }

        // 2. Large preparation stage: dead-row `ids` recount, dead-row merge compaction
        //    (`compact::merged_controlled`), dropped-key ghost construction, and new-batch
        //    sorting (`compact::sorted_controlled`) each poll cancellation mid-loop with
        //    work remaining, preserve live graph/defaults/change state, and retry identically.
        {
            const SEED_PER_RUN: usize = 1_500;
            const SEED_TOTAL: usize = SEED_PER_RUN * 2;
            const SEED_DEAD: usize = 1_200; // 1200 * 4 >= 3000 -> triggers ids_retain_alive + ghost compaction
            const BATCH: usize = 1_500;
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut pairs = Vec::with_capacity(BATCH);
            for i in 0..BATCH {
                let f = intern(&mut txn, &format!("http://ex.org/large_prep_f/{i}")).0;
                let g = intern(&mut txn, &format!("http://ex.org/large_prep_g/{i}")).0;
                txn.insert([Id(f), has, Id(g), Id::DEFAULT_GRAPH]).unwrap();
                pairs.push((f, g));
            }
            let mut seed_runs = Vec::with_capacity(SEED_TOTAL);
            for i in 0..SEED_TOTAL {
                let f = intern(&mut txn, &format!("http://ex.org/large_seed_f/{i}")).0;
                let g = intern(&mut txn, &format!("http://ex.org/large_seed_g/{i}")).0;
                seed_runs.push([f, default.0, g]);
            }
            txn.commit().unwrap();
            let snap = store.snapshot();

            let make_large_closure = |budget: &Arc<Budget>| {
                let terms = Terms::new_in(snap.clone(), budget).unwrap();
                let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
                let mut graph = graph::Graph::with_base_in(Arc::new(base), budget).unwrap();
                // Two runs + >=25% killed rows + floor = u32::MAX exercises ids recount,
                // dead-row merge compaction, dropped-key ghost construction, and batch sort.
                graph
                    .try_add_batch(seed_runs[..SEED_PER_RUN].iter().copied())
                    .unwrap();
                graph
                    .try_add_batch(seed_runs[SEED_PER_RUN..].iter().copied())
                    .unwrap();
                for row in 0..(SEED_DEAD / 2) {
                    assert!(graph.kill(&seed_runs[row]).unwrap());
                    assert!(graph.kill(&seed_runs[SEED_PER_RUN + row]).unwrap());
                }
                graph.set_compaction_floor(u32::MAX);
                let mut closure = incremental::Closure::new(graph, terms).unwrap();
                closure.defaults =
                    Some(incremental::Defaults::new(default.0, FxHashMap::default()));
                closure.put_lookups(lookups::Lookups::new(budget, 0));
                closure.settle().unwrap();
                closure
            };
            let make_ch = || maintain::Changes {
                base_removed: pairs.iter().map(|&(f, g)| [f, default.0, g]).collect(),
                ..Default::default()
            };

            let ref_budget = Budget::new(Some(16 << 20));
            let mut ref_closure = make_large_closure(&ref_budget);
            let ref_base = ref_closure.graph.base_arc().unwrap();
            let mut ref_ch = make_ch();
            let _ref_guard = tier::track_order_prep_progress();
            let (ref_touched, ref_th) = default_geometry_changes_controlled(
                &ref_base,
                &mut ref_closure,
                &mut ref_ch,
                &ref_budget,
                || Ok(()),
            )
            .unwrap();
            let total = tier::read_order_prep_progress();
            drop(_ref_guard);
            let alive_per_order = SEED_TOTAL - SEED_DEAD;
            assert_eq!(
                total.recount_visited, SEED_TOTAL,
                "expected full dead-row ids recount across {SEED_TOTAL} seed rows"
            );
            assert_eq!(
                total.merge_emitted,
                alive_per_order * 2,
                "expected full dead-row merge emission across rel_subj + rel_obj ({} rows)",
                alive_per_order * 2
            );
            assert_eq!(
                total.ghost_checked,
                SEED_DEAD * 2,
                "expected full dropped-key ghost checks across rel_subj + rel_obj ({} keys)",
                SEED_DEAD * 2
            );
            assert!(
                total.sort_compared >= BATCH * 2,
                "expected sort comparisons across rel_subj + rel_obj (>= {}), got {}",
                BATCH * 2,
                total.sort_compared
            );
            let ref_live: Vec<([u64; 3], bool)> = ref_closure.live().collect();
            drop(ref_th);
            drop(ref_base);
            drop(ref_closure);
            assert_eq!(ref_budget.used(), 0);

            #[derive(Clone, Copy)]
            enum Stage {
                Recount,
                Merge,
                Ghost,
                Sort,
            }
            for (name, stage) in [
                ("ids recount", Stage::Recount),
                ("dead-row merge compaction", Stage::Merge),
                ("dropped-key ghost construction", Stage::Ghost),
                ("new-batch sort", Stage::Sort),
            ] {
                let budget = Budget::new(Some(16 << 20));
                let mut closure = make_large_closure(&budget);
                let base = closure.graph.base_arc().unwrap();
                let mut ch = make_ch();
                let used_before = budget.used();
                let live_before: Vec<([u64; 3], bool)> = closure.live().collect();
                let len_before = closure.graph.len();
                let heap_before = closure.graph.heap_bytes();
                let removed_before = ch.base_removed.clone();

                let _prep_guard = tier::track_order_prep_progress();
                let err = default_geometry_changes_controlled(
                    &base,
                    &mut closure,
                    &mut ch,
                    &budget,
                    || {
                        let p = tier::read_order_prep_progress();
                        let hit = match stage {
                            Stage::Recount => p.recount_visited >= 1_024,
                            Stage::Merge => p.merge_emitted >= 1_024,
                            Stage::Ghost => p.ghost_checked >= 1_024,
                            Stage::Sort => p.sort_compared >= 1_024,
                        };
                        if hit {
                            anyhow::bail!("reasoning cancelled");
                        }
                        Ok(())
                    },
                )
                .expect_err("cancellation mid-preparation stage must abort");
                let p = tier::read_order_prep_progress();
                drop(_prep_guard);

                assert!(
                    err.to_string().contains("reasoning cancelled"),
                    "{name}: {err:#}"
                );
                let (done, order_limit) = match stage {
                    Stage::Recount => (p.recount_visited, SEED_TOTAL),
                    Stage::Merge => (p.merge_emitted, alive_per_order),
                    Stage::Ghost => (p.ghost_checked, SEED_DEAD),
                    Stage::Sort => (p.sort_compared, total.sort_compared / 2),
                };
                assert!(
                    done >= 1_024 && done < order_limit,
                    "{name}: expected cancellation mid-loop inside first order (1024 <= done < {order_limit}), got done={done} (progress={p:?}, total={total:?})"
                );
                match stage {
                    Stage::Recount => {
                        assert_eq!(p.merge_emitted, 0, "{name}");
                        assert_eq!(p.ghost_checked, 0, "{name}");
                        assert_eq!(p.sort_compared, 0, "{name}");
                    }
                    Stage::Merge => {
                        assert_eq!(p.recount_visited, SEED_TOTAL, "{name}");
                        assert_eq!(p.ghost_checked, 0, "{name}");
                        assert_eq!(p.sort_compared, 0, "{name}");
                    }
                    Stage::Ghost => {
                        assert_eq!(p.merge_emitted, alive_per_order, "{name}");
                        assert_eq!(p.sort_compared, 0, "{name}");
                    }
                    Stage::Sort => {
                        assert_eq!(p.merge_emitted, alive_per_order, "{name}");
                        assert_eq!(p.ghost_checked, SEED_DEAD, "{name}");
                    }
                }
                assert_eq!(closure.graph.len(), len_before, "{name}");
                assert_eq!(closure.graph.heap_bytes(), heap_before, "{name}");
                assert_eq!(closure.live().collect::<Vec<_>>(), live_before, "{name}");
                assert_eq!(ch.base_removed, removed_before, "{name}");
                assert_eq!(budget.used(), used_before, "{name}");

                let (retry_touched, retry_th) = default_geometry_changes(
                    &base,
                    &mut closure,
                    &mut ch,
                    &budget,
                    &ReasonOptions::default(),
                )
                .expect("retry after preparation cancellation must succeed");
                assert_eq!(retry_touched, ref_touched, "{name}");
                assert_eq!(closure.live().collect::<Vec<_>>(), ref_live, "{name}");
                drop(retry_th);
                drop(base);
                drop(closure);
                assert_eq!(budget.used(), 0, "{name}");
            }
        }
    }

    #[test]
    fn default_geometry_changes_cancellation_polls_radix_sort_flag_merge_and_withdrawals() {
        // 1. `radix_sort_u64` polls inside uniform diff-mask and chunked copy-back, reuses
        //    the caller `Held`'s rounded-up credit under a tight budget, and shrinks `Held`
        //    back on cancellation.
        {
            const N: usize = 9_000;
            let budget = Budget::new(Some(4 << 20));
            let mut held = Held::new(&budget);
            let mut uniform = vec![42u64; N];
            let mut uniform_polls = 0usize;
            radix_sort_u64(&mut uniform, &mut held, "", &mut || {
                uniform_polls += 1;
                Ok(())
            })
            .unwrap();
            assert!(
                uniform_polls >= 3,
                "expected multiple polls across {N} uniform u64 values, got {uniform_polls}"
            );

            // Tight-budget credit reuse: pre-charge `held` so it owns 100% of `budget` with
            // `step - 1` unused rounded-up credit; a separate `Held` would fail, while
            // charging the caller's `held` fits the 800-byte scratch buffer cleanly.
            {
                const STEP: usize = 1024;
                const LIMIT: usize = STEP << 14;
                let tight = Budget::new(Some(LIMIT));
                let mut tight_held = Held::new(&tight);
                tight_held.try_grow(LIMIT - STEP).unwrap();
                tight_held.try_grow(1).unwrap();
                assert_eq!(tight.used(), LIMIT);
                let mut small: Vec<u64> = (0..100u64).rev().collect();
                radix_sort_u64(&mut small, &mut tight_held, "", &mut || Ok(()))
                    .expect("radix_sort_u64 must reuse caller Held credit under tight budget");
                assert!(small.windows(2).all(|w| w[0] <= w[1]));
                assert_eq!(tight_held.bytes(), LIMIT - STEP + 1);
                drop(tight_held);
                assert_eq!(tight.used(), 0);
            }

            // 3 active byte lanes (shifts 0, 8, 16) so final chunked copy-back runs.
            let mut vals: Vec<u64> = (0..N as u64)
                .rev()
                .map(|i| ((i & 0xFF) << 16) | i)
                .collect();
            let _guard = track_reconcile_cancel_progress();
            let err = radix_sort_u64(&mut vals, &mut held, "", &mut || {
                if read_reconcile_cancel_progress().radix_u64_copyback_rows >= 4_096 {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            })
            .expect_err("radix_sort_u64 must abort mid-copy-back on cancellation");
            let p = read_reconcile_cancel_progress();
            drop(_guard);
            assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
            assert!(
                (4_096..N).contains(&p.radix_u64_copyback_rows),
                "expected cancellation strictly mid-copy-back (4096 <= rows < {N}), got {}",
                p.radix_u64_copyback_rows
            );
            assert_eq!(held.bytes(), 0);
            drop(held);
            assert_eq!(budget.used(), 0);
        }

        // 2. `radix_sort_triples_by_subject` reuses caller `Held` credit under a tight
        //    budget and cancels strictly mid-copy-back while shrinking `Held`.
        {
            const N: usize = 9_000;
            {
                const STEP: usize = 4096;
                const LIMIT: usize = STEP << 14;
                let tight = Budget::new(Some(LIMIT));
                let mut tight_held = Held::new(&tight);
                tight_held.try_grow(LIMIT - STEP).unwrap();
                tight_held.try_grow(1).unwrap();
                assert_eq!(tight.used(), LIMIT);
                let mut small: Vec<[u64; 3]> = (0..100u64).rev().map(|i| [i, 7, i + 1]).collect();
                radix_sort_triples_by_subject(&mut small, &mut tight_held, "", || Ok(()))
                    .expect("radix_sort_triples_by_subject must reuse caller Held credit");
                assert!(small.windows(2).all(|w| w[0][0] <= w[1][0]));
                assert_eq!(tight_held.bytes(), LIMIT - STEP + 1);
                drop(tight_held);
                assert_eq!(tight.used(), 0);
            }

            let budget = Budget::new(Some(4 << 20));
            let mut held = Held::new(&budget);
            let mut triples: Vec<[u64; 3]> = (0..N as u64)
                .rev()
                .map(|i| [((i & 0xFF) << 16) | i, 7, i + 1])
                .collect();
            let _guard = track_reconcile_cancel_progress();
            let err = radix_sort_triples_by_subject(&mut triples, &mut held, "", || {
                if read_reconcile_cancel_progress().radix_triple_copyback_rows >= 4_096 {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            })
            .expect_err("radix_sort_triples_by_subject must abort mid-copy-back on cancellation");
            let p = read_reconcile_cancel_progress();
            drop(_guard);
            assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
            assert!(
                (4_096..N).contains(&p.radix_triple_copyback_rows),
                "expected cancellation strictly mid-copy-back (4096 <= rows < {N}), got {}",
                p.radix_triple_copyback_rows
            );
            assert_eq!(held.bytes(), 0);
            drop(held);
            assert_eq!(budget.used(), 0);
        }

        // 3. Restored flag-restoration merge inner advance (`changed[ci] < d[0]`) and
        //    `hasGeometry`-only large `base_removed` withdrawal scan each cancel mid-loop
        //    through `default_geometry_changes_controlled` with live state preserved.
        {
            const SMALL_CHANGED: usize = 2_500;
            let store = Store::in_memory(StoreOptions::default());
            let mut txn = store.write();
            let (has, default) = geo_preds(&mut txn);
            let mut removed_has = Vec::with_capacity(SMALL_CHANGED);
            for i in 0..SMALL_CHANGED {
                let f = intern(&mut txn, &format!("http://ex.org/small_chg_f/{i}")).0;
                let g = intern(&mut txn, &format!("http://ex.org/small_chg_g/{i}")).0;
                removed_has.push([f, has.0, g]);
            }
            // Interned last so `f_hi > all small_chg_f` (forcing `changed[ci] < d[0]` to skip
            // all 2,500 entries in one inner while-loop when `now` contains `f_hi`), plus
            // `f_new` which produces a `new` default so withdrawal scanning inspects `base_removed`.
            let f_hi = intern(&mut txn, "http://ex.org/hi_unchanged_f");
            let g_hi = intern(&mut txn, "http://ex.org/hi_unchanged_g");
            txn.insert([f_hi, has, g_hi, Id::DEFAULT_GRAPH]).unwrap();
            let f_new = intern(&mut txn, "http://ex.org/new_default_f");
            let g_new = intern(&mut txn, "http://ex.org/new_default_g");
            txn.insert([f_new, has, g_new, Id::DEFAULT_GRAPH]).unwrap();
            txn.commit().unwrap();
            let snap = store.snapshot();

            // 3a. Cancel strictly inside the flag-restoration merge inner advance.
            {
                let budget = Budget::new(Some(8 << 20));
                let terms = Terms::new_in(snap.clone(), &budget).unwrap();
                let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
                let mut graph = graph::Graph::with_base_in(Arc::new(base), &budget).unwrap();
                let hi_row = [f_hi.0, default.0, g_hi.0];
                graph.try_add_batch(std::iter::once(hi_row)).unwrap();
                let mut closure = incremental::Closure::new(graph, terms).unwrap();
                closure.defaults = None;
                closure.put_lookups(lookups::Lookups::new(&budget, 0));
                closure.settle().unwrap();
                let base_arc = closure.graph.base_arc().unwrap();
                let mut ch = maintain::Changes {
                    base_added: vec![[f_new.0, has.0, g_new.0]],
                    base_removed: removed_has.clone(),
                    ..Default::default()
                };
                let used_before = budget.used();
                let added_before = ch.base_added.clone();
                let removed_before = ch.base_removed.clone();

                let _guard = track_reconcile_cancel_progress();
                let err = default_geometry_changes_controlled(
                    &base_arc,
                    &mut closure,
                    &mut ch,
                    &budget,
                    || {
                        if read_reconcile_cancel_progress().flag_merge_skipped >= 1_024 {
                            anyhow::bail!("reasoning cancelled");
                        }
                        Ok(())
                    },
                )
                .expect_err("flag-restoration inner advance must abort on cancellation");
                let p = read_reconcile_cancel_progress();
                drop(_guard);
                assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
                assert!(
                    (1_024..SMALL_CHANGED).contains(&p.flag_merge_skipped),
                    "expected cancellation mid flag-merge advance (1024 <= skipped < {SMALL_CHANGED}), got {}",
                    p.flag_merge_skipped
                );
                assert!(closure.defaults.is_none());
                assert!(!closure.flagged(closure.graph.position(&hi_row).unwrap()));
                assert_eq!(ch.base_added, added_before);
                assert_eq!(ch.base_removed, removed_before);
                assert_eq!(budget.used(), used_before);

                let (touched, th) = default_geometry_changes(
                    &base_arc,
                    &mut closure,
                    &mut ch,
                    &budget,
                    &ReasonOptions::default(),
                )
                .expect("retry after flag-merge cancellation must succeed");
                assert_eq!(touched.len(), SMALL_CHANGED + 1);
                assert_eq!(touched.last(), Some(&[f_new.0, default.0, g_new.0]));
                assert!(closure.flagged(closure.graph.position(&hi_row).unwrap()));
                drop(th);
                drop(base_arc);
                drop(closure);
                assert_eq!(budget.used(), 0);
            }

            // 3b. Cancel strictly inside withdrawal scanning (`CancelIndex::build(&ch.base_removed)`)
            //     through `default_geometry_changes_controlled` on a `hasGeometry`-only removal batch.
            {
                let budget = Budget::new(Some(8 << 20));
                let terms = Terms::new_in(snap.clone(), &budget).unwrap();
                let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
                let graph = graph::Graph::with_base_in(Arc::new(base), &budget).unwrap();
                let mut closure = incremental::Closure::new(graph, terms).unwrap();
                let mut init_of = FxHashMap::default();
                init_of.insert(f_hi.0, g_hi.0);
                closure.defaults = Some(incremental::Defaults::new(default.0, init_of));
                closure.put_lookups(lookups::Lookups::new(&budget, 0));
                closure.settle().unwrap();
                let base_arc = closure.graph.base_arc().unwrap();
                let mut ch = maintain::Changes {
                    base_added: vec![[f_new.0, has.0, g_new.0]],
                    base_removed: removed_has,
                    ..Default::default()
                };
                let used_before = budget.used();
                let added_before = ch.base_added.clone();
                let removed_before = ch.base_removed.clone();

                let _guard = track_reconcile_cancel_progress();
                let err = default_geometry_changes_controlled(
                    &base_arc,
                    &mut closure,
                    &mut ch,
                    &budget,
                    || {
                        if read_reconcile_cancel_progress().withdrawal_scan_rows >= 1_024 {
                            anyhow::bail!("reasoning cancelled");
                        }
                        Ok(())
                    },
                )
                .expect_err("withdrawal scan through reconciliation must abort on cancellation");
                let p = read_reconcile_cancel_progress();
                drop(_guard);
                assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
                assert!(
                    (1_024..SMALL_CHANGED).contains(&p.withdrawal_scan_rows),
                    "expected cancellation mid withdrawal scan (1024 <= rows < {SMALL_CHANGED}), got {}",
                    p.withdrawal_scan_rows
                );
                assert_eq!(closure.defaults.as_ref().unwrap().of.len(), 1);
                assert_eq!(ch.base_added, added_before);
                assert_eq!(ch.base_removed, removed_before);
                assert_eq!(budget.used(), used_before);

                let (touched, th) = default_geometry_changes(
                    &base_arc,
                    &mut closure,
                    &mut ch,
                    &budget,
                    &ReasonOptions::default(),
                )
                .expect("retry after withdrawal-scan cancellation must succeed");
                assert_eq!(touched, vec![[f_new.0, default.0, g_new.0]]);
                assert_eq!(closure.defaults.as_ref().unwrap().of.len(), 2);
                drop(th);
                drop(base_arc);
                drop(closure);
                assert_eq!(budget.used(), 0);
            }
        }
    }

    #[test]
    fn explicit_graph_conversion_refuses_or_declines_past_u32_row_space() {
        let store = Store::in_memory(Default::default());
        let snap = store.snapshot();
        let make_oversized_derivation = || {
            let budget = Budget::unlimited();
            let terms = Terms::new_in(snap.clone(), &budget).unwrap();
            let base = Arc::new(facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
            let mut graph = graph::Graph::with_base_in(base, &budget).unwrap();
            let same_as = terms
                .id_for(&Term::NamedNode(NamedNode::new_unchecked(
                    equiv::OWL_SAME_AS,
                )))
                .unwrap();
            // 65,600 aliases -> 65,600 * 65,599 = 4,303,294,400 > u32::MAX derived rows,
            // constructed in O(N) without materializing quadratic pairs.
            let mut eq =
                equiv::EquivTable::new(same_as, true, FxHashSet::default(), &budget).unwrap();
            for i in 1..65_600u64 {
                eq.union(1_000_000, 1_000_000 + i).unwrap();
            }
            graph.set_equiv(Some(eq));
            let warnings = WorkingWarnings::new(&budget);
            Derivation {
                graph,
                terms,
                rules: 0,
                iterations: 0,
                warnings,
                budget,
                defaults: None,
                base_scans: 0,
                threads: 1,
                relation_part: None,
            }
        };

        // 1. Required explicit closure refuses cleanly BEFORE allocating staging buffers
        //    even under an unlimited memory budget.
        let err = match make_oversized_derivation().into_closure(None, None) {
            Ok(_) => panic!("explicit closure exceeding u32 row space must fail"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("row id space exhausted"),
            "unexpected error: {err:#}"
        );

        // 2. Optional bounded caching declines cleanly (`Ok(None)`) BEFORE allocating
        //    even when `cache_limit == usize::MAX` and the memory budget is unlimited.
        let cached = make_oversized_derivation()
            .into_closure_bounded(usize::MAX, None)
            .expect("optional cache conversion must decline cleanly instead of failing");
        assert!(
            cached.is_none(),
            "optional caching must decline when derived count exceeds u32 row space"
        );
    }

    #[test]
    fn owl_rl_reflexive_profile_round_trips_and_uses_enum_variant() {
        let p = Profile::owl_rl_reflexive();
        assert_eq!(p, Profile::OwlRlReflexive);
        assert_eq!(p.name(), "owl-rl-reflexive");
        assert_eq!(
            "owl-rl-reflexive".parse::<Profile>().unwrap(),
            Profile::OwlRlReflexive
        );
        assert!(p.representative_rules());
        assert!(p.text().starts_with(OWL_RL_RULES));
        assert!(p.text().contains("eq-ref-s"));
        assert!(p.rules().is_ok());
    }

    #[test]
    fn maintain_cache_enforces_byte_ceiling() {
        let store = Store::in_memory(StoreOptions::default());
        {
            let mut txn = store.write();
            let a = intern(&mut txn, "urn:a");
            let b = intern(&mut txn, "urn:b");
            let x = intern(&mut txn, "urn:x");
            let sub = intern(&mut txn, "http://www.w3.org/2000/01/rdf-schema#subClassOf");
            let rdf_type = intern(&mut txn, "http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
            txn.insert([a, sub, b, Id::DEFAULT_GRAPH]).unwrap();
            txn.insert([x, rdf_type, a, Id::DEFAULT_GRAPH]).unwrap();
            txn.commit().unwrap();
        }
        let tiny = Cache::default().with_max_bytes(1);
        assert_eq!(tiny.max_bytes(), 1);
        let rep = materialize_incremental(
            &store,
            &Profile::Rdfs,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&tiny),
            },
            &ReasonOptions::default(),
        )
        .unwrap();
        assert!(rep.inferred > 0);
        assert!(
            tiny.kept().is_none(),
            "1-byte cache ceiling must decline retaining the closure"
        );

        let default_cache = Cache::default();
        assert_eq!(default_cache.max_bytes(), DEFAULT_CACHE_BYTES);
        materialize_incremental(
            &store,
            &Profile::Rdfs,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&default_cache),
            },
            &ReasonOptions::default(),
        )
        .unwrap();
        assert!(
            default_cache.kept().is_some(),
            "default byte budget must retain a small closure"
        );
    }
}

#[cfg(test)]
mod finish_warning_tests;

#[cfg(test)]
mod run_inputs_tests;

#[cfg(test)]
mod write_full_tests;
