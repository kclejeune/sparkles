//! Query-time reasoning (spec F17 Phase 1): the [`ReasoningProvider`] a query carries
//! to derive, on demand, the facts its patterns need.
//!
//! A session compiles the rules for the snapshot the query reads, with backward rules
//! among them, makes the demand program of [`demand`] for the query's demands, and
//! evaluates it with the semi-naive engine over the base tier of the input graphs as the
//! caller sees them. Lower stages (the patterns `noValue` reads) run first, to their
//! fixpoint. Each call of [`derive`](ReasoningSession::derive) adds the magic facts of
//! its demands' constants and seeds and continues the evaluation from them, so later
//! calls build on what earlier calls derived. Each derivation runs under the query's
//! deadline, cancellation and memory budget and a limit of derived facts.

mod checkpoint;
mod representatives;

use crate::budget::{Budget, BudgetFailure, Held, WorkingWarnings, table_bytes, table_capacity};
use crate::demand::{self, ConeStats, Key, KeyP, Pass, Program, TransformError, Vocab};
use crate::engine::{self, Atom, CHead, CRule, Slot};
use crate::facts::Base;
use crate::graph::{Graph, Triple};
use crate::inputs::{self, Inputs};
use crate::parser::{Direction, Rule};
use crate::tables::{self, Chunk, Table};
use crate::terms::{LocalTerm, Terms};
use crate::{Extras, InferredLimitExceeded, Profile};
use oxrdf::Term;
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::error::ComponentError;
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::sparql::reasoning::{
    Demand, DemandInfo, DemandReport, DemandTerm, Derived, LocalTerm as OutTerm, ReasoningProvider,
    ReasoningSession, Report, SessionRead, SessionRequest, SharedTable,
};
use sparkles_core::store::{SharedOverlay, Snapshot};
use sparkles_core::{Error, Result};
use sparkles_incremental::footprint::Resolved as FootprintResolved;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The facts one query may derive by default (spec F17 §8). Magic facts do not count:
/// they are charged to the query's memory budget.
pub const DEFAULT_MAX_DERIVED: usize = 1_000_000;

/// The code of an error for a derivation that passed a limit.
pub const BUDGET_CODE: &str = "reasoning-budget";
/// The code of an error for rules that cannot be evaluated on demand.
pub const RULES_CODE: &str = "reasoning-rules";

/// How often a derivation checks the query's deadline and cancellation.
const STOP_POLL: Duration = Duration::from_millis(5);

#[derive(Clone)]
struct Shared {
    profile: Profile,
    extras: Extras,
    rules: Arc<Vec<Rule>>,
    /// the profile or vocabulary of each rule of `rules`
    sources: Arc<Vec<String>>,
    /// whether the materialization adds GeoSPARQL default geometries
    geo_default: bool,
    inputs: Inputs,
    digest: u64,
    max_derived: usize,
    max_iterations: usize,
    /// the most branches of one basic graph pattern's OWL 2 QL rewriting
    max_union: usize,
    warnings: Vec<String>,
    /// a rule program of the IR (item 839) that the sessions evaluate in place of
    /// `rules`, made over each session's terms (see [`QueryReasoner::with_program`])
    program: Option<ProgramSource>,
    /// `program` was given directly (by a test) and not made from the rule text, so the
    /// table cache's keys do not name it
    direct_program: bool,
    /// for the built-in OWL program, its rules split so that a session compiles the Jena
    /// rules as the profile path does and only the rules with relations as a program
    split: Option<Arc<Split>>,
    /// whether the sessions close the adorned copies of transitive rules with closure
    /// operators (spec F23 Phase 2); `SPARKLES_DEMAND_CLOSURES=0` turns them off
    closures: bool,
    /// the server/dataset query pool used when a caller passes no explicit parent handle
    pool: Option<Arc<sparkles_core::sparql::pool::QueryPool>>,
    /// explicit parent handle override for sessions/rewrites when `req.memory_parent` is absent
    memory_parent: Option<crate::ParentHandle>,
}

impl Shared {
    fn resolve_memory_parent(&self, req: &SessionRead) -> Option<crate::ParentHandle> {
        req.memory_parent
            .clone()
            .or_else(|| self.memory_parent.clone())
            .or_else(|| self.pool.as_ref().map(|p| p.work_parent()))
    }
}

/// The rules of the built-in OWL program (items 517 and 1740) in two parts. Its rules with
/// relations are few, and the rest are Jena rules, which the frontend would compile one by
/// one, enter into the program, stratify, lower and flatten again in every session. A
/// session compiles the Jena rules as the profile path does and the program of the rules
/// with relations alone, and merges the two in the text's order. The program has no
/// negation and keeps Jena's order of list reads, so the merged rules are those that the
/// whole program lowers to.
struct Split {
    jena: Vec<Rule>,
    /// the index in the whole text of each rule of `jena`
    jena_index: Vec<usize>,
    relations: Vec<Rule>,
    /// the index in the whole text of each rule of `relations`
    relations_index: Vec<usize>,
    relations_checked: crate::engine::frontend::Checked,
}

impl Split {
    fn of(rules: &[Rule]) -> anyhow::Result<Split> {
        let mut split = Split {
            jena: Vec::new(),
            jena_index: Vec::new(),
            relations: Vec::new(),
            relations_index: Vec::new(),
            relations_checked: crate::engine::frontend::Checked { owl: true },
        };
        for (i, r) in rules.iter().enumerate() {
            if crate::parser::uses_program(std::slice::from_ref(r)) {
                split.relations.push(r.clone());
                split.relations_index.push(i);
            } else {
                split.jena.push(r.clone());
                split.jena_index.push(i);
            }
        }
        split.relations_checked = crate::engine::frontend::Checked::of(&split.relations)?;
        anyhow::ensure!(
            split.relations_checked.owl,
            "the rules with relations of the OWL program are not the OWL set"
        );
        Ok(split)
    }
}

/// A rule program of the IR over a session's terms.
pub(crate) type ProgramSource = Arc<
    dyn Fn(
            &Terms,
            &mut WorkingWarnings,
            &mut dyn FnMut() -> anyhow::Result<()>,
        ) -> anyhow::Result<crate::engine::frontend::ProgramInfo>
        + Send
        + Sync,
>;

/// A reasoner that derives facts for queries on demand, with the rules of a profile.
#[derive(Clone)]
pub struct QueryReasoner {
    shared: Arc<Shared>,
}

impl QueryReasoner {
    /// The rules of `profile` with the vocabularies of `extras`, over the input graphs
    /// `inputs`, with [`DEFAULT_MAX_DERIVED`] as the limit of derived facts.
    pub fn new(profile: Profile, extras: &Extras, inputs: Inputs) -> anyhow::Result<QueryReasoner> {
        // Keep only the four immutable, built-in programs. A session still resolves
        // its own inputs and SWRL and never publishes a pool or request handle here.
        static SIMPLE: std::sync::OnceLock<QueryReasoner> = std::sync::OnceLock::new();
        static RDFS: std::sync::OnceLock<QueryReasoner> = std::sync::OnceLock::new();
        static RL: std::sync::OnceLock<QueryReasoner> = std::sync::OnceLock::new();
        static QL: std::sync::OnceLock<QueryReasoner> = std::sync::OnceLock::new();
        let slot = match profile {
            Profile::RdfsSimple => &SIMPLE,
            Profile::Rdfs => &RDFS,
            Profile::OwlRl => &RL,
            Profile::OwlQl => &QL,
            _ => return Self::build(profile, extras, inputs),
        };
        if extras != &Extras::default() {
            return Self::build(profile, extras, inputs);
        }
        if slot.get().is_none() {
            let _ = slot.set(Self::build(profile, extras, Inputs::default())?);
        }
        let mut r = slot.get().expect("built-in initialized").clone();
        let closures = std::env::var("SPARKLES_DEMAND_CLOSURES").map_or(true, |v| v != "0");
        // Options belong to one reasoner. Only the immutable program and
        // the profile's parsed rule and source arrays are shared.
        let shared = Arc::make_mut(&mut r.shared);
        shared.inputs = inputs;
        shared.closures = closures;
        Ok(r)
    }

    fn build(profile: Profile, extras: &Extras, inputs: Inputs) -> anyhow::Result<QueryReasoner> {
        let rules = crate::profile_rules(&profile, extras)?;
        let sources = crate::rule_sources(&profile, extras)?;
        let mut warnings = Vec::new();
        if extras.geo_default_geometry {
            warnings.push(
                "geo:hasDefaultGeometry is materialized only; query-time reasoning does not derive it"
                    .to_string(),
            );
        }
        // a rule text with relations or `not` is a rule program, compiled by the frontend
        // over each session's terms (item 839's plan, §22.4)
        // which depends only on the text, so the sessions do not check it again
        let checked = crate::engine::frontend::Checked::of(&rules)?;
        let split = match crate::parser::uses_program(&rules) && checked.owl {
            true => Some(Arc::new(Split::of(&rules)?)),
            false => None,
        };
        let program: Option<ProgramSource> = crate::parser::uses_program(&rules).then(|| {
            let (parsed, checked) = match &split {
                Some(s) => (Arc::new(s.relations.clone()), s.relations_checked),
                None => (Arc::new(rules.clone()), checked),
            };
            let source: ProgramSource = Arc::new(
                move |t: &Terms,
                      w: &mut WorkingWarnings,
                      check: &mut dyn FnMut() -> anyhow::Result<()>| {
                    crate::engine::frontend::compile_checked(&parsed, checked, t, w, true, check)
                },
            );
            source
        });
        Ok(QueryReasoner {
            shared: Arc::new(Shared {
                digest: crate::rules_digest(&profile, extras),
                profile,
                extras: extras.clone(),
                rules: Arc::new(rules),
                sources: Arc::new(sources),
                geo_default: extras.geo_default_geometry,
                inputs,
                max_derived: DEFAULT_MAX_DERIVED,
                // a linear chain of n nodes takes n iterations, so the limit of derived
                // facts and the query's deadline bound the run instead
                max_iterations: usize::MAX,
                max_union: crate::qlrewrite::DEFAULT_MAX_UNION,
                warnings,
                program,
                direct_program: false,
                split,
                closures: std::env::var("SPARKLES_DEMAND_CLOSURES").map_or(true, |v| v != "0"),
                pool: None,
                memory_parent: None,
            }),
        })
    }

    /// The same reasoner with at most `n` derived facts per query (`usize::MAX` sets no
    /// limit).
    pub fn with_max_derived(self, n: usize) -> QueryReasoner {
        let mut s = (*self.shared).clone();
        s.max_derived = n;
        QueryReasoner {
            shared: Arc::new(s),
        }
    }

    /// The same reasoner with at most `n` branches in the OWL 2 QL rewriting of one basic
    /// graph pattern (`budget.maxUnion`, spec F17 §7). Only the `owl-ql` profile rewrites.
    pub fn with_max_union(self, n: usize) -> QueryReasoner {
        let mut s = (*self.shared).clone();
        s.max_union = n.max(1);
        QueryReasoner {
            shared: Arc::new(s),
        }
    }

    /// Bind this reasoner to `pool` so sessions and OWL 2 QL rewrites without a query-level
    /// parent handle reserve from fresh per-run `pool.work_parent()` handles.
    pub fn with_pool(self, pool: Arc<sparkles_core::sparql::pool::QueryPool>) -> QueryReasoner {
        let mut s = (*self.shared).clone();
        s.pool = Some(pool);
        QueryReasoner {
            shared: Arc::new(s),
        }
    }

    /// Bind this reasoner to an explicit parent handle used when `SessionRequest::memory_parent`
    /// is `None`.
    pub fn with_memory_parent(self, parent: crate::ParentHandle) -> QueryReasoner {
        let mut s = (*self.shared).clone();
        s.memory_parent = Some(parent);
        QueryReasoner {
            shared: Arc::new(s),
        }
    }

    /// The same reasoner over the rule program that `source` makes over each session's
    /// terms, in place of its profile's rules (item 839's plan, §20.2), for tests that
    /// build IR rules directly. Its sessions neither read nor fill the table cache, whose
    /// keys name the profile's rule text and not `source`.
    #[cfg(test)]
    pub(crate) fn with_program(self, source: ProgramSource) -> QueryReasoner {
        let mut s = (*self.shared).clone();
        s.sources = Arc::new(vec!["rules".to_string()]);
        s.program = Some(source);
        s.direct_program = true;
        s.split = None;
        QueryReasoner {
            shared: Arc::new(s),
        }
    }

    /// The same reasoner with the closure operators of its demand programs on or off,
    /// for the tests that compare the two.
    #[cfg(test)]
    pub(crate) fn with_closures(self, on: bool) -> QueryReasoner {
        let mut shared = Arc::try_unwrap(self.shared).unwrap_or_else(|s| (*s).clone());
        shared.closures = on;
        QueryReasoner {
            shared: Arc::new(shared),
        }
    }

    /// The most branches of one basic graph pattern's OWL 2 QL rewriting.
    pub fn max_union(&self) -> usize {
        self.shared.max_union
    }

    /// Under `owl-ql`, the OWL 2 QL TBox of the input graphs that the caller of `req`
    /// reads, with the axioms the rewriting ignores (spec F17 §7). `None` for the other
    /// profiles.
    ///
    /// The raw payload is caller-owned after construction. Use
    /// [`Self::owl_ql_tbox_guarded`] to keep admission for its full lifetime.
    pub fn owl_ql_tbox(&self, req: &SessionRequest) -> Result<Option<Arc<crate::qlrewrite::Tbox>>> {
        Ok(self.owl_ql_tbox_guarded(req)?.map(|c| c.tbox))
    }

    /// Keep a TBox admitted while it is used.
    pub fn owl_ql_tbox_guarded(
        &self,
        req: &SessionRequest,
    ) -> Result<Option<crate::qlrewrite::ChargedTbox>> {
        self.owl_ql_tbox_for_read(&SessionRead::from(req))
    }

    #[doc(hidden)]
    pub fn owl_ql_tbox_for_read(
        &self,
        req: &SessionRead,
    ) -> Result<Option<crate::qlrewrite::ChargedTbox>> {
        (req.stop)()?;
        if self.shared.profile != Profile::OwlQl {
            return Ok(None);
        }
        let parent = self.shared.resolve_memory_parent(req);
        let budget = crate::budget::Budget::with_parent(
            req.max_memory.map(|m| m.min(usize::MAX as u64) as usize),
            parent,
        );
        crate::qlrewrite::tbox_charged(req, &self.shared.inputs, &budget).map(Some)
    }

    /// The limit of derived facts per query.
    pub fn max_derived(&self) -> usize {
        self.shared.max_derived
    }

    /// The profile.
    pub fn profile(&self) -> &Profile {
        &self.shared.profile
    }

    /// The configured inputs of this query-time program.
    pub fn inputs(&self) -> &Inputs {
        &self.shared.inputs
    }

    /// The vocabularies and default-geometry setting of the configured program.
    pub fn extras(&self) -> &Extras {
        &self.shared.extras
    }

    /// The digest of the rules ([`crate::rules_digest`]), which a materialization with
    /// the same rules records.
    pub fn digest(&self) -> u64 {
        self.shared.digest
    }

    /// Why the facts of a materialization of these rules cannot be read beside facts
    /// derived for a query, when the rules hold a top-level backward rule (spec F17 §4.3
    /// as built). The two sources agree only when the program is monotone and makes no
    /// terms, so that the materialization, which skips the backward rules, holds a subset
    /// of what the whole program derives. Any builtin outside the pure tests and functions
    /// of their arguments therefore counts as a hazard: `noValue` and the list builtins
    /// read facts the backward rules can add, so their answers can change, and `makeTemp`,
    /// `makeSkolem` and `now` make terms that differ between the two runs. A head that
    /// holds a blank-node constant, a functor or a list action does the same. An unknown
    /// builtin counts as a hazard too. `None` when the two can be read together.
    pub fn mixing_hazard(&self) -> Option<String> {
        use crate::builtins::{BuiltinKind as B, HeadAction};
        use crate::parser::{Clause, Node};
        if !self.has_backward_rules() {
            return None;
        }
        fn pure(kind: B) -> bool {
            !matches!(
                kind,
                B::NoValue
                    | B::MakeTemp
                    | B::MakeSkolem
                    | B::Now
                    | B::ListMember
                    | B::ListContains
                    | B::ListNotContains
                    | B::ListLength
                    | B::ListEntry
                    | B::ListForAll
            )
        }
        fn makes_terms(n: &Node) -> bool {
            matches!(
                n,
                Node::Const(oxrdf::Term::BlankNode(_)) | Node::Functor(..)
            )
        }
        fn find(clauses: &[Clause], head: bool) -> Option<String> {
            clauses.iter().find_map(|c| match c {
                Clause::Builtin(b) if head => matches!(HeadAction::from_name(&b.name), Some(Ok(_)))
                    .then(|| format!("calls {}", b.name)),
                Clause::Builtin(b) => {
                    (!B::from_name(&b.name).is_some_and(pure)).then(|| format!("calls {}", b.name))
                }
                Clause::Rule(r) => find(&r.body, false).or_else(|| find(&r.head, true)),
                // a relation atom reads or gives facts as a triple does, so a head atom
                // that holds a blank node or a functor makes terms, and `not` reads the
                // facts as `noValue` does
                Clause::Relation(a) => (head && a.args.iter().any(makes_terms))
                    .then(|| "makes a blank node or functor in its head".to_string()),
                Clause::Not(_) => Some("negates an atom".to_string()),
                Clause::Triple(t) => (head
                    && [&t.subject, &t.predicate, &t.object]
                        .into_iter()
                        .any(makes_terms))
                .then(|| "makes a blank node or functor in its head".to_string()),
            })
        }
        self.shared
            .rules
            .iter()
            .find_map(|r| {
                find(&r.body, false)
                    .or_else(|| find(&r.head, true))
                    .map(|b| (r, b))
            })
            .map(|(r, b)| {
                format!(
                    "rule '{}' {b}, so the materialization, which skips the backward rules, \
                     cannot be read beside derived facts",
                    r.label()
                )
            })
    }

    /// Whether the rules hold a top-level backward rule, whose facts a materialization
    /// lacks since the materializer skips such rules (spec F17 §5.1). The profiles
    /// `rdfs`, `rdfs-simple` and `owl-rl` hold none.
    pub fn has_backward_rules(&self) -> bool {
        self.shared
            .rules
            .iter()
            .any(|r| r.direction == Direction::Backward)
    }

    /// This reasoner as the provider [`QueryOptions::reasoning`] takes.
    ///
    /// [`QueryOptions::reasoning`]: sparkles_core::sparql::QueryOptions::reasoning
    pub fn provider(&self) -> Arc<dyn ReasoningProvider> {
        Arc::new(self.clone())
    }
}

impl ReasoningProvider for QueryReasoner {
    fn label(&self) -> String {
        format!("demand, profile {}", self.shared.profile.name())
    }

    /// A session for one query. Under `owl-ql` it derives the patterns the rewriting
    /// leaves with the rules of the OWL 2 QL axioms of the input graphs the caller reads
    /// (`qlrewrite::FallbackRules`), so it reads no axiom outside the profile.
    fn start(&self, req: SessionRequest) -> Result<Box<dyn ReasoningSession>> {
        self.start_read(SessionRead::from(&req))
    }

    fn rewrites(&self) -> bool {
        self.shared.profile == Profile::OwlQl
    }

