//! Forward rules as a program of the fixed-point operator of F13 §4.3
//! ([`sparkles_core::incr::fixpoint`]), the reasoner's plug-in to the one fixed-point
//! interface that property paths share.
//!
//! [`RuleProgram`] takes forward rules of triple patterns in Jena's syntax, as
//! [`crate::parser`] reads them, and keeps their closure over the triples of the default
//! graph. Its facts are triples. A triple of the store is a fact with the record of an
//! explicit fact, and a derived triple records the rule and the bindings of the instance
//! that first derived it. The operator then maintains the closure from each commit's
//! changes by backward and forward rederivation, and annotates each triple with the
//! witness of its recorded derivation (spec F13 §5).
//!
//! The program keeps its facts in an [`IndexedStore`], which indexes them by predicate, by
//! predicate and subject and by predicate and object, and matches rule bodies against
//! that index, so a rule premise is any fact
//! the operator holds, explicit or derived. Rules with builtins, functors, wildcards,
//! nested rules, more than [`MAX_VARS`] variables or a head variable that the body does
//! not bind are refused. The reasoner's own materialization does not use this program;
//! it is the interface through which its maintenance can move onto F13's operator.

use crate::parser::{Clause, Direction, Node, Rule};
use oxrdf::Term;
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::Id;
use sparkles_core::incr::fixpoint::{self, FactStore, NewStore, Program, Sink};
use sparkles_core::incr::pass::Which;
use sparkles_core::incr::persist::{Reader, Writer};
use sparkles_core::incr::prov::{Ann, Atom, FactKey, Provenance};
use sparkles_core::incr::terms::Terms;
use sparkles_core::store::Snapshot;
use sparkles_core::task::Control;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The most variables a rule of the program binds.
pub const MAX_VARS: usize = 4;

/// The record of an explicit fact.
const EXPLICIT: u32 = u32::MAX;

/// A fact: subject, predicate, object.
pub type Triple = [Id; 3];

/// The instance that derived a fact: the rule's number and its variables' values, or an
/// explicit fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Record {
    pub rule: u32,
    pub vars: [Id; MAX_VARS],
}

impl Record {
    pub const EXPLICIT: Record = Record {
        rule: EXPLICIT,
        vars: [Id::UNDEF; MAX_VARS],
    };

    pub fn is_explicit(&self) -> bool {
        self.rule == EXPLICIT
    }
}

/// A position of a compiled pattern.
#[derive(Clone, Debug)]
enum Pos {
    Var(usize),
    Const(Term),
}

/// A position resolved at a pass.
#[derive(Clone, Copy, Debug)]
enum R {
    Var(usize),
    Id(Id),
    /// a position that matches nothing
    Never,
}

/// A rule's body and head resolved at a pass.
type Resolved = (Vec<[R; 3]>, Vec<[R; 3]>);

#[derive(Clone, Debug)]
struct CRule {
    body: Vec<[Pos; 3]>,
    head: Vec<[Pos; 3]>,
}

/// What a pass of the program reads: the snapshots before and after the changes, the
/// changed triples of the default graph and the task's control.
pub struct RuleCx<'a> {
    pub new: Arc<Snapshot>,
    pub old: Arc<Snapshot>,
    pub added: &'a [Triple],
    pub removed: &'a [Triple],
    pub control: &'a Control,
}

impl RuleCx<'_> {
    fn snap(&self, w: Which) -> &Snapshot {
        match w {
            Which::New => &self.new,
            Which::Old => &self.old,
        }
    }
}

/// Memory reservation tracker attached to an [`IndexedStore`] during a maintained pass.
///
/// Charges all store growth and operator scratch reservations against a shared
/// [`crate::budget::Budget`] so simultaneous allocations (prior sets, staged clones,
/// operator scratch, and output sets) obey one hard byte ceiling, while isolating
/// `max_deletion_held_bytes` strictly to the deletion phase.
#[derive(Debug)]
pub(crate) struct StoreBudgetTracker {
    budget: Arc<crate::budget::Budget>,
    store_held: Mutex<Option<crate::budget::Held>>,
    live_reserved: AtomicU64,
    deletion_live_reserved: AtomicU64,
    peak_deletion_reserved: AtomicU64,
    in_deletion_phase: AtomicBool,
    max_deletion_held_bytes: Option<u64>,
    tripped_held: AtomicBool,
    tripped_held_bytes: AtomicU64,
}

impl Drop for StoreBudgetTracker {
    fn drop(&mut self) {
        let rem = self.live_reserved.swap(0, Ordering::Relaxed);
        if rem > 0 {
            self.budget.release(rem as usize);
        }
    }
}

fn budget_failure_to_core(e: crate::budget::BudgetFailure, requested: u64) -> sparkles_core::Error {
    if let Some(core) = e.core_error() {
        return core;
    }
    let limit = match e {
        crate::budget::BudgetFailure::Local(m) => m.limit as u64,
        crate::budget::BudgetFailure::Parent { .. } => 0,
    };
    sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
        kind: sparkles_core::BudgetKind::Memory,
        limit,
        requested,
    })
}

