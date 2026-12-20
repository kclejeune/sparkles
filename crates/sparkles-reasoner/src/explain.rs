//! Explanations of inferred triples (spec F18 §3, U10 §3.3).
//!
//! Two engines give the facts a search reads. Over a materialized closure, the search reads
//! the input graphs and the inferred graph of a snapshot through the reasoner's base tier,
//! so nothing is loaded up front ([`explain`]). Over F17's demand engine, a run of the demand
//! program with the triple as its only seed derives the facts the triple needs, generalized
//! ones included, and the search reads the input graphs and those facts ([`explain_demand`]).
//! The demand program of an explanation does not rewrite linear recursion, so every fact
//! it derives has, among the facts derived, the premises of an instance of an original
//! rule, and a tree exists for every fact it derives.
//!
//! The search walks backward from the triple a level at a time. Each level enumerates, for
//! the facts it reached, the rule instances whose head is the fact and whose premises are
//! among the facts read, with the same backward plans as the incremental search. After
//! each level it propagates support through newly reached instances. The root
//! never supports its own premises. The first level that supports the root
//! determines its minimum depth. One final breadth-first pass over the same
//! incidence lists selects minimum-depth instances, including any shorter
//! proofs discovered during the search for alternatives. Each instance keeps
//! its bindings, so a node names the values its rule bound and the builtins
//! it passed.
//!
//! The leaves are the facts of the input graphs the caller passes, which are the graphs
//! the caller can read, in the snapshot of the caller's view, and for a why-not answer the
//! facts of the hypothesis. A derivation is returned only when it reaches such facts, and
//! when none exists the answer is the same as for a triple that is not entailed.
//!
//! The search keeps every instance it enumerates until it answers. Its memory grows with
//! the instance budget, about 100 bytes per instance and its bindings, so a request at the
//! default budget of 100,000 instances holds about 10 to 20 MB at most, and all of it is
//! charged to the request's memory budget. The deadline is read between rules and inside
//! each rule's evaluation, so a rule whose candidates all fail stops at it too.

use crate::budget::{Budget, BudgetFailure, Held, WorkingWarnings};
use crate::engine::{self, CRule, Eval, Mode, RuleInfo, Slot, Step};
use crate::facts::Base;
use crate::graph::{Graph, Triple};
use crate::incremental::{Plans, bind_head, insert_set_charged, push_charged};
use crate::query::QueryReasoner;
use crate::terms::Terms;
use crate::{Extras, Profile};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
pub use sparkles_core::explain::{
    Derivation, DerivationKind, ExplainBudgetExceeded, Explained, RelationAtom, RuleRef,
};
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::sparql::reasoning::SessionRequest;
#[cfg(test)]
use sparkles_core::sparql::reasoning::{Demand, DemandTerm};
use sparkles_core::store::Snapshot;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// The rule instances one explanation visits by default.
pub const DEFAULT_MAX_INSTANCES: usize = 100_000;
/// The depth of a returned tree by default. Deeper subtrees are cut as `ref` nodes.
pub const DEFAULT_MAX_DEPTH: u32 = 32;
/// The largest depth a request may ask for.
pub const MAX_DEPTH_LIMIT: u32 = 64;
/// The most distinct top-level derivations a request may ask for.
pub const MAX_TREES_LIMIT: usize = 10;
/// The most levels the search walks back from the triple. A derivation deeper than this
/// is reported as over the budget.
pub const SEARCH_DEPTH: u32 = 128;
/// After the first tree is found, the levels the search walks further to find derivations
/// whose top rule differs. Their trees may be deeper than the first one.
const EXTRA_LEVELS: u32 = 3;
/// The rule index of the GeoSPARQL default geometry, which no rule of the program derives.
const GEO_RULE: u32 = u32::MAX - 1;

/// Limits of one explanation.
#[derive(Clone, Debug)]
pub struct ExplainOptions {
    /// distinct top-level derivations, at least 1 and at most [`MAX_TREES_LIMIT`]
    pub max_trees: usize,
    /// the depth of the returned trees, at most [`MAX_DEPTH_LIMIT`]
    pub max_depth: u32,
    /// the rule instances the search may visit
    pub max_instances: usize,
    /// when the search gives up
    pub deadline: Option<Instant>,
    /// set to `true` to stop the search
    pub cancel: Option<Arc<AtomicBool>>,
    /// the memory the search and its rule evaluations may hold, unbounded when `None`
    pub max_memory: Option<usize>,
    /// parent memory handle that the explanation's budget reserves from (`None`: unpooled)
    pub memory_parent: Option<crate::ParentHandle>,
}

impl Default for ExplainOptions {
    fn default() -> ExplainOptions {
        ExplainOptions {
            max_trees: 1,
            max_depth: DEFAULT_MAX_DEPTH,
            max_instances: DEFAULT_MAX_INSTANCES,
            deadline: None,
            cancel: None,
            max_memory: None,
            memory_parent: None,
        }
    }
}

/// What the search over a materialized closure reads.
pub struct ExplainInput<'a> {
    /// the snapshot of the caller's view, at the commit the closure was computed
    pub snap: Arc<Snapshot>,
    /// the profile and the vocabularies the closure was computed with
    pub profile: &'a Profile,
    pub extras: &'a Extras,
    /// the input graphs whose facts are leaves, in the order the run resolved them, and
    /// only those the caller can read
    pub inputs: &'a [Id],
    /// the inferred graph, when the caller can read it
    pub inferred: Option<Id>,
}

/// What an explanation over the demand engine reads (spec F18 §3.1).
pub struct DemandInput<'a> {
    /// the rules, the input graphs and the limit of derived facts of query-time reasoning
    pub reasoner: &'a QueryReasoner,
    /// the snapshot of the caller's view
    pub snap: Arc<Snapshot>,
    /// the caller's bound graph access, `None` for every graph
    pub readable: Option<Arc<sparkles_core::access::GraphAccess>>,
}

/// The OWL 2 RL rule id of a rule of the `owl-rl` profile: its name when the name follows
/// the profile's tables.
pub fn owl2rl_id(profile: &str, name: &str) -> Option<String> {
    const PREFIXES: &[&str] = &["prp-", "cax-", "scm-", "eq-", "cls-", "dt-"];
    (profile == "owl-rl" && PREFIXES.iter().any(|p| name.starts_with(p))).then(|| name.to_string())
}

/// One rule instance the search enumerated.
struct Inst {
    rule: u32,
    head: u32,
    /// the premises, as a range of `Search::premises`
    from: u32,
    to: u32,
    /// the bindings, as a range of `Search::binds`
    binds: u32,
}

const NONE: u32 = u32::MAX;

/// A fact gains support once. The agenda never propagates the root, so a
/// cyclic alternative cannot use the answer as its own evidence. Fact zero
/// is the root throughout both the prefix and the unrestricted search.
struct Settlement {
    users: Vec<Vec<u32>>,
    open: Vec<u32>,
    agenda: Vec<u32>,
    /// Charge only the dependencies and queue needed to settle proof depths.
    held: Held,
}

impl Settlement {
    fn new(budget: &Arc<Budget>) -> Self {
        Self {
            users: Vec::new(),
            open: Vec::new(),
            agenda: Vec::new(),
            held: Held::new(budget),
        }
    }

    fn enqueue(&mut self, f: u32) -> Result<(), Stop> {
        if f != 0 {
            push_charged(&mut self.agenda, f, &mut self.held)?;
        }
        Ok(())
    }
}

impl From<BudgetFailure> for Stop {
    fn from(error: BudgetFailure) -> Self {
        Self::Error(error.into())
    }
}

/// What a leaf of a tree is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leaf {
    /// a fact of an input graph the caller reads
    Graph(Id),
    /// a missing fact of a why-not hypothesis
    Missing,
}

/// The rules a search reads, with what a tree names of them.
pub(crate) struct RuleSet<'r> {
    pub rules: &'r [CRule],
    pub infos: &'r [RuleInfo],
    /// the profile or vocabulary of each parsed rule
    pub sources: &'r [String],
    /// the ids of `geo:hasGeometry` and `geo:hasDefaultGeometry`, when default geometries
    /// are facts of the closure
    pub geo: Option<(u64, u64)>,
    /// the declared relations of a rule program (item 839), whose facts are nodes of
    /// their own
    pub relations: Option<&'r crate::ir::Relations>,
}