    /// Under `owl-ql`, the query rewritten against the OWL 2 QL axioms of the input
    /// graphs the caller reads (spec F17 §7).
    fn rewrite(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::Rewritten>> {
        Ok(self
            .rewrite_guarded(query, bound, req)?
            .map(sparkles_core::sparql::reasoning::GuardedRewritten::into_rewritten))
    }

    fn rewrite_guarded(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.rewrite_guarded_with_extensions(query, bound, req, None)
    }

    fn rewrite_guarded_with_extensions(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.rewrite_read(query, bound, &SessionRead::from(req), extensions)
    }

    fn rewrite_on_store_default(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.rewrite_scoped(query, bound, &SessionRead::from(req), extensions, true)
    }
}

impl QueryReasoner {
    #[doc(hidden)]
    pub fn start_read(&self, req: SessionRead) -> Result<Box<dyn ReasoningSession>> {
        let (shared, fallback) = self.session_config(&req)?;
        Ok(Box::new(Session::new_in(shared, req, fallback)?))
    }

    #[doc(hidden)]
    pub fn rewrite_read(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRead,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.rewrite_scoped(query, bound, req, extensions, false)
    }

    #[doc(hidden)]
    pub fn rewrite_scoped(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRead,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
        store_default: bool,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        if self.shared.profile != Profile::OwlQl {
            return Ok(None);
        }
        let parent = self.shared.resolve_memory_parent(req);
        let budget = crate::budget::Budget::with_parent(
            req.max_memory.map(|m| m.min(usize::MAX as u64) as usize),
            parent,
        );
        let charged_tbox = crate::qlrewrite::tbox_charged(req, &self.shared.inputs, &budget)?;
        crate::qlrewrite::rewrite_scoped(
            query,
            bound,
            &charged_tbox.tbox,
            &charged_tbox.graphs,
            self.shared.max_union,
            &budget,
            extensions,
            Some(&req.snap),
            store_default,
            &*req.stop,
        )
    }
}

impl QueryReasoner {
    /// The configuration of a session for `req`, a query's or an explanation's: under
    /// `owl-ql` the program of the OWL 2 QL axioms ([`Self::ql_fallback`]) with the budget
    /// and the reservation of its rules, which the session keeps, and the reasoner's own
    /// configuration under the other profiles.
    fn session_config(&self, req: &SessionRead) -> Result<(Arc<Shared>, Option<Fallback>)> {
        if self.shared.profile == Profile::OwlQl {
            let (shared, fallback) = self.ql_fallback(req)?;
            return Ok((shared, Some(fallback)));
        }
        Ok((self.shared.clone(), None))
    }

    /// The configuration of an `owl-ql` session: the rules of the OWL 2 QL axioms of the
    /// input graphs `req`'s caller reads, with the configured vocabularies, in place of
    /// the `owl-rl` rules. The digest of the rule text keys its tables. The copy of the
    /// rules stays charged, with the session's budget, while the session runs.
    fn ql_fallback(&self, req: &SessionRead) -> Result<(Arc<Shared>, Fallback)> {
        let parent = self.shared.resolve_memory_parent(req);
        let budget = crate::budget::Budget::with_parent(
            req.max_memory.map(|m| m.min(usize::MAX as u64) as usize),
            parent,
        );
        let tbox = crate::qlrewrite::tbox_charged(req, &self.shared.inputs, &budget)?;
        // the rules are made once per TBox, and the session's copy lives while it runs
        let (fallback, rules_held) = tbox.fallback_charged(&budget, &*req.stop)?;
        let profile = Profile::Rules(fallback.text.clone());
        let mut rules = fallback.rules.clone();
        let mut sources = vec!["owl-ql".to_string(); rules.len()];
        for v in &self.shared.extras.vocabularies {
            let more = v
                .rules()
                .map_err(|e| component("reasoning-failed", format!("the {v} vocabulary: {e}")))?;
            sources.extend(std::iter::repeat_n(v.name().to_string(), more.len()));
            rules.extend(more);
        }
        let mut shared = (*self.shared).clone();
        shared.digest = crate::rules_digest(&profile, &self.shared.extras);
        shared.rules = Arc::new(rules);
        shared.sources = Arc::new(sources);
        shared.program = None;
        shared.direct_program = false;
        drop(tbox);
        Ok((Arc::new(shared), Fallback { rules_held, budget }))
    }

    /// A query's session, with linear recursion rewritten or not, for tests.
    #[cfg(test)]
    pub(crate) fn test_session(&self, req: SessionRequest, linear: bool) -> Result<Session> {
        let mut s = Session::new(self.shared.clone(), req)?;
        s.rewrite_linear = linear;
        Ok(s)
    }

    /// F18 needs all intermediate rows and original premises. Skip filtered
    /// result tables and linear rewriting. The schema and complete stage
    /// checkpoints remain usable unless a hypothesis changes the inputs.
    /// Under `owl-ql` the explanation's program is the query's, of the OWL 2 QL axioms
    /// alone, so it proves no fact that a query omits (spec F18 §3.1).
    pub(crate) fn explain_session(&self, req: SessionRequest, cached: bool) -> Result<Session> {
        // Graph-only policies are applied by resolve_session_inputs_controlled,
        // which skips denied roots before even probing their imports.
        let mut req = if req.readable.as_ref().is_some_and(|a| a.hides_triples()) {
            req.prepare_read_only()?
        } else {
            SessionRead::from(&req)
        };
        let (shared, fallback) = self.session_config(&req)?;
        req.no_cache = true;
        let mut s = Session::new_in(shared, req, fallback)?;
        s.rewrite_linear = false;
        s.closures = Some(false);
        s.view = None;
        if !cached {
            s.schema_view = None;
        }
        Ok(s)
    }
}

fn component(code: &str, msg: impl Into<String>) -> Error {
    Error::Component(Box::new(ComponentError::new("reasoner", code, msg)))
}

pub(crate) fn memory_error(e: BudgetFailure, what: &str) -> Error {
    if let Some(core) = e.core_error() {
        return core;
    }
    if matches!(&e, BudgetFailure::Parent { .. }) {
        return component(
            "reasoning-failed",
            format!("memory ownership refusal while deriving {what}: {e}"),
        );
    }
    component(
        BUDGET_CODE,
        format!("query-time reasoning passed the query's memory budget while deriving {what}: {e}"),
    )
}

/// The query's demand `d`, written for messages.
fn demand_text(d: &Demand) -> String {
    let t = |x: &DemandTerm| match x {
        DemandTerm::Var => "?".to_string(),
        DemandTerm::Const(t) => t.to_string(),
        DemandTerm::Seeded => "(seeds)".to_string(),
    };
    format!("{{ {} {} {} }}", t(&d.s), t(&d.p), t(&d.o))
}

/// What a [`Session::run`] call is deriving, formatted lazily only on error or debug
/// tracing so large literal demands are never formatted on the normal path.
#[derive(Clone, Copy)]
enum RunWhat<'a> {
    Label(&'a str),
    Demands(&'a [usize]),
}

fn format_what<'a>(
    what: RunWhat<'a>,
    demands: &[Demand],
    keys: &[Key],
    consts: &[[u64; 3]],
) -> std::borrow::Cow<'a, str> {
    match what {
        RunWhat::Label(s) => std::borrow::Cow::Borrowed(s),
        RunWhat::Demands(ids) => std::borrow::Cow::Owned(
            ids.iter()
                .map(|&d| {
                    if let Some(demand) = demands.get(d) {
                        demand_text(demand)
                    } else {
                        let c = &consts[d];
                        let k = &keys[d];
                        let s = if k.s {
                            format!("#{}", c[0])
                        } else {
                            "?".to_string()
                        };
                        let p = match k.p {
                            KeyP::Const(id) => format!("#{id}"),
                            _ => "?".to_string(),
                        };
                        let o = if k.o {
                            format!("#{}", c[2])
                        } else {
                            "?".to_string()
                        };
                        format!("{{ {s} {p} {o} }}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
        ),
    }
}

/// A short name of a term for EXPLAIN.
fn short(t: &Term) -> String {
    const NS: [(&str, &str); 4] = [
        ("rdf:", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
        ("rdfs:", "http://www.w3.org/2000/01/rdf-schema#"),
        ("owl:", "http://www.w3.org/2002/07/owl#"),
        ("xsd:", "http://www.w3.org/2001/XMLSchema#"),
    ];
    if let Term::NamedNode(n) = t {
        for (p, ns) in NS {
            if let Some(l) = n.as_str().strip_prefix(ns) {
                return format!("{p}{l}");
            }
        }
    }
    t.to_string()
}

/// The statistics of a snapshot for the cone estimate of a demand (spec F17 §4.3): the
/// generation's predicate statistics with the delta's, over every graph, since the
/// input graphs' share of the store is not known before the program runs.
struct SnapStats<'a> {
    snap: &'a Snapshot,
}

impl ConeStats for SnapStats<'_> {
    fn predicate(&self, p: u64) -> (f64, f64, f64) {
        let count = self
            .snap
            .predicate_count(Perm::Pso, &[p])
            .unwrap_or_else(|| self.snap.estimate(Perm::Pso, &[p]));
        let base = self.snap.generation.stats.predicate(p);
        let delta = self.snap.delta.predicate(p);
        let mut ds =
            base.map_or(0, |s| s.distinct_subjects) + delta.map_or(0, |d| d.distinct_subjects);
        let mut dos =
            base.map_or(0, |s| s.distinct_objects) + delta.map_or(0, |d| d.distinct_objects);
        // a store without statistics: every fact counts as its own subject and object
        if ds == 0 {
            ds = count;
        }
        if dos == 0 {
            dos = count;
        }
        (count as f64, ds as f64, dos as f64)
    }

    fn totals(&self) -> (f64, f64, f64) {
        let s = &self.snap.generation.stats;
        let n = s.quads + self.snap.delta.inserts() as u64;
        (
            n as f64,
            s.distinct_subjects.max(1) as f64,
            s.distinct_predicates.max(1) as f64,
        )
    }
}

/// Which rows of a range of the derived tier [`Session::export_rows`] returns.
#[derive(Clone, Copy)]
enum Rows {
    All,
    /// the facts of the schema vocabulary
    Schema,
    /// the others
    Instances,
}

/// Which position of a demand its seeds bind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seeded {
    None,
    Subject,
    Object,
}

/// The parts of a session an explanation's search reads (see [`Session::parts`]).
pub(crate) struct Parts<'a> {
    pub graph: &'a mut Graph,
    pub terms: &'a Terms,
    pub rules: &'a [CRule],
    pub infos: &'a [engine::RuleInfo],
    pub sources: &'a [String],
    pub geo_default: bool,
    pub inputs: &'a [Id],
    pub snap: &'a Arc<Snapshot>,
    pub budget: &'a Arc<Budget>,
    pub compact_rounds: &'a [u32],
    /// the relations of the session's rule program (item 839)
    pub relations: Option<&'a crate::ir::Relations>,
}

/// The rules a session evaluates: its profile's, compiled, or a rule program's, lowered
/// with the infos of its IR rules and its relations (item 839).
enum Compiled {
    Profile(engine::CompiledInfo),
    Program {
        rules: Vec<CRule>,
        infos: Vec<engine::RuleInfo>,
        /// the program, which charges its relation catalog, kept for the catalog
        program: Box<crate::engine::frontend::ProgramInfo>,
        /// the program runs as `engine::run_program` runs it: it has an IR feature, so
        /// its lists are read again when their cells arrive, in every stage
        replay: bool,
        /// the charges of the rules, their infos and the lowering's buffers, and of the
        /// Jena rules compiled beside the program ([`Split`])
        _held: (
            crate::budget::Held,
            crate::ir::lower::Lowered,
            Option<(crate::budget::Held, crate::budget::Held)>,
        ),
    },
}

fn session_check(
    stop: &Arc<dyn Fn() -> Result<()> + Send + Sync>,
) -> impl FnMut() -> anyhow::Result<()> + '_ {
    move || stop().map_err(anyhow::Error::new)
}

pub(crate) fn session_compile_error(e: anyhow::Error, what: &str) -> Error {
    if let Some(m) = BudgetFailure::from_anyhow(&e) {
        return memory_error(m, what);
    }
    match e.downcast::<Error>() {
        Ok(core) => core,
        Err(e) => component(RULES_CODE, format!("{e:#}")),
    }
}

/// The lowered rules of the program that `source` makes over `terms`, in stratum order.
/// Demand stages every negation in a stage of its own below its rule (see
/// [`demand::transform`]), so the strata's boundaries are not kept.
fn program_rules(
    source: &ProgramSource,
    split: Option<&Split>,
    terms: &Terms,
    budget: &Arc<Budget>,
    warnings: &mut WorkingWarnings,
    stop: &Arc<dyn Fn() -> Result<()> + Send + Sync>,
) -> Result<Compiled> {
    let mut check = session_check(stop);
    // the Jena rules of a split program as the profile path compiles them
    let jena = match split {
        Some(s) => Some(
            engine::compile_info_controlled(&s.jena, terms, warnings, true, &mut check)
                .map_err(|e| session_compile_error(e, "the compiled rules"))?,
        ),
        None => None,
    };
    let program = Box::new(
        source(terms, warnings, &mut check)
            .map_err(|e| session_compile_error(e, "the rule program"))?,
    );
    let mut lowered = program
        .program
        .lower_without_existentials(budget)
        .map_err(|e| match e {
            crate::ir::lower::LowerError::Memory(m) => memory_error(m, "the rule program"),
            e => component(RULES_CODE, e.to_string()),
        })?;
    // the built-in OWL relations keep the Jena path's order of list reads (item 517)
    let replay = lowered.shape != crate::ir::lower::Shape::Jena && !program.program.ordered;
    let mut held = crate::budget::Held::new(budget);
    let (mut rules, mut infos) =
        crate::explain::flat_rules(&program.program, &mut lowered, &mut held, &program.lines)
            .map_err(|e| memory_error(e, "the rule program"))?;
    let jena_held = match (split, jena) {
        (Some(s), Some(jena)) => {
            let (jrules, mut jinfos, mut jheld) = jena.into_parts();
            for i in &mut infos {
                i.parsed = s.relations_index[i.parsed];
            }
            for i in &mut jinfos {
                i.parsed = s.jena_index[i.parsed];
            }
            // merge the two in the text's order, each already in it. The merged buffers
            // are charged before they are allocated, since the four input buffers stay
            // allocated in their iterators until the merge ends; then the input buffers'
            // slots, which the charges of both parts hold, are given back
            let n = rules.len() + jrules.len();
            let slots =
                |r: usize, i: usize| r * size_of::<CRule>() + i * size_of::<engine::RuleInfo>();
            let program_slots = slots(rules.capacity(), infos.capacity());
            let (jena_rule_slots, jena_info_slots) =
                (slots(jrules.capacity(), 0), slots(0, jinfos.capacity()));
            held.try_grow(slots(n, n))
                .map_err(|e| memory_error(e, "the rule program"))?;
            let mut merged_rules = Vec::with_capacity(n);
            let mut merged_infos = Vec::with_capacity(n);
            let mut a = rules.into_iter().zip(infos).peekable();
            let mut b = jrules.into_iter().zip(jinfos).peekable();
            // the origins of the builtins as the whole program numbers them: the
            // builtins of the text in its order, and those that lowering adds after
            // the body and head literals of every rule before theirs
            let mut text = 0usize;
            let mut shift = 0usize;
            loop {
                let take_a = match (a.peek(), b.peek()) {
                    (Some((_, ia)), Some((_, ib))) => ia.parsed <= ib.parsed,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => break,
                };
                let (mut r, i) = if take_a { a.next() } else { b.next() }.expect("peeked");
                for c in &mut r.builtins {
                    if !take_a || c.origin < crate::ir::lower::ORIGIN_BASE {
                        c.origin = text;
                        text += 1;
                    } else {
                        c.origin += shift;
                    }
                }
                if !take_a {
                    shift += r.atoms.len() + r.builtins.len() + r.head.len();
                }
                merged_rules.push(r);
                merged_infos.push(i);
            }
            drop(a);
            drop(b);
            held.shrink(program_slots);
            jheld.0.shrink(jena_rule_slots);
            jheld.1.shrink(jena_info_slots);
            rules = merged_rules;
            infos = merged_infos;
            Some(jheld)
        }
        _ => None,
    };
    Ok(Compiled::Program {
        rules,
        infos,
        program,
        replay,
        _held: (held, lowered, jena_held),
    })
}

impl Compiled {
    fn rules(&self) -> &[CRule] {
        match self {
            Compiled::Profile(c) => c.rules(),
            Compiled::Program { rules, .. } => rules,
        }
    }

    fn infos(&self) -> &[engine::RuleInfo] {
        match self {
            Compiled::Profile(c) => c.infos(),
            Compiled::Program { infos, .. } => infos,
        }
    }

    /// Whether the rules run as `engine::run_program` runs a program with an IR feature,
    /// reading lists again when their cells arrive (item 839's plan, §21).
    fn replays_lists(&self) -> bool {
        matches!(self, Compiled::Program { replay: true, .. })
    }

    fn relations(&self) -> Option<&crate::ir::Relations> {
        match self {
            Compiled::Profile(_) => None,
            Compiled::Program { program, .. } => Some(&program.program.relations),
        }
    }
}

pub(crate) struct Session {
    shared: Arc<Shared>,
    snap: Arc<Snapshot>,
    terms: Terms,
    compiled: Compiled,
    /// whether the demand program rewrites linear recursion (see [`demand::transform`])
    representatives: Option<representatives::Representatives>,
    rewrite_linear: bool,
    graphs: Vec<Id>,
    _graphs_held: Held,
    absent: bool,
    stop: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    /// the cache's view key, when the view is a committed one and the query may read
    /// cached tables
    view: Option<String>,
    /// the view key of the schema's table, which `nocache` does not bypass: like the
    /// compiled rules, the schema is the same for every query of the view
    schema_view: Option<String>,
    /// the view without its commit and the rules' digest, which name the view's anchor
    /// (spec F17 §6.2)
    anchor_key: Option<(String, u64)>,
    /// the cache keys come from an anchor of another commit, whose tables answer this one
    anchored: bool,
    previous: Option<Arc<crate::reuse::Anchor>>,
    #[cfg(test)]
    advanced: bool,
    /// under such an anchor, the length of its commit's delta vocabulary: a table with a
    /// later term is not kept under the anchor's key
    publish_limit: Option<u64>,
    warnings: WorkingWarnings,
    demands: Vec<Demand>,
    /// the demands were given by id ([`Session::derive_ids`]), and their terms name
    /// them only in part, so no table is kept for them
    by_id: bool,
    keys: Vec<Key>,
    /// the constants of each demand (0 where none), and its seeded position
    consts: Vec<[u64; 3]>,
    seeded: Vec<Seeded>,
    program: Option<Program>,
    graph: Option<Graph>,
    /// derived rows already returned, from the start of the derived tier
    exported: usize,
    locals_sent: FxHashSet<u64>,
    /// the facts returned
    chunks: Vec<Chunk>,
    /// whether the lower stages were evaluated
    lower_done: bool,
    /// the schema pass's program, when it ran in this session
    pre: Option<Program>,
    /// whether the program was specialized to the schema, or found not to need it
    specialized: bool,
    /// A bounded finite positive program whose adorned copies cost more than its closure.
    compact: bool,
    /// The fixed visible graph is closed under all original positive rules.
    compact_done: bool,
    /// A retry may start from nonasserted partial facts, not original inputs.
    compact_started: bool,
    /// Initial rows, then successful merge ends. Overflow keeps ordinary search.
    compact_rounds: [u32; 65],
    compact_round_count: usize,
    compact_round_overflow: bool,
    /// the magic predicates of every program of the session
    hidden: FxHashSet<u64>,
    /// the schema vocabulary as a shared incremental footprint (with `rdf:type`), and the
    /// rows of the derived tier that the schema pass gave. The schema facts among those
    /// rows go out only to the demands that can read them. The instance facts the pass
    /// derived on the way go out with the next derivation like any other, since the
    /// query's program finds them already held and does not derive them again.
    schema_footprint: Option<(FootprintResolved, u64)>,
    schema_rows: Option<(usize, usize)>,
    schema_instance_rows: Option<(usize, usize)>,
    /// the rows the lower stages of the schema pass derived, the facts its `noValue`
    /// builtins read, which go out with the next derivation like any other
    lower_rows: Option<(usize, usize)>,
    /// whether the equality stages of the program may read and fill the table cache:
    /// the program is specialized to the schema, its view is cacheable, and no fact was
    /// added to the session's graph from outside the view
    equality_cacheable: bool,
    /// the facts of the equality stages were read from the table cache
    cached_equality: bool,
    /// a fact was added to the session's graph from outside the view
    added_facts: bool,
    /// tables read from the cache
    cached: Vec<Arc<Table>>,
    reports: Vec<DemandReport>,
    seeds: Vec<FxHashSet<u64>>,
    /// number of `derive` calls for each prepared demand in this session
    demand_calls: Vec<u32>,
    /// exact distinct match count for each demand when known without re-scanning chunks
    demand_counts: Vec<Option<u64>>,
    /// number of non-empty exported chunks / cached tables that contributed facts for each predicate
    pred_contributors: FxHashMap<u64, usize>,
    /// number of non-empty wildcard tables or `add_facts` calls that may match any predicate
    wildcard_contributors: usize,
    /// total non-empty exported chunks / cached tables / `add_facts` calls in this session
    total_contributors: usize,
    /// whether the session's demand programs may use closure operators (spec F23 Phase
    /// 2): the reasoner allows them, the session is not an explanation's, and the source
    /// rules admit them. `None` until the first run decides it, so that a session whose
    /// tables all come from the cache does not check the rules.
    closures: Option<bool>,
    /// a run derived list structure that its rules read, so the session's runs go on
    /// without operators (see [`closure::Restart`])
    closures_off: bool,
    /// the magic predicates of the session's programs for the operators, made again when
    /// the set grows
    magic: Option<Arc<FxHashSet<u64>>>,
    /// the facts that are not magic facts among the rows a restarted run killed, which
    /// the session's limit of derived facts does not count again
    killed: usize,
    /// what the closure operators of the session's runs did
    closure_stats: crate::closure::Stats,
    /// the reservation of the `owl-ql` fallback program's rules, which the session's
    /// configuration holds, charged to `budget` while the session runs
    _fallback_held: Option<Held>,
    /// Declared last so every session payload (`graph`, `terms`, `compiled`, `warnings`,
    /// `_graphs_held`, `demands`, `reports`, `seeds`, `magic`) drops before parent credit returns.
    budget: Arc<Budget>,
}