impl StoreBudgetTracker {
    pub(crate) fn new(
        budget: Arc<crate::budget::Budget>,
        initial_store_held: crate::budget::Held,
        max_deletion_held_bytes: Option<u64>,
        in_deletion_phase: bool,
    ) -> Arc<StoreBudgetTracker> {
        Arc::new(StoreBudgetTracker {
            budget,
            store_held: Mutex::new(Some(initial_store_held)),
            live_reserved: AtomicU64::new(0),
            deletion_live_reserved: AtomicU64::new(0),
            peak_deletion_reserved: AtomicU64::new(0),
            in_deletion_phase: AtomicBool::new(in_deletion_phase),
            max_deletion_held_bytes,
            tripped_held: AtomicBool::new(false),
            tripped_held_bytes: AtomicU64::new(0),
        })
    }

    pub(crate) fn set_deletion_phase(&self, active: bool) {
        self.in_deletion_phase.store(active, Ordering::Relaxed);
    }

    /// Extract the store's [`crate::budget::Held`] charge when detaching the tracker so
    /// the surviving [`IndexedStore`] remains charged in the shared budget for its full
    /// lifetime.
    pub(crate) fn take_store_held(&self) -> Option<crate::budget::Held> {
        self.store_held.lock().take()
    }

    fn admit_store_bytes(&self, bytes: u64) -> sparkles_core::Result<()> {
        let mut guard = self.store_held.lock();
        let Some(held) = guard.as_mut() else {
            return Ok(());
        };
        let want = bytes as usize;
        if want > held.bytes() {
            let delta = want - held.bytes();
            held.try_grow(delta).map_err(|e| {
                budget_failure_to_core(e, self.budget.used().saturating_add(delta) as u64)
            })?;
        }
        Ok(())
    }

    fn update_store_bytes(&self, bytes: u64) -> sparkles_core::Result<()> {
        let mut guard = self.store_held.lock();
        let Some(held) = guard.as_mut() else {
            return Ok(());
        };
        let want = bytes as usize;
        if want > held.bytes() {
            let delta = want - held.bytes();
            held.try_grow(delta).map_err(|e| {
                budget_failure_to_core(e, self.budget.used().saturating_add(delta) as u64)
            })?;
        } else if want < held.bytes() {
            held.shrink(held.bytes() - want);
        }
        Ok(())
    }

    fn reserve(&self, bytes: u64) -> sparkles_core::Result<()> {
        let deleting = self.in_deletion_phase.load(Ordering::Relaxed);
        if deleting {
            let del_live = self
                .deletion_live_reserved
                .fetch_add(bytes, Ordering::Relaxed)
                .saturating_add(bytes);
            self.peak_deletion_reserved
                .fetch_max(del_live, Ordering::Relaxed);
            if let Some(limit) = self.max_deletion_held_bytes
                && del_live > limit
            {
                self.deletion_live_reserved
                    .fetch_sub(bytes, Ordering::Relaxed);
                self.tripped_held.store(true, Ordering::Relaxed);
                self.tripped_held_bytes
                    .fetch_max(del_live, Ordering::Relaxed);
                return Err(sparkles_core::Error::BudgetExceeded(
                    sparkles_core::Budget {
                        kind: sparkles_core::BudgetKind::Memory,
                        limit,
                        requested: del_live,
                    },
                ));
            }
        }
        if let Err(e) = self.budget.try_charge(bytes as usize) {
            if deleting {
                let _ = self.deletion_live_reserved.try_update(
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                    |cur| Some(cur.saturating_sub(bytes)),
                );
            }
            return Err(budget_failure_to_core(
                e,
                self.budget.used().saturating_add(bytes as usize) as u64,
            ));
        }
        self.live_reserved.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }

    fn release(&self, bytes: u64) {
        let mut released = 0u64;
        let _ = self
            .live_reserved
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                let take = cur.min(bytes);
                released = take;
                Some(cur - take)
            });
        if released > 0 {
            self.budget.release(released as usize);
        }
        let _ =
            self.deletion_live_reserved
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(bytes))
                });
    }

    pub(crate) fn peak_deletion_reserved(&self) -> u64 {
        self.peak_deletion_reserved.load(Ordering::Relaxed)
    }

    pub(crate) fn peak_total(&self) -> u64 {
        self.budget.peak() as u64
    }

    pub(crate) fn tripped_held(&self) -> Option<(usize, usize)> {
        if self.tripped_held.load(Ordering::Relaxed) {
            Some((
                self.tripped_held_bytes.load(Ordering::Relaxed) as usize,
                self.max_deletion_held_bytes.unwrap_or(0) as usize,
            ))
        } else {
            None
        }
    }
}

/// Typed limit tripped inside [`RuleRunGuard`].
#[derive(Clone, Debug)]
pub(crate) enum TrippedRuleLimit {
    Inferred(crate::InferredLimitExceeded),
    Iterations { limit: usize },
}