struct Search<'a> {
    snap: &'a Snapshot,
    g: &'a Graph,
    terms: &'a Terms,
    rs: &'a RuleSet<'a>,
    inputs: &'a [Id],
    /// the facts of a why-not hypothesis, leaves of their own
    extra: &'a FxHashSet<Triple>,
    budget: &'a Arc<Budget>,
    opts: &'a ExplainOptions,
    /// Complete synchronous positive rounds, for a single minimum-depth tree.
    rounds: &'a [u32],
    abort: AtomicBool,
    facts: Vec<Triple>,
    index: FxHashMap<Triple, u32>,
    /// per fact: what makes it a leaf, or `None`
    leaf: Vec<Option<Leaf>>,
    /// per fact: its instances
    by_head: Vec<Vec<u32>>,
    insts: Vec<Inst>,
    premises: Vec<u32>,
    binds: Vec<u64>,
    visited: usize,
    /// per fact, after [`settle`](Self::settle): its depth (`NONE` when it has none) and
    /// the instance that gives it (`NONE` for a leaf)
    depth: Vec<u32>,
    via: Vec<u32>,
    settlement: Settlement,
    /// Facts, instances and their depths stay live through tree construction.
    held: Held,
    steps: Cell<u8>,
    /// Discovery restarts after a prefix proof, without a fresh search allowance.
    full_schedule: Option<Vec<bool>>,
    _full_schedule_allocation: Option<Held>,
}

/// Why a search stopped before its answer.
enum Stop {
    Budget(String),
    Error(anyhow::Error),
}

fn stop(e: Stop) -> anyhow::Error {
    match e {
        Stop::Budget(m) => ExplainBudgetExceeded(m).into(),
        Stop::Error(e) => e,
    }
}

/// The heap one fact takes in the search: its triple, its index entry, its leaf and its
/// list of instances.
const FACT_BYTES: usize = 3 * 8 + 48 + 16 + 24 + 8;
/// The heap one instance takes, without its premises and bindings.
const INST_BYTES: usize = std::mem::size_of::<Inst>() + 4;

impl<'a> Search<'a> {
    /// Charge `n` bytes of the search's own state to the budget.
    fn charge(&mut self, n: usize) -> Result<(), Stop> {
        self.held.try_grow(n).map_err(|e| {
            Stop::Error(
                e.with_context(" while explaining a triple".to_string())
                    .into(),
            )
        })
    }

    fn fact(&mut self, t: Triple) -> Result<(u32, bool), Stop> {
        if let Some(&i) = self.index.get(&t) {
            return Ok((i, false));
        }
        self.charge(FACT_BYTES + if self.full_schedule.is_some() { 4 } else { 0 })?;
        let i = self.facts.len() as u32;
        let leaf = self.asserted(&t);
        self.facts.push(t);
        self.index.insert(t, i);
        self.leaf.push(leaf);
        self.by_head.push(Vec::new());
        // Expansion can be the last work completed before the deadline. Keep these
        // arrays aligned even before settle gives derived premises their proof depths.
        push_charged(
            &mut self.depth,
            if leaf.is_some() { 0 } else { NONE },
            &mut self.held,
        )?;
        push_charged(&mut self.via, NONE, &mut self.held)?;
        push_charged(
            &mut self.settlement.users,
            Vec::new(),
            &mut self.settlement.held,
        )?;
        if let Some(scheduled) = &mut self.full_schedule {
            scheduled.push(false);
        }
        Ok((i, true))
    }

    /// What makes `t` a leaf: a hypothesis holds it, or an input graph does.
    fn asserted(&self, t: &Triple) -> Option<Leaf> {
        if self.extra.contains(t) {
            return Some(Leaf::Missing);
        }
        if t.iter().any(|&x| Id(x).tag() == Tag::Local) {
            return None;
        }
        self.inputs
            .iter()
            .copied()
            .find(|g| {
                self.snap
                    .count(Perm::Gspo, &[g.0, t[0], t[1], t[2]])
                    .is_ok_and(|n| n > 0)
            })
            .map(Leaf::Graph)
    }