/// The budget of an `owl-ql` session and the reservation of its fallback program's rules,
/// made before the session so its rules are charged to the session's budget.
pub(crate) struct Fallback {
    rules_held: Held,
    budget: Arc<Budget>,
}

impl Session {
    /// A session of `shared`'s configuration in a budget of its own, for tests.
    #[cfg(test)]
    fn new(shared: Arc<Shared>, req: SessionRequest) -> Result<Session> {
        Session::new_in(shared, SessionRead::from(&req), None)
    }

    /// A session of `shared`'s configuration, in the budget of `fallback` when the
    /// configuration's rules were charged to it ([`QueryReasoner::session_config`]).
    fn new_in(
        shared: Arc<Shared>,
        req: SessionRead,
        fallback: Option<Fallback>,
    ) -> Result<Session> {
        let t0 = std::time::Instant::now();
        let snap = req.snap.clone();
        let (budget, fallback_held) = match fallback {
            Some(f) => (f.budget, Some(f.rules_held)),
            None => {
                let parent = shared.resolve_memory_parent(&req);
                let budget = Budget::with_parent(
                    req.max_memory.map(|m| m.min(usize::MAX as u64) as usize),
                    parent,
                );
                (budget, None)
            }
        };
        let terms = Terms::new_in_controlled(snap.clone(), &budget, session_check(&req.stop))
            .map_err(|e| session_compile_error(e, "the rules"))?;
        let mut warnings = WorkingWarnings::try_clone_from(&shared.warnings, &budget)
            .map_err(|e| memory_error(e, "the rule warnings"))?;
        // imports are followed only through the graphs the caller reads (spec F17 §4.5)
        let (graphs, _graphs_held) = {
            let mut check = session_check(&req.stop);
            inputs::resolve_session_inputs_controlled(
                &snap,
                &shared.inputs,
                req.readable.as_ref(),
                &mut warnings,
                &budget,
                &mut check,
            )
            .map_err(|e| session_compile_error(e, "input graphs"))?
        };
        // Rules in the input are scoped to this snapshot and its readable
        // graphs. Static-profile table keys cannot identify their program.
        let mut shared = shared;
        let mut fallback_held = fallback_held;
        if shared.profile == Profile::OwlRl
            && !shared.direct_program
            && snap.lookup_iri(sparkles_owl::vocab::SWRL_IMP).is_some()
        {
            let base = Base::new(snap.clone(), &graphs)
                .map_err(|e| session_compile_error(e, "SWRL inputs"))?;
            let (extra, mut held) = crate::swrl::read_rules(&base, &terms, &budget, &|| {
                (req.stop)().map_err(anyhow::Error::new)
            })
            .map_err(|e| session_compile_error(e, "SWRL rules"))?;
            if !extra.is_empty() {
                let bytes = crate::rules_bytes(&shared.rules)
                    .checked_mul(3)
                    .ok_or_else(|| memory_error(budget.overflow(), "SWRL program"))?;
                held.try_grow(bytes)
                    .map_err(|e| memory_error(e, "SWRL program"))?;
                let session = Arc::make_mut(&mut shared);
                let mut split = Split::of(&session.rules)
                    .map_err(|e| session_compile_error(e, "SWRL program"))?;
                for rule in extra {
                    (req.stop)()?;
                    split.jena_index.push(session.sources.len());
                    split.jena.push(rule);
                    Arc::make_mut(&mut session.sources).push("swrl".into());
                }
                session.split = Some(Arc::new(split));
                session.direct_program = true;
                fallback_held = Some(held);
            }
        }
        let compiled = match &shared.program {
            None => Compiled::Profile(
                engine::compile_info_controlled(
                    &shared.rules,
                    &terms,
                    &mut warnings,
                    true,
                    &mut session_check(&req.stop),
                )
                .map_err(|e| session_compile_error(e, "the compiled rules"))?,
            ),
            Some(source) => program_rules(
                source,
                shared.split.as_deref(),
                &terms,
                &budget,
                &mut warnings,
                &req.stop,
            )?,
        };
        let closures = (!shared.closures).then_some(false);
        tracing::debug!(target: "sparkles_reasoner::demand", "session: rules compiled and inputs resolved in {:?}", t0.elapsed());
        let absent = graphs.contains(&Id::DEFAULT_GRAPH);
        // The view without its commit names the anchor whose tables may answer this
        // commit too (spec F17 §6.2): the session then keys the cache by the anchor's view.
        // Anchors own delta roots. A mask must never enter the cross-request cache.
        let anchor_key = (snap.cacheable && !snap.has_mask()).then(|| {
            (
                format!(
                    "{}|{}|{:?}",
                    snap.generation.uid,
                    snap.mask_key().unwrap_or(""),
                    graphs
                ),
                shared.digest,
            )
        });
        let (schema_view, publish_limit) = match &anchor_key {
            Some(key) => {
                let own = format!(
                    "{}|{}|{}|{:?}",
                    snap.generation.uid,
                    snap.commit,
                    snap.mask_key().unwrap_or(""),
                    graphs
                );
                let (v, known) = crate::reuse::view_key(key, &snap, &graphs, own, &*req.stop);
                (Some(v), known)
            }
            None => (None, None),
        };
        // the tables of a program that a test gives directly are not kept, since the
        // cache's keys name the profile's rule text; a program from the rule text is
        // named by the digest of that text (item 839's plan, §22.5)
        let (anchor_key, schema_view, publish_limit) = if shared.direct_program {
            (None, None, None)
        } else {
            (anchor_key, schema_view, publish_limit)
        };
        let view = schema_view.clone().filter(|_| !req.no_cache);
        Ok(Session {
            shared,
            snap: snap.clone(),
            terms,
            compiled,
            representatives: None,
            rewrite_linear: true,
            graphs,
            _graphs_held,
            absent,
            stop: req.stop,
            budget,
            view,
            schema_view,
            previous: anchor_key
                .as_ref()
                .filter(|_| publish_limit.is_none() && tables::capacity() > 0)
                .and_then(|key| crate::reuse::previous(key, &snap)),
            anchor_key,
            anchored: publish_limit.is_some(),
            #[cfg(test)]
            advanced: false,
            publish_limit,
            warnings,
            demands: Vec::new(),
            by_id: false,
            keys: Vec::new(),
            consts: Vec::new(),
            seeded: Vec::new(),
            program: None,
            graph: None,
            exported: 0,
            locals_sent: FxHashSet::default(),
            chunks: Vec::new(),
            lower_done: false,
            pre: None,
            specialized: false,
            compact: false,
            compact_done: false,
            compact_started: false,
            compact_rounds: [0; 65],
            compact_round_count: 0,
            compact_round_overflow: false,
            hidden: FxHashSet::default(),
            schema_footprint: None,
            schema_rows: None,
            schema_instance_rows: None,
            lower_rows: None,
            equality_cacheable: false,
            cached_equality: false,
            added_facts: false,
            cached: Vec::new(),
            reports: Vec::new(),
            seeds: Vec::new(),
            demand_calls: Vec::new(),
            demand_counts: Vec::new(),
            pred_contributors: FxHashMap::default(),
            wildcard_contributors: 0,
            total_contributors: 0,
            closures,
            closures_off: false,
            magic: None,
            killed: 0,
            closure_stats: Default::default(),
            _fallback_held: fallback_held,
        })
    }

    fn id_of(&self, t: &Term) -> Result<u64> {
        self.terms
            .try_id_for_controlled(t, session_check(&self.stop))
            .map_err(|e| session_compile_error(e, "pattern constants"))
    }

    /// The table cache's key of demand `d` with `seeds` (sorted), when it may be cached.
    fn table_key(&self, d: usize, seeds: &[u64]) -> Option<tables::Key> {
        if self.by_id {
            return None;
        }
        let view = self.view.as_ref()?;
        // the demand names its constants by term, but seeds by the session's ids
        if seeds.iter().any(|&s| Id(s).tag() == Tag::Local) {
            return None;
        }
        let mut h = crate::maintain::FNV_START;
        for s in seeds {
            h = crate::maintain::fnv(&s.to_le_bytes(), h);
        }
        Some(tables::Key {
            view: view.clone(),
            digest: self.shared.digest,
            demand: format!("{:?}|{:?}", self.demands[d], self.seeded[d] as u8),
            seeds: (seeds.len(), h),
        })
    }

    /// Evaluate `rules` from row `start` on, under the limits, checking the query's
    /// deadline and cancellation meanwhile.
    fn run(&mut self, pre: bool, stage: usize, start: u32, what: RunWhat<'_>) -> Result<()> {
        if !pre && self.compact_done {
            (self.stop)()?;
            return Ok(());
        }
        let program = if pre { &self.pre } else { &self.program };
        let program = program.as_ref().expect("prepared");
        let compact = !pre && self.compact;
        let rules = if compact {
            self.compiled.rules()
        } else {
            &program.stages[stage].rules
        };
        // a lowered program's rules read a list again when its cells arrive, as its full
        // run reads them (item 839's plan, §20.1)
        // in every stage, since a lower stage may hold none of the IR's features
        let lists = (!compact && self.compiled.replays_lists())
            .then_some((self.terms.rdf_first, self.terms.rdf_rest));
        // the adorned copies of transitive rules are closed by operators, but not in a
        // compact run, which reads the source rules, nor in a lowered program's
        let closures = !self.closures_off && !compact && lists.is_none() && {
            match self.closures {
                Some(c) => c,
                None => {
                    let c = crate::closure::Closures::admits(self.compiled.rules(), &self.terms)
                        .map_err(|e| memory_error(e, "the rules"))?;
                    self.closures = Some(c);
                    c
                }
            }
        };
        let magic = if closures {
            match &self.magic {
                Some(m) if m.len() == self.hidden.len() => Some(m.clone()),
                _ => {
                    let m = Arc::new(self.hidden.clone());
                    self.magic = Some(m.clone());
                    Some(m)
                }
            }
        } else {
            None
        };
        let g = self.graph.as_mut().expect("graph made");
        // the limit of derived facts counts every fact that is not a magic fact, the rows
        // of declared relations among them, across the session's stages; magic facts are
        // charged to the memory budget, not to the limit of facts, and the rows a
        // restarted run killed are not counted again
        let derived = g.facts_since(g.offset()).saturating_sub(self.killed);
        let max = self.shared.max_derived;
        if derived > max {
            let what = format_what(what, &self.demands, &self.keys, &self.consts);
            return Err(component(
                BUDGET_CODE,
                format!(
                    "query-time reasoning passed the limit of {max} derived facts while deriving {what}"
                ),
            ));
        }
        let flag = Arc::new(AtomicBool::new(false));
        let mut limits = engine::Limits {
            max_iterations: self.shared.max_iterations,
            max_inferred: max - derived,
            cancel: Some(flag.clone()),
            deadline: None,
            progress: None,
            budget: self.budget.clone(),
            closures,
            magic,
            sampled_planning: false,
            relations: engine::RelationRows::Counted,
            chase_mode: crate::ChaseMode::Restricted,
        };
        let terms = &self.terms;
        let ends = &mut self.compact_rounds;
        let count = &mut self.compact_round_count;
        let overflow = &mut self.compact_round_overflow;
        if compact {
            *count = 0;
            *overflow = self.compact_started;
            self.compact_started = true;
        }
        let mut note = |end| {
            if *overflow || (*count > 0 && ends[*count - 1] == end) {
                return;
            }
            if *count == ends.len() {
                *overflow = true;
                return;
            }
            ends[*count] = end;
            *count += 1;
        };
        // the rows from here on are this run's: a run with operators that derived list
        // structure its rules read starts again from here without them
        let entry = g.len();
        let mut killed = 0usize;
        let mut restarted = false;
        let (r, stopped) = loop {
            let (r, stopped) = watched(&self.stop, &flag, || {
                if compact {
                    engine::run_observed(g, rules, terms, &limits, None, Some(&mut note))
                } else if lists.is_some() {
                    let origin = engine::Origin {
                        lists,
                        ..engine::Origin::default()
                    };
                    engine::run_from(g, rules, terms, &limits, Some(start), None, origin)
                } else {
                    engine::run(g, rules, terms, &limits, Some(start))
                }
            });
            match &r {
                Err(e)
                    if stopped.is_none()
                        && limits.closures
                        && e.is::<crate::closure::Restart>() =>
                {
                    tracing::debug!(target: "sparkles_reasoner::demand", "{e}");
                    // one row at a time, so that nothing beside the dead bits is held,
                    // polling the query's stop meanwhile
                    for i in entry..g.len() {
                        if i % 4096 == 0 {
                            (self.stop)()?;
                        }
                        if !g.alive(i) {
                            continue;
                        }
                        let t = g.triple(i);
                        g.kill(&t).map_err(|e| {
                            let what = format_what(what, &self.demands, &self.keys, &self.consts);
                            memory_error(e, &what)
                        })?;
                        killed += !self.hidden.contains(&t[1]) as usize;
                    }
                    limits.closures = false;
                    limits.magic = None;
                    restarted = true;
                }
                _ => break (r, stopped),
            }
        };
        self.killed += killed;
        if restarted {
            self.closures_off = true;
        }
        if let Ok(o) = &r {
            self.closure_stats.add(&o.closure);
        }
        if tracing::enabled!(target: "sparkles_reasoner::demand", tracing::Level::DEBUG) {
            self.trace_facts(pre);
        }
        if let Some(e) = stopped {
            return Err(e);
        }
        if r.is_ok() && compact {
            self.compact_done = true;
        }
        r.map(|_| ()).map_err(|e| {
            let what = format_what(what, &self.demands, &self.keys, &self.consts);
            if let Some(l) = e.downcast_ref::<InferredLimitExceeded>() {
                return component(
                    BUDGET_CODE,
                    format!(
                        "query-time reasoning passed the limit of {max} derived facts while \
                         deriving {what}{}; raise the limit with maxDerived",
                        l.context
                    ),
                );
            }
            if let Some(m) = BudgetFailure::from_anyhow(&e) {
                return memory_error(m, &what);
            }
            let msg = format!("{e:#}");
            if msg.contains("did not reach a fixpoint") {
                return component(
                    BUDGET_CODE,
                    format!("query-time reasoning stopped while deriving {what}: {msg}"),
                );
            }
            component(
                "reasoning-failed",
                format!("query-time reasoning failed: {msg}"),
            )
        })
    }

    /// Make the graph over the input graphs, once.
    fn make_graph(&mut self) -> Result<()> {
        if self.graph.is_some() {
            return Ok(());
        }
        let base = Base::new(self.snap.clone(), &self.graphs)
            .map_err(|e| component("reasoning-failed", format!("{e:#}")))?;
        let mut g = Graph::with_base_in(Arc::new(base), &self.budget)
            .map_err(|e| memory_error(e, "the input graphs"))?;
        // relation facts are hidden from every atom with a variable predicate
        if self.compiled.relations().is_some_and(|r| !r.is_empty()) {
            g.set_relations();
        }
        self.graph = Some(g);
        Ok(())
    }

    /// Evaluate the lower stages, the first time a demand needs them.
    fn ensure_graph(&mut self) -> Result<()> {
        self.make_graph()?;
        if self.lower_done {
            return Ok(());
        }
        self.lower_done = true;
        self.run_lower(false, "the patterns noValue reads")
    }

    /// Evaluate the lower stages of the query's program or the schema pass's (`pre`), the
    /// last first.
    fn run_lower(&mut self, pre: bool, what: &str) -> Result<()> {
        let program = if pre { &self.pre } else { &self.program };
        let stages = program.as_ref().map_or(0, |p| p.stages.len());
        // the equality stages come last, and do not depend on the query: their facts are
        // read from the table cache, or kept there once they are derived
        let equality = if pre {
            None
        } else {
            program
                .as_ref()
                .and_then(|p| p.stages.iter().position(|s| s.equality))
                .filter(|&e| e > 0)
                .and_then(|e| self.equality_key().map(|k| (e, k)))
        };
        if let Some((_, key)) = &equality
            && let Some(t) = tables::get(key)
        {
            // the table's local terms get this session's ids, and its facts go to the
            // graph, which charges them, as they are read
            let (map, _map_held) = self.replay_ids(&t.keys)?;
            let g = self.graph.as_mut().expect("graph made");
            g.try_add_batch(
                t.facts()
                    .map(|f| f.map(|x| map.get(&x).copied().unwrap_or(x))),
            )
            .map_err(|e| memory_error(e, "the equality stages"))?;
            self.cached_equality = true;
        }
        for si in (1..stages).rev() {
            let program = if pre { &self.pre } else { &self.program };
            let stage = &program.as_ref().expect("prepared").stages[si];
            if !pre && self.cached_equality && stage.equality {
                continue;
            }
            let g = self.graph.as_mut().expect("graph made");
            if let Some(p) = stage.only_if
                && g.count_p(p, 0, g.len()) == 0
            {
                continue;
            }
            let seeds = stage.seeds.clone();
            let start = g.len();
            g.try_add_batch(seeds).map_err(|e| memory_error(e, what))?;
            self.run(pre, si, start, RunWhat::Label(what))?;
        }
        if let Some((_, key)) = equality
            && !self.cached_equality
        {
            self.cache_equality(key);
        }
        Ok(())
    }