/// Per-pass work-limit and telemetry guard attached to [`RuleProgram`].
#[derive(Debug)]
pub(crate) struct RuleRunGuard {
    pub max_inferred: usize,
    pub max_iterations: usize,
    pub max_deletion_visits: Option<u64>,
    pub live_initialized: bool,
    pub live_derived: FxHashSet<Triple>,
    pub wave_of: FxHashMap<Triple, usize>,
    pub guard_held: crate::budget::Held,
    pub tracker: Option<Arc<StoreBudgetTracker>>,
    pub iterations: usize,
    pub deletion_visits: u64,
    pub checked_facts: u64,
    pub tripped_fallback: Option<crate::contract::FallbackReason>,
    pub tripped_limit: Option<TrippedRuleLimit>,
}

impl RuleRunGuard {
    pub(crate) fn new(
        budget: &Arc<crate::budget::Budget>,
        tracker: Option<Arc<StoreBudgetTracker>>,
        max_inferred: usize,
        max_iterations: usize,
        max_deletion_visits: Option<u64>,
    ) -> Arc<Mutex<RuleRunGuard>> {
        Arc::new(Mutex::new(RuleRunGuard {
            max_inferred,
            max_iterations,
            max_deletion_visits,
            live_initialized: false,
            live_derived: FxHashSet::default(),
            wave_of: FxHashMap::default(),
            guard_held: crate::budget::Held::new(budget),
            tracker,
            iterations: 0,
            deletion_visits: 0,
            checked_facts: 0,
            tripped_fallback: None,
            tripped_limit: None,
        }))
    }

    fn end_deletion_phase(&self) {
        if let Some(t) = &self.tracker {
            t.set_deletion_phase(false);
        }
    }

    fn record_deletion_visit(&mut self, n: u64) -> sparkles_core::Result<()> {
        self.deletion_visits = self.deletion_visits.saturating_add(n);
        if let Some(limit) = self.max_deletion_visits
            && self.deletion_visits > limit
        {
            let reason = crate::contract::FallbackReason::VisitBoundExceeded {
                visited: self.deletion_visits,
                limit,
                estimated: false,
            };
            self.tripped_fallback = Some(reason.clone());
            return Err(sparkles_core::Error::invalid(reason.to_string()));
        }
        Ok(())
    }

    fn charge_guard(&mut self, bytes: usize) -> sparkles_core::Result<()> {
        self.guard_held
            .try_grow(bytes)
            .map_err(|e| budget_failure_to_core(e, bytes as u64))
    }