    fn check_cancel(&self) -> Result<(), Stop> {
        if self
            .opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(Stop::Error(sparkles_core::Error::Cancelled.into()));
        }
        Ok(())
    }

    /// Count across short lists and across phases, including scans that
    /// find no new support. A deadline still allows a partial answer.
    fn proof_step(&self) -> Result<(), Stop> {
        let n = self.steps.get().wrapping_add(1);
        self.steps.set(n);
        if n.is_multiple_of(32) {
            self.check_cancel()?;
        }
        Ok(())
    }

    fn premise_depth(&self, ps: &[u32]) -> Result<u32, Stop> {
        let mut depth = 0;
        for &p in ps {
            self.proof_step()?;
            depth = depth.max(self.depth[p as usize]);
            if depth == NONE {
                break;
            }
        }
        Ok(depth)
    }

    /// Reserve both payloads before copying even a single premise. Keep
    /// the original order for the proof, including implicit list reads.
    fn collect_instance(
        &self,
        matched: &[Triple],
        implicit: &[Triple],
        vals: &[u64],
        found: &mut Vec<(Vec<Triple>, Vec<u64>)>,
        held: &mut Held,
    ) -> Result<(), Stop> {
        let len = matched.len().saturating_add(implicit.len());
        held.try_grow(
            len.saturating_mul(size_of::<Triple>())
                .saturating_add(std::mem::size_of_val(vals)),
        )?;
        let mut body = Vec::with_capacity(len);
        let mut seen = FxHashSet::default();
        let mut scratch = Held::new(self.budget);
        for &u in matched.iter().chain(implicit) {
            self.proof_step()?;
            let fresh = if len <= 8 {
                !body.contains(&u)
            } else {
                insert_set_charged(&mut seen, u, &mut scratch)?
            };
            if fresh {
                body.push(u);
            }
        }
        let mut bindings = Vec::with_capacity(vals.len());
        for &value in vals {
            self.proof_step()?;
            bindings.push(value);
        }
        push_charged(found, (body, bindings), held)?;
        Ok(())
    }

    fn check_time(&self) -> Result<(), Stop> {
        self.check_cancel()?;
        if self.opts.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Stop::Budget(
                "the explanation passed its timeout".to_string(),
            ));
        }
        Ok(())
    }

    /// Enumerate the instances of fact `f`, returning the facts they reached first.
    fn expand(&mut self, plans: &Plans, f: u32, next: &mut Vec<u32>) -> Result<(), Stop> {
        self.check_time()?;
        let t = self.facts[f as usize];
        // Every new positive fact has a witness in the preceding immutable
        // round. Restrict only candidate premises; builtins still see the whole
        // current graph and every advertised instance is replayed there.
        let cutoff = self.g.position(&t).and_then(|row| {
            self.rounds
                .windows(2)
                .find(|ends| ends[0] <= row && row < ends[1])
                .map(|ends| ends[0])
        });
        // a default geometry follows from the feature's one geometry
        if let Some((has, default)) = self.rs.geo
            && t[1] == default
        {
            let premise = [t[0], has, t[2]];
            if self.g.contains(&premise) {
                self.visited += 1;
                self.keep_one(f, GEO_RULE, &[premise], &[], next)?;
            }
        }
        for (ri, hi) in plans.heads(t[1]) {
            self.check_time()?;
            let Some((steps, pre)) = &plans.back[ri][hi] else {
                continue;
            };
            let _limited_allocation = cutoff
                .map(|_| {
                    Held::try_new(
                        self.budget,
                        steps.len().saturating_mul(std::mem::size_of::<Step>()),
                    )
                })
                .transpose()
                .map_err(|e| Stop::Error(e.into()))?;
            let limited;
            let steps = if let Some(end) = cutoff {
                limited = steps
                    .iter()
                    .map(|step| match *step {
                        Step::Atom { atom, lo, hi } => Step::Atom {
                            atom,
                            lo,
                            hi: hi.min(end),
                        },
                        Step::Builtin(builtin) => Step::Builtin(builtin),
                    })
                    .collect::<Vec<_>>();
                &limited
            } else {
                steps
            };
            let rule = &self.rs.rules[ri];
            let Some(mut b) = bind_head(rule, hi, pre, t) else {
                continue;
            };
            // A spill from bind_head stays live while the sink copies each instance.
            let mut held = Held::new(self.budget);
            if b.spilled() {
                held.try_grow(b.capacity().saturating_mul(size_of::<u64>()))?;
            }
            let mut found = Vec::new();
            let mut over = false;
            let mut stopped = None;
            let room = self.opts.max_instances.saturating_sub(self.visited);
            let deadline = self.opts.deadline;
            let failed = {
                let mut sink = |matched: &[Triple], implicit: &[Triple], vals: &[u64]| -> bool {
                    if let Some(end) = cutoff {
                        for fact in matched.iter().chain(implicit) {
                            if let Err(e) = self.proof_step() {
                                stopped = Some(e);
                                return false;
                            }
                            if self.g.position(fact).is_some_and(|row| row >= end) {
                                return true;
                            }
                        }
                    }
                    if found.len() >= room
                        || deadline
                            .is_some_and(|d| found.len().is_multiple_of(32) && Instant::now() >= d)
                    {
                        over = true;
                        return false;
                    }
                    if let Err(e) =
                        self.collect_instance(matched, implicit, vals, &mut found, &mut held)
                    {
                        stopped = Some(e);
                        return false;
                    }
                    true
                };
                let mut ev = Eval::new(
                    self.g,
                    self.terms,
                    rule,
                    steps,
                    self.g.len(),
                    &self.abort,
                    self.opts.cancel.as_deref(),
                    usize::MAX,
                    Mode::Instances {
                        head: hi,
                        target: t,
                        sink: &mut sink,
                    },
                    self.budget,
                );
                ev.set_deadline(deadline);
                ev.run(0, &mut b, None);
                ev.err.take()
            };
            if let Some(e) = stopped {
                return Err(e);
            }
            if let Some(e) = failed {
                return Err(Stop::Error(e));
            }
            self.check_time()?;
            for (body, vals) in found {
                self.proof_step()?;
                self.visited += 1;
                self.keep_one(f, ri as u32, &body, &vals, next)?;
            }
            if over {
                self.check_time()?;
                return Err(Stop::Budget(format!(
                    "the explanation visited its limit of {} rule instances",
                    self.opts.max_instances
                )));
            }
        }
        Ok(())
    }

    /// Keep one instance of rule `ri` for fact `f`, with its premises `body` and its
    /// bindings `vals`.
    fn keep_one(
        &mut self,
        f: u32,
        ri: u32,
        body: &[Triple],
        vals: &[u64],
        next: &mut Vec<u32>,
    ) -> Result<(), Stop> {
        let t = self.facts[f as usize];
        // an instance among whose premises is its own head supports nothing
        for premise in body {
            self.proof_step()?;
            if *premise == t {
                return Ok(());
            }
        }
        self.charge(INST_BYTES + 4 * body.len())?;
        let from = self.premises.len() as u32;
        for &u in body {
            self.proof_step()?;
            let (m, new) = self.fact(u)?;
            self.premises.push(m);
            if self.leaf[m as usize].is_none() {
                let queue = if let Some(scheduled) = &mut self.full_schedule {
                    let queued = scheduled[m as usize];
                    scheduled[m as usize] = true;
                    !queued
                } else {
                    new
                };
                if queue {
                    next.push(m);
                }
            }
        }
        let binds = self.binds.len() as u32;
        for &value in vals {
            self.proof_step()?;
            push_charged(&mut self.binds, value, &mut self.held)?;
        }
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            rule: ri,
            head: f,
            from,
            to: self.premises.len() as u32,
            binds,
        });
        self.by_head[f as usize].push(i);
        Ok(())
    }

    /// Register only new instances, draining the agenda before inspecting
    /// the next one. Thus each premise either starts supported or sends
    /// exactly one notification. No unresolved cycle can initiate a proof.
    fn settle(&mut self) -> Result<(), Stop> {
        for i in self.settlement.open.len()..self.insts.len() {
            self.proof_step()?;
            let inst = &self.insts[i];
            let ps = &self.premises[inst.from as usize..inst.to as usize];
            let mut open = 0;
            for &p in ps {
                self.proof_step()?;
                push_charged(
                    &mut self.settlement.users[p as usize],
                    i as u32,
                    &mut self.settlement.held,
                )?;
                if p == 0 || self.depth[p as usize] == NONE {
                    open += 1;
                }
            }
            push_charged(&mut self.settlement.open, open, &mut self.settlement.held)?;
            if open == 0 {
                self.support(i)?;
                self.propagate()?;
            }
        }
        Ok(())
    }

    fn support(&mut self, i: usize) -> Result<(), Stop> {
        let inst = &self.insts[i];
        let h = inst.head as usize;
        if self.depth[h] == NONE {
            let ps = &self.premises[inst.from as usize..inst.to as usize];
            self.depth[h] = 1 + self.premise_depth(ps)?;
            self.via[h] = i as u32;
            self.settlement.enqueue(inst.head)?;
        }
        Ok(())
    }

    fn propagate(&mut self) -> Result<(), Stop> {
        let mut cursor = 0;
        while cursor < self.settlement.agenda.len() {
            self.proof_step()?;
            let f = self.settlement.agenda[cursor] as usize;
            cursor += 1;
            for j in 0..self.settlement.users[f].len() {
                self.proof_step()?;
                let i = self.settlement.users[f][j] as usize;
                self.settlement.open[i] -= 1;
                if self.settlement.open[i] == 0 {
                    self.support(i)?;
                }
            }
        }
        self.settlement.agenda.clear();
        Ok(())
    }

    /// Reuse the admitted arrays for a single breadth-first traversal.
    /// Leaves precede axioms, then ready instances in discovery order,
    /// preserving the original tie breaking even after a schedule restart.
    fn minimum_depths(&mut self) -> Result<(), Stop> {
        self.settle()?;
        for (f, leaf) in self.leaf.iter().enumerate() {
            self.proof_step()?;
            self.via[f] = NONE;
            self.depth[f] = if leaf.is_some() {
                self.settlement.enqueue(f as u32)?;
                0
            } else {
                NONE
            };
        }
        for i in 0..self.insts.len() {
            self.proof_step()?;
            let inst = &self.insts[i];
            self.settlement.open[i] = inst.to - inst.from;
            if inst.to == inst.from {
                self.support(i)?;
            }
        }
        self.propagate()?;
        // Ranking and decoding need only the settled depths and chosen
        // instances. Drop the dependency buffers with their charge first.
        self.settlement = Settlement::new(self.budget);
        Ok(())
    }

    /// Distinct supported root instances (F18 §3.1). Discovery needs only
    /// a count up to the cutoff. The final pass uses the least-depth proof
    /// first and gives each rule a turn before repeating a rule.
    fn tops(&self, cutoff: Option<usize>) -> Result<(Vec<u32>, Held), Stop> {
        let mut held = Held::new(self.budget);
        let mut ranked = Vec::new();
        let mut key = Vec::new();
        let mut prefixes = FxHashMap::default();
        let mut seen = FxHashSet::default();
        for &i in &self.by_head[0] {
            self.proof_step()?;
            let inst = &self.insts[i as usize];
            let ps = &self.premises[inst.from as usize..inst.to as usize];
            let depth = self.premise_depth(ps)?;
            if depth == NONE {
                continue;
            }
            key.clear();
            for &p in ps {
                self.proof_step()?;
                push_charged(&mut key, p, &mut held)?;
            }
            sparkles_budget::sort_checked_by(
                &mut key,
                || self.proof_step(),
                |a, b| {
                    self.proof_step()?;
                    Ok(a.cmp(b))
                },
            )?;
            // Intern fixed-size chunks so neither hashing nor comparing a
            // single wide support can scan an unbounded slice without polling.
            let mut prefix = 0;
            for chunk in key.chunks(8) {
                let mut words = [NONE; 8];
                for (slot, &word) in words.iter_mut().zip(chunk) {
                    self.proof_step()?;
                    *slot = word;
                }
                let entry = (prefix, words);
                crate::incremental::reserve_map_charged(&mut prefixes, &entry, &mut held)?;
                let next = prefixes.len() + 1;
                prefix = *prefixes.entry(entry).or_insert(next);
            }
            if !insert_set_charged(&mut seen, (inst.rule, prefix), &mut held)? {
                continue;
            }
            let d = 1 + depth;
            push_charged(&mut ranked, (d, i), &mut held)?;
            if cutoff.is_some_and(|n| ranked.len() > n) {
                break;
            }
        }
        self.check_cancel()?;
        if cutoff.is_none() {
            let rank = |(d, i)| (i != self.via[0], d, i);
            sparkles_budget::sort_checked_by(
                &mut ranked,
                || self.proof_step(),
                |&a, &b| {
                    self.proof_step()?;
                    Ok(rank(a).cmp(&rank(b)))
                },
            )?;
            self.check_cancel()?;
        }
        let mut given = FxHashSet::default();
        let mut first = Vec::new();
        let mut again = Vec::new();
        for (_, i) in ranked {
            self.proof_step()?;
            if cutoff.is_some()
                || insert_set_charged(&mut given, self.insts[i as usize].rule, &mut held)?
            {
                push_charged(&mut first, i, &mut held)?;
            } else {
                push_charged(&mut again, i, &mut held)?;
            }
        }
        for i in again {
            self.proof_step()?;
            push_charged(&mut first, i, &mut held)?;
        }
        self.check_cancel()?;
        let kept = held.split(first.capacity() * size_of::<u32>());
        Ok((first, kept))
    }
}

/// The heap a decoded term holds.
fn term_bytes(t: &Term) -> usize {
    sparkles_core::explain::term_bytes(t)
}

pub(crate) struct CallBytes(pub usize);
impl std::fmt::Write for CallBytes {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0 = self.0.checked_add(s.len()).ok_or(std::fmt::Error)?;
        Ok(())
    }
}

pub(crate) fn write_call(
    out: &mut impl std::fmt::Write,
    prefix: &str,
    name: &str,
    args: &[Option<Term>],
    sep: &str,
) -> std::fmt::Result {
    write!(out, "{prefix}{name}(")?;
    for (i, arg) in args.iter().enumerate() {
        if i != 0 {
            out.write_str(sep)?;
        }
        match arg {
            Some(term) => write!(out, "{term}")?,
            None => out.write_str("_")?,
        }
    }
    out.write_str(")")
}