    /// The table cache's key of the facts of the equality stages, when they may be
    /// cached: those of a program specialized to the schema of a cacheable view, whose
    /// graph holds the view's facts alone. Explanation sessions, which keep linear
    /// recursion as the rules state it, derive other intermediate facts and keep a key
    /// of their own.
    fn equality_key(&self) -> Option<tables::Key> {
        // Time and the allocation order of Skolem labels belong to a
        // session. Neither is part of the view key used for reads and writes.
        use crate::builtins::BuiltinKind::{MakeSkolem, Now};
        if !self.equality_cacheable
            || self.added_facts
            || self.compiled.rules().iter().any(|r| {
                r.builtins
                    .iter()
                    .any(|b| matches!(b.kind, Now | MakeSkolem))
            })
        {
            return None;
        }
        Some(tables::Key {
            view: self.schema_view.clone()?,
            digest: self.shared.digest,
            demand: format!("equality|{}", self.rewrite_linear),
            seeds: (0, 0),
        })
    }

    /// Keep every derived fact of the session's graph in the table cache, after its
    /// lower stages: they include the premises of each fact the equality stages derived,
    /// so that an explanation in a session that reads the table still finds them. Facts
    /// RDF cannot state are kept too, since the stages' consequences can follow from
    /// them. Magic facts are left out, and nothing is kept when a rule made a blank
    /// node, when the table would pass the cache's capacity, or when the workspace that
    /// builds it does not fit the session's memory budget.
    fn cache_equality(&self, key: tables::Key) {
        let Some((table, _held)) = self.equality_table() else {
            return;
        };
        self.publish(key, Arc::new(table));
    }

    /// This session's ids for the local terms of an equality table, by the table's ids,
    /// with the charge for the map that holds them. The map is made at its full size
    /// once its heap is charged, so that it does not grow or rehash.
    fn replay_ids(&self, keys: &[(u64, Vec<u8>)]) -> Result<(FxHashMap<u64, u64>, Held)> {
        let held = Held::try_new(
            &self.budget,
            table_bytes(
                table_capacity(keys.len()),
                std::mem::size_of::<(u64, u64)>(),
            ),
        )
        .map_err(|e| memory_error(e, "the equality stages"))?;
        let mut map: FxHashMap<u64, u64> =
            FxHashMap::with_capacity_and_hasher(keys.len(), Default::default());
        for (old, key) in keys {
            let new = self
                .terms
                .try_id_for_key_controlled(key, session_check(&self.stop))
                .map_err(|e| session_compile_error(e, "the equality stages"))?;
            map.insert(*old, new);
        }
        Ok((map, held))
    }

    /// The equality table of the session's derived facts, with the charge for building
    /// it, or `None` when it is not kept (see [`Session::cache_equality`]).
    /// The facts of [`equality_table`](Self::equality_table), for tests.
    #[cfg(test)]
    pub(crate) fn equality_facts_for_tests(&self) -> Option<Vec<[u64; 3]>> {
        self.equality_table()
            .map(|(t, _)| t.facts().copied().collect())
    }

    /// The bytes charged to `budget` while the rules of `source` over `terms` live, for
    /// tests.
    #[cfg(test)]
    pub(crate) fn program_rules_for_tests(
        source: &ProgramSource,
        terms: &Terms,
        budget: &Arc<Budget>,
    ) -> Result<usize> {
        // the bytes the session's rules hold charged while they live
        let mut w = WorkingWarnings::new(budget);
        let stop: Arc<dyn Fn() -> Result<()> + Send + Sync> = Arc::new(|| Ok(()));
        program_rules(source, None, terms, budget, &mut w, &stop).map(|_compiled| budget.used())
    }

    fn equality_table(&self) -> Option<(Table, Held)> {
        let g = self.graph.as_ref().expect("graph made");
        // a relation fact is left out: the handle of its tail is a local term whose
        // columns a replay cannot map, and the stages above the equality stages, where
        // only owl:sameAs is complete, derive the relation facts they ask for again
        let kept = || {
            g.facts().enumerate().filter_map(|(i, t)| {
                (!self.hidden.contains(&t[1]) && !crate::ir::lower::is_key(t[1]) && live(g, i))
                    .then_some(t)
            })
        };
        let local = |x: &u64| Id(*x).tag() == Tag::Local;
        // the facts and their local ids are counted first, and each list is made at the
        // size its charge admits, so that none of them grows
        let (rows, locals) = kept().fold((0usize, 0usize), |(r, l), t| {
            (r + 1, l + t.iter().filter(|x| local(x)).count())
        });
        let bytes = rows.saturating_mul(std::mem::size_of::<[u64; 3]>());
        let cap = tables::capacity();
        if cap == 0 || bytes as u64 > cap {
            return None;
        }
        // the table's one chunk: its pointer, and the shared vector's counts and header
        let chunk = std::mem::size_of::<Chunk>()
            + 2 * std::mem::size_of::<usize>()
            + std::mem::size_of::<Vec<[u64; 3]>>();
        let mut held = Held::try_new(
            &self.budget,
            bytes
                .saturating_add(locals.saturating_mul(std::mem::size_of::<u64>()))
                .saturating_add(chunk),
        )
        .ok()?;
        let mut facts: Vec<[u64; 3]> = Vec::with_capacity(rows);
        let mut ids: Vec<u64> = Vec::with_capacity(locals);
        for t in kept() {
            ids.extend(t.iter().copied().filter(local));
            facts.push(t);
        }
        ids.sort_unstable();
        ids.dedup();
        // the keys are read in place to size their copies, and a blank node made by a
        // rule leaves the table out
        let mut key_bytes = ids
            .len()
            .saturating_mul(std::mem::size_of::<(u64, Vec<u8>)>());
        for &x in &ids {
            key_bytes = key_bytes.saturating_add(self.terms.local_key(x)?.len());
        }
        held.try_grow(key_bytes).ok()?;
        let mut keys: Vec<(u64, Vec<u8>)> = Vec::with_capacity(ids.len());
        for &x in &ids {
            keys.push((x, self.terms.local_key(x)?.to_vec()));
        }
        Some((
            Table {
                lease: Default::default(),
                records: None,
                chunks: vec![Arc::new(facts)],
                keys,
                overlay: None,
                exact_count: None,
            },
            held,
        ))
    }

    fn hide(&mut self, preds: &FxHashSet<u64>) {
        self.hidden.extend(preds.iter().copied());
        if let Some(g) = self.graph.as_mut() {
            g.set_hidden(Arc::new(self.hidden.clone()));
        }
    }

    fn transform(&self, rules: &[CRule], roots: &[Key], pass: Pass<'_>) -> Result<Program> {
        let g = self.graph.as_ref().expect("graph made");
        let est = |a: &Atom, bound: &[bool]| estimate(g, a, bound);
        // whether the program reads lists again when their cells arrive is the source
        // program's, since the schema pass and specialization may leave out the rules
        // that hold its IR features (item 839)
        let replay = self.compiled.replays_lists();
        let mut check = session_check(&self.stop);
        demand::transform_controlled(
            rules,
            &self.terms,
            roots,
            &est,
            pass,
            self.rewrite_linear,
            replay,
            &mut check,
        )
        .map_err(|e| match e {
            TransformError::Memory(m) => memory_error(m, "the demand program"),
            TransformError::TooLarge(_) => component(BUDGET_CODE, e.to_string()),
            TransformError::NotStratified => component(RULES_CODE, e.to_string()),
            TransformError::Control(e) => session_compile_error(e, "the demand program"),
        })
    }

    /// A finite, deliberately small original closure can be cheaper than many
    /// thousands of adorned copies. No constructor, negation, explicit list
    /// writer or head action can enter this plan. Existing engine limits still
    /// apply; conservative capacity checks avoid trading a selective success
    /// for a full-closure budget failure.
    fn prefer_compact(&self, expanded: usize) -> Result<bool> {
        let graph = self.graph.as_ref().expect("graph made");
        if self.compiled.rules().len() > 256
            || self.compiled.rules().iter().any(|r| {
                r.atoms
                    .len()
                    .saturating_add(r.builtins.len())
                    .saturating_add(r.head.len())
                    > 64
            })
            || expanded < 4096
            || expanded < self.compiled.rules().len().saturating_mul(32)
            || graph.len() > 64
            || !self.hidden.is_empty()
            || !finite_positive(self.compiled.rules(), &self.terms)
        {
            return Ok(false);
        }
        // the key of a relation (item 517) names no RDF term, so the closure's bound
        // below, over the terms the facts can hold, does not count it
        fn insert(ids: &mut [u64; 128], count: &mut usize, id: u64) -> bool {
            if ids[..*count].contains(&id) || crate::ir::lower::is_key(id) {
                return true;
            }
            if *count == ids.len() {
                return false;
            }
            ids[*count] = id;
            *count += 1;
            true
        }
        let mut ids = [0u64; 128];
        let mut count = 0usize;
        for rule in self.compiled.rules() {
            (self.stop)()?;
            for atom in &rule.atoms {
                for slot in [atom.s, atom.p, atom.o] {
                    if let Slot::Const(id) = slot
                        && !insert(&mut ids, &mut count, id)
                    {
                        return Ok(false);
                    }
                }
            }
            for head in &rule.head {
                let (s, p, o) = demand::head_slots(head);
                for slot in [s, p, o] {
                    if let Slot::Const(id) = slot
                        && !insert(&mut ids, &mut count, id)
                    {
                        return Ok(false);
                    }
                }
            }
            for builtin in &rule.builtins {
                for slot in &builtin.args {
                    if let Slot::Const(id) = slot
                        && !insert(&mut ids, &mut count, *id)
                    {
                        return Ok(false);
                    }
                }
            }
        }
        let constants = count;
        let mut stopped = None;
        let mut refused = false;
        let mut feedback = false;
        let mut visit = |triple: Triple| {
            if let Err(error) = (self.stop)() {
                stopped = Some(error);
                return false;
            }
            // Without a structural-list term in input or a rule head, finite
            // non-generating rules cannot introduce one. Positive list tests
            // then remain stable, including the empty rdf:nil list.
            if triple.contains(&self.terms.rdf_first) || triple.contains(&self.terms.rdf_rest) {
                refused = true;
                return false;
            }
            // A relation between program symbols signals the measured schema
            // feedback case. Ordinary instance/schema data stays selective.
            feedback |= triple.iter().all(|id| ids[..constants].contains(id));
            refused = !triple
                .into_iter()
                .all(|id| insert(&mut ids, &mut count, id));
            !refused
        };
        let base_complete = if let Some(base) = graph.base() {
            base.for_each(None, None, None, &mut visit)
                .map_err(|e| component("reasoning-failed", format!("{e:#}")))?
        } else {
            true
        };
        if base_complete {
            for triple in graph.facts() {
                if !visit(triple) {
                    break;
                }
            }
        }
        if let Some(error) = stopped {
            return Err(error);
        }
        if refused || !feedback {
            return Ok(false);
        }
        let closure = count.saturating_pow(3);
        Ok(closure <= self.shared.max_derived
            && closure <= self.shared.max_iterations
            && closure.saturating_mul(1024) <= self.budget.available())
    }