    fn record_derivation(
        &mut self,
        cx: &RuleCx,
        store: &IndexedStore,
        held: &dyn Fn(&Triple) -> bool,
        premise: &Triple,
        derived: &Triple,
    ) -> sparkles_core::Result<()> {
        if !self.live_initialized {
            let mut err: Option<sparkles_core::Error> = None;
            store.for_each(&mut |f, r| {
                if err.is_some() || r.is_explicit() || !held(f) {
                    return;
                }
                if !f.iter().any(|id| id.tag() == sparkles_core::id::Tag::Local) {
                    match RuleProgram::explicit(cx, Which::New, f) {
                        Ok(true) => return,
                        Ok(false) => {}
                        Err(e) => {
                            err = Some(e);
                            return;
                        }
                    }
                }
                if !self.live_derived.contains(f) {
                    if let Err(e) = self.charge_guard(size_of::<Triple>() + 8) {
                        err = Some(e);
                        return;
                    }
                    self.live_derived.insert(*f);
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            self.live_initialized = true;
        }
        let wave = self.wave_of.get(premise).copied().unwrap_or(0) + 1;
        if !self.wave_of.contains_key(derived) {
            self.charge_guard(size_of::<Triple>() + size_of::<usize>() + 8)?;
            self.wave_of.insert(*derived, wave);
        }
        if wave > self.iterations {
            self.iterations = wave;
        }
        if self.iterations > self.max_iterations {
            self.tripped_limit = Some(TrippedRuleLimit::Iterations {
                limit: self.max_iterations,
            });
            return Err(sparkles_core::Error::invalid(format!(
                "iteration limit ({}) exceeded during rule evaluation",
                self.max_iterations
            )));
        }
        if !self.live_derived.contains(derived) {
            self.charge_guard(size_of::<Triple>() + 8)?;
            self.live_derived.insert(*derived);
        }
        if self.live_derived.len() > self.max_inferred {
            let err = crate::InferredLimitExceeded {
                limit: self.max_inferred,
                context: " (record fixed-point evaluation)".into(),
            };
            let msg = err.to_string();
            self.tripped_limit = Some(TrippedRuleLimit::Inferred(err));
            return Err(sparkles_core::Error::invalid(msg));
        }
        Ok(())
    }
}

/// Forward rules over the default graph's triples, as a fixed-point program.
#[derive(Debug, Default)]
pub struct RuleProgram {
    rules: Vec<CRule>,
    /// the rules' patterns resolved at the current pass
    resolved: Vec<Resolved>,
    /// the rules' constants that the store does not hold, as local ids, which the
    /// facts and their checkpoints share
    terms: Terms,
    /// the ids the rules' constants resolved to at the last pass
    consts: Vec<Id>,
    /// the facts one batched call takes, at least one
    batch: usize,
    /// optional per-pass work limits and telemetry guard (not copied across clones)
    run_guard: Option<Arc<Mutex<RuleRunGuard>>>,
}

impl Clone for RuleProgram {
    fn clone(&self) -> Self {
        RuleProgram {
            rules: self.rules.clone(),
            resolved: self.resolved.clone(),
            terms: self.terms.clone(),
            consts: self.consts.clone(),
            batch: self.batch,
            run_guard: None,
        }
    }
}

/// The facts of a [`RuleProgram`] with their records, indexed by predicate, by predicate
/// and subject and by predicate and object.
#[derive(Debug, Default)]
pub struct IndexedStore {
    facts: FxHashMap<Triple, Record>,
    by_p: FxHashMap<Id, FxHashSet<(Id, Id)>>,
    ps: FxHashMap<(Id, Id), FxHashSet<Id>>,
    po: FxHashMap<(Id, Id), FxHashSet<Id>>,
    /// optional per-pass memory tracker (not copied across clones)
    tracker: Option<Arc<StoreBudgetTracker>>,
}

impl Clone for IndexedStore {
    fn clone(&self) -> Self {
        IndexedStore {
            facts: self.facts.clone(),
            by_p: self.by_p.clone(),
            ps: self.ps.clone(),
            po: self.po.clone(),
            tracker: None,
        }
    }
}

impl IndexedStore {
    pub(crate) fn set_tracker(&mut self, tracker: Option<Arc<StoreBudgetTracker>>) {
        self.tracker = tracker;
    }
    fn index(&mut self, t: &Triple, add: bool) {
        let [s, p, o] = *t;
        if add {
            self.by_p.entry(p).or_default().insert((s, o));
            self.ps.entry((p, s)).or_default().insert(o);
            self.po.entry((p, o)).or_default().insert(s);
        } else {
            if let Some(x) = self.by_p.get_mut(&p) {
                x.remove(&(s, o));
                if x.is_empty() {
                    self.by_p.remove(&p);
                }
            }
            for (m, k, v) in [(&mut self.ps, (p, s), o), (&mut self.po, (p, o), s)] {
                if let Some(x) = m.get_mut(&k) {
                    x.remove(&v);
                    if x.is_empty() {
                        m.remove(&k);
                    }
                }
            }
        }
    }

    /// The facts that match `pat` under `b`, read from the index without a copy.
    fn candidates<'a>(
        &'a self,
        pat: &[R; 3],
        b: &[Id; MAX_VARS],
    ) -> Box<dyn Iterator<Item = Triple> + 'a> {
        if pat.iter().any(|r| matches!(r, R::Never)) {
            return Box::new(std::iter::empty());
        }
        let (s, p, o) = (
            RuleProgram::value(&pat[0], b),
            RuleProgram::value(&pat[1], b),
            RuleProgram::value(&pat[2], b),
        );
        match (s, p, o) {
            (Some(s), Some(p), Some(o)) => Box::new(
                self.ps
                    .get(&(p, s))
                    .is_some_and(|x| x.contains(&o))
                    .then_some([s, p, o])
                    .into_iter(),
            ),
            (Some(s), Some(p), None) => Box::new(
                self.ps
                    .get(&(p, s))
                    .into_iter()
                    .flat_map(move |x| x.iter().map(move |&o| [s, p, o])),
            ),
            (None, Some(p), Some(o)) => Box::new(
                self.po
                    .get(&(p, o))
                    .into_iter()
                    .flat_map(move |x| x.iter().map(move |&s| [s, p, o])),
            ),
            (_, Some(p), _) => Box::new(self.by_p.get(&p).into_iter().flat_map(move |x| {
                x.iter()
                    .filter(move |(xs, xo)| {
                        s.is_none_or(|s| s == *xs) && o.is_none_or(|o| o == *xo)
                    })
                    .map(move |&(xs, xo)| [xs, p, xo])
            })),
            (_, None, _) => Box::new(
                self.by_p
                    .iter()
                    .flat_map(|(&p, x)| x.iter().map(move |&(xs, xo)| [xs, p, xo]))
                    .filter(move |t| s.is_none_or(|s| s == t[0]) && o.is_none_or(|o| o == t[2])),
            ),
        }
    }
}

impl FactStore<Triple, Record> for IndexedStore {
    type Error = sparkles_core::Error;

    fn contains(&self, f: &Triple) -> bool {
        self.facts.contains_key(f)
    }

    fn record(&self, f: &Triple) -> Option<Record> {
        self.facts.get(f).copied()
    }

    fn len(&self) -> usize {
        self.facts.len()
    }

    fn for_each(&self, visit: &mut dyn FnMut(&Triple, &Record)) {
        for (f, r) in &self.facts {
            visit(f, r);
        }
    }

    fn bytes(&self) -> u64 {
        // the key, the record, the map's slot overhead and three index entries
        self.facts.capacity() as u64 * (24 + 40 + 8 + 3 * 24)
    }

    fn insert(&mut self, f: Triple, r: Record) -> sparkles_core::Result<bool> {
        if self.facts.contains_key(&f) {
            return Ok(false);
        }
        if let Some(t) = &self.tracker
            && self.facts.len() >= self.facts.capacity()
        {
            let projected_cap = (self.facts.capacity().max(4)).saturating_mul(2);
            t.admit_store_bytes(projected_cap as u64 * (24 + 40 + 8 + 3 * 24))?;
        }
        self.facts.insert(f, r);
        self.index(&f, true);
        if let Some(t) = &self.tracker {
            t.update_store_bytes(self.bytes())?;
        }
        Ok(true)
    }