/// Builds the answer's trees, numbering facts once across them.
struct Builder<'s, 'a> {
    s: &'s Search<'a>,
    /// Own the output's credit until it is transferred to the returned proof.
    memory: Held,
    max_depth: u32,
    ids: FxHashMap<u32, u32>,
    next: u32,
}

impl Builder<'_, '_> {
    fn charge(&mut self, bytes: usize) -> Result<(), BudgetFailure> {
        self.memory
            .try_grow(bytes)
            .map_err(|e| e.with_context(" while building an explanation".to_string()))
    }

    fn term(&mut self, id: u64) -> anyhow::Result<Term> {
        let (term, held) = self.s.terms.term_admitted(id, self.memory.budget())?;
        let term = term.ok_or_else(|| anyhow::anyhow!("term {id} of a derivation is unknown"))?;
        self.memory.absorb(held);
        Ok(term)
    }

    /// The relation fact `f`, when it is one.
    fn relation(&mut self, f: u32) -> anyhow::Result<Option<RelationAtom>> {
        let t = self.s.facts[f as usize];
        let Some(r) = crate::ir::lower::rel_of(t[1]) else {
            return Ok(None);
        };
        let rel = self
            .s
            .rs
            .relations
            .and_then(|rs| rs.get(r))
            .ok_or_else(|| anyhow::anyhow!("relation {} of a derivation is unknown", r.0))?;
        let mut cols = Vec::with_capacity(rel.arity as usize);
        match rel.arity {
            0 => {}
            1 => cols.push(t[0]),
            2 => cols.extend([t[0], t[2]]),
            _ => {
                let (_, tail) = self
                    .s
                    .terms
                    .tail(t[2])
                    .ok_or_else(|| anyhow::anyhow!("a tail of a derivation is unknown"))?;
                cols.push(t[0]);
                cols.extend(tail);
            }
        }
        self.charge(rel.name.len())?;
        let args = cols
            .into_iter()
            .map(|x| self.term(x))
            .collect::<anyhow::Result<Vec<Term>>>()?;
        Ok(Some(RelationAtom {
            name: rel.name.to_string(),
            args,
        }))
    }

    fn triple(&mut self, f: u32) -> anyhow::Result<[Term; 3]> {
        let t = self.s.facts[f as usize];
        if let Some(r) = crate::ir::lower::rel_of(t[1]) {
            // a relation node's triple names its relation, and is no fact
            let name = self
                .s
                .rs
                .relations
                .and_then(|rs| rs.get(r))
                .map(|r| r.name.to_string())
                .unwrap_or_default();
            let iri = Term::NamedNode(
                RelationAtom {
                    name,
                    args: Vec::new(),
                }
                .iri(),
            );
            self.charge(std::mem::size_of::<Derivation>() + 3 * term_bytes(&iri))?;
            return Ok([iri.clone(), iri.clone(), iri]);
        }
        self.charge(std::mem::size_of::<Derivation>())?;
        Ok([self.term(t[0])?, self.term(t[1])?, self.term(t[2])?])
    }

    fn graph(&mut self, g: Id) -> anyhow::Result<String> {
        if g == Id::DEFAULT_GRAPH {
            self.charge("default".len())?;
            return Ok("default".to_string());
        }
        match self.term(g.0)? {
            Term::NamedNode(n) => Ok(n.into_string()),
            t => anyhow::bail!("graph {t} is not an IRI"),
        }
    }

    fn rule(&self, inst: u32) -> RuleRef {
        let ri = self.s.insts[inst as usize].rule;
        if ri == GEO_RULE {
            return RuleRef {
                name: "geo-default-geometry".to_string(),
                profile: "geosparql".to_string(),
                owl2rl: None,
            };
        }
        let rs = self.s.rs;
        let name = rs.rules[ri as usize].name.clone();
        let profile = rs
            .infos
            .get(ri as usize)
            .and_then(|i| rs.sources.get(i.parsed))
            .cloned()
            .unwrap_or_default();
        RuleRef {
            owl2rl: owl2rl_id(&profile, &name),
            name,
            profile,
        }
    }

    /// The bindings of instance `inst` by variable name, and its builtins as calls.
    #[allow(clippy::type_complexity)]
    fn bindings(&mut self, inst: u32) -> anyhow::Result<(Vec<(String, Term)>, Vec<String>)> {
        let s = self.s;
        let i = &s.insts[inst as usize];
        if i.rule == GEO_RULE {
            return Ok((Vec::new(), Vec::new()));
        }
        let rule = &s.rs.rules[i.rule as usize];
        let Some(info) = s.rs.infos.get(i.rule as usize) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let vals = &s.binds[i.binds as usize..i.binds as usize + rule.nvars];
        let mut bindings = Vec::new();
        for (v, &x) in vals.iter().enumerate() {
            if x == 0 {
                continue;
            }
            let name = info.vars.get(v).cloned().unwrap_or_else(|| format!("v{v}"));
            // a variable a relation's lowering added, such as a tail handle
            if name.is_empty() {
                continue;
            }
            self.charge(name.len())?;
            bindings.push((name, self.term(x)?));
        }
        let mut builtins = Vec::new();
        for (j, b) in rule.builtins.iter().enumerate() {
            use crate::builtins::BuiltinKind as B;
            let call = match b.kind {
                // the lowering of a relation atom, which the node shows as its premise
                B::RelTail | B::RelTuple => continue,
                B::RelAbsent => self.negated(&b.args, vals)?,
                _ => {
                    let name = info.builtins.get(j).map_or("builtin", String::as_str);
                    self.builtin_call("", name, &[&b.args], ", ", vals)?
                }
            };
            builtins.push(call);
        }
        Ok((bindings, builtins))
    }

    /// A negated atom (item 839) as a call: `not name(args)` for a relation, whose lowered
    /// arguments are the first column, the key and the other columns, and `not (s p o)`
    /// for a triple.
    fn negated(&mut self, args: &[Slot], vals: &[u64]) -> anyhow::Result<String> {
        let key = match args.get(1) {
            Some(Slot::Const(k)) => crate::ir::lower::rel_of(*k),
            _ => None,
        };
        let rel = key.and_then(|r| self.s.rs.relations.and_then(|rs| rs.get(r)));
        let Some(rel) = rel else {
            return self.builtin_call("not ", "", &[args], " ", vals);
        };
        let cols: &[&[Slot]] = match rel.arity {
            0 => &[],
            1 => &[&args[..1]],
            2 => &[&args[..1], &args[2..3]],
            _ => &[&args[..1], &args[2..]],
        };
        self.builtin_call("not ", &rel.name, cols, ", ", vals)
    }

    fn builtin_call(
        &mut self,
        prefix: &str,
        name: &str,
        groups: &[&[Slot]],
        sep: &str,
        vals: &[u64],
    ) -> anyhow::Result<String> {
        let count = groups.iter().map(|group| group.len()).sum::<usize>();
        let mut temporary = Held::try_new_exact(
            self.memory.budget(),
            count * std::mem::size_of::<Option<Term>>(),
        )?;
        let mut args = Vec::with_capacity(count);
        for arg in groups.iter().flat_map(|group| group.iter()) {
            let id = match *arg {
                Slot::Const(c) => c,
                Slot::Var(v) => vals[v],
                Slot::Any => 0,
            };
            let (term, held) = self.s.terms.term_admitted(id, self.memory.budget())?;
            temporary.absorb(held);
            args.push(term);
        }
        let mut bytes = CallBytes(0);
        write_call(&mut bytes, prefix, name, &args, sep)?;
        self.charge(bytes.0 + std::mem::size_of::<String>())?;
        let mut call = String::with_capacity(bytes.0);
        write_call(&mut call, prefix, name, &args, sep)?;
        Ok(call)
    }

    fn generalized(&self, f: u32) -> bool {
        let t = &self.s.facts[f as usize];
        !crate::ir::lower::is_key(t[1]) && !self.s.terms.valid(t)
    }

    fn leaf_node(&mut self, f: u32, id: u32, shared: bool, l: Leaf) -> anyhow::Result<Derivation> {
        let triple = self.triple(f)?;
        let mut d = Derivation::asserted(triple, None);
        d.id = id;
        d.shared = shared;
        match l {
            Leaf::Graph(g) => d.graph = Some(self.graph(g)?),
            Leaf::Missing => d.missing = true,
        }
        d.generalized = self.generalized(f);
        Ok(d)
    }