    /// Specialize the rules to the schema (see [`crate::specialize`]), the first time a
    /// demand derives: the schema comes from the table cache or a pass of its own, and the
    /// query's program is made again over the specialized rules.
    /// Make this session's view the anchor of later and earlier commits whose differing
    /// quads `rules`, the rules its program is made from, cannot read or give (spec F17
    /// §6.2). Only a session that holds the view's facts and nothing else yet anchors, as
    /// only such a session keeps the schema's table: its rules are those of the view.
    fn anchor_program(
        &self,
        rules: &[CRule],
        left_out: &[CRule],
        vocab: &Vocab,
        rdf_type: u64,
        fresh: bool,
    ) -> Result<()> {
        if self.anchored || !fresh || self.added_facts || self.schema_view.is_none() {
            return Ok(());
        }
        let Some(key) = self.anchor_key.clone() else {
            return Ok(());
        };
        let iri = |s: &str| Term::NamedNode(oxrdf::NamedNode::new_unchecked(s));
        let always = [
            self.id_of(&iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#first"))?,
            self.id_of(&iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#rest"))?,
            self.id_of(&iri("http://www.w3.org/2002/07/owl#sameAs"))?,
        ];
        // Specialization leaves out the rules whose every head is a relation proven
        // complete, as written or once specialized, and a change their atoms read can
        // change the schema (Codex review qtr-step2 #1, round 2).
        let schema = crate::specialize::closed(vocab, rdf_type);
        let mut relevance =
            crate::reuse::Relevance::of(rules.iter().chain(left_out), &schema, &always, 1 << 16);
        relevance.key_locals(|id| self.terms.local_key(id));
        crate::reuse::anchor(
            key,
            &self.snap,
            self.schema_view.clone().expect("checked"),
            relevance,
        );
        Ok(())
    }

    fn ensure_program(&mut self) -> Result<()> {
        if self.specialized {
            return Ok(());
        }
        self.specialized = true;
        if let Some(g) = &mut self.graph {
            // Record indices belong to the previous demand transformation.
            g.discard_records();
        }
        self.equality_cacheable = false;
        self.cached_equality = false;
        if self.compact_done {
            let program = demand::compact_roots(&self.terms, &self.keys)
                .map_err(|e| memory_error(e, "compact demand roots"))?;
            self.hide(&program.magic_preds);
            self.program = Some(program);
            self.lower_done = true;
            return Ok(());
        }
        self.compact = false;
        let iri = |s: &str| Term::NamedNode(oxrdf::NamedNode::new_unchecked(s));
        let rdf_type = self.id_of(&iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"))?;
        let vocab = Vocab::of_controlled(
            self.compiled.rules(),
            &self.terms,
            session_check(&self.stop),
        )
        .map_err(|e| session_compile_error(e, "the demand vocabulary"))?;
        let roots = demand::schema_roots(&vocab, rdf_type);
        self.make_graph()?;
        let t0 = std::time::Instant::now();
        // A preliminary pass would allocate a second fresh witness for stored
        // bindings when ordinary demand later reaches the same rule. Keep these
        // non-idempotent programs in one demand derivation, with their complete
        // ordinary lower stages and existing result-table policy.
        let fresh_witnesses = self.compiled.rules().iter().any(|r| {
            r.builtins
                .iter()
                .any(|b| b.kind == crate::builtins::BuiltinKind::MakeTemp)
        });
        if roots.is_empty() || fresh_witnesses {
            let fresh = self.graph.as_ref().expect("graph made").derived_len() == 0;
            self.anchor_program(self.compiled.rules(), &[], &vocab, rdf_type, fresh)?;
            let program = self.transform(self.compiled.rules(), &self.keys, Pass::Plain)?;
            self.hide(&program.magic_preds);
            self.program = Some(program);
            self.lower_done = false;
            return Ok(());
        }
        let key = self.schema_view.as_ref().map(|v| tables::Key {
            view: v.clone(),
            digest: self.shared.digest,
            demand: "schema".into(),
            seeds: (0, 0),
        });
        let schema_from = self.graph.as_ref().expect("graph made").derived_len();
        // A session prepared again holds the facts its earlier derivations gave, so its
        // schema is more than a session of the view holds, and it keeps neither the
        // schema's table nor a completeness proof for other sessions (spec F17, item
        // 911). Facts a session adds of its own make the same difference.
        let fresh = schema_from == 0;
        let mut lower_end = schema_from;
        // the schema's table this session read, whose sessions share a proof
        let mut table_read = None;
        if let Some(t) = key.as_ref().and_then(tables::get) {
            let facts = self.remap(&t)?;
            table_read = Some(t);
            let g = self.graph.as_mut().expect("graph made");
            g.try_add_batch(facts)
                .map_err(|e| memory_error(e, "the schema"))?;
        } else {
            let keys: Vec<Key> = roots.iter().map(|r| r.0).collect();
            let pre = self.transform(self.compiled.rules(), &keys, Pass::Schema)?;
            let expanded = pre.stages.iter().map(|stage| stage.rules.len()).sum();
            if self.prefer_compact(expanded)? {
                drop(pre);
                self.anchor_program(self.compiled.rules(), &[], &vocab, rdf_type, fresh)?;
                let program = demand::compact_roots(&self.terms, &self.keys)
                    .map_err(|e| memory_error(e, "compact demand roots"))?;
                self.hide(&program.magic_preds);
                self.program = Some(program);
                self.compact = true;
                self.lower_done = false;
                tracing::debug!(target: "sparkles_reasoner::demand", expanded, rules = self.compiled.rules().len(), "selected bounded compact positive evaluation");
                return Ok(());
            }
            self.hide(&pre.magic_preds);
            let seeds: Vec<Triple> = roots
                .iter()
                .map(|(k, v)| {
                    let m = pre.stages[0]
                        .magic(k)
                        .expect("a root key has a magic predicate");
                    demand::magic_fact(k, m, pre.dummy, v[0], v[1], v[2])
                })
                .collect();
            self.pre = Some(pre);
            // the patterns the schema rules' noValue reads are complete before stage zero
            // reads them (Codex review F17-P1 #3)
            self.run_lower(true, "the schema")?;
            // The axioms, the facts of rules without a body, join the facts the pass
            // reads as stored: a schema fact can follow from an axiom about an instance,
            // such as `rdf:nil rdf:type rdf:List`, which the pass would otherwise miss
            // and the completeness proof would then leave open (spec F17, item 911). An
            // axiom the input graphs hold is left out: a batch is deduplicated against
            // the derived facts only, and a derived copy of a stored fact would reach
            // the answer twice, since the overlay takes derived facts as absent from
            // the store.
            let axioms = self
                .compiled
                .rules()
                .iter()
                .filter(|r| r.atoms.is_empty() && r.builtins.is_empty());
            let mut seeds = seeds;
            let base = self.graph.as_ref().expect("graph made").base_arc();
            for r in axioms {
                for h in &r.head {
                    if let CHead::Triple(Slot::Const(s), Slot::Const(p), Slot::Const(o)) = *h {
                        let stored = match &base {
                            Some(b) => b
                                .contains(&[s, p, o])
                                .map_err(|e| component("reasoning-failed", format!("{e:#}")))?,
                            None => false,
                        };
                        if !stored {
                            seeds.push([s, p, o]);
                        }
                    }
                }
            }
            let g = self.graph.as_mut().expect("graph made");
            lower_end = g.derived_len();
            let start = g.len();
            g.try_add_batch(seeds)
                .map_err(|e| memory_error(e, "the schema"))?;
            self.run(true, 0, start, RunWhat::Label("the schema"))?;
            if let Some(key) = key.filter(|_| fresh) {
                // the schema facts the lower stages gave belong to the schema, and their
                // instance facts are derived again by the sessions that read the table
                let schema_fp = vocab.resolved_footprint(rdf_type);
                self.cache_schema(key, schema_from, lower_end, &schema_fp);
            }
        }
        let schema_to = self.graph.as_ref().expect("graph made").derived_len();
        if self.exported == schema_from {
            self.exported = schema_to;
            self.schema_rows = Some((lower_end, schema_to));
            self.schema_instance_rows = Some((lower_end, schema_to));
            if lower_end > schema_from {
                self.lower_rows = Some((schema_from, lower_end));
            }
        }
        // Cached schema rows are valid seeds even when a relation is not yet
        // complete. Keep that vocabulary footprint for exposure independently of closure.
        self.schema_footprint = Some((vocab.resolved_footprint(rdf_type), rdf_type));
        let same_as = self.id_of(&iri("http://www.w3.org/2002/07/owl#sameAs"))?;
        // The proof reads the rules and the session's graph. A fresh session that read
        // the schema's table holds the view's facts and that table's facts and nothing
        // else, so every such session of the same table proves the same relations, and
        // they share the proof of the first (spec F17, item 911). A session whose
        // schema came from a pass of its own proves again: two passes can differ, as
        // with rules that read `now`, and the table can lack a fact its pass held.
        let proof_key = self
            .schema_view
            .as_ref()
            .filter(|_| fresh && !self.added_facts)
            .zip(table_read)
            .map(|(v, t)| ((v.clone(), self.shared.digest), t));
        // the analysis's admission lasts while its closure sets are in use
        let mut _admission = None;
        // the session's own closure sets, made from a cached proof or copied from the
        // analysis, are charged while they are in use
        let set_bytes = |n: usize| n.saturating_mul(64).saturating_add(256);
        let mut _sets = None;
        let closed_proof = match proof_key.as_ref().and_then(|(k, t)| proofs::get(k, t)) {
            Some(proof) => {
                _sets = Some(
                    Held::try_new(
                        &self.budget,
                        set_bytes(proof.preds.len() + proof.relations.len() + proof.classes.len()),
                    )
                    .map_err(|e| memory_error(e, "schema completeness"))?,
                );
                demand::Closed {
                    preds: proof
                        .preds
                        .iter()
                        .map(|t| self.id_of(t))
                        .chain(proof.relations.iter().map(|&k| Ok(k)))
                        .collect::<Result<_>>()?,
                    classes: proof
                        .classes
                        .iter()
                        .map(|t| self.id_of(t))
                        .collect::<Result<_>>()?,
                    rdf_type,
                }
            }
            None => {
                let flag = AtomicBool::new(false);
                let (complete, stopped) = watched(&self.stop, &flag, || {
                    demand::complete_schema(
                        self.compiled.rules(),
                        &vocab,
                        rdf_type,
                        same_as,
                        &self.budget,
                        &flag,
                    )
                });
                if let Some(error) = stopped {
                    return Err(error);
                }
                let mut complete = complete
                    .map_err(|e| memory_error(e, "schema completeness"))?
                    .expect("an unstopped completeness analysis returns its result");
                let flag = AtomicBool::new(false);
                let (refined, stopped) = watched(&self.stop, &flag, || {
                    demand::refine_schema(
                        self.compiled.rules(),
                        &vocab,
                        &self.terms,
                        self.graph.as_ref().expect("graph made"),
                        &mut complete.closed,
                        &self.budget,
                        &flag,
                    )
                });
                if let Some(error) = stopped {
                    return Err(error);
                }
                refined.map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(error) => memory_error(error, "schema completeness"),
                    None => component("reasoning-failed", format!("{e:#}")),
                })?;
                _sets = Some(
                    Held::try_new(
                        &self.budget,
                        set_bytes(complete.closed.preds.len() + complete.closed.classes.len()),
                    )
                    .map_err(|e| memory_error(e, "schema completeness"))?,
                );
                let closed = complete.closed.clone();
                if let Some((key, table)) = proof_key {
                    let terms = |ids: &mut dyn Iterator<Item = u64>| -> Option<Vec<Term>> {
                        ids.map(|x| self.terms.term(x)).collect()
                    };
                    let is_key = crate::ir::lower::is_key;
                    let relations: Vec<u64> = closed
                        .preds
                        .iter()
                        .copied()
                        .filter(|&p| is_key(p))
                        .collect();
                    if let (Some(preds), Some(classes)) = (
                        terms(&mut closed.preds.iter().copied().filter(|&p| !is_key(p))),
                        terms(&mut closed.classes.iter().copied()),
                    ) {
                        proofs::put(
                            key,
                            &table,
                            proofs::Proof {
                                preds,
                                classes,
                                relations,
                            },
                        );
                    }
                }
                _admission = Some(complete);
                closed
            }
        };
        let closed = &closed_proof;
        // RDF lists are read as stored unless a rule gives their facts
        let lists: Vec<u64> = ["first", "rest"]
            .into_iter()
            .map(|l| {
                self.id_of(&iri(&format!(
                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#{l}"
                )))
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .filter(|&p| {
                !self.compiled.rules().iter().any(|r| {
                    r.head
                        .iter()
                        .any(|h| demand::head_slots(h).1 == Slot::Const(p))
                })
            })
            .collect();
        let g = self.graph.as_ref().expect("graph made");
        let t1 = std::time::Instant::now();
        // the schema joins can be long, so they stop with the query (Codex review F17-P1 #5)
        let flag = AtomicBool::new(false);
        let (rules, stopped) = watched(&self.stop, &flag, || {
            crate::specialize::specialize(
                self.compiled.rules(),
                closed,
                &lists,
                g,
                &self.terms,
                &self.budget,
                &flag,
            )
        });
        if let Some(e) = stopped {
            return Err(e);
        }
        let rules = rules.map_err(|e| memory_error(e, "the rules specialized to the schema"))?;
        let g = self.graph.as_ref().expect("graph made");
        let crate::specialize::Specialized {
            rules,
            left_out,
            held,
        } = rules;
        let rules = crate::specialize::without_equality(rules, same_as, g);
        self.anchor_program(&rules, &left_out, &vocab, rdf_type, fresh)?;
        drop((left_out, held));
        let t2 = std::time::Instant::now();
        let program = self.transform(&rules, &self.keys, Pass::Closed(closed))?;
        tracing::debug!(
            target: "sparkles_reasoner::demand",
            "schema {:?}, {} rules specialized in {:?}, program of {} rules in {:?}, stages {:?}",
            t1 - t0,
            rules.len(),
            t2 - t1,
            program.stages.iter().map(|s| s.rules.len()).sum::<usize>(),
            t2.elapsed(),
            program
                .stages
                .iter()
                .map(|s| (s.keys().count(), s.rules.len()))
                .collect::<Vec<_>>()
        );
        self.hide(&program.magic_preds);
        self.program = Some(program);
        self.lower_done = false;
        self.equality_cacheable = true;
        Ok(())
    }

    /// The parts a search over the session's facts reads, borrowed at once.
    pub(crate) fn parts(&mut self) -> Result<Parts<'_>> {
        self.make_graph()?;
        Ok(Parts {
            graph: self.graph.as_mut().expect("graph made"),
            terms: &self.terms,
            rules: self.compiled.rules(),
            infos: self.compiled.infos(),
            sources: &self.shared.sources,
            geo_default: self.shared.geo_default,
            inputs: &self.graphs,
            snap: &self.snap,
            budget: &self.budget,
            compact_rounds: if self.compact_done && !self.compact_round_overflow {
                &self.compact_rounds[..self.compact_round_count]
            } else {
                &[]
            },
            relations: self.compiled.relations(),
        })
    }

    /// Add `facts` to the session's graph before it derives, as facts of the derived
    /// tier: a why-not hypothesis (spec F18 §4.2) or the GeoSPARQL default geometries a
    /// materialization adds.
    pub(crate) fn add_facts(&mut self, facts: Vec<Triple>) -> Result<()> {
        self.make_graph()?;
        self.added_facts = true;
        self.wildcard_contributors = self.wildcard_contributors.saturating_add(1);
        self.total_contributors = self.total_contributors.saturating_add(1);
        let g = self.graph.as_mut().expect("graph made");
        g.try_add_batch(facts)
            .map_err(|e| memory_error(e, "the facts of an explanation"))?;
        if self.compact_done {
            self.compact_done = false;
            self.compact = false;
            self.specialized = false;
            self.lower_done = false;
            self.program = None;
        }
        Ok(())
    }

    /// Derive every fact of `demands`, each with its constants alone.
    pub(crate) fn derive_all(&mut self, demands: &[Demand]) -> Result<()> {
        self.prepare(demands, false)?;
        let seeds = (0..demands.len()).map(|d| (d, Vec::new())).collect();
        self.derive(seeds)?;
        Ok(())
    }

    /// [`derive_all`](Self::derive_all) for patterns of ids, `None` where a position is
    /// free, which may name a relation's key (item 839's plan, §20.2). Keeps demands in id
    /// form without decoding terms back into [`Demand`] or cloning held terms.
    pub(crate) fn derive_ids(&mut self, pats: &[[Option<u64>; 3]]) -> Result<()> {
        self.prepare_ids_only(pats)?;
        let seeds = (0..pats.len()).map(|d| (d, Vec::new())).collect();
        self.derive(seeds)?;
        Ok(())
    }

    /// The relations of the session's rule program, when it has one.
    pub(crate) fn relations(&self) -> Option<&crate::ir::Relations> {
        self.compiled.relations()
    }

    /// The session's graph, made when no demand derived yet.
    pub(crate) fn graph_mut(&mut self) -> Result<&mut Graph> {
        self.make_graph()?;
        Ok(self.graph.as_mut().expect("graph made"))
    }

    pub(crate) fn original_premises(&self) -> bool {
        !self.equality_cacheable || self.compact
    }

    pub(crate) fn positive_support(&self) -> bool {
        self.compiled.rules().iter().all(|r| {
            !engine::reads_lists(r)
                && !r.builtins.iter().any(|b| {
                    matches!(
                        b.kind,
                        crate::builtins::BuiltinKind::NoValue
                            | crate::builtins::BuiltinKind::RelAbsent
                    )
                })
        })
    }

    pub(crate) fn graph(&self) -> Option<&Graph> {
        self.graph.as_ref()
    }

    pub(crate) fn terms(&self) -> &Terms {
        &self.terms
    }

    pub(crate) fn rules(&self) -> &[CRule] {
        self.compiled.rules()
    }

    pub(crate) fn infos(&self) -> &[engine::RuleInfo] {
        self.compiled.infos()
    }

    /// The profile or vocabulary of each parsed rule.
    pub(crate) fn sources(&self) -> &[String] {
        &self.shared.sources
    }

    pub(crate) fn geo_default(&self) -> bool {
        self.shared.geo_default
    }

    pub(crate) fn budget(&self) -> &Arc<Budget> {
        &self.budget
    }

    /// Whether `t` is a fact of the schema vocabulary, which only the demands that
    /// [`Session::reads_schema`] can read.
    fn schema_fact(&self, t: &[u64; 3]) -> bool {
        self.schema_footprint
            .as_ref()
            .is_some_and(|(fp, _)| fp.matches_triple(&[Id(t[0]), Id(t[1]), Id(t[2])]))
    }

    /// Whether demand `d` can read facts of the schema.
    fn reads_schema(&self, d: usize) -> bool {
        let Some((fp, rdf_type)) = &self.schema_footprint else {
            return true;
        };
        let k = &self.keys[d];
        match k.p {
            KeyP::Const(p) if p == *rdf_type => k
                .class
                .is_none_or(|x| fp.matches_triple(&[Id::UNDEF, Id(p), Id(x)])),
            KeyP::Const(p) => fp.matches_predicate(Id(p)),
            _ => true,
        }
    }

    /// Keep the facts the schema pass derived from row `from` of the derived tier in the
    /// table cache, unless a rule made a blank node among them. Of the rows before
    /// `lower_end`, which its lower stages derived, only the schema facts `schema_fp`
    /// names are kept (Codex re-review F17-P1 #1).
    fn cache_schema(
        &self,
        key: tables::Key,
        from: usize,
        lower_end: usize,
        schema_fp: &FootprintResolved,
    ) {
        let g = self.graph.as_ref().expect("graph made");
        let mut facts: Vec<[u64; 3]> = Vec::new();
        let mut keys: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut seen: FxHashSet<u64> = FxHashSet::default();
        // The local terms of a fact, a tail's after its columns, so that the session that
        // reads the table interns every column before the tail that holds it.
        let terms = &self.terms;
        let note = |x: u64, keys: &mut Vec<(u64, Vec<u8>)>, seen: &mut FxHashSet<u64>| -> bool {
            if Id(x).tag() != Tag::Local || !seen.insert(x) {
                return true;
            }
            match terms.local(x) {
                Some(LocalTerm::Key(k)) => keys.push((x, k)),
                _ => return false,
            }
            true
        };
        for (i, t) in g.facts_from(from).enumerate() {
            let t = &t;
            if self.hidden.contains(&t[1]) || !live(g, from + i) {
                continue;
            }
            let schema = || schema_fp.matches_triple(&[Id(t[0]), Id(t[1]), Id(t[2])]);
            // The rows of the relations only the schema gives (item 839) belong to the
            // schema, which their rules' specialization reads, and the other relations'
            // rows to no table.
            let relation = crate::ir::lower::is_key(t[1]);
            if relation && !schema() || !relation && !self.terms.valid(t) {
                continue;
            }
            if from + i < lower_end && !schema() {
                continue;
            }
            for &x in t {
                if relation && x == t[1] || x == crate::ir::lower::NIL {
                    continue;
                }
                if let Some(entry) = self.terms.tail_entry(x) {
                    if seen.contains(&x) {
                        continue;
                    }
                    let Some((_, cols)) = crate::terms::split_tail_key(&entry) else {
                        return;
                    };
                    for c in cols {
                        if !note(c, &mut keys, &mut seen) {
                            return;
                        }
                    }
                    seen.insert(x);
                    keys.push((x, entry));
                } else if !note(x, &mut keys, &mut seen) {
                    return;
                }
            }
            facts.push(*t);
        }
        self.publish(
            key,
            Arc::new(Table {
                lease: Default::default(),
                records: None,
                chunks: vec![Arc::new(facts)],
                keys,
                overlay: None,
                exact_count: None,
            }),
        );
    }

    /// Keep `table` in the cache under `key`. Under an anchor of another commit, a table
    /// that holds a term the anchor's commit did not know is not kept: the key names that
    /// commit's view, whose sessions could not read the term's id (spec F17 §6.2).
    fn publish(&self, key: tables::Key, table: Arc<Table>) {
        if let Some(known) = self.publish_limit {
            let late = |x: u64| Id(x).tag() == Tag::Delta && Id(x).payload() >= known;
            // a relation tail's columns are terms of the table too (item 839)
            let late_tail = table.keys.iter().any(|(_, k)| {
                crate::terms::split_tail_key(k).is_some_and(|(_, cols)| cols.into_iter().any(late))
            });
            if late_tail || table.facts().any(|t| t.iter().any(|&x| late(x))) {
                return;
            }
        }
        tables::put(key, table, &self.snap.cache);
    }

    /// The facts of a cached table in this session's ids.
    fn remap(&self, t: &Table) -> Result<Vec<[u64; 3]>> {
        let mut map: FxHashMap<u64, u64> = FxHashMap::default();
        for (old, key) in &t.keys {
            // a relation tail's columns precede it in the keys
            let new = match crate::terms::split_tail_key(key) {
                Some((rel, cols)) => {
                    let cols: Vec<u64> = cols
                        .into_iter()
                        .map(|c| map.get(&c).copied().unwrap_or(c))
                        .collect();
                    self.terms
                        .try_tail(rel, &cols)
                        .map_err(|e| memory_error(e, "a cached table"))?
                }
                None => self
                    .terms
                    .try_id_for_key_controlled(key, session_check(&self.stop))
                    .map_err(|e| session_compile_error(e, "a cached table"))?,
            };
            map.insert(*old, new);
        }
        Ok(t.facts()
            .map(|f| f.map(|x| map.get(&x).copied().unwrap_or(x)))
            .collect())
    }

    /// The derived facts not returned yet, without magic facts and facts RDF cannot state.
    fn export(&mut self, out: &mut Derived) {
        let end = self.graph.as_ref().expect("graph made").derived_len();
        self.export_rows(self.exported, end, Rows::All, out);
        self.exported = end;
    }

    /// The derived facts of rows `lo` to `hi` of the derived tier, as [`export`] returns
    /// them.
    fn export_rows(&mut self, lo: usize, hi: usize, which: Rows, out: &mut Derived) {
        let g = self.graph.as_ref().expect("graph made");
        let mut chunk: Vec<[u64; 3]> = Vec::new();
        for (i, t) in g.facts_range(lo, hi).enumerate() {
            let t = &t;
            if self.hidden.contains(&t[1]) || !self.terms.valid(t) || !live(g, lo + i) {
                continue;
            }
            match which {
                Rows::All => {}
                Rows::Schema if !self.schema_fact(t) => continue,
                Rows::Instances if self.schema_fact(t) => continue,
                Rows::Schema | Rows::Instances => {}
            }
            for &x in t {
                if Id(x).tag() == Tag::Local && self.locals_sent.insert(x) {
                    let lt = match self.terms.local(x) {
                        Some(LocalTerm::Key(k)) => OutTerm::Key(k),
                        _ => OutTerm::BNode,
                    };
                    out.locals.push((x, lt));
                }
            }
            chunk.push(*t);
        }
        // The uncached RL pass never reuses the full export as a POS
        // table. Preserve the ordered interface for custom rule programs
        // and the overlay insertion order on reuse.
        let ordered = self.view.is_some() || self.shared.profile != Profile::OwlRl;
        if ordered {
            chunk.sort_unstable_by_key(|t| (t[1], t[2], t[0]));
        }
        out.facts.extend_from_slice(&chunk);
        if !chunk.is_empty() {
            let mut previous = None;
            let mut predicates = FxHashSet::default();
            for t in &chunk {
                if previous != Some(t[1]) && (ordered || predicates.insert(t[1])) {
                    *self.pred_contributors.entry(t[1]).or_default() += 1;
                }
                previous = Some(t[1]);
            }
            self.total_contributors = self.total_contributors.saturating_add(1);
            self.chunks.push(Arc::new(chunk));
        }
    }

    /// A cached table in this session's ids: the local terms it holds, which another
    /// session made, get this session's ids, and the new ones go out with `out`.
    fn adopt(&mut self, t: Arc<Table>, out: &mut Derived) -> Result<Arc<Table>> {
        if t.keys.is_empty() {
            return Ok(t);
        }
        let mut map: FxHashMap<u64, u64> = FxHashMap::default();
        for (old, key) in &t.keys {
            let new = self
                .terms
                .try_id_for_key_controlled(key, session_check(&self.stop))
                .map_err(|e| session_compile_error(e, "a cached table"))?;
            map.insert(*old, new);
            if Id(new).tag() == Tag::Local && self.locals_sent.insert(new) {
                out.locals.push((new, OutTerm::Key(key.clone())));
            }
        }
        let facts: Vec<[u64; 3]> = t
            .facts()
            .map(|f| f.map(|x| map.get(&x).copied().unwrap_or(x)))
            .collect();
        let exact_count = t.exact_count;
        Ok(Arc::new(Table {
            lease: Default::default(),
            records: None,
            chunks: vec![Arc::new(facts)],
            keys: Vec::new(),
            overlay: None,
            exact_count,
        }))
    }

    /// Debug output: the magic facts of each key and the derived facts of each predicate.
    fn trace_facts(&self, pre: bool) {
        let program = if pre { &self.pre } else { &self.program };
        let program = program.as_ref().expect("prepared");
        let g = self.graph.as_ref().expect("graph made");
        let mut by_magic: FxHashMap<u64, usize> = FxHashMap::default();
        let mut by_pred: FxHashMap<u64, usize> = FxHashMap::default();
        let mut first: FxHashMap<u64, Vec<[u64; 3]>> = FxHashMap::default();
        for t in g.facts() {
            let t = &t;
            if self.hidden.contains(&t[1]) {
                *by_magic.entry(t[1]).or_default() += 1;
                let f = first.entry(t[1]).or_default();
                if f.len() < 3 {
                    f.push(*t);
                }
            } else {
                *by_pred.entry(t[1]).or_default() += 1;
            }
        }
        let name = |x: u64| format!("#{x}");
        for (si, st) in program.stages.iter().enumerate() {
            for (k, m) in st.keys() {
                if let Some(n) = by_magic.get(&m) {
                    let p = match k.p {
                        KeyP::Const(c) => name(c),
                        _ => format!("{:?}", k.p),
                    };
                    let sample: Vec<String> = first
                        .get(&m)
                        .into_iter()
                        .flatten()
                        .map(|t| {
                            let v = |x: u64| {
                                if x == program.dummy {
                                    "_".to_string()
                                } else {
                                    name(x)
                                }
                            };
                            format!("({} {})", v(t[0]), v(t[2]))
                        })
                        .collect();
                    tracing::debug!(
                        target: "sparkles_reasoner::demand",
                        "stage {si} key {p}^{}{} magic facts {n} first {}",
                        k.adornment(),
                        if k.neq { " neq" } else { "" },
                        sample.join(" ")
                    );
                }
            }
        }
        for (p, n) in by_pred {
            tracing::debug!(target: "sparkles_reasoner::demand", "derived {} {n}", name(p));
        }
    }

    fn matches(&self, d: usize, t: &[u64; 3]) -> bool {
        let c = &self.consts[d];
        let k = &self.keys[d];
        let pos = |i: usize, bound: bool| -> bool {
            if !bound {
                return true;
            }
            let seeded = match self.seeded[d] {
                Seeded::Subject => i == 0,
                Seeded::Object => i == 2,
                Seeded::None => false,
            };
            if seeded {
                self.seeds[d].contains(&t[i])
            } else {
                t[i] == c[i]
            }
        };
        pos(0, k.s) && pos(1, matches!(k.p, KeyP::Const(_))) && pos(2, k.o)
    }

    fn matches_with_seeds(&self, d: usize, seeds: &[u64], t: &[u64; 3]) -> bool {
        let c = &self.consts[d];
        let k = &self.keys[d];
        let pos = |i: usize, bound: bool| -> bool {
            if !bound {
                return true;
            }
            let seeded = match self.seeded[d] {
                Seeded::Subject => i == 0,
                Seeded::Object => i == 2,
                Seeded::None => false,
            };
            if seeded {
                seeds.binary_search(&t[i]).is_ok()
            } else {
                t[i] == c[i]
            }
        };
        pos(0, k.s) && pos(1, matches!(k.p, KeyP::Const(_))) && pos(2, k.o)
    }

    /// Filter the session's exported facts to those matching demand `d` with exact sorted
    /// `seeds`, returning `(optional_exact_count, optional_cached_table)`.
    ///
    /// All temporary build buffers and optional [`SharedOverlay`] trees are admitted
    /// against `self.budget` before allocation; if the query budget cannot admit the
    /// workspace, caching (or overlay indexing) is skipped cleanly without unbudgeted
    /// allocations.
    fn build_demand_table(
        &self,
        d: usize,
        seeds: &[u64],
        can_cache: bool,
    ) -> Result<(Option<u64>, Option<Arc<Table>>)> {
        let mut matching = 0usize;
        let mut checked = 0usize;
        for chunk in &self.chunks {
            for t in chunk.iter() {
                checked += 1;
                if checked.is_multiple_of(4096) {
                    (self.stop)()?;
                }
                if self.matches_with_seeds(d, seeds, t) {
                    matching += 1;
                }
            }
        }
        // A single export walks distinct live graph rows once. No copy or sort
        // is needed for its count when the table cannot be kept.
        let cap = tables::capacity();
        let can_cache = can_cache && (matching as u64).saturating_mul(24) < cap;
        if !can_cache && self.chunks.len() <= 1 {
            return Ok((Some(matching as u64), None));
        }
        let filtered_bytes = matching.saturating_mul(std::mem::size_of::<[u64; 3]>());
        let Ok(mut filtered_held) = Held::try_new(&self.budget, filtered_bytes) else {
            return Ok((None, None));
        };
        let mut filtered: Vec<[u64; 3]> = Vec::with_capacity(matching);
        checked = 0;
        for chunk in &self.chunks {
            for t in chunk.iter() {
                checked += 1;
                if checked.is_multiple_of(4096) {
                    (self.stop)()?;
                }
                if self.matches_with_seeds(d, seeds, t) {
                    filtered.push(*t);
                }
            }
        }
        filtered.sort_unstable_by_key(|t| (t[1], t[2], t[0]));
        filtered.dedup();
        let exact_count = filtered.len() as u64;
        if !can_cache {
            return Ok((Some(exact_count), None));
        }
        // Validate publish_limit and count local-term references before allocating key buffers.
        let mut local_refs = 0usize;
        for (i, t) in filtered.iter().enumerate() {
            if i.is_multiple_of(4096) {
                (self.stop)()?;
            }
            for &x in t {
                let id = Id(x);
                if let Some(known) = self.publish_limit
                    && id.tag() == Tag::Delta
                    && id.payload() >= known
                {
                    return Ok((Some(exact_count), None));
                }
                if id.tag() == Tag::Local {
                    local_refs += 1;
                }
            }
        }
        let mut keys: Vec<(u64, Vec<u8>)> = Vec::new();
        if local_refs > 0 {
            if filtered_held
                .try_grow(local_refs.saturating_mul(std::mem::size_of::<u64>()))
                .is_err()
            {
                return Ok((Some(exact_count), None));
            }
            let mut local_ids: Vec<u64> = Vec::with_capacity(local_refs);
            for (i, t) in filtered.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    (self.stop)()?;
                }
                for &x in t {
                    if Id(x).tag() == Tag::Local {
                        local_ids.push(x);
                    }
                }
            }
            local_ids.sort_unstable();
            local_ids.dedup();
            let mut key_bytes = local_ids
                .len()
                .saturating_mul(std::mem::size_of::<(u64, Vec<u8>)>());
            for (i, &x) in local_ids.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    (self.stop)()?;
                }
                let Some(k) = self.terms.local_key(x) else {
                    return Ok((Some(exact_count), None));
                };
                key_bytes = key_bytes.saturating_add(k.len());
            }
            if filtered_held.try_grow(key_bytes).is_err() {
                return Ok((Some(exact_count), None));
            }
            keys.reserve_exact(local_ids.len());
            for (i, &x) in local_ids.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    (self.stop)()?;
                }
                let Some(k) = self.terms.local_key(x) else {
                    return Ok((Some(exact_count), None));
                };
                keys.push((x, k.to_vec()));
            }
        }
        let (chunks, overlay) = if filtered.is_empty() {
            (Vec::new(), None)
        } else {
            let chunk = Arc::new(filtered);
            let overlay_upper = (chunk.len() as u64).saturating_mul(260);
            // Conservatively reserve scratch buffer (32 B/triple) + 7 packed KeySets
            // (~280 B/triple) + worst-case per-fact distinct predicate vector & PMap
            // nodes + reifier keys against the session budget before building.
            let overlay_workspace = chunk.len().saturating_mul(512).saturating_add(8192);
            // Keep room for compact tables and the schema on a rotating workload.
            // An optional seven-index overlay must fit without evicting cached
            // facts. Final admission still checks the current cap under lock.
            let overlay = if keys.is_empty() && tables::overlay_fits(overlay_upper) {
                if let Ok(_overlay_held) = Held::try_new(&self.budget, overlay_workspace) {
                    let mut check = || (self.stop)();
                    SharedOverlay::try_from_sorted_pos_triples(
                        &self.snap.generation,
                        chunk.clone(),
                        &mut check,
                    )?
                    .map(Arc::new)
                } else {
                    None
                }
            } else {
                None
            };
            (vec![chunk], overlay)
        };
        Ok((
            Some(exact_count),
            Some(Arc::new(Table {
                lease: Default::default(),
                records: None,
                chunks,
                keys,
                overlay,
                exact_count: Some(exact_count),
            })),
        ))
    }
}