    fn set_record(&mut self, f: Triple, r: Record) -> sparkles_core::Result<()> {
        if !self.facts.contains_key(&f)
            && let Some(t) = &self.tracker
            && self.facts.len() >= self.facts.capacity()
        {
            let projected_cap = (self.facts.capacity().max(4)).saturating_mul(2);
            t.admit_store_bytes(projected_cap as u64 * (24 + 40 + 8 + 3 * 24))?;
        }
        if self.facts.insert(f, r).is_none() {
            self.index(&f, true);
        }
        if let Some(t) = &self.tracker {
            t.update_store_bytes(self.bytes())?;
        }
        Ok(())
    }

    fn remove(&mut self, f: &Triple) -> sparkles_core::Result<bool> {
        if self.facts.remove(f).is_none() {
            return Ok(false);
        }
        self.index(f, false);
        if let Some(t) = &self.tracker {
            let _ = t.update_store_bytes(self.bytes());
        }
        Ok(true)
    }

    fn clear(&mut self) -> sparkles_core::Result<()> {
        self.facts.clear();
        self.by_p.clear();
        self.ps.clear();
        self.po.clear();
        if let Some(t) = &self.tracker {
            let _ = t.update_store_bytes(self.bytes());
        }
        Ok(())
    }

    fn reserve(&self, bytes: u64) -> sparkles_core::Result<()> {
        if let Some(t) = &self.tracker {
            t.reserve(bytes)?;
        }
        Ok(())
    }

    fn release(&self, bytes: u64) {
        if let Some(t) = &self.tracker {
            t.release(bytes);
        }
    }
}

/// Why a rule cannot be part of a [`RuleProgram`].
#[derive(Debug, Clone, thiserror::Error)]
#[error("rule {rule}: {reason}")]
pub struct Unsupported {
    pub rule: String,
    pub reason: String,
}

impl RuleProgram {
    /// The program of `rules`, which must be forward rules of triple patterns.
    pub fn new(rules: &[Rule]) -> Result<RuleProgram, Unsupported> {
        let mut out = Vec::new();
        for rule in rules {
            let bad = |reason: &str| Unsupported {
                rule: rule.label(),
                reason: reason.to_string(),
            };
            if rule.direction != Direction::Forward {
                return Err(bad("a backward rule"));
            }
            let mut vars: Vec<String> = Vec::new();
            let mut compile = |clauses: &[Clause],
                               bind: bool|
             -> Result<Vec<[Pos; 3]>, Unsupported> {
                let mut pats = Vec::new();
                for c in clauses {
                    let Clause::Triple(t) = c else {
                        return Err(bad("a builtin or a nested rule"));
                    };
                    let mut pat = Vec::with_capacity(3);
                    for n in [&t.subject, &t.predicate, &t.object] {
                        pat.push(match n {
                            Node::Var(v) => match vars.iter().position(|x| x == v) {
                                Some(i) => Pos::Var(i),
                                None if bind => {
                                    vars.push(v.clone());
                                    Pos::Var(vars.len() - 1)
                                }
                                None => return Err(bad("a head variable the body does not bind")),
                            },
                            Node::Const(t) => Pos::Const(t.clone()),
                            Node::Any => return Err(bad("a wildcard")),
                            Node::Functor(..) => return Err(bad("a functor")),
                        });
                    }
                    let [s, p, o] = <[Pos; 3]>::try_from(pat).expect("three positions");
                    pats.push([s, p, o]);
                }
                Ok(pats)
            };
            let body = compile(&rule.body, true)?;
            let head = compile(&rule.head, false)?;
            if body.is_empty() || head.is_empty() {
                return Err(bad("an empty body or head"));
            }
            if vars.len() > MAX_VARS {
                return Err(bad(&format!("more than {MAX_VARS} variables")));
            }
            out.push(CRule { body, head });
        }
        Ok(RuleProgram {
            rules: out,
            ..Default::default()
        })
    }

    /// Resolve the rules' constants at the pass's new snapshot. Call it before each
    /// build or advance. A constant that the store does not hold gets a local id, in
    /// bodies and heads alike, so that a rule matches the triples that another rule
    /// derives with it. When the store comes to hold such a constant, the program's
    /// facts name the wrong id: `begin` then returns `true`, and the caller builds the
    /// fixed point again instead of advancing it.
    pub fn begin(&mut self, cx: &RuleCx) -> bool {
        self.resolve(&cx.new)
    }

    /// Resolve the rules' constants at `snap`, and whether one of them moved since the
    /// last resolution.
    fn resolve(&mut self, snap: &Snapshot) -> bool {
        let mut consts = Vec::new();
        let mut resolved = Vec::with_capacity(self.rules.len());
        for c in &self.rules {
            let mut side = |pats: &[[Pos; 3]]| -> Vec<[R; 3]> {
                pats.iter()
                    .map(|pat| {
                        let mut out = [R::Never; 3];
                        for (i, p) in pat.iter().enumerate() {
                            out[i] = match p {
                                Pos::Var(v) => R::Var(*v),
                                Pos::Const(t) => {
                                    let id = self.terms.intern(snap, t);
                                    consts.push(id);
                                    R::Id(id)
                                }
                            };
                        }
                        out
                    })
                    .collect()
            };
            let b = side(&c.body);
            let h = side(&c.head);
            resolved.push((b, h));
        }
        self.resolved = resolved;
        let moved = !self.consts.is_empty() && self.consts != consts;
        self.consts = consts;
        moved
    }