    /// The node of fact `f` at `level` of a tree, by instance `inst` (or the fact's own).
    fn node(&mut self, f: u32, level: u32, inst: Option<u32>) -> anyhow::Result<Derivation> {
        let s = self.s;
        self.next += 1;
        let (id, shared) = match (inst, self.ids.get(&f)) {
            (None, Some(&id)) => {
                self.next -= 1;
                (id, true)
            }
            // a root by an instance of its own is a node of its own, and is never a
            // premise, since a premise of a well-founded tree is not its root
            (Some(_), _) => (self.next, false),
            (None, None) => {
                // a node cut at the depth limit is no target for sharing, so a shallower
                // repeat of its fact shows its premises
                let i = s.via[f as usize];
                let cut = s.leaf[f as usize].is_none()
                    && level >= self.max_depth
                    && i != NONE
                    && s.insts[i as usize].from != s.insts[i as usize].to;
                if !cut {
                    self.ids.insert(f, self.next);
                }
                (self.next, false)
            }
        };
        let depth = s.depth[f as usize];
        if let Some(l) = s.leaf[f as usize] {
            return self.leaf_node(f, id, shared, l);
        }
        let triple = self.triple(f)?;
        let i = inst.unwrap_or(s.via[f as usize]);
        let ps = &s.insts[i as usize];
        let ps = &s.premises[ps.from as usize..ps.to as usize];
        let inst_depth = 1 + s.premise_depth(ps).map_err(stop)?;
        let kind = if ps.is_empty() {
            DerivationKind::Axiom
        } else if level >= self.max_depth {
            DerivationKind::Ref
        } else {
            DerivationKind::Derived
        };
        let rule = (kind != DerivationKind::Ref).then(|| self.rule(i));
        let (bindings, builtins) = if kind == DerivationKind::Ref || shared {
            (Vec::new(), Vec::new())
        } else {
            self.bindings(i)?
        };
        let mut premises = Vec::new();
        if kind == DerivationKind::Derived && !shared {
            for &p in ps {
                s.proof_step().map_err(stop)?;
                premises.push(self.node(p, level + 1, None)?);
            }
        }
        Ok(Derivation {
            id,
            triple,
            kind,
            graph: None,
            rule,
            premises,
            shared,
            depth: if inst.is_some() { inst_depth } else { depth },
            bindings,
            builtins,
            generalized: self.generalized(f),
            missing: false,
            read: None,
            relation: self.relation(f)?,
        })
    }

    /// The node of fact `f` in a partial tree (ROADMAP item 135): a fact with a depth has
    /// its tree, and one without takes the instance with the most premises that have one,
    /// whose other premises are explained the same way, or is `unexplained`.
    fn partial(&mut self, f: u32, level: u32, path: &mut Vec<u32>) -> anyhow::Result<Derivation> {
        let s = self.s;
        if s.depth[f as usize] != NONE {
            return self.node(f, level, None);
        }
        self.next += 1;
        let id = self.next;
        let triple = self.triple(f)?;
        let mut best: Option<(usize, usize, u32)> = None;
        if level < self.max_depth {
            'candidate: for &i in &s.by_head[f as usize] {
                s.proof_step().map_err(stop)?;
                let inst = &s.insts[i as usize];
                let ps = &s.premises[inst.from as usize..inst.to as usize];
                let mut known = 0;
                for &p in ps {
                    s.proof_step().map_err(stop)?;
                    if p == f {
                        continue 'candidate;
                    }
                    for &ancestor in path.iter() {
                        s.proof_step().map_err(stop)?;
                        if ancestor == p {
                            continue 'candidate;
                        }
                    }
                    known += usize::from(s.depth[p as usize] != NONE);
                }
                let key = (known, usize::MAX - ps.len(), i);
                if best.is_none_or(|b| key > b) {
                    best = Some(key);
                }
            }
        }
        let Some((_, _, i)) = best else {
            let mut d = Derivation::asserted(triple, None);
            d.id = id;
            d.kind = DerivationKind::Unexplained;
            d.generalized = self.generalized(f);
            d.relation = self.relation(f)?;
            return Ok(d);
        };
        let rule = Some(self.rule(i));
        let (bindings, builtins) = self.bindings(i)?;
        let inst = &s.insts[i as usize];
        let ps = &s.premises[inst.from as usize..inst.to as usize];
        path.push(f);
        let mut premises = Vec::new();
        let mut depth = 1;
        for &p in ps {
            s.proof_step().map_err(stop)?;
            let child = self.partial(p, level + 1, path)?;
            depth = depth.max(1 + child.depth);
            premises.push(child);
        }
        path.pop();
        Ok(Derivation {
            id,
            triple,
            kind: DerivationKind::Derived,
            graph: None,
            rule,
            premises,
            shared: false,
            depth,
            bindings,
            builtins,
            generalized: self.generalized(f),
            missing: false,
            read: None,
            relation: self.relation(f)?,
        })
    }
}

/// Resolve the smallest key of an actual input quad. A failed membership
/// probe can change which key wins, even after finding a containing graph.
fn recorded_fact_key(
    terms: &Terms,
    t: Triple,
    graphs: impl Iterator<Item = Id>,
    mut contains: impl FnMut(Id) -> anyhow::Result<bool>,
    budget: &Arc<Budget>,
) -> anyhow::Result<Option<sparkles_incremental::FactKey>> {
    use sparkles_core::id;
    use sparkles_incremental::FactKey;

    let key = |raw| -> anyhow::Result<(Vec<u8>, Held)> {
        let (term, _decoded) = terms.term_admitted(raw, budget)?;
        let term = term.ok_or_else(|| anyhow::anyhow!("missing recorded input term"))?;
        let len = id::term_key_len(term.as_ref()).ok_or_else(|| budget.overflow())?;
        let held = Held::try_new(budget, len)?;
        let mut bytes = Vec::with_capacity(len);
        id::write_term_ref_key(term.as_ref(), &mut bytes);
        Ok((bytes, held))
    };
    let (s, _s) = key(t[0])?;
    let (p, _p) = key(t[1])?;
    let (o, _o) = key(t[2])?;
    let mut best = None;
    for graph in graphs {
        if contains(graph)? {
            let g = (graph != Id::DEFAULT_GRAPH)
                .then(|| key(graph.0))
                .transpose()?;
            let candidate = FactKey::of_keys(&s, &p, &o, g.as_ref().map(|(k, _)| k.as_slice()));
            best = Some(best.map_or(candidate, |old: FactKey| old.min(candidate)));
        }
    }
    Ok(best)
}

/// Follow only the retained instances. A missing or cyclic branch gives no
/// answer, so a caller can use the bounded rule search instead. Check every
/// leaf against the explicit tier before attributing an input quad to it.
pub(crate) fn recorded_witness(
    c: &crate::incremental::Closure,
    root: &oxrdf::Triple,
    opts: &ExplainOptions,
) -> anyhow::Result<Option<sparkles_incremental::prov::Witness>> {
    let budget = Budget::with_parent(opts.max_memory, opts.memory_parent.clone());
    let Some(t) = c
        .terms
        .lookup_triple_admitted(root, &budget, || check_controls(opts))?
    else {
        return Ok(None);
    };
    support(&c.graph, &c.terms, t, &budget, opts)
}

fn support(
    graph: &Graph,
    terms: &Terms,
    t: Triple,
    budget: &Arc<Budget>,
    opts: &ExplainOptions,
) -> anyhow::Result<Option<sparkles_incremental::prov::Witness>> {
    use sparkles_incremental::prov::{Atom, Witness};
    let mut held = Held::new(budget);
    let mut stack = Vec::new();
    let mut done = FxHashSet::default();
    let mut pending = FxHashSet::default();
    let mut atoms = Vec::new();
    let mut instances = 0;
    push_charged(&mut stack, (t, false), &mut held)?;
    while let Some((fact, expanded)) = stack.pop() {
        check_controls(opts)?;
        if expanded {
            pending.remove(&fact);
            insert_set_charged(&mut done, fact, &mut held)?;
        } else if done.contains(&fact) || graph.hides_pred(fact[1]) {
            continue;
        } else if graph.position(&fact).is_none() {
            let Some(base) = graph.base() else {
                return Ok(None);
            };
            if fact.iter().any(|&x| Id(x).tag() == Tag::Local) {
                return Ok(None);
            }
            let [s, p, o] = fact.map(Id);
            let Some(key) = recorded_fact_key(
                terms,
                fact,
                base.iter_graph_ids(),
                |graph| {
                    check_controls(opts)?;
                    Ok(base.snap.contains(&[s, p, o, graph])?)
                },
                budget,
            )?
            else {
                return Ok(None);
            };
            insert_set_charged(&mut done, fact, &mut held)?;
            push_charged(&mut atoms, Atom::Fact(key), &mut held)?;
        } else {
            let Some((schema, bindings)) = graph.record(&fact) else {
                return Ok(None);
            };
            if !insert_set_charged(&mut pending, fact, &mut held)? {
                return Ok(None);
            }
            if instances >= opts.max_instances {
                return Err(
                    ExplainBudgetExceeded("recorded proof exceeds instance bound".into()).into(),
                );
            }
            instances += 1;
            push_charged(&mut stack, (fact, true), &mut held)?;
            for parent in crate::tier::records::premises(schema, bindings) {
                push_charged(&mut stack, (parent, false), &mut held)?;
            }
        }
    }
    held.try_grow(atoms.len() * size_of::<Atom>())?;
    Ok(Some(Witness::new(atoms)))
}