/// The compact plan cannot introduce new RDF terms or bypass negative/list
/// strata or fresh generators. Positive list reads use the same evaluator as
/// full materialization; explicit list-producing programs retain their stages.
/// `canonicalValue` is no generator: a canonical literal is its own canonical
/// form, so it adds at most one term for each literal of the closure.
///
/// The tail builtins of relations (the built-in OWL rule set's chains and keys,
/// item 517) intern handles of tails over the facts' terms, a finite set, and
/// make no RDF term.
fn finite_positive(rules: &[CRule], terms: &Terms) -> bool {
    use crate::builtins::BuiltinKind::*;
    rules.iter().all(|rule| {
        rule.head.iter().all(|head| match head {
            CHead::Triple(Slot::Any, _, _)
            | CHead::Triple(_, Slot::Any, _)
            | CHead::Triple(_, _, Slot::Any) => false,
            CHead::Triple(s, p, o) => [s, p, o].iter().all(|slot|
                !matches!(slot, Slot::Const(id) if *id == terms.rdf_first || *id == terms.rdf_rest)),
            CHead::Action(..) => false,
        }) && rule.builtins.iter().all(|builtin| {
            matches!(
                builtin.kind,
                Equal
                    | NotEqual
                    | LessThan
                    | GreaterThan
                    | Le
                    | Ge
                    | IsLiteral
                    | NotLiteral
                    | IsBNode
                    | NotBNode
                    | IsDType
                    | NotDType
                    | IsFunctor
                    | NotFunctor
                    | ListMember
                    | ListContains
                    | ListForAll
                    | CanonicalValue
                    | RelTail
                    | RelTuple
            )
        })
    })
}

/// The demand transformation's estimate of the facts atom `a` matches with the variables
/// `bound` bound, before any derivation: from the input graphs' statistics, and for a
/// pattern of unknown predicate.
fn estimate(g: &Graph, a: &Atom, bound: &[bool]) -> (f64, f64) {
    let b = |s: Slot| match s {
        Slot::Const(_) => true,
        Slot::Var(v) => bound[v],
        Slot::Any => false,
    };
    let (sb, pb, ob) = (b(a.s), b(a.p), b(a.o));
    let n = g.len().max(1) as f64;
    let fan = (n / g.distinct_subjects() as f64).max(1.0);
    let per_p = (n / g.distinct_predicates() as f64).max(1.0);
    let unknown = match (sb, ob) {
        (true, true) => 1.0,
        (true, false) | (false, true) => {
            if pb {
                fan
            } else {
                fan * 4.0
            }
        }
        (false, false) => {
            if pb {
                per_p
            } else {
                n * 2.0
            }
        }
    };
    let stored = match a.p {
        Slot::Const(p) => {
            let cnt = g.count_p(p, 0, g.len()) as f64;
            let (ds, dos) = g.pstats(p);
            match (sb, ob) {
                (true, true) => cnt.min(1.0),
                (true, false) => cnt / ds.max(1) as f64,
                (false, true) => cnt / dos.max(1) as f64,
                (false, false) => cnt,
            }
        }
        _ => unknown,
    };
    (stored, unknown)
}

impl Session {
    /// Prepare patterns given only by id, without allocating or cloning [`Demand`] terms.
    fn prepare_ids_only(&mut self, pats: &[[Option<u64>; 3]]) -> Result<()> {
        self.demands.clear();
        self.by_id = true;
        self.keys.clear();
        self.consts.clear();
        self.seeded.clear();
        let rdf_type = self.id_of(&Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()))?;
        for pat in pats {
            let mut c = [0u64; 3];
            let mut fixed = [false; 3];
            for i in 0..3 {
                if let Some(id) = pat[i] {
                    c[i] = id;
                    fixed[i] = true;
                }
            }
            let kp = if fixed[1] {
                KeyP::Const(c[1])
            } else {
                KeyP::Free
            };
            let k = Key::new(fixed[0], kp, fixed[2]);
            self.keys.push(if fixed[1] && fixed[2] && c[1] == rdf_type {
                k.with_class(c[2])
            } else {
                k
            });
            self.consts.push(c);
            self.seeded.push(Seeded::None);
        }
        self.reports = vec![DemandReport::default(); pats.len()];
        self.seeds = vec![FxHashSet::default(); pats.len()];
        self.demand_calls = vec![0; pats.len()];
        self.demand_counts = vec![None; pats.len()];
        self.program = None;
        self.specialized = false;
        Ok(())
    }

    /// [`ReasoningSession::prepare`] for term-bearing demands.
    fn prepare_demands(&mut self, demands: &[Demand], estimates: bool) -> Result<Vec<DemandInfo>> {
        self.demands = demands.to_vec();
        self.by_id = false;
        self.keys.clear();
        self.consts.clear();
        self.seeded.clear();
        let rdf_type = self.id_of(&Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()))?;
        // which positions of each demand are constants
        let mut constant: Vec<[bool; 3]> = Vec::with_capacity(demands.len());
        for d in demands {
            let mut c = [0u64; 3];
            let mut fixed = [false; 3];
            let mut val = |t: &DemandTerm, i: usize| -> Result<bool> {
                Ok(match t {
                    DemandTerm::Const(t) => {
                        let id = self.id_of(t)?;
                        c[i] = id;
                        fixed[i] = true;
                        true
                    }
                    DemandTerm::Seeded => true,
                    DemandTerm::Var => false,
                })
            };
            let s = val(&d.s, 0)?;
            let p = val(&d.p, 1)?;
            let o = val(&d.o, 2)?;
            let kp = if p { KeyP::Const(c[1]) } else { KeyP::Free };
            let k = Key::new(s, kp, o);
            constant.push(fixed);
            self.keys.push(if fixed[1] && fixed[2] && c[1] == rdf_type {
                k.with_class(c[2])
            } else {
                k
            });
            self.consts.push(c);
            self.seeded.push(match (&d.s, &d.o) {
                (DemandTerm::Seeded, _) => Seeded::Subject,
                (_, DemandTerm::Seeded) => Seeded::Object,
                _ => Seeded::None,
            });
        }
        // the program is made at the first derivation, which a cached table may spare
        let stats = SnapStats { snap: &self.snap };
        let infos = demands
            .iter()
            .zip(&self.keys)
            .zip(&self.consts)
            .enumerate()
            .map(|(i, ((d, k), c))| {
                let pred = match &d.p {
                    DemandTerm::Const(t) => short(t),
                    _ => "?p".to_string(),
                };
                let fixed = constant[i];
                let slot = |j: usize| {
                    if fixed[j] {
                        Slot::Const(c[j])
                    } else {
                        Slot::Var(j)
                    }
                };
                let pattern = (slot(0), slot(1), slot(2));
                let cone = demand::cone_indices(self.compiled.rules(), &self.terms, pattern);
                // the materializer skips top-level backward rules (spec F17 §5.1), so a
                // materialization lacks the facts of a cone that holds one
                let materialized = !cone.iter().any(|&r| {
                    self.shared
                        .rules
                        .get(self.compiled.infos()[r].parsed)
                        .is_some_and(|p| p.direction == Direction::Backward)
                });
                let seeded = [
                    matches!(d.s, DemandTerm::Seeded),
                    false,
                    matches!(d.o, DemandTerm::Seeded),
                ];
                // the estimate walks the cone against the statistics, which costs about
                // as much as a narrow derivation, so it is made only when asked for
                let estimate = if estimates {
                    demand::estimate_cone(self.compiled.rules(), pattern, seeded, &stats)
                } else {
                    0.0
                };
                let cached = self.seeded[i] == Seeded::None
                    && self.table_key(i, &[]).is_some_and(|key| tables::peek(&key));
                let mut rules: Vec<String> = cone
                    .iter()
                    .map(|&r| self.compiled.rules()[r].name.clone())
                    .collect();
                rules.sort();
                rules.dedup();
                DemandInfo {
                    adornment: format!("{pred}^{}", k.adornment()),
                    rules,
                    estimate,
                    materialized,
                    cached,
                }
            })
            .collect();
        self.reports = vec![DemandReport::default(); demands.len()];
        self.seeds = vec![FxHashSet::default(); demands.len()];
        self.demand_calls = vec![0; demands.len()];
        self.demand_counts = vec![None; demands.len()];
        self.program = None;
        self.specialized = false;
        Ok(infos)
    }
}

impl ReasoningSession for Session {
    fn description_seed(&self, term: &Term) -> Result<Option<u64>> {
        self.id_of(term).map(Some)
    }

    fn intensional(&self, s: Option<&Term>, p: Option<&Term>, o: Option<&Term>) -> Result<bool> {
        let slot = |t: Option<&Term>, v: usize| match t {
            Some(t) => self.id_of(t).map(Slot::Const),
            None => Ok(Slot::Var(v)),
        };
        Ok(demand::intensional(
            self.compiled.rules(),
            (slot(s, 0)?, slot(p, 1)?, slot(o, 2)?),
        ))
    }

    fn prepare(&mut self, demands: &[Demand], estimates: bool) -> Result<Vec<DemandInfo>> {
        self.prepare_demands(demands, estimates)
    }

    fn derive(&mut self, seeds: Vec<(usize, Vec<u64>)>) -> Result<Derived> {
        (self.stop)()?;
        self.prepare_representatives()?;
        if self.representatives.is_some() {
            return self.derive_representatives(seeds);
        }
        let mut out = Derived {
            absent_from_default: self.absent,
            ..Default::default()
        };
        let mut misses: Vec<(usize, Vec<u64>, Option<tables::Key>)> = Vec::new();
        let mut hits: Vec<(usize, Arc<Table>)> = Vec::new();
        for (d, mut s) in seeds {
            s.sort_unstable();
            s.dedup();
            self.demand_calls[d] = self.demand_calls[d].saturating_add(1);
            if self.demand_calls[d] > 1 || self.added_facts {
                self.demand_counts[d] = None;
            }
            let rep = &mut self.reports[d];
            rep.used = true;
            rep.seeds += s.len() as u64;
            self.seeds[d].extend(s.iter().copied());
            let key = self.table_key(d, &s);
            if let Some(t) = key.as_ref().and_then(tables::get) {
                self.reports[d].cached = true;
                hits.push((d, t));
                continue;
            }
            misses.push((d, s, key));
        }
        if !misses.is_empty() {
            let miss_ids: Vec<usize> = misses.iter().map(|(d, _, _)| *d).collect();
            self.ensure_program()?;
            self.ensure_graph()?;
            if let Some((lo, hi)) = self.lower_rows.take() {
                self.export_rows(lo, hi, Rows::All, &mut out);
            }
            if let Some((lo, hi)) = self.schema_instance_rows.take() {
                self.export_rows(lo, hi, Rows::Instances, &mut out);
            }
            if let Some((lo, hi)) = self.schema_rows {
                if misses.iter().any(|(d, _, _)| self.reads_schema(*d)) {
                    self.schema_rows = None;
                    self.export_rows(lo, hi, Rows::Schema, &mut out);
                } else {
                    // a withheld fact is one that no demand of this derivation can read
                    debug_assert!(
                        self.graph
                            .as_ref()
                            .expect("graph made")
                            .facts_range(lo, hi)
                            .filter(|t| self.schema_fact(t))
                            .all(|t| misses.iter().all(|(d, _, _)| !self.matches(*d, &t)))
                    );
                }
            }
            let program = self.program.as_ref().expect("prepared");
            let stage = &program.stages[0];
            let mut magic: Vec<Triple> = Vec::new();
            for (d, s, _) in &misses {
                let k = &self.keys[*d];
                let m = stage.magic(k).expect("a root key has a magic predicate");
                let c = self.consts[*d];
                match self.seeded[*d] {
                    Seeded::None => {
                        magic.push(demand::magic_fact(k, m, program.dummy, c[0], c[1], c[2]))
                    }
                    Seeded::Subject => magic.extend(
                        s.iter()
                            .map(|&v| demand::magic_fact(k, m, program.dummy, v, c[1], c[2])),
                    ),
                    Seeded::Object => magic.extend(
                        s.iter()
                            .map(|&v| demand::magic_fact(k, m, program.dummy, c[0], c[1], v)),
                    ),
                }
            }
            let g = self.graph.as_mut().expect("graph made");
            let start = g.len();
            g.try_add_batch(magic).map_err(|e| {
                let what = format_what(
                    RunWhat::Demands(&miss_ids),
                    &self.demands,
                    &self.keys,
                    &self.consts,
                );
                memory_error(e, &what)
            })?;
            let t0 = std::time::Instant::now();
            let checkpoint = self.checkpoint_key(start)?;
            let restored = if let Some(key) = &checkpoint {
                self.restore_stage(key)?
            } else {
                false
            };
            if !restored {
                self.run(false, 0, start, RunWhat::Demands(&miss_ids))?;
            }
            if let Some(key) = checkpoint {
                self.save_stage(key)?;
            }
            if tracing::enabled!(target: "sparkles_reasoner::demand", tracing::Level::DEBUG) {
                let what = format_what(
                    RunWhat::Demands(&miss_ids),
                    &self.demands,
                    &self.keys,
                    &self.consts,
                );
                tracing::debug!(target: "sparkles_reasoner::demand", "derived {what} in {:?}", t0.elapsed());
            }
            self.export(&mut out);
            let single_miss = misses.len() == 1;
            for (d, s, key) in misses {
                let can_cache = key.is_some();
                if can_cache || (self.demand_calls[d] == 1 && !self.added_facts) {
                    let (exact_count, maybe_table) = self.build_demand_table(d, &s, can_cache)?;
                    if let Some(count) = exact_count
                        && self.demand_calls[d] == 1
                        && !self.added_facts
                    {
                        self.demand_counts[d] = Some(count);
                    }
                    if let (Some(k), Some(t)) = (key, maybe_table) {
                        if single_miss
                            && self.chunks.len() == 1
                            && out.locals.is_empty()
                            && t.exact_count == Some(out.facts.len() as u64)
                            && let Some(overlay) = &t.overlay
                        {
                            out.facts.clear();
                            out.shared.push(SharedTable {
                                overlay: overlay.clone(),
                                hold: Some(t.clone()),
                            });
                        }
                        self.publish(k, t);
                    }
                }
            }
        }
        for (d, t) in hits {
            let count = t.exact_count;
            let non_empty = t.chunks.iter().any(|c| !c.is_empty());
            if t.keys.is_empty() {
                if let Some(overlay) = &t.overlay {
                    out.shared.push(SharedTable {
                        overlay: overlay.clone(),
                        hold: Some(t.clone()),
                    });
                } else {
                    out.facts.extend(t.facts().copied());
                }
                self.cached.push(t);
            } else {
                let t = self.adopt(t, &mut out)?;
                out.facts.extend(t.facts().copied());
                self.cached.push(t);
            }
            if non_empty {
                self.total_contributors = self.total_contributors.saturating_add(1);
                match self.keys[d].p {
                    KeyP::Const(p) => {
                        *self.pred_contributors.entry(p).or_default() += 1;
                    }
                    _ => {
                        self.wildcard_contributors = self.wildcard_contributors.saturating_add(1);
                    }
                }
            }
            if let Some(count) = count
                && self.demand_calls[d] == 1
                && !self.added_facts
            {
                self.demand_counts[d] = Some(count);
            }
        }
        Ok(out)
    }