    /// The bytes of the fixed point `fp` of a program, with the term table of its local
    /// constants. A checkpoint must use it, or [`Self::decode`]'s counterpart, rather
    /// than a writer over other terms, because the facts name the program's local ids.
    pub fn encode(
        fp: &fixpoint::FixedPoint<RuleProgram>,
        snap: &Snapshot,
    ) -> sparkles_core::Result<Vec<u8>> {
        let mut w = Writer::new(snap, &fp.program.terms);
        fp.save(&mut w)?;
        Ok(w.finish())
    }

    /// Load into `fp` the state that [`Self::encode`] wrote, mapping its terms into the
    /// id space of `snap` and the program's fresh local terms. The constants are
    /// resolved at `snap`, so that the next [`Self::begin`] reports a constant that the
    /// store came to hold after `snap` and the caller builds again.
    pub fn decode(
        fp: &mut fixpoint::FixedPoint<RuleProgram>,
        data: &[u8],
        snap: &Snapshot,
    ) -> sparkles_core::Result<()> {
        let mut terms = Terms::default();
        let mut r = Reader::new(data, snap, &mut terms)?;
        fp.program.terms = terms;
        fp.program.consts.clear();
        fp.program.resolve(snap);
        fp.load(&mut r)
    }

    /// The term of an id of the program's facts at `snap`.
    pub fn term(&self, snap: &Snapshot, id: Id) -> Option<Term> {
        self.terms.term(snap, id)
    }

    /// Bind `t` into `b` by pattern `pat`, or `false` when it does not match.
    fn bind(pat: &[R; 3], t: &Triple, b: &mut [Id; MAX_VARS]) -> bool {
        for (r, &x) in pat.iter().zip(t.iter()) {
            match *r {
                R::Never => return false,
                R::Id(c) if c != x => return false,
                R::Id(_) => {}
                R::Var(v) if b[v].is_undef() => b[v] = x,
                R::Var(v) if b[v] != x => return false,
                R::Var(_) => {}
            }
        }
        true
    }

    fn value(r: &R, b: &[Id; MAX_VARS]) -> Option<Id> {
        match *r {
            R::Id(c) => Some(c),
            R::Var(v) if !b[v].is_undef() => Some(b[v]),
            _ => None,
        }
    }

    fn instance(pat: &[R; 3], b: &[Id; MAX_VARS]) -> Option<Triple> {
        Some([
            Self::value(&pat[0], b)?,
            Self::value(&pat[1], b)?,
            Self::value(&pat[2], b)?,
        ])
    }

    /// Give `emit` every binding that extends `b` to match the patterns `rest` with
    /// held facts, one at a time, until it returns `true`. Returns whether it stopped.
    fn solve(
        store: &IndexedStore,
        pats: &[[R; 3]],
        rest: &mut Vec<usize>,
        b: [Id; MAX_VARS],
        held: &dyn Fn(&Triple) -> bool,
        emit: &mut dyn FnMut(&[Id; MAX_VARS]) -> sparkles_core::Result<bool>,
    ) -> sparkles_core::Result<bool> {
        let Some(&i) = rest.last() else {
            return emit(&b);
        };
        rest.pop();
        for t in store.candidates(&pats[i], &b) {
            if !held(&t) {
                continue;
            }
            let mut nb = b;
            if Self::bind(&pats[i], &t, &mut nb) {
                match Self::solve(store, pats, rest, nb, held, emit) {
                    Ok(false) => {}
                    other => {
                        rest.push(i);
                        return other;
                    }
                }
            }
        }
        rest.push(i);
        Ok(false)
    }

    fn explicit(cx: &RuleCx, w: Which, t: &Triple) -> sparkles_core::Result<bool> {
        cx.snap(w).contains(&[t[0], t[1], t[2], Id::DEFAULT_GRAPH])
    }
}

impl RuleProgram {
    /// Take `n` facts in each batched call of the operator, for tests of batching.
    #[doc(hidden)]
    pub fn set_batch_len(&mut self, n: usize) {
        self.batch = n;
    }

    /// Attach a per-pass work-limit and telemetry guard.
    pub(crate) fn set_run_guard(&mut self, guard: Option<Arc<Mutex<RuleRunGuard>>>) {
        self.run_guard = guard;
    }