/// Explain why the closure holds `triple`: up to `opts.max_trees` derivations from the
/// facts of `input.inputs`, whose top rules differ. Fails with [`ExplainBudgetExceeded`]
/// when the search passes its limits before it reaches a rule instance of the triple, and
/// answers [`Explained::Partial`] when it passes them after.
pub fn explain(
    input: &ExplainInput<'_>,
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Explained> {
    // the memory limit is one of the explanation's limits, answered as the others are
    budget_errors(materialized(input, triple, opts))
}

pub(crate) fn budget_errors<T>(r: anyhow::Result<T>) -> anyhow::Result<T> {
    r.map_err(|e| {
        if e.downcast_ref::<crate::budget::MemoryExceeded>().is_some() {
            ExplainBudgetExceeded(format!("{e:#}")).into()
        } else {
            e
        }
    })
}

fn materialized(
    input: &ExplainInput<'_>,
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Explained> {
    let snap = input.snap.clone();
    let budget = Budget::with_parent(opts.max_memory, opts.memory_parent.clone());
    let mut graphs: Vec<Id> = input.inputs.to_vec();
    graphs.extend(input.inferred);
    let base = Arc::new(Base::new(snap.clone(), &graphs)?);
    let mut g = Graph::with_base_in(base, &budget)?;
    let terms = Terms::new_in_controlled(snap.clone(), &budget, || check_controls(opts))?;
    let mut warnings = WorkingWarnings::new(&budget);
    let parsed = crate::profile_rules(input.profile, input.extras)?;
    let sources = crate::rule_sources(input.profile, input.extras)?;
    if crate::parser::uses_program(&parsed) {
        drop(g);
        drop(terms);
        let source =
            |t: &Terms, w: &mut WorkingWarnings, check: &mut dyn FnMut() -> anyhow::Result<()>| {
                crate::engine::frontend::compile_controlled(&parsed, t, w, false, check)
            };
        // the generalized facts are not part of the dataset's graphs, so a derivation
        // through one is not found, as for Jena rules
        return program_search(
            snap,
            &source,
            &sources,
            input.extras.geo_default_geometry,
            input.inputs,
            input.inferred,
            &[],
            triple,
            opts,
        );
    }
    let compiled =
        engine::compile_info_controlled(&parsed, &terms, &mut warnings, false, &mut || {
            check_controls(opts)
        })?;
    let (rules, infos) = (compiled.rules(), compiled.infos());
    let rs = RuleSet {
        rules,
        infos,
        sources: &sources,
        geo: input
            .extras
            .geo_default_geometry
            .then(|| crate::geo_ids_controlled(&terms, || check_controls(opts)))
            .transpose()?,
        relations: None,
    };
    let mut root = [0u64; 3];
    for (k, t) in triple.iter().enumerate() {
        let id = terms.try_id_for_controlled(t, || check_controls(opts))?;
        if Id(id).tag() == Tag::Local {
            return Ok(Explained::NotFound);
        }
        root[k] = id;
    }
    if !g.contains(&root) {
        return Ok(Explained::NotFound);
    }
    let extra = FxHashSet::default();
    search(
        &snap,
        &mut g,
        &terms,
        &rs,
        input.inputs,
        &extra,
        &budget,
        root,
        opts,
        &[],
    )
}

/// [`explain`] for a rule program with relations (item 839's plan, §12.3 and §13), whose
/// closure was materialized into `inferred`, with `generalized` the derived facts that
/// are no RDF, which the run saved beside it. The relation facts are not written, so they
/// are rebuilt on the graph of the inputs, the inferred graph and the generalized facts,
/// which is the complete closure of triples, with the explanation's budget and
/// cancellation, and the answer does not depend on a kept closure. [`explain`] reaches the
/// same search when a profile is a rule program. `program`'s constants must be terms of
/// the store, since the explanation compiles it again over its own terms.
#[cfg(test)]
pub(crate) fn explain_program(
    snap: Arc<Snapshot>,
    program: &crate::ir::Program,
    inputs: &[Id],
    inferred: Option<Id>,
    generalized: &[[Vec<u8>; 3]],
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Explained> {
    let source =
        |t: &Terms, _: &mut WorkingWarnings, check: &mut dyn FnMut() -> anyhow::Result<()>| {
            let vocab = crate::ir::Vocab::try_of_controlled(t, check)?;
            let p = crate::ir::Program::new(
                program.relations.clone(),
                program.rules.clone(),
                &vocab,
                &t.budget(),
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(crate::engine::frontend::ProgramInfo::bare(p, &t.budget()))
        };
    let sources = vec!["rules".to_string()];
    budget_errors(program_search(
        snap,
        &source,
        &sources,
        false,
        inputs,
        inferred,
        generalized,
        triple,
        opts,
    ))
}

/// What a program explanation compiles over its own terms.
type ExplainSource<'a> = dyn Fn(
        &Terms,
        &mut WorkingWarnings,
        &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<crate::engine::frontend::ProgramInfo>
    + 'a;

/// The lowered rules of every stratum of `program`, in stratum order, with the infos of
/// their IR rules: the names of the IR rules' variables, where the variables and builtins
/// a lowering adds have none. `held` is charged for the rules, their infos and the
/// origins, and the strata's buffers, which `lowered` charges, are given back to it as
/// the rules move out (item 839's plan, §12.3 and §20.2).
pub(crate) fn flat_rules(
    program: &crate::ir::Program,
    lowered: &mut crate::ir::lower::Lowered,
    held: &mut Held,
    lines: &[(usize, usize)],
) -> Result<(Vec<CRule>, Vec<RuleInfo>), BudgetFailure> {
    // the lowered rules of every stratum, with the names of their IR rules' variables;
    // the variables and builtins a lowering adds have none
    // the origins (exact vectors, with the scratch counts that size them), the flat
    // rules and their infos; the strata's own buffers, which `lowered` charges, are freed
    // as the rules move out and their bytes are given back below
    let n: usize = lowered.strata.iter().map(Vec::len).sum();
    let count = lowered.strata.len();
    held.try_grow(
        count * (size_of::<Vec<usize>>() + size_of::<usize>())
            + n * (size_of::<usize>() + size_of::<CRule>() + size_of::<RuleInfo>()),
    )?;
    let origins = program.lowered_origins();
    held.shrink(count * size_of::<usize>());
    let mut rules: Vec<CRule> = Vec::with_capacity(n);
    let mut infos: Vec<RuleInfo> = Vec::with_capacity(n);
    for (stratum, ris) in std::mem::take(&mut lowered.strata)
        .into_iter()
        .zip(&origins)
    {
        for (r, &ri) in stratum.into_iter().zip(ris) {
            let ir = &program.rules[ri];
            // the names of the variables and builtins, charged before they are made
            let names = (0..r.nvars.min(ir.nvars))
                .map(|v| {
                    ir.vars
                        .get(v)
                        .map_or(2 + v.checked_ilog10().unwrap_or(0) as usize, String::len)
                })
                .sum::<usize>()
                + r.builtins
                    .iter()
                    .map(|b| b.kind.rule_name().len())
                    .sum::<usize>();
            held.try_grow(names + (r.nvars + r.builtins.len()) * size_of::<String>())?;
            let vars = (0..r.nvars)
                .map(|v| {
                    if v >= ir.nvars {
                        String::new()
                    } else {
                        ir.vars.get(v).cloned().unwrap_or_else(|| format!("v{v}"))
                    }
                })
                .collect();
            let builtins = r
                .builtins
                .iter()
                .map(|b| b.kind.rule_name().to_string())
                .collect();
            let (line, parsed) = lines.get(ri).copied().unwrap_or((0, 0));
            infos.push(RuleInfo {
                vars,
                builtins,
                line,
                parsed,
            });
            rules.push(r);
        }
    }
    // the strata's buffers, exact in `lower`, are freed
    held.shrink(count * size_of::<Vec<CRule>>() + n * size_of::<CRule>());
    Ok((rules, infos))
}

#[allow(clippy::too_many_arguments)]
fn program_search(
    snap: Arc<Snapshot>,
    source: &ExplainSource<'_>,
    sources: &[String],
    geo: bool,
    inputs: &[Id],
    inferred: Option<Id>,
    generalized: &[[Vec<u8>; 3]],
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Explained> {
    let budget = Budget::with_parent(opts.max_memory, opts.memory_parent.clone());
    let mut graphs: Vec<Id> = inputs.to_vec();
    graphs.extend(inferred);
    let base = Arc::new(Base::new(snap.clone(), &graphs)?);
    let mut g = Graph::with_base_in(base, &budget)?;
    let terms = Terms::new_in_controlled(snap.clone(), &budget, || check_controls(opts))?;
    // the generalized facts, saved as term keys, in this explanation's terms; the credit
    // also holds the metadata of the rules below while the search runs
    let mut held = Held::new(&budget);
    {
        held.try_grow(generalized.len() * size_of::<Triple>())?;
        let id = |k: &[u8]| terms.try_id_for_key_controlled(k, || check_controls(opts));
        let mut facts: Vec<Triple> = Vec::with_capacity(generalized.len());
        for k in generalized {
            facts.push([id(&k[0])?, id(&k[1])?, id(&k[2])?]);
        }
        g.try_add_batch(facts)?;
        held.shrink(generalized.len() * size_of::<Triple>());
    }
    // the program is compiled over this explanation's terms, which hold the local terms
    // its constants need
    let mut warnings = WorkingWarnings::new(&budget);
    let info = source(&terms, &mut warnings, &mut || check_controls(opts))?;
    let program = &info.program;
    let vocab = crate::ir::Vocab::try_of_controlled(&terms, || check_controls(opts))?;
    let part = program
        .relation_part(&vocab, &budget)
        .map_err(|e| match e {
            crate::ir::ProgramError::Memory(m) => anyhow::Error::from(m),
            e => anyhow::anyhow!("{e}"),
        })?;
    let mut lowered = program
        .lower_without_existentials(&budget)
        .map_err(crate::ir::lower::LowerError::into_anyhow)?;
    let (rules, infos) = flat_rules(program, &mut lowered, &mut held, &info.lines)?;
    let mut makes_terms = false;
    if let Some(part) = &part {
        let lp = part
            .lower_without_existentials(&budget)
            .map_err(crate::ir::lower::LowerError::into_anyhow)?;
        makes_terms = lp
            .strata
            .iter()
            .flatten()
            .any(|r| crate::ir::rebuild::makes_terms(r, &terms));
        drop(lp);
        let limits = engine::Limits {
            max_iterations: usize::MAX,
            max_inferred: usize::MAX,
            budget: budget.clone(),
            closures: false,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: crate::ChaseMode::Restricted,
            cancel: opts.cancel.clone(),
            deadline: opts.deadline,
            progress: None,
        };
        if let Err(e) = crate::ir::rebuild::rebuild_relations(&mut g, part, &terms, &limits) {
            if opts.deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(ExplainBudgetExceeded(
                    "the explanation passed its timeout".to_string(),
                )
                .into());
            }
            return Err(e);
        }
    }
    let rs = RuleSet {
        rules: &rules,
        infos: &infos,
        sources,
        geo: geo
            .then(|| crate::geo_ids_controlled(&terms, || check_controls(opts)))
            .transpose()?,
        relations: Some(&program.relations),
    };
    let mut root = [0u64; 3];
    for (k, t) in triple.iter().enumerate() {
        let id = terms.try_id_for_controlled(t, || check_controls(opts))?;
        if Id(id).tag() == Tag::Local {
            return Ok(Explained::NotFound);
        }
        root[k] = id;
    }
    if !g.contains(&root) {
        return Ok(Explained::NotFound);
    }
    let extra = FxHashSet::default();
    let found = search(
        &snap,
        &mut g,
        &terms,
        &rs,
        inputs,
        &extra,
        &budget,
        root,
        opts,
        &[],
    )?;
    if makes_terms && matches!(found, Explained::NotFound) {
        anyhow::bail!(
            "the derivation may pass relation facts that make new terms, which an explanation cannot rebuild"
        );
    }
    Ok(found)
}

/// The search for `root` over `g`, whose leaves are the facts of `inputs` and `extra`.
#[allow(clippy::too_many_arguments)]
fn search(
    snap: &Snapshot,
    g: &mut Graph,
    terms: &Terms,
    rs: &RuleSet<'_>,
    inputs: &[Id],
    extra: &FxHashSet<Triple>,
    budget: &Arc<Budget>,
    root: Triple,
    opts: &ExplainOptions,
    rounds: &[u32],
) -> anyhow::Result<Explained> {
    let (plans, plans_held) = Plans::charged(g, rs.rules, budget, |_| false)?;
    let g: &Graph = g;
    let max_trees = opts.max_trees.clamp(1, MAX_TREES_LIMIT);
    let mut s = Search {
        snap,
        g,
        terms,
        rs,
        inputs,
        extra,
        budget,
        opts,
        rounds: if max_trees == 1 { rounds } else { &[] },
        abort: AtomicBool::new(false),
        facts: Vec::new(),
        index: FxHashMap::default(),
        leaf: Vec::new(),
        by_head: Vec::new(),
        insts: Vec::new(),
        premises: Vec::new(),
        binds: Vec::new(),
        visited: 0,
        depth: Vec::new(),
        via: Vec::new(),
        settlement: Settlement::new(budget),
        held: Held::new(budget),
        steps: Cell::new(0),
        full_schedule: None,
        _full_schedule_allocation: None,
    };
    let (r, _) = s.fact(root).map_err(stop)?;
    debug_assert_eq!(r, 0);
    let mut frontier = if s.leaf[r as usize].is_some() {
        Vec::new()
    } else {
        vec![r]
    };
    let mut found_at: Option<u32> = None;
    let mut level = 0u32;
    // the limit the search passed before it found a tree, when it reached instances of
    // the root: the answer is then a partial tree
    let mut short: Option<String> = None;
    loop {
        // the controls hold at every level, also when the root needs no expansion
        if let Err(e) = s.check_time() {
            match e {
                Stop::Budget(m) if !s.by_head[r as usize].is_empty() => {
                    short = Some(m);
                    break;
                }
                e => return Err(stop(e)),
            }
        }
        s.settle().map_err(stop)?;
        if s.depth[r as usize] != NONE && found_at.is_none() {
            found_at = Some(level);
        }
        // The prefix proves one minimum-depth tree, not completeness under
        // root exclusion. Discover alternatives with the original unpruned BFS:
        // a later independent support can be hidden by an earlier root-dependent
        // witness. Keep all consumed budgets and already proven instances.
        if found_at.is_some()
            && !s.rounds.is_empty()
            && s.leaf[r as usize].is_none()
            && s.tops(Some(max_trees)).map_err(stop)?.0.len() <= max_trees
        {
            let allocation =
                Held::try_new(budget, s.facts.len().saturating_mul(4).saturating_add(64))
                    .map_err(|error| stop(Stop::Error(error.into())))?;
            let mut scheduled = vec![false; s.facts.len()];
            scheduled[r as usize] = true;
            s.full_schedule = Some(scheduled);
            s._full_schedule_allocation = Some(allocation);
            s.rounds = &[];
            frontier = vec![r];
            level = 0;
            continue;
        }
        let enough = match found_at {
            None => false,
            Some(at) => {
                level >= at + EXTRA_LEVELS
                    || s.tops(Some(max_trees)).map_err(stop)?.0.len() > max_trees
            }
        };
        if enough || frontier.is_empty() {
            break;
        }
        if level >= SEARCH_DEPTH {
            if found_at.is_some() {
                break;
            }
            let m =
                format!("the derivation is deeper than the search allows ({SEARCH_DEPTH} levels)");
            if s.by_head[r as usize].is_empty() {
                return Err(ExplainBudgetExceeded(m).into());
            }
            short = Some(m);
            break;
        }
        let mut next = Vec::new();
        let mut stopped = None;
        for f in std::mem::take(&mut frontier) {
            if let Err(e) = s.expand(&plans, f, &mut next) {
                stopped = Some(e);
                break;
            }
        }
        match stopped {
            None => {}
            // the trees found so far stand
            Some(Stop::Budget(_)) if found_at.is_some() => {
                s.settle().map_err(stop)?;
                break;
            }
            Some(Stop::Budget(m)) if !s.by_head[r as usize].is_empty() => {
                s.settle().map_err(stop)?;
                if s.depth[r as usize] != NONE {
                    found_at = Some(level);
                    break;
                }
                short = Some(m);
                break;
            }
            Some(e) => return Err(stop(e)),
        }
        frontier = next;
        level += 1;
    }
    // Expansion is over. Neither proof settlement nor decoding visits a
    // join plan. Return their storage before allocating terms for the tree.
    drop(plans);
    drop(plans_held);
    s.minimum_depths().map_err(stop)?;
    s.check_cancel().map_err(stop)?;
    if found_at.is_none() {
        if let Some(reason) = short {
            let mut b = Builder {
                s: &s,
                memory: Held::new(budget),
                max_depth: opts.max_depth.min(MAX_DEPTH_LIMIT),
                ids: FxHashMap::default(),
                next: 0,
            };
            let tree = b.partial(r, 0, &mut Vec::new())?;
            s.check_cancel().map_err(stop)?;
            b.memory.into_bytes();
            return Ok(Explained::Partial {
                tree: Box::new(tree),
                reason,
            });
        }
        return Ok(Explained::NotFound);
    }
    let (tops, _tops_held) = s.tops(None).map_err(stop)?;
    let mut b = Builder {
        s: &s,
        memory: Held::new(budget),
        max_depth: opts.max_depth.min(MAX_DEPTH_LIMIT),
        ids: FxHashMap::default(),
        next: 0,
    };
    let mut trees = Vec::new();
    if s.leaf[r as usize].is_some() {
        trees.push(b.node(r, 0, None)?);
    }
    for &i in tops.iter().take(max_trees.saturating_sub(trees.len())) {
        // a tree shares repeated facts within itself only, so each reads on its own
        b.ids.clear();
        trees.push(b.node(r, 0, Some(i))?);
    }
    let more = tops.len() + usize::from(s.leaf[r as usize].is_some()) > trees.len();
    s.check_cancel().map_err(stop)?;
    b.memory.into_bytes();
    Ok(Explained::Found { trees, more })
}

/// Fail when an explanation's cancellation flag or deadline has tripped.
pub(crate) fn check_controls(opts: &ExplainOptions) -> anyhow::Result<()> {
    if opts
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Relaxed))
    {
        return Err(anyhow::Error::new(sparkles_core::Error::Cancelled));
    }
    if opts.deadline.is_some_and(|d| Instant::now() >= d) {
        return Err(ExplainBudgetExceeded("the explanation passed its timeout".to_string()).into());
    }
    Ok(())
}

/// The stop function of a session from an explanation's controls.
pub(crate) fn session_stop(
    opts: &ExplainOptions,
) -> Arc<dyn Fn() -> sparkles_core::Result<()> + Send + Sync> {
    let deadline = opts.deadline;
    let cancel = opts.cancel.clone();
    Arc::new(move || {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(sparkles_core::Error::Cancelled);
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(sparkles_core::Error::Timeout);
        }
        Ok(())
    })
}

/// An error of a demand session as an explanation's: a passed limit is
/// [`ExplainBudgetExceeded`].
pub(crate) fn session_error(e: sparkles_core::Error) -> anyhow::Error {
    match e {
        sparkles_core::Error::Timeout => {
            ExplainBudgetExceeded("the explanation passed its timeout".to_string()).into()
        }
        sparkles_core::Error::Component(c) if c.code == crate::query::BUDGET_CODE => {
            ExplainBudgetExceeded(c.message.clone()).into()
        }
        sparkles_core::Error::Cancelled => anyhow::Error::new(sparkles_core::Error::Cancelled),
        e => anyhow::Error::new(e),
    }
}

/// A demand for `t` with its three positions constant.
#[cfg(test)]
pub(crate) fn demand_of(t: &[Term; 3]) -> Demand {
    Demand {
        s: DemandTerm::Const(t[0].clone()),
        p: DemandTerm::Const(t[1].clone()),
        o: DemandTerm::Const(t[2].clone()),
    }
}

/// A demand session over `input`'s view, with the GeoSPARQL default geometries added when
/// the materialization adds them, and with `cached` as [`QueryReasoner::explain_session`]
/// takes it.
pub(crate) fn demand_session(
    input: &DemandInput<'_>,
    opts: &ExplainOptions,
    cached: bool,
) -> anyhow::Result<crate::query::Session> {
    let stop = session_stop(opts);
    stop().map_err(session_error)?;
    let mut session = input
        .reasoner
        .explain_session(
            SessionRequest {
                snap: input.snap.clone(),
                readable: input.readable.clone(),
                stop: session_stop(opts),
                max_memory: opts.max_memory.map(|m| m as u64),
                memory_parent: opts.memory_parent.clone(),
                no_cache: false,
            },
            cached,
        )
        .map_err(session_error)?;
    if session.geo_default() {
        let budget = session.budget().clone();
        let base = session
            .graph_mut()
            .map_err(session_error)?
            .base_arc()
            .ok_or_else(|| anyhow::anyhow!("the session's graph has no base tier"))?;
        let (facts, _held) =
            crate::default_geometries_controlled(&base, session.terms(), &budget, || {
                stop().map_err(session_error)
            })?;
        // Every local ID belongs to the same dictionary as the compiled rules.
        session.add_facts(facts).map_err(session_error)?;
    }
    Ok(session)
}

/// The search for `root` over a demand session's facts.
pub(crate) fn search_session(
    session: &mut crate::query::Session,
    extra: &FxHashSet<Triple>,
    root: Triple,
    opts: &ExplainOptions,
) -> anyhow::Result<Explained> {
    // The full search reconstructs original instances, including alternatives
    // and specialized-away schema premises. Release the checkpoint copy before
    // admitting its plans and settlement arrays.
    session
        .graph_mut()
        .map_err(session_error)?
        .discard_records();
    let p = session.parts().map_err(session_error)?;
    let rs = RuleSet {
        rules: p.rules,
        infos: p.infos,
        sources: p.sources,
        geo: p
            .geo_default
            .then(|| crate::geo_ids_controlled(p.terms, || check_controls(opts)))
            .transpose()?,
        relations: p.relations,
    };
    search(
        p.snap,
        p.graph,
        p.terms,
        &rs,
        p.inputs,
        extra,
        p.budget,
        root,
        opts,
        p.compact_rounds,
    )
}

fn derive_root(
    input: &DemandInput<'_>,
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Option<(crate::query::Session, Triple)>> {
    let mut session = demand_session(input, opts, true)?;
    let root = {
        let terms = session.terms();
        [
            terms.try_id_for_controlled(&triple[0], || check_controls(opts))?,
            terms.try_id_for_controlled(&triple[1], || check_controls(opts))?,
            terms.try_id_for_controlled(&triple[2], || check_controls(opts))?,
        ]
    };
    session
        .derive_ids(&[[Some(root[0]), Some(root[1]), Some(root[2])]])
        .map_err(session_error)?;
    let holds = session
        .graph()
        .map(|g| g.try_contains(&root))
        .transpose()?
        .unwrap_or(false);
    if !holds {
        return Ok(None);
    }
    Ok(Some((session, root)))
}

/// One complete positive support for a demand, in F13 fact keys. A specialized
/// rule may have dropped schema premises, so use the original rule search for
/// those tables. A cut tree or an unsupported dependency gives no witness.
pub fn why_demand(
    input: &DemandInput<'_>,
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Option<sparkles_incremental::prov::Witness>> {
    use sparkles_incremental::prov::{Atom, Witness};
    // QL compiles ontology inclusions into rules with no corresponding
    // premise atom. Neither recorded nor searched proofs can recover the
    // missing input quads from these rules.
    if matches!(input.reasoner.profile(), crate::Profile::OwlQl) {
        check_controls(opts)?;
        return Ok(None);
    }
    budget_errors((|| {
        let Some((mut session, root)) = derive_root(input, triple, opts)? else {
            return Ok(None);
        };
        if !session.positive_support() {
            return Ok(None);
        }
        if session.original_premises()
            && let Some(w) = support(
                session.graph().unwrap(),
                session.terms(),
                root,
                session.budget(),
                opts,
            )?
        {
            return Ok(Some(w));
        }
        let Explained::Found { trees, .. } =
            search_session(&mut session, &FxHashSet::default(), root, opts)?
        else {
            return Ok(None);
        };
        let Some(tree) = trees.first() else {
            return Ok(None);
        };
        let mut held = Held::new(session.budget());
        let mut stack = Vec::new();
        let mut atoms = Vec::new();
        push_charged(&mut stack, tree, &mut held)?;
        while let Some(node) = stack.pop() {
            check_controls(opts)?;
            match node.kind {
                DerivationKind::Asserted => {
                    let Some(base) = session.graph().and_then(Graph::base) else {
                        return Ok(None);
                    };
                    let terms = session.terms();
                    let id = |t| terms.try_id_for_controlled(t, || check_controls(opts));
                    let [s, p, o] = &node.triple;
                    let fact = [id(s)?, id(p)?, id(o)?];
                    let [s, p, o] = fact.map(Id);
                    let Some(key) = recorded_fact_key(
                        terms,
                        fact,
                        base.iter_graph_ids(),
                        |g| {
                            check_controls(opts)?;
                            Ok(base.snap.contains(&[s, p, o, g])?)
                        },
                        session.budget(),
                    )?
                    else {
                        return Ok(None);
                    };
                    push_charged(&mut atoms, Atom::Fact(key), &mut held)?;
                }
                DerivationKind::Ref | DerivationKind::Unexplained => return Ok(None),
                DerivationKind::Derived | DerivationKind::Axiom => {
                    for child in &node.premises {
                        push_charged(&mut stack, child, &mut held)?;
                    }
                }
            }
        }
        held.try_grow(atoms.len() * size_of::<Atom>())?;
        Ok(Some(Witness::new(atoms)))
    })())
}

/// Explain why `triple` is entailed, with F17's demand engine over the caller's view
/// (spec F18 §3.1): the demand program derives what the triple needs, and the search
/// reads the input graphs and the facts derived. Answers [`Explained::NotFound`] when the
/// program does not derive the triple.
pub fn explain_demand(
    input: &DemandInput<'_>,
    triple: &[Term; 3],
    opts: &ExplainOptions,
) -> anyhow::Result<Explained> {
    budget_errors((|| {
        let Some((mut session, root)) = derive_root(input, triple, opts)? else {
            return Ok(Explained::NotFound);
        };
        search_session(&mut session, &FxHashSet::default(), root, opts)
    })())
}

#[cfg(test)]
#[path = "explain_partial_tests.rs"]
mod partial_tests;