    fn report(&self) -> Report {
        let mut demands = self.reports.clone();
        let derived: u64 = self.chunks.iter().map(|c| c.len() as u64).sum();
        let used: Vec<usize> = (0..demands.len()).filter(|&d| demands[d].used).collect();
        let mut need_scan: Vec<usize> = Vec::new();
        for &d in &used {
            let can_use_cached = if let Some(n) = self.demand_counts[d]
                && !self.added_facts
                && self.demand_calls[d] == 1
            {
                let own = usize::from(n > 0);
                let others = match self.keys[d].p {
                    KeyP::Const(p) => {
                        if self.wildcard_contributors > 0 {
                            1
                        } else {
                            self.pred_contributors
                                .get(&p)
                                .copied()
                                .unwrap_or(0)
                                .saturating_sub(own)
                        }
                    }
                    _ => self.total_contributors.saturating_sub(own),
                };
                if others == 0 { Some(n) } else { None }
            } else {
                None
            };
            if let Some(n) = can_use_cached {
                demands[d].derived = n;
            } else {
                need_scan.push(d);
            }
        }
        if !need_scan.is_empty() {
            let facts = self
                .chunks
                .iter()
                .chain(self.cached.iter().flat_map(|t| t.chunks.iter()));
            let mut seen: FxHashMap<usize, FxHashSet<[u64; 3]>> = FxHashMap::default();
            for c in facts {
                for t in c.iter() {
                    for &d in &need_scan {
                        if self.matches(d, t) {
                            seen.entry(d).or_default().insert(*t);
                        }
                    }
                }
            }
            for (d, s) in seen {
                demands[d].derived = s.len() as u64;
            }
        }
        Report {
            derived,
            tables: used.len() as u64,
            cached: used.iter().filter(|&&d| demands[d].cached).count() as u64,
            demands,
            // Existing infallible public Report output is a mandatory675 phase3 boundary.
            warnings: self.warnings.as_slice().to_vec(),
        }
    }
}

/// Whether the `i`-th fact of `g`'s derived tier is live: a run that started again
/// without closure operators killed the rows it had derived with them.
#[inline]
fn live(g: &Graph, i: usize) -> bool {
    g.dead_rows() == 0 || g.alive(g.offset() + i as u32)
}

/// `f` run while a thread polls `stop`, the query's deadline and cancellation, and sets
/// `flag` when it fails, with the error it gave.
fn watched<R>(
    stop: &Arc<dyn Fn() -> Result<()> + Send + Sync>,
    flag: &AtomicBool,
    f: impl FnOnce() -> R,
) -> (R, Option<Error>) {
    let stopped: Mutex<Option<Error>> = Mutex::new(None);
    let done = AtomicBool::new(false);
    let r = std::thread::scope(|sc| {
        let watch = sc.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                if let Err(e) = stop() {
                    *stopped.lock() = Some(e);
                    flag.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::park_timeout(STOP_POLL);
            }
        });
        let r = f();
        done.store(true, Ordering::Relaxed);
        watch.thread().unpark();
        r
    });
    (r, stopped.into_inner())
}

#[cfg(test)]
#[path = "query_compact_tests.rs"]
mod compact_tests;

#[cfg(test)]
mod equality_cache_tests {
    use super::*;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    fn store(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                format!(
                    "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . {ttl}"
                )
                .into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    fn session(reasoner: &QueryReasoner, store: &Store) -> Session {
        Session::new(
            reasoner.shared.clone(),
            SessionRequest {
                snap: store.snapshot(),
                readable: None,
                stop: Arc::new(|| Ok(())),
                max_memory: None,
                memory_parent: None,
                no_cache: true,
            },
        )
        .unwrap()
    }

    fn types_of_c() -> Demand {
        Demand {
            s: DemandTerm::Var,
            p: DemandTerm::Const(Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned())),
            o: DemandTerm::Const(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/C",
            ))),
        }
    }

    fn holds(session: &Session, s: &str) -> bool {
        let id = |t: &str| {
            session
                .terms
                .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(t)))
                .unwrap()
        };
        let t = [
            id(s),
            id("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
            id("http://ex.org/C"),
        ];
        session.graph().is_some_and(|g| g.contains(&t))
    }

    #[test]
    fn masked_read_neither_keeps_ql_deltas_nor_anchors_demand() {
        use sparkles_core::access::{GraphAccess, Graphs, Protection, Rule, TripleRules};
        let store = store(
            "ex:a owl:sameAs ex:b . ex:a a ex:B . ex:B a owl:Class . ex:C a owl:Class . ex:B <http://www.w3.org/2000/01/rdf-schema#subClassOf> ex:C .",
        );
        let policy = Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::none(),
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "hidden".into(),
                        predicates: Some(vec!["http://www.w3.org/2002/07/owl#sameAs".into()]),
                        classes: None,
                        subclasses: false,
                        graphs: None,
                        pattern: None,
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Default::default(),
                limits: Default::default(),
            },
        ));
        let pool = sparkles_core::sparql::pool::QueryPool::new(128 << 20);
        let ql = QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
        let rl = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        let _lock = crate::qlrewrite::KEPT_TEST_LOCK.lock();
        for round in 0..2 {
            if round == 1 {
                sparkles_core::sparql::update::update(
                    &store,
                    "INSERT DATA { <http://ex.org/d> a <http://ex.org/B> }",
                    &Default::default(),
                )
                .unwrap();
            }
            let read = SessionRequest {
                snap: store.snapshot(),
                readable: Some(policy.clone()),
                stop: Arc::new(|| Ok(())),
                max_memory: None,
                memory_parent: Some(pool.work_parent()),
                no_cache: false,
            }
            .prepare_read_only()
            .unwrap();
            assert!(read.snap.cacheable);
            assert_eq!(read.snap.hidden_quad_count(), 1);
            let generation = read.snap.generation.uid;
            let tbox = ql.owl_ql_tbox_for_read(&read).unwrap().unwrap();
            assert_eq!(tbox.checked_at, read.snap.commit);
            assert!(tbox.axioms > 0);
            drop(tbox);
            let mut session = Session::new_in(rl.shared.clone(), read, None).unwrap();
            session.derive_all(&[types_of_c()]).unwrap();
            assert!(holds(&session, "http://ex.org/a"));
            assert!(session.anchor_key.is_none());
            drop(session);
            assert!(!crate::qlrewrite::kept_generation(generation));
            assert!(!crate::reuse::anchored_generation(generation));
            assert_eq!(pool.granted(), 0);
        }
    }

    #[test]
    fn skolem_programs_do_not_share_equality_stages() {
        let store = store("ex:a a ex:C .");
        for (generator, cacheable) in [("makeSkolem(?b, ?x)", false), ("", true)] {
            let rules = format!(
                "@prefix ex: <http://ex.org/> .
                 [eq: (?x rdf:type ex:C) {generator} -> (?x owl:sameAs ex:b)]"
            );
            let reasoner =
                QueryReasoner::new(Profile::Rules(rules), &Extras::default(), Inputs::default())
                    .unwrap();
            let mut s = session(&reasoner, &store);
            s.equality_cacheable = true;
            assert_eq!(s.equality_key().is_some(), cacheable, "{generator}");
        }
    }

    /// The equality stages run in the first session of a view and are read from the table
    /// cache in the next, with the same facts. The sessions ask for no result tables,
    /// which would answer the demand without a derivation, but `no_cache` does not
    /// bypass the view's equality table, as it does not bypass the schema table.
    #[test]
    fn equality_stages_are_read_from_the_cache_in_later_sessions() {
        let store = store("ex:a owl:sameAs ex:b . ex:b a ex:C . ex:unrelated ex:p ex:x .");
        let reasoner =
            QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        let mut first = session(&reasoner, &store);
        first.derive_all(&[types_of_c()]).unwrap();
        assert!(!first.cached_equality);
        assert!(holds(&first, "http://ex.org/a"));
        for _ in 0..2 {
            let mut next = session(&reasoner, &store);
            next.derive_all(&[types_of_c()]).unwrap();
            assert!(next.cached_equality);
            assert!(holds(&next, "http://ex.org/a"));
        }
        // an explanation session keeps a table of its own
        let mut explaining = reasoner
            .explain_session(
                SessionRequest {
                    snap: store.snapshot(),
                    readable: None,
                    stop: Arc::new(|| Ok(())),
                    max_memory: None,
                    memory_parent: None,
                    no_cache: false,
                },
                true,
            )
            .unwrap();
        explaining.derive_all(&[types_of_c()]).unwrap();
        assert!(!explaining.cached_equality);
    }

    #[test]
    fn synthetic_rl_snapshot_derives_noncompact_schema_at_its_budget_without_publishing() {
        let store = store(
            "ex:A <http://www.w3.org/2000/01/rdf-schema#subClassOf> ex:C .
             ex:a a ex:A . ex:intersection owl:intersectionOf (ex:A ex:C) .",
        );
        let reasoner =
            QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        let mut private = store.snapshot();
        Arc::make_mut(&mut private).cacheable = false;
        let open = |max_memory| {
            Session::new(
                reasoner.shared.clone(),
                SessionRequest {
                    snap: private.clone(),
                    readable: None,
                    stop: Arc::new(|| Ok(())),
                    max_memory,
                    memory_parent: None,
                    no_cache: true,
                },
            )
            .unwrap()
        };
        let mut baseline = open(None);
        baseline.derive_all(&[types_of_c()]).unwrap();
        assert!(baseline.pre.is_some());
        assert!(holds(&baseline, "http://ex.org/a"));
        let limit = baseline.budget.peak();
        let mut bounded = open(Some(limit as u64));
        bounded.derive_all(&[types_of_c()]).unwrap();
        assert!(bounded.pre.is_some());
        assert!(holds(&bounded, "http://ex.org/a"));
        assert!(bounded.schema_view.is_none());
        // The identical committed view would publish a schema table despite no_cache.
        let cached = session(&reasoner, &store);
        let key = tables::Key {
            view: cached.schema_view.clone().unwrap(),
            digest: reasoner.shared.digest,
            demand: "schema".into(),
            seeds: (0, 0),
        };
        assert!(!tables::peek(&key));
        let mut cached = cached;
        cached.derive_all(&[types_of_c()]).unwrap();
        assert!(cached.pre.is_some());
        assert!(tables::peek(&key));
    }

    /// A session whose graph holds facts from outside the view, as a why-not hypothesis
    /// adds them, neither reads nor fills the equality table.
    #[test]
    fn added_facts_bypass_the_equality_table() {
        let store = store("ex:a owl:sameAs ex:b . ex:b a ex:C .");
        let reasoner =
            QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        let mut hypothesis = session(&reasoner, &store);
        let id = |t: &str| {
            hypothesis
                .terms
                .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(t)))
                .unwrap()
        };
        let extra = [
            id("http://ex.org/z"),
            id("http://www.w3.org/2002/07/owl#sameAs"),
            id("http://ex.org/a"),
        ];
        hypothesis.add_facts(vec![extra]).unwrap();
        hypothesis.derive_all(&[types_of_c()]).unwrap();
        assert!(!hypothesis.cached_equality);
        assert!(holds(&hypothesis, "http://ex.org/z"));
        let mut plain = session(&reasoner, &store);
        plain.derive_all(&[types_of_c()]).unwrap();
        assert!(!plain.cached_equality, "the hypothesis filled no table");
        assert!(!holds(&plain, "http://ex.org/z"));
        let mut next = session(&reasoner, &store);
        next.derive_all(&[types_of_c()]).unwrap();
        assert!(next.cached_equality);
        assert!(!holds(&next, "http://ex.org/z"));
    }
}

#[cfg(test)]
mod equality_workspace_tests {
    use super::*;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    /// The workspace that builds the equality table is charged to the session's budget,
    /// and the table, which is optional, is not kept when the workspace does not fit.
    #[test]
    fn equality_table_workspace_is_charged() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . ex:a owl:sameAs ex:b . ex:b a ex:C ."
                    .as_bytes()
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let reasoner =
            QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        let mut session = Session::new(
            reasoner.shared.clone(),
            SessionRequest {
                snap: store.snapshot(),
                readable: None,
                stop: Arc::new(|| Ok(())),
                max_memory: Some(1 << 30),
                memory_parent: None,
                no_cache: true,
            },
        )
        .unwrap();
        session.make_graph().unwrap();
        let id = |t: &str| {
            session
                .terms
                .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(t)))
                .unwrap()
        };
        let fact = [
            id("http://ex.org/a"),
            id("http://ex.org/p"),
            id("http://ex.org/b"),
        ];
        session.graph_mut().unwrap().add_batch([fact]);
        session.equality_cacheable = true;
        let key = session.equality_key().expect("cacheable");
        let _rest = Held::try_new(&session.budget, session.budget.available()).unwrap();
        session.cache_equality(key.clone());
        assert!(tables::get(&key).is_none());
        drop(_rest);
        session.cache_equality(key.clone());
        assert!(tables::get(&key).is_some());
    }

    fn session(store: &Store) -> Session {
        let reasoner =
            QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        let mut session = Session::new(
            reasoner.shared.clone(),
            SessionRequest {
                snap: store.snapshot(),
                readable: None,
                stop: Arc::new(|| Ok(())),
                max_memory: Some(1 << 30),
                memory_parent: None,
                no_cache: true,
            },
        )
        .unwrap();
        session.make_graph().unwrap();
        session
    }

    /// Building the equality table allocates no more than it charges, for a large
    /// local key whose copy dominates and for enough small ones that the lists grow.
    #[test]
    fn equality_table_charges_what_it_allocates() {
        let store = Store::in_memory(StoreOptions::default());
        let mut session = session(&store);
        let p = session
            .terms
            .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/p",
            )))
            .unwrap();
        let mut keys = vec![vec![b'k'; 1 << 20]];
        keys.extend((0..3000).map(|i| format!("k{i}").into_bytes()));
        let ids: Vec<u64> = keys
            .iter()
            .map(|k| session.terms.try_id_for_key(k).unwrap())
            .collect();
        let facts: Vec<[u64; 3]> = ids.windows(2).map(|w| [w[0], p, w[1]]).collect();
        session.graph_mut().unwrap().add_batch(facts);
        let ((table, held), peak) =
            crate::alloc_probe::peak_of(|| session.equality_table().expect("kept"));
        // the store is empty, so the predicate is a local term too
        assert_eq!(table.keys.len(), keys.len() + 1);
        assert!(
            peak <= held.bytes(),
            "allocated {peak} bytes at the peak, charged {}",
            held.bytes()
        );
    }

    /// Mapping a table's local terms to the session's ids allocates no more than it
    /// charges, at a size where the map's capacity rounds up and growth would rehash.
    #[test]
    fn replay_map_charges_what_it_allocates() {
        let store = Store::in_memory(StoreOptions::default());
        let session = session(&store);
        let keys: Vec<(u64, Vec<u8>)> = (0..28_673)
            .map(|i| {
                let k = format!("k{i}").into_bytes();
                (session.terms.try_id_for_key(&k).unwrap(), k)
            })
            .collect();
        let ((map, held), peak) =
            crate::alloc_probe::peak_of(|| session.replay_ids(&keys).unwrap());
        assert_eq!(map.len(), keys.len());
        // a lookup copies its key while it runs, and these keys are at most 6 bytes
        assert!(
            peak <= held.bytes() + 6,
            "allocated {peak} bytes at the peak, charged {}",
            held.bytes()
        );
    }
}

/// The schema relations a session proved complete (spec F17, item 911), by view and rules
/// digest, as the IRIs of the closed predicates and classes, since a session's ids of
/// terms the store lacks are its own. A proof holds for the sessions that read the schema
/// table it was made over, which it names, and a table made again gets a proof of its own.
mod proofs {
    use super::Table;
    use oxrdf::Term;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, Weak};

    /// The views whose proofs are kept, the oldest dropped first.
    const VIEWS: usize = 64;

    pub(super) struct Proof {
        pub preds: Vec<Term>,
        pub classes: Vec<Term>,
        /// the keys of the schema relations (item 839) the proof closed, which have no
        /// term: a key names the same relation in every session of the rules' digest,
        /// which the proof's key holds
        pub relations: Vec<u64>,
    }

    type Key = (String, u64);

    /// A proof and the table it was made over. The weak reference keeps the table's
    /// allocation, though not its facts, so its address names no other table while the
    /// proof is kept.
    struct Entry {
        key: Key,
        table: Weak<Table>,
        proof: Arc<Proof>,
    }

    static PROOFS: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

    /// The proof made over `table`, the schema table of `key` this session read.
    pub(super) fn get(key: &Key, table: &Arc<Table>) -> Option<Arc<Proof>> {
        let proofs = PROOFS.lock().unwrap_or_else(|e| e.into_inner());
        proofs
            .iter()
            .find(|e| e.key == *key && std::ptr::eq(e.table.as_ptr(), Arc::as_ptr(table)))
            .map(|e| e.proof.clone())
    }

    /// Keep the proof made over `table`, in place of the view's proof over another table.
    pub(super) fn put(key: Key, table: &Arc<Table>, proof: Proof) {
        let mut proofs = PROOFS.lock().unwrap_or_else(|e| e.into_inner());
        proofs.retain(|e| e.key != key);
        if proofs.len() == VIEWS {
            proofs.pop_front();
        }
        proofs.push_back(Entry {
            key,
            table: Arc::downgrade(table),
            proof: Arc::new(proof),
        });
    }
}