    /// Approximate heap bytes owned by this compiled program (rules, resolved patterns,
    /// constant terms, local term table, and resolved constant IDs) that a deep clone
    /// allocates alongside the fact store.
    pub(crate) fn heap_bytes(&self) -> usize {
        let mut bytes = size_of::<RuleProgram>()
            .saturating_add(self.rules.capacity().saturating_mul(size_of::<CRule>()))
            .saturating_add(
                self.resolved
                    .capacity()
                    .saturating_mul(size_of::<Resolved>()),
            )
            .saturating_add(self.consts.capacity().saturating_mul(size_of::<Id>()))
            .saturating_add(usize::try_from(self.terms.bytes()).unwrap_or(usize::MAX));
        for rule in &self.rules {
            bytes = bytes.saturating_add(
                rule.body
                    .capacity()
                    .saturating_add(rule.head.capacity())
                    .saturating_mul(size_of::<[Pos; 3]>()),
            );
            for pat in rule.body.iter().chain(&rule.head) {
                for pos in pat {
                    if let Pos::Const(term) = pos {
                        bytes = bytes.saturating_add(crate::contract::term_approx_bytes(term));
                    }
                }
            }
        }
        for (body, head) in &self.resolved {
            bytes = bytes.saturating_add(
                body.capacity()
                    .saturating_add(head.capacity())
                    .saturating_mul(size_of::<[R; 3]>()),
            );
        }
        bytes
    }

    /// Lower-bound heap estimate for compiling and resolving `rules` into a fresh
    /// [`RuleProgram`], used to admit program memory before allocation.
    pub(crate) fn estimated_rules_bytes(rules: &[Rule]) -> usize {
        let mut bytes = size_of::<RuleProgram>().saturating_add(
            rules
                .len()
                .saturating_mul(size_of::<CRule>().saturating_add(size_of::<Resolved>())),
        );
        for rule in rules {
            for clause in rule.body.iter().chain(&rule.head) {
                if let Clause::Triple(t) = clause {
                    bytes = bytes
                        .saturating_add(size_of::<[Pos; 3]>().saturating_add(size_of::<[R; 3]>()));
                    for node in [&t.subject, &t.predicate, &t.object] {
                        if let Node::Const(term) = node {
                            bytes = bytes
                                .saturating_add(crate::contract::term_approx_bytes(term))
                                .saturating_add(size_of::<Id>());
                        }
                    }
                }
            }
        }
        bytes
    }

    /// The instances of the rules that use `f` as a premise, with their other premises
    /// held, into `out`.
    fn instances_of(
        &self,
        store: &IndexedStore,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
        out: &mut Sink<'_, (Triple, Record), sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        for (ri, (body, head)) in self.resolved.iter().enumerate() {
            for i in 0..body.len() {
                let mut b = [Id::UNDEF; MAX_VARS];
                if !Self::bind(&body[i], f, &mut b) {
                    continue;
                }
                let mut rest: Vec<usize> = (0..body.len()).filter(|&j| j != i).collect();
                // each binding goes into the sink as it is found, so a large fan-out
                // fails while it is produced
                Self::solve(store, body, &mut rest, b, held, &mut |vars| {
                    let rec = Record {
                        rule: ri as u32,
                        vars: *vars,
                    };
                    for h in head {
                        if let Some(t) = Self::instance(h, vars) {
                            out.push((t, rec))?;
                        }
                    }
                    Ok(false)
                })?;
            }
        }
        Ok(())
    }

    /// [`instances_of`](Self::instances_of) enforcing [`RuleRunGuard`] when attached.
    fn instances_of_guarded(
        &self,
        cx: &RuleCx,
        store: &IndexedStore,
        w: Which,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
        out: &mut Sink<'_, (Triple, Record), sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        if self.run_guard.is_none() {
            return self.instances_of(store, f, held, out);
        }
        for (ri, (body, head)) in self.resolved.iter().enumerate() {
            for i in 0..body.len() {
                let mut b = [Id::UNDEF; MAX_VARS];
                if !Self::bind(&body[i], f, &mut b) {
                    continue;
                }
                let mut rest: Vec<usize> = (0..body.len()).filter(|&j| j != i).collect();
                Self::solve(store, body, &mut rest, b, held, &mut |vars| {
                    if let Some(guard) = &self.run_guard
                        && matches!(w, Which::Old)
                    {
                        guard.lock().record_deletion_visit(1)?;
                    }
                    let rec = Record {
                        rule: ri as u32,
                        vars: *vars,
                    };
                    for h in head {
                        if let Some(t) = Self::instance(h, vars) {
                            if let Some(guard) = &self.run_guard
                                && matches!(w, Which::New)
                                && !held(&t)
                                && (t.iter().any(|id| id.tag() == sparkles_core::id::Tag::Local)
                                    || !Self::explicit(cx, Which::New, &t)?)
                            {
                                guard.lock().record_derivation(cx, store, held, f, &t)?;
                            }
                            out.push((t, rec))?;
                        }
                    }
                    Ok(false)
                })?;
            }
        }
        Ok(())
    }

    /// One instance of the rules that derives `f` from held facts, or the explicit
    /// record when the new snapshot holds `f`.
    fn one_step(
        &self,
        cx: &RuleCx,
        store: &IndexedStore,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
    ) -> sparkles_core::Result<Option<Record>> {
        if let Some(guard) = &self.run_guard {
            guard.lock().checked_facts += 1;
        }
        if Self::explicit(cx, Which::New, f)? {
            return Ok(Some(Record::EXPLICIT));
        }
        for (ri, (body, head)) in self.resolved.iter().enumerate() {
            for h in head {
                let mut b = [Id::UNDEF; MAX_VARS];
                if !Self::bind(h, f, &mut b) {
                    continue;
                }
                if let Some(guard) = &self.run_guard {
                    guard.lock().record_deletion_visit(1)?;
                }
                let mut rest: Vec<usize> = (0..body.len()).collect();
                let mut first = None;
                Self::solve(store, body, &mut rest, b, held, &mut |vars| {
                    first = Some(*vars);
                    Ok(true)
                })?;
                if let Some(vars) = first {
                    return Ok(Some(Record {
                        rule: ri as u32,
                        vars,
                    }));
                }
            }
        }
        Ok(None)
    }
}