#[cfg(test)]
mod proof_cache_tests {
    use super::Table;
    use super::proofs::{Proof, get, put};
    use std::sync::Arc;

    fn table() -> Arc<Table> {
        Arc::new(Table {
            lease: Default::default(),
            records: None,
            chunks: vec![Arc::new(vec![[1, 2, 3]])],
            keys: Vec::new(),
            overlay: None,
            exact_count: None,
        })
    }

    fn proof() -> Proof {
        Proof {
            preds: Vec::new(),
            classes: Vec::new(),
            relations: Vec::new(),
        }
    }

    /// A proof answers the readers of the table it was made over and no other table of
    /// its view, also after that table was dropped and another made in its place (spec
    /// F17, item 911).
    #[test]
    fn a_proof_answers_only_the_readers_of_its_table() {
        let key = ("proof-cache-test-view".to_string(), 7u64);
        let first = table();
        let other = table();
        put(key.clone(), &first, proof());
        assert!(get(&key, &first).is_some());
        assert!(get(&key, &other).is_none());
        assert!(get(&("another view".to_string(), 7), &first).is_none());
        // the table made again after the cache dropped the first
        let weak = Arc::downgrade(&first);
        drop(first);
        assert!(weak.upgrade().is_none(), "the proof keeps no facts alive");
        let again = table();
        assert!(get(&key, &again).is_none());
        // a proof over the new table takes the view's place
        put(key.clone(), &again, proof());
        assert!(get(&key, &again).is_some());
        assert!(get(&key, &other).is_none());
    }
}

#[cfg(test)]
mod program_identity_tests {
    use super::*;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    /// A session of the OWL program compiles its Jena rules on the profile path and its
    /// rules with relations as a program ([`Split`]), and gets the rules, in the same
    /// order and with the same infos, that the whole program lowers to.
    #[test]
    fn the_split_owl_program_compiles_to_the_whole_programs_rules() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
                  ex:c owl:propertyChainAxiom ( ex:p ex:q ex:r ) . ex:a ex:p ex:b ."
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let reasoner = QueryReasoner::new(
            Profile::OwlRl,
            &crate::Extras::default(),
            crate::Inputs::default(),
        )
        .unwrap();
        assert!(reasoner.shared.split.is_some());
        let rules = crate::profile_rules(&Profile::OwlRl, &crate::Extras::default()).unwrap();
        let budget = Budget::new(None);
        let terms = Terms::new_in(store.snapshot(), &budget).unwrap();
        let whole: ProgramSource = Arc::new(move |t, w, check| {
            crate::engine::frontend::compile_controlled(&rules, t, w, true, check)
        });
        let stop: Arc<dyn Fn() -> Result<()> + Send + Sync> = Arc::new(|| Ok(()));
        let mut w = WorkingWarnings::new(&budget);
        let one = program_rules(&whole, None, &terms, &budget, &mut w, &stop).unwrap();
        let mut w2 = WorkingWarnings::new(&budget);
        let two = program_rules(
            reasoner.shared.program.as_ref().unwrap(),
            reasoner.shared.split.as_deref(),
            &terms,
            &budget,
            &mut w2,
            &stop,
        )
        .unwrap();
        let show = |c: &Compiled| -> Vec<String> {
            c.rules()
                .iter()
                .zip(c.infos())
                .map(|(r, i)| {
                    format!(
                        "{r:?} {:?} {:?} {} {}",
                        i.vars, i.builtins, i.line, i.parsed
                    )
                })
                .collect()
        };
        assert!(one.rules().len() > 100);
        assert_eq!(show(&one), show(&two));
        assert_eq!(one.replays_lists(), two.replays_lists());
        assert_eq!(
            format!("{:?}", one.relations().map(|r| r.len())),
            format!("{:?}", two.relations().map(|r| r.len()))
        );
    }

    /// The demand programs of `rdfs` and `owl-rl` for LUBM-style patterns, printed rule by
    /// rule, to compare two builds (item 839's plan, §20.6). Run with `--ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn print_profile_demand_programs() {
        const UB: &str = "http://swat.cse.lehigh.edu/onto/univ-bench.owl#";
        let ttl = format!(
            "@prefix ub: <{UB}> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
             @prefix owl: <http://www.w3.org/2002/07/owl#> . \
             ub:GraduateStudent rdfs:subClassOf ub:Student . ub:takesCourse rdfs:domain ub:Student . \
             ub:memberOf owl:inverseOf ub:member . ub:subOrganizationOf a owl:TransitiveProperty . \
             ub:worksFor rdfs:subPropertyOf ub:memberOf . <http://ex.org/s> ub:takesCourse <http://ex.org/c> ."
        );
        for profile in [Profile::Rdfs, Profile::OwlRl] {
            let store = Store::in_memory(StoreOptions::default());
            store
                .load(&[Source::from_bytes(
                    ttl.clone().into_bytes(),
                    RdfFormat::Turtle,
                    None,
                )])
                .unwrap();
            let name = profile.name().to_string();
            let reasoner =
                QueryReasoner::new(profile, &crate::Extras::default(), crate::Inputs::default())
                    .unwrap();
            let mut session = Session::new(
                reasoner.shared.clone(),
                SessionRequest {
                    snap: store.snapshot(),
                    readable: None,
                    stop: Arc::new(|| Ok(())),
                    max_memory: None,
                    memory_parent: None,
                    no_cache: true,
                },
            )
            .unwrap();
            session.make_graph().unwrap();
            let id = |iri: &str| {
                session
                    .terms
                    .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(iri)))
                    .unwrap()
            };
            let ty = id("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
            let keys = [
                Key::new(false, KeyP::Const(ty), true).with_class(id(&format!("{UB}Student"))),
                Key::new(true, KeyP::Const(id(&format!("{UB}memberOf"))), false),
                Key::new(
                    false,
                    KeyP::Const(id(&format!("{UB}subOrganizationOf"))),
                    true,
                ),
                Key::new(true, KeyP::Free, false),
                Key::new(false, KeyP::Free, false),
            ];
            for (ki, k) in keys.iter().enumerate() {
                let rules: Vec<CRule> = session
                    .compiled
                    .rules()
                    .iter()
                    .map(CRule::clone_shallow)
                    .collect();
                let program = session.transform(&rules, &[*k], Pass::Plain).unwrap();
                for (si, st) in program.stages.iter().enumerate() {
                    for r in &st.rules {
                        eprintln!("ident {name} key{ki} stage{si} {r:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "query_closure_tests.rs"]
mod closure_tests;

#[cfg(test)]
mod shared_overlay_tests {
    use super::*;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    fn make_store() -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .
                  @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                  ex:Sub rdfs:subClassOf ex:Base .
                  ex:p1 rdfs:subPropertyOf ex:p .
                  ex:a1 a ex:Sub ; ex:p1 ex:b1 .
                  ex:a2 a ex:Sub ; ex:p1 ex:b2 .
                  ex:a3 a ex:Sub ; ex:p1 ex:b3 ."
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    fn make_session(reasoner: &QueryReasoner, store: &Store, no_cache: bool) -> Session {
        Session::new(
            reasoner.shared.clone(),
            SessionRequest {
                snap: store.snapshot(),
                readable: None,
                stop: Arc::new(|| Ok(())),
                max_memory: None,
                memory_parent: None,
                no_cache,
            },
        )
        .unwrap()
    }

    #[test]
    fn joint_misses_publish_filtered_per_demand_tables_and_hits_are_zero_copy() {
        let store = make_store();
        let reasoner =
            QueryReasoner::new(Profile::Rdfs, &Extras::default(), Inputs::default()).unwrap();
        let d_type = Demand {
            s: DemandTerm::Var,
            p: DemandTerm::Const(Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned())),
            o: DemandTerm::Const(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/Base",
            ))),
        };
        let d_prop = Demand {
            s: DemandTerm::Var,
            p: DemandTerm::Const(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/p",
            ))),
            o: DemandTerm::Var,
        };
        let demands = [d_type, d_prop];

        // Baseline without cache.
        let mut base = make_session(&reasoner, &store, true);
        base.prepare(&demands, false).unwrap();
        base.derive(vec![(0, Vec::new()), (1, Vec::new())]).unwrap();
        let base_report = base.report();

        // Joint miss populates per-demand filtered tables with SharedOverlay.
        let mut s1 = make_session(&reasoner, &store, false);
        s1.prepare(&demands, false).unwrap();
        s1.derive(vec![(0, Vec::new()), (1, Vec::new())]).unwrap();
        let k0 = s1.table_key(0, &[]).expect("cacheable key 0");
        let k1 = s1.table_key(1, &[]).expect("cacheable key 1");
        let t0 = tables::get(&k0).expect("d0 cached");
        let t1 = tables::get(&k1).expect("d1 cached");
        assert_eq!(
            t0.exact_count,
            Some(3),
            "d0 table holds only its 3 type facts"
        );
        assert_eq!(t0.facts().count(), 3, "d0 table must not contain d1 facts");
        assert!(
            t0.overlay.is_some(),
            "store-stable d0 table has SharedOverlay"
        );
        assert_eq!(
            t1.exact_count,
            Some(3),
            "d1 table holds only its 3 prop facts"
        );
        assert_eq!(t1.facts().count(), 3, "d1 table must not contain d0 facts");
        assert!(
            t1.overlay.is_some(),
            "store-stable d1 table has SharedOverlay"
        );
        assert_eq!(
            s1.report()
                .demands
                .iter()
                .map(|d| d.derived)
                .collect::<Vec<_>>(),
            base_report
                .demands
                .iter()
                .map(|d| d.derived)
                .collect::<Vec<_>>()
        );

        // Cache hit delivers zero-copy SharedTables with empty `out.facts` and exact O(1) report.
        let mut s2 = make_session(&reasoner, &store, false);
        s2.prepare(&demands, false).unwrap();
        let out = s2.derive(vec![(0, Vec::new()), (1, Vec::new())]).unwrap();
        assert!(
            out.facts.is_empty(),
            "store-stable cache hits must not copy facts into out.facts"
        );
        assert_eq!(
            out.shared.len(),
            2,
            "both hits must return SharedTable overlays"
        );
        let rep2 = s2.report();
        assert_eq!(rep2.cached, 2);
        assert_eq!(rep2.derived, 0);
        assert_eq!(
            rep2.demands.iter().map(|d| d.derived).collect::<Vec<_>>(),
            base_report
                .demands
                .iter()
                .map(|d| d.derived)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn report_invalidates_cached_count_after_add_facts_and_later_derive() {
        let store = make_store();
        let reasoner =
            QueryReasoner::new(Profile::Rdfs, &Extras::default(), Inputs::default()).unwrap();
        let d_type = Demand {
            s: DemandTerm::Var,
            p: DemandTerm::Const(Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned())),
            o: DemandTerm::Const(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/Base",
            ))),
        };
        let d_prop = Demand {
            s: DemandTerm::Var,
            p: DemandTerm::Const(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/p",
            ))),
            o: DemandTerm::Var,
        };
        let demands = [d_type, d_prop];

        let run_seq = |no_cache: bool| {
            let mut s = make_session(&reasoner, &store, no_cache);
            s.prepare(&demands, false).unwrap();
            s.derive(vec![(0, Vec::new())]).unwrap();
            let extra = [
                s.id_of(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    "http://ex.org/extra",
                )))
                .unwrap(),
                s.id_of(&Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()))
                    .unwrap(),
                s.id_of(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    "http://ex.org/Base",
                )))
                .unwrap(),
            ];
            s.add_facts(vec![extra]).unwrap();
            s.derive(vec![(1, Vec::new())]).unwrap();
            s.report()
        };

        let expected = run_seq(true);
        let actual = run_seq(false);
        assert_eq!(
            actual.demands.iter().map(|d| d.derived).collect::<Vec<_>>(),
            expected
                .demands
                .iter()
                .map(|d| d.derived)
                .collect::<Vec<_>>(),
            "session.report() must reflect facts added after d0 was derived"
        );
        assert_eq!(actual.demands[0].derived, 4);
    }
}

#[cfg(test)]
mod owl_ql_session_tests {
    use super::*;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    fn store(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                format!(
                    "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
                     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {ttl}"
                )
                .into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    fn req(store: &Store) -> SessionRequest {
        SessionRequest {
            snap: store.snapshot(),
            readable: None,
            stop: Arc::new(|| Ok(())),
            max_memory: None,
            memory_parent: None,
            no_cache: true,
        }
    }

    fn iri(local: &str) -> Term {
        Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
            "http://ex.org/{local}"
        )))
    }

    fn holds(session: &Session, t: [&Term; 3]) -> bool {
        let id = |t: &Term| session.terms.id_for(t).unwrap();
        session
            .graph()
            .is_some_and(|g| g.contains(&[id(t[0]), id(t[1]), id(t[2])]))
    }

    #[test]
    fn checkpoint_refusal_leaves_room_for_cold_derivation() {
        // Just past a capacity boundary the restored rows and proof pool
        // cannot coexist with the private candidate at the cold-run peak.
        let n = 4097;
        let data = (0..n)
            .map(|i| format!("ex:s{i} ex:p ex:o . "))
            .collect::<String>();
        let store = store(&data);
        let qr = QueryReasoner::new(
            Profile::Rules(
                "@prefix ex: <http://ex.org/> . [copy: (?x ex:p ?y) -> (?x ex:q ?y)]".into(),
            ),
            &Extras::default(),
            Inputs::default(),
        )
        .unwrap();
        let run = |cached, limit| -> Result<_> {
            let mut request = req(&store);
            request.max_memory = limit;
            let mut s = qr.explain_session(request, cached)?;
            let pred = s.terms.id_for(&iri("q")).unwrap();
            s.derive_ids(&[[None, Some(pred), None]])?;
            assert!(holds(&s, [&iri("s4096"), &iri("q"), &iri("o")]));
            Ok((s.budget.peak(), s.graph().unwrap().derived_len()))
        };
        let (cold, count) = run(false, None).unwrap();
        assert_eq!(run(true, None).unwrap().1, count);
        let limit = Some(cold as u64);
        assert_eq!(run(false, limit).unwrap().1, count);
        assert_eq!(run(true, limit).unwrap().1, count);
    }

    #[test]
    fn demand_table_advances_through_cycles_and_mixed_commits() {
        let store = store("ex:a ex:p ex:b . ex:b ex:p ex:a . ex:b ex:p ex:c . ex:c ex:q ex:d .");
        let rules = "@prefix ex: <http://ex.org/> .
            [reach: (?x ex:p ?y) -> (?x ex:q ?y)]
            [step: (?x ex:q ?y) (?y ex:p ?z) -> (?x ex:q ?z)]";
        let qr = QueryReasoner::new(
            Profile::Rules(rules.into()),
            &Extras::default(),
            Inputs::default(),
        )
        .unwrap();
        let demand = Demand {
            s: DemandTerm::Var,
            p: DemandTerm::Const(iri("q")),
            o: DemandTerm::Var,
        };
        for (change, expected) in [
            ("", true),
            ("DELETE DATA { ex:b ex:p ex:c }", false),
            ("INSERT DATA { ex:a ex:p ex:c }", true),
            (
                "DELETE DATA { ex:a ex:p ex:c }; INSERT DATA { ex:b ex:p ex:c }",
                true,
            ),
            ("INSERT DATA { ex:a ex:q ex:c }", true),
            ("DELETE DATA { ex:a ex:p ex:b }", true),
            ("DELETE DATA { ex:a ex:q ex:c }", false),
        ] {
            if !change.is_empty() {
                sparkles_core::sparql::update::update(
                    &store,
                    &format!("PREFIX ex: <http://ex.org/> {change}"),
                    &Default::default(),
                )
                .unwrap();
            }
            let mut request = req(&store);
            request.no_cache = false;
            let mut session = Session::new(qr.shared.clone(), request).unwrap();
            session.derive_all(std::slice::from_ref(&demand)).unwrap();
            assert_eq!(holds(&session, [&iri("a"), &iri("q"), &iri("c")]), expected);
            assert!(
                session.graph().unwrap().tier().records.is_some(),
                "no checkpoint for {change}"
            );
            assert_eq!(session.advanced, !change.is_empty(), "{change}");
            let mut cold = Session::new(qr.shared.clone(), req(&store)).unwrap();
            cold.derive_all(std::slice::from_ref(&demand)).unwrap();
            for x in ["a", "b", "c"] {
                for y in ["a", "b", "c"] {
                    let t = [&iri(x), &iri("q"), &iri(y)];
                    assert_eq!(holds(&session, t), holds(&cold, t), "{change} {x} {y}");
                }
            }
        }
    }

    const TRANSITIVE: &str = "ex:p a owl:ObjectProperty , owl:TransitiveProperty . \
                              ex:a ex:p ex:b . ex:b ex:p ex:c .";

    /// Item 985 (r2): an explanation under `owl-ql` derives with the program of the OWL 2
    /// QL axioms, as the query does, so it proves no fact of an axiom outside the profile.
    #[test]
    fn an_owl_ql_explanation_uses_the_query_program() {
        let s = store(TRANSITIVE);
        let demand = crate::explain::demand_of(&[iri("a"), iri("p"), iri("c")]);
        let triple = [&iri("a"), &iri("p"), &iri("c")];
        for (profile, derived) in [(Profile::OwlQl, false), (Profile::OwlRl, true)] {
            let reasoner =
                QueryReasoner::new(profile.clone(), &Extras::default(), Inputs::default()).unwrap();
            for cached in [false, true] {
                let mut session = reasoner.explain_session(req(&s), cached).unwrap();
                session.derive_all(std::slice::from_ref(&demand)).unwrap();
                assert_eq!(
                    holds(&session, triple),
                    derived,
                    "{profile:?} cached={cached}"
                );
            }
        }
    }

    /// Item 985 (r2): the copy of the fallback program's rules stays charged to the
    /// session's own budget while the session runs.
    #[test]
    fn an_owl_ql_session_keeps_its_rules_charged() {
        let s = store(&format!(
            "{TRANSITIVE} ex:A a owl:Class . ex:B a owl:Class . ex:B rdfs:subClassOf ex:A . \
             ex:q a owl:ObjectProperty ; rdfs:domain ex:A ."
        ));
        let reasoner =
            QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
        let (shared, fallback) = reasoner
            .session_config(&SessionRead::from(&req(&s)))
            .unwrap();
        let fallback = fallback.expect("an owl-ql session charges its rules");
        let rules = fallback.rules_held.bytes();
        assert!(rules > 0);
        let budget = fallback.budget.clone();
        let session = Session::new_in(shared, SessionRead::from(&req(&s)), Some(fallback)).unwrap();
        assert!(Arc::ptr_eq(&session.budget, &budget));
        assert_eq!(
            session._fallback_held.as_ref().map(Held::bytes),
            Some(rules)
        );
        assert!(budget.used() >= rules, "{} < {rules}", budget.used());
        drop(session);
        assert!(budget.used() < rules, "{}", budget.used());
        // a session of another profile charges no fallback
        let rl = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
        assert!(
            rl.session_config(&SessionRead::from(&req(&s)))
                .unwrap()
                .1
                .is_none()
        );
    }
}