impl NewStore for RuleProgram {
    fn new_store(&self) -> IndexedStore {
        IndexedStore::default()
    }
}

impl Program for RuleProgram {
    type Fact = Triple;
    type Record = Record;
    type Cx<'c> = RuleCx<'c>;
    type Error = sparkles_core::Error;
    type Store = IndexedStore;

    fn batch_len(&self) -> usize {
        self.batch.max(1)
    }

    fn premises(
        &self,
        _f: &Triple,
        r: &Record,
        out: &mut Sink<'_, Triple, sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        if r.is_explicit() {
            return Ok(());
        }
        let (body, _) = &self.resolved[r.rule as usize];
        for pat in body {
            if let Some(t) = Self::instance(pat, &r.vars) {
                out.push(t)?;
            }
        }
        Ok(())
    }

    fn axioms(
        &mut self,
        cx: &mut RuleCx,
        _store: &IndexedStore,
        out: &mut Sink<'_, (Triple, Record), sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        cx.new.for_each_quad_in(&[Id::DEFAULT_GRAPH.0], |q| {
            out.push(([q[0], q[1], q[2]], Record::EXPLICIT))
        })
    }

    fn consequences(
        &mut self,
        cx: &mut RuleCx,
        store: &IndexedStore,
        w: Which,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
        out: &mut Sink<'_, (Triple, Record), sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        self.instances_of_guarded(cx, store, w, f, held, out)
    }

    fn prove(
        &mut self,
        cx: &mut RuleCx,
        store: &IndexedStore,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
    ) -> sparkles_core::Result<Option<Record>> {
        self.one_step(cx, store, f, held)
    }

    fn broken(
        &mut self,
        cx: &mut RuleCx,
        _store: &IndexedStore,
        recorded: &dyn Fn(&Triple) -> Option<Record>,
        out: &mut Sink<'_, Triple, sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        for t in cx.removed {
            if recorded(t).is_some_and(|r| r.is_explicit()) {
                out.push(*t)?;
            }
        }
        Ok(())
    }

    fn added(
        &mut self,
        cx: &mut RuleCx,
        _store: &IndexedStore,
        _held: &dyn Fn(&Triple) -> bool,
        out: &mut Sink<'_, (Triple, Record), sparkles_core::Error>,
    ) -> sparkles_core::Result<()> {
        if let Some(guard) = &self.run_guard {
            guard.lock().end_deletion_phase();
        }
        for t in cx.added {
            out.push((*t, Record::EXPLICIT))?;
        }
        Ok(())
    }

    fn annotate(
        &mut self,
        cx: &mut RuleCx,
        _store: &IndexedStore,
        mode: Provenance,
        f: &Triple,
        r: &Record,
        premises: &[&Ann],
    ) -> sparkles_core::Result<Ann> {
        if matches!(mode, Provenance::None | Provenance::Count) {
            return Ok(Ann::derivation(mode, Vec::new()));
        }
        if r.is_explicit() {
            let key = |i: Id| self.terms.key(&cx.new, i).unwrap_or_default();
            let k = FactKey::of_keys(&key(f[0]), &key(f[1]), &key(f[2]), None);
            return Ok(Ann::derivation(mode, vec![Atom::Fact(k)]));
        }
        let atoms: Vec<Atom> = premises
            .iter()
            .flat_map(|a| fixpoint::atoms_of(a))
            .collect();
        Ok(Ann::derivation(mode, atoms))
    }

    fn tick(&mut self, cx: &mut RuleCx) -> sparkles_core::Result<()> {
        cx.control.check()
    }

    fn save(&self, w: &mut Writer, f: &Triple, r: &Record) -> sparkles_core::Result<()> {
        for &i in f {
            w.id(i)?;
        }
        w.u64(u64::from(r.rule));
        for &v in &r.vars {
            w.id(v)?;
        }
        Ok(())
    }

    fn load(&self, r: &mut Reader) -> sparkles_core::Result<(Triple, Record)> {
        let t = [r.id()?, r.id()?, r.id()?];
        let rule = u32::try_from(r.u64()?)
            .map_err(|_| sparkles_core::Error::Corrupt("a rule number out of range".into()))?;
        if rule != EXPLICIT && rule as usize >= self.rules.len() {
            return Err(sparkles_core::Error::Corrupt(
                "a fixed point's record names a rule the program does not have".into(),
            ));
        }
        let mut vars = [Id::UNDEF; MAX_VARS];
        for v in &mut vars {
            *v = r.id()?;
        }
        Ok((t, Record { rule, vars }))
    }
}

#[cfg(test)]
mod tests;
