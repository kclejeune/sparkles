//! Incremental maintenance of a materialization with the backward/forward algorithm
//! (Motik, Nenov, Piro, Horrocks: *Incremental Update of Datalog Materialisation: the
//! Backward/Forward Algorithm*, AAAI 2015).
//!
//! The closure of the previous run is a [`Closure`]: the input graphs of a snapshot as
//! its base tier, and every derived fact, the generalized ones included, in memory as its
//! derived tier. An update reads the input graphs of the snapshot it brings the closure
//! to, so the inserted facts are in the base tier from its start and the deleted ones are
//! not. Given the explicit facts deleted and inserted since, an update
//!
//! 1. **deletes** what no longer follows. A deleted explicit fact is a candidate, held
//!    in the derived tier while the search decides whether it still follows. Before a
//!    candidate is deleted, a backward search looks for another proof of it among the
//!    facts not deleted, and keeps it if one exists. Only facts without a proof are
//!    deleted, and the heads of the rule instances that used them become candidates.
//!    DRed (Gupta, Mumick, Subrahmanian 1993) would delete every consequence first and
//!    derive the survivors again; with RDFS that deletes most of the closure for a single
//!    `rdf:type` triple, through `rdfs:Resource` and the class axioms;
//! 2. **inserts** the new explicit facts and runs the rules semi-naively from them, with
//!    the closure that remains as the old facts. The inserted facts are delta rows of the
//!    derived tier, flagged explicit, for the length of the run, and leave it at its
//!    end, since the base tier holds them.
//!
//! The backward search decides provability exactly. It explores the rule instances that
//! derive a fact, depth first, and counts for each instance the body facts not proved
//! yet. Explicit facts and facts proved earlier in the run are proved. When the search
//! finds no proof and has explored every instance it reached, none of the facts it
//! reached has a proof, and they are all remembered as unprovable.

use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_capacity, table_grown};
use crate::closure::{DeletionOps, ReachScratch};
use crate::engine::{self, CHead, CRule, Eval, First, Limits, Mode, Slot, Step, VISIT_BATCH};
use crate::facts::{Base, Memo};
use crate::graph::{Cands, Graph, Triple};
use crate::lookups::{self, Lookups};
use crate::terms::Terms;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::Id;
use sparkles_core::store::Snapshot;
use sparkles_incremental::fixpoint::{Change, FactStore, FixedPoint, Program, Sink};
use sparkles_incremental::pass::Which;
use sparkles_incremental::persist::{Reader, Writer};
use sparkles_incremental::prov::{Ann, Provenance};
use std::marker::PhantomData;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A run that cannot be maintained incrementally and must materialize in full.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Fallback(pub crate::contract::FallbackReason);

/// The rule instances that the deletion of an update may visit for each fact of the
/// closure before the run gives up the update and materializes in full (see [`Bound`]).
pub(crate) const DEFAULT_VISITS_PER_FACT: u64 = 4;
const VISITS_PER_FACT: u64 = DEFAULT_VISITS_PER_FACT;

/// The fewest rule instances that the deletion of an update may visit, so that a small
/// closure is not materialized in full for a deletion of ordinary cost.
const MIN_VISITS: u64 = 1 << 20;

/// The fewest bytes that the deletion of an update may hold beyond what the run held
/// when it started, so that a small closure is not materialized in full for a deletion
/// of ordinary cost (see [`Bound`]).
const MIN_HELD: usize = 64 << 20;

/// The memory bound of a deletion, which a test of this thread can set.
fn held_bound(n: usize) -> usize {
    #[cfg(test)]
    if let Some(m) = tests::HELD_BOUND.with(std::cell::Cell::get) {
        return m;
    }
    n
}

/// The cost of the deletion of one update and its bound, past which the update gives
/// way to a full run.
///
/// The deletion counts the rule instances it visits, in its searches for other proofs
/// and in the steps that find the consequences of deleted facts, and it compares the
/// memory the run holds with what the run held when the deletion started. A full run
/// derives every fact of the closure at least once and holds the closure, so its cost
/// grows at least with the size of the closure. The searches can cost far more. In a
/// clique of a symmetric and transitive property each fact has a derivation through
/// every member, and a search for another proof of a removed edge reaches most of the
/// closure through each of them, keeping a node for every fact it reaches and a record
/// for every instance.
///
/// The deletion may visit [`VISITS_PER_FACT`] instances for each fact of the closure, and
/// at least [`MIN_VISITS`]. The charges of the run may grow by as many bytes beyond their
/// total when the deletion started as the closure's own heap, and by at least
/// [`MIN_HELD`]. That total already holds the closure, the changes, the removed facts
/// held as candidates and, for a pass without witnesses, the plans. A witness pass
/// starts the bound before preparing the old closure and keeps that baseline. Past either bound the
/// update stops with a [`Fallback`], its state is dropped, and the run materializes in
/// full, which gives the same closure.
///
/// The bound is a heuristic on sampled charges. Each search, and each evaluation that
/// finds consequences, compares them once every [`VISIT_BATCH`] instances it matched and
/// once more when it ends, so the charges can pass the bound by what the batches under
/// way charge before the update stops. A deletion that ends within the bound counts the
/// same visits on every run with the same number of threads. When the bound stops it, the
/// parallel work of a round has counted what it reached by then, and the memory it held
/// depends on how it interleaved, so near the bound one run can fall back where another
/// does not.
pub(crate) struct Bound {
    visits: AtomicU64,
    max_visits: u64,
    budget: Arc<Budget>,
    /// what the run held when the deletion started
    base: usize,
    max_held: usize,
    /// the most the deletion held beyond `base` when it compared
    peak_held: AtomicUsize,
}

impl Bound {
    /// The maximum rule-instance visits allowed for a deletion on `c`.
    pub(crate) fn max_visits_for(c: &Closure) -> u64 {
        let facts = c.graph.offset() as u64 + c.graph.live() as u64;
        facts.saturating_mul(VISITS_PER_FACT).max(MIN_VISITS)
    }

    /// The bound for the deletion of an update of `c`, charged to `budget`, as it starts.
    #[allow(dead_code)]
    pub(crate) fn for_closure(c: &Closure, budget: &Arc<Budget>) -> Bound {
        Self::for_closure_carrying(c, budget, 0, 0)
    }

    /// The bound for the deletion of an update of `c`, carrying forward `prior_visits`
    /// and `prior_peak_held` from metered preparation while anchoring the memory baseline
    /// at the current `budget.used()`.
    #[allow(dead_code)]
    pub(crate) fn for_closure_carrying(
        c: &Closure,
        budget: &Arc<Budget>,
        prior_visits: u64,
        prior_peak_held: usize,
    ) -> Bound {
        Self::for_closure_carrying_with(c, budget, prior_visits, prior_peak_held, None, None)
    }

    /// [`for_closure_carrying`](Self::for_closure_carrying) with optional overrides from
    /// [`crate::contract::DerivationLimits`].
    pub(crate) fn for_closure_carrying_with(
        c: &Closure,
        budget: &Arc<Budget>,
        prior_visits: u64,
        prior_peak_held: usize,
        max_visits_override: Option<u64>,
        max_held_override: Option<usize>,
    ) -> Bound {
        let max_visits = max_visits_override.unwrap_or_else(|| Bound::max_visits_for(c));
        let max_held =
            max_held_override.unwrap_or_else(|| held_bound(c.heap_bytes().max(MIN_HELD)));
        let mut b = Bound::new(budget, max_visits, max_held);
        b.visits = AtomicU64::new(prior_visits);
        b.peak_held = AtomicUsize::new(prior_peak_held);
        b
    }

    pub(crate) fn new(budget: &Arc<Budget>, max_visits: u64, max_held: usize) -> Bound {
        Bound {
            visits: AtomicU64::new(0),
            max_visits,
            budget: budget.clone(),
            base: budget.used(),
            max_held,
            peak_held: AtomicUsize::new(0),
        }
    }

    /// The rule instances visited so far.
    pub(crate) fn visits(&self) -> u64 {
        self.visits.load(Ordering::Relaxed)
    }

    /// The effective visit limit of this bound.
    pub(crate) fn max_visits(&self) -> u64 {
        self.max_visits
    }

    /// The most the deletion was seen to hold beyond what the run held at its start.
    pub(crate) fn peak_held(&self) -> usize {
        self.peak_held.load(Ordering::Relaxed)
    }

    /// The effective scratch memory limit of this bound.
    pub(crate) fn max_held(&self) -> usize {
        self.max_held
    }

    /// Count `n` more visits, and give way to a full run when the visits or the memory
    /// held pass the bound.
    pub(crate) fn add(&self, n: u64) -> Result<(), Fallback> {
        let done = self
            .visits
            .fetch_add(n, Ordering::Relaxed)
            .saturating_add(n);
        if done > self.max_visits {
            return Err(Fallback(
                crate::contract::FallbackReason::VisitBoundExceeded {
                    visited: done,
                    limit: self.max_visits,
                    estimated: false,
                },
            ));
        }
        let held = self.budget.used().saturating_sub(self.base);
        self.peak_held.fetch_max(held, Ordering::Relaxed);
        if held > self.max_held {
            return Err(Fallback(
                crate::contract::FallbackReason::MemoryBoundExceeded {
                    held_bytes: held,
                    limit_bytes: self.max_held,
                },
            ));
        }
        Ok(())
    }
}

/// A materialization: the input graphs of a snapshot as the base tier of its graph (see
/// [`crate::facts`]), and the derived facts in memory as its derived tier.
///
/// A fact is explicit when the base tier holds it. The derived tier holds the facts the
/// base tier does not, and a flag marks those of them that count as explicit too: the
/// GeoSPARQL default geometries, and for the length of an update the inserted facts.
/// Whether a fact of the closure is explicit therefore needs no read of the store: it
/// is explicit when the derived tier does not hold it, or holds it flagged.
pub(crate) struct Closure {
    pub graph: Graph,
    pub terms: Terms,
    /// the GeoSPARQL default geometries the closure holds as explicit facts, when they
    /// are known (see [`crate::default_geometry_changes`])
    pub defaults: Option<Defaults>,
    /// the heap of the closure's own buffers, charged to the budget of the graph. The
    /// flags that mark derived facts explicit are the tier's. Returned after the
    /// default-geometry payloads have been destroyed.
    flags_held: Held,
    /// Only predicate-to-body positions. No rows, traces or negative proofs.
    deletion_bodies: Option<BodyIndex>,
}

/// The GeoSPARQL default geometries of a closure: each feature's default geometry, and
/// the id of `geo:hasDefaultGeometry`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Defaults {
    pub pred: u64,
    pub of: FxHashMap<u64, u64>,
    /// Monotonic nominal capacity backing `of`'s live physical bucket allocation.
    /// `HashMap::capacity()` shrinks under `hashbrown` tombstones while the underlying
    /// buckets stay allocated, so `heap_bytes()` charges `phys_cap` until `of` is
    /// replaced or dropped.
    phys_cap: usize,
    #[cfg(test)]
    pub rebuilds: usize,
}

impl Defaults {
    pub fn new(pred: u64, of: FxHashMap<u64, u64>) -> Self {
        let phys_cap = of.capacity();
        Self {
            pred,
            of,
            phys_cap,
            #[cfg(test)]
            rebuilds: 0,
        }
    }

    /// The nominal capacity of `of`'s live physical bucket allocation.
    pub fn phys_cap(&self) -> usize {
        self.phys_cap.max(self.of.capacity())
    }

    /// Replace `of` with a freshly allocated table, resetting `phys_cap` to the new
    /// table's nominal capacity.
    pub fn replace_map(&mut self, of: FxHashMap<u64, u64>) {
        self.phys_cap = of.capacity();
        self.of = of;
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
    }

    /// Record any capacity increase on `of` without shrinking under tombstones.
    pub fn observe_capacity(&mut self) {
        self.phys_cap = self.phys_cap.max(self.of.capacity());
    }

    /// Whether `t` is one of the default geometries.
    pub fn contains(&self, t: &Triple) -> bool {
        t[1] == self.pred && self.of.get(&t[0]) == Some(&t[2])
    }

    pub fn facts(&self) -> impl Iterator<Item = Triple> + '_ {
        self.of.iter().map(|(f, g)| [*f, self.pred, *g])
    }

    /// The heap of the map, based on its live physical bucket allocation.
    pub fn heap_bytes(&self) -> usize {
        table_bytes(self.phys_cap(), size_of::<(u64, u64)>())
    }

    /// Replace ids that moved. The new map is charged before it is built, beside the old
    /// one (which stays charged to the closure until it settles), failing past the limit
    /// when `strict`.
    fn remap(
        &mut self,
        moved: &FxHashMap<u64, u64>,
        budget: &Arc<Budget>,
        strict: bool,
    ) -> Result<(), BudgetFailure> {
        let m = |x: u64| moved.get(&x).copied().unwrap_or(x);
        self.pred = m(self.pred);
        if self
            .of
            .iter()
            .any(|(f, g)| moved.contains_key(f) || moved.contains_key(g))
        {
            let mut held = Held::new(budget);
            let bytes = table_bytes(table_capacity(self.of.len()), size_of::<(u64, u64)>());
            if strict {
                held.try_grow(bytes)?;
            } else {
                held.grow(bytes)?;
            }
            let rebuilt: FxHashMap<u64, u64> =
                self.of.iter().map(|(f, g)| (m(*f), m(*g))).collect();
            self.replace_map(rebuilt);
        }
        Ok(())
    }
}

impl Closure {
    /// The closure of `graph`, whose base tier holds the explicit facts and whose
    /// derived tier holds the derived ones, none of them flagged.
    pub fn new(mut graph: Graph, terms: Terms) -> anyhow::Result<Closure> {
        let flags_held = Held::new(graph.budget());
        if graph.base().is_some() {
            let lookups = Lookups::new(graph.budget(), lookups::DEFAULT_MAX_BYTES);
            match graph.base_mut() {
                // the closure holds the only reference to its tier
                Some(b) => b.set_lookups(lookups),
                // a tier shared with others gets a copy of its own, whose count of the
                // input graphs reads the store and can fail
                None => {
                    let b = graph.base().expect("checked above");
                    let b = Base::new(b.snap.clone(), &b.graph_ids())?;
                    graph.set_base(Arc::new(b.with_lookups(lookups)))?;
                }
            }
        }
        Ok(Closure {
            graph,
            terms,
            flags_held,
            deletion_bodies: None,
            defaults: None,
        })
    }

    /// Copy the live rows of a detached closure for an update that can
    /// roll back. Share the base only until set_inputs installs the new
    /// snapshot. The prior entry retains its own lookup cache.
    pub(crate) fn try_copy_for_update(
        &mut self,
        budget: &Arc<Budget>,
        opts: &crate::ReasonOptions,
    ) -> anyhow::Result<Self> {
        crate::check_run_controls(opts)?;
        let terms = self.terms.try_copy_for_update(budget, opts)?;
        let mut graph = self.graph.try_like(self.graph.live(), budget, true)?;
        let mut stopped = None;
        let rows = (self.graph.offset()..self.graph.len()).take_while(|r| {
            if r.is_multiple_of(32) {
                stopped = crate::check_run_controls(opts).err();
            }
            stopped.is_none()
        });
        graph.try_add_batch(
            rows.filter(|&r| self.graph.alive(r))
                .map(|r| self.graph.triple(r)),
        )?;
        if let Some(err) = stopped {
            return Err(err);
        }
        let mut next = graph.offset();
        for r in self.graph.offset()..self.graph.len() {
            if r.is_multiple_of(32) {
                crate::check_run_controls(opts)?;
            }
            if self.graph.alive(r) {
                if self.flagged(r) {
                    graph.set_flag_with(next, true, true)?;
                }
                next += 1;
            }
        }
        graph.copy_records(&self.graph)?;
        let flags_held = Held::try_new_exact(budget, self.own_bytes())?;
        let defaults = if let Some(old) = &self.defaults {
            let mut of = FxHashMap::with_capacity_and_hasher(old.phys_cap(), Default::default());
            for (i, (&f, &g)) in old.of.iter().enumerate() {
                if i.is_multiple_of(32) {
                    crate::check_run_controls(opts)?;
                }
                of.insert(f, g);
            }
            Some(Defaults::new(old.pred, of))
        } else {
            None
        };
        Ok(Self {
            graph,
            terms,
            defaults,
            flags_held,
            // The original entry keeps its optional cache on rollback.
            deletion_bodies: None,
        })
    }

    /// The heap of the closure: its derived tier, its local terms, the flags, the default
    /// geometries and the remembered lookups. The base tier is the store's.
    pub fn heap_bytes(&self) -> usize {
        self.graph.heap_bytes()
            + self.terms.heap_bytes()
            + self.own_bytes()
            + self.routing_bytes()
            + self.lookups().map_or(0, Lookups::bytes)
    }

    /// The lookups of the base tier the closure remembers.
    pub fn lookups(&self) -> Option<&Lookups> {
        self.graph.base().and_then(Base::lookups)
    }

    /// The remembered lookups, to change between runs, while no run shares the tier.
    pub fn lookups_mut(&mut self) -> Option<&mut Lookups> {
        self.graph.base_mut().and_then(Base::lookups_mut)
    }

    fn routing_bytes(&self) -> usize {
        self.deletion_bodies.as_ref().map_or(0, |b| b._held.bytes())
    }

    pub(crate) fn drop_deletion_index(&mut self) {
        self.deletion_bodies = None;
    }

    fn remember_bodies(&mut self, mut index: BodyIndex) {
        // Keep this optional metadata small relative to the derived
        // tier. Only migrate an index charged to the graph's own budget.
        let bytes = index._held.bytes();
        if bytes == 0
            || bytes > 64 * 1024
            || bytes > self.graph.live() / 4
            || !Arc::ptr_eq(index._held.budget(), self.graph.budget())
        {
            return;
        }
        // Return spare credit now. Retention counts only actual storage.
        index._held = index._held.split(bytes);
        self.deletion_bodies = Some(index);
    }

    fn deletion_index(
        &mut self,
        rules: &[CRule],
        plans: &Plans,
        limits: &Limits,
    ) -> anyhow::Result<BodyIndex> {
        if let Some(index) = self.deletion_bodies.take()
            && Arc::ptr_eq(index._held.budget(), &limits.budget)
            && index.covers(rules, plans, limits)?
        {
            return Ok(index);
        }
        BodyIndex::new(rules, plans, limits)
    }

    fn own_bytes(&self) -> usize {
        self.defaults.as_ref().map_or(0, Defaults::heap_bytes)
    }
}

/// Validated byte plan for migrating a [`Closure`] onto a target [`Budget`].
pub(crate) struct ClosureTransferPlan {
    graph: Arc<Budget>,
    terms: Arc<Budget>,
    flags: Arc<Budget>,
    lookups: Option<Arc<Budget>>,
    graph_bytes: usize,
    routing_bytes: usize,
    term_bytes: usize,
    flag_bytes: usize,
    lookup_bytes: usize,
    pub(crate) total: usize,
}

impl Closure {
    /// Charge the closure to `budget` from now on, or fail when it does not fit.
    #[cfg(test)]
    pub fn set_budget(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        let plan = self.plan_budget_transfer(budget)?;
        let mut prepared = Held::try_new_exact(budget, plan.total)?;
        self.apply_budget_transfer(plan, budget, &mut prepared);
        debug_assert_eq!(prepared.bytes(), 0);
        drop(prepared);
        Ok(())
    }

    /// Validate domain rules and compute the exact bytes required to move this closure
    /// onto `budget`, without mutating any existing credit owner.
    pub(crate) fn plan_budget_transfer(
        &self,
        budget: &Arc<Budget>,
    ) -> Result<ClosureTransferPlan, BudgetFailure> {
        // Validate exclusivity before reserving or mutating any existing owner.
        if self.lookups().is_some() && self.graph.base_is_shared() {
            return Err(BudgetFailure::parent(
                sparkles_budget::ParentRefused::DifferentParent,
            ));
        }
        let graph = self.graph.budget().clone();
        let terms = self.terms.budget();
        let flags = self.flags_held.budget().clone();
        let lookups = self.lookups().map(|l| l.budget().clone());
        let move_bytes = |source: &Arc<Budget>, bytes: usize| -> Result<usize, BudgetFailure> {
            if Arc::ptr_eq(source, budget) {
                return Ok(0);
            }
            if bytes != 0
                && source.parent().is_some()
                && budget.parent().is_some()
                && source.domain() != budget.domain()
            {
                return Err(BudgetFailure::parent(
                    sparkles_budget::ParentRefused::ForeignDomain,
                ));
            }
            Ok(bytes)
        };
        let graph_bytes = move_bytes(&graph, self.graph.heap_bytes())?;
        let routing_bytes = move_bytes(&graph, self.routing_bytes())?;
        let term_bytes = move_bytes(&terms, self.terms.heap_bytes())?;
        let flag_bytes = move_bytes(&flags, self.own_bytes())?;
        let lookup_bytes = match &lookups {
            Some(source) => move_bytes(source, self.lookups().expect("captured lookups").bytes())?,
            None => 0,
        };
        let total = graph_bytes
            .checked_add(routing_bytes)
            .and_then(|n| n.checked_add(term_bytes))
            .and_then(|n| n.checked_add(flag_bytes))
            .and_then(|n| n.checked_add(lookup_bytes))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        Ok(ClosureTransferPlan {
            graph,
            terms,
            flags,
            lookups,
            graph_bytes,
            routing_bytes,
            term_bytes,
            flag_bytes,
            lookup_bytes,
            total,
        })
    }

    /// Commit a validated transfer plan using already-prepared credit on `budget`.
    pub(crate) fn apply_budget_transfer(
        &mut self,
        plan: ClosureTransferPlan,
        budget: &Arc<Budget>,
        prepared: &mut Held,
    ) {
        let old_terms = (!Arc::ptr_eq(&plan.terms, budget)).then(|| {
            self.terms
                .replace_credit(&plan.terms, prepared.split(plan.term_bytes))
        });
        let old_graph = (!Arc::ptr_eq(&plan.graph, budget))
            .then(|| self.graph.replace_credit(prepared.split(plan.graph_bytes)));
        let old_routing = self
            .deletion_bodies
            .as_mut()
            .filter(|_| !Arc::ptr_eq(&plan.graph, budget))
            .map(|b| std::mem::replace(&mut b._held, prepared.split(plan.routing_bytes)));
        let old_flags = (!Arc::ptr_eq(&plan.flags, budget))
            .then(|| std::mem::replace(&mut self.flags_held, prepared.split(plan.flag_bytes)));
        let old_lookups = plan
            .lookups
            .as_ref()
            .filter(|source| !Arc::ptr_eq(source, budget))
            .map(|_| {
                self.lookups_mut()
                    .expect("exclusive prepared lookups")
                    .replace_credit(prepared.split(plan.lookup_bytes))
            });
        // The entire transition is visible before returning any old contribution.
        drop(old_graph);
        drop(old_routing);
        drop(old_flags);
        if let Some((source, bytes, retired_cache)) = old_terms {
            drop(retired_cache);
            source.release(bytes);
        }
        if let Some((source, bytes)) = old_lookups {
            source.release(bytes);
        }
    }

    /// Charge the change of the closure's own buffers (the flags and the default
    /// geometries) since the last call.
    pub fn settle(&mut self) -> Result<(), BudgetFailure> {
        let own = self.own_bytes();
        self.flags_held.set(own)?;
        self.graph.settle()
    }

    /// [`settle`](Self::settle), failing instead of charging past the limit.
    pub fn try_settle(&mut self) -> Result<(), BudgetFailure> {
        let own = self.own_bytes();
        self.flags_held.try_set(own)?;
        self.graph.try_settle()
    }

    /// Infallibly publish `defaults` whose exact heap charge is already held by `held`
    /// on the same budget, swapping `self.flags_held` directly without a release gap.
    pub(crate) fn commit_defaults(&mut self, defaults: Defaults, held: Held) {
        debug_assert_eq!(held.bytes(), defaults.heap_bytes());
        debug_assert!(Arc::ptr_eq(held.budget(), self.flags_held.budget()));
        self.defaults = Some(defaults);
        let old = std::mem::replace(&mut self.flags_held, held);
        drop(old);
    }

    /// Replace the base tier by the input graphs `graphs` of `snap`, a later snapshot of
    /// the same generation, in the order the run resolved them. The new tier starts with
    /// no remembered lookups. Those of the old tier are returned frozen, and they hold
    /// for the old snapshot only. A caller that brings them up to date with the changes
    /// since gives them back with [`put_lookups`](Self::put_lookups), and any other
    /// caller drops them.
    pub fn set_inputs(
        &mut self,
        snap: Arc<Snapshot>,
        graphs: &[Id],
    ) -> anyhow::Result<Option<Lookups>> {
        let base = Base::new(snap, graphs)?;
        let fresh = Lookups::new(self.graph.budget(), lookups::DEFAULT_MAX_BYTES);
        let old = self.graph.swap_base(Arc::new(base.with_lookups(fresh)))?;
        // the lookups move over only when no one else shares the old tier, which holds
        // between runs
        let mut lookups = old
            .and_then(|b| Arc::try_unwrap(b).ok())
            .and_then(|mut b| b.take_lookups());
        if let Some(l) = &mut lookups {
            l.freeze();
        }
        Ok(lookups)
    }

    /// Give the base tier remembered lookups that hold for its snapshot, in place of
    /// those it has.
    pub fn put_lookups(&mut self, lookups: Lookups) {
        if let Some(b) = self.graph.base_mut() {
            b.set_lookups(lookups);
        }
    }

    /// Whether row `row` of the derived tier is flagged explicit.
    #[inline]
    pub fn flagged(&self, row: u32) -> bool {
        self.graph.flagged(row)
    }

    pub fn set_flag(&mut self, row: u32, on: bool) {
        let done = self.set_flag_with(row, on, false);
        debug_assert!(done.is_ok(), "charges that may pass the limit do not fail");
    }

    /// [`set_flag`](Self::set_flag), charging the growth of the flags before it is
    /// allocated, and with `strict` failing when it does not fit.
    pub fn set_flag_with(&mut self, row: u32, on: bool, strict: bool) -> Result<(), BudgetFailure> {
        self.graph.set_flag_with(row, on, strict)
    }

    /// Whether a fact of the closure is explicit: the base tier holds it when the
    /// derived tier does not, and a fact of the derived tier is explicit when it is
    /// flagged. A triple that is not in the closure counts as explicit, so the caller
    /// asks only about facts it read from the closure.
    #[inline]
    pub fn explicit_held(&self, t: &Triple) -> bool {
        self.graph.position(t).is_none_or(|r| self.flagged(r))
    }

    /// The live facts of the derived tier, in row order, with their flags.
    pub fn live(&self) -> impl Iterator<Item = (Triple, bool)> + '_ {
        let g = &self.graph;
        let rows = (g.offset()..g.len()).filter(|&r| g.alive(r));
        rows.map(|r| (g.triple(r), self.flagged(r)))
    }

    /// Replace local ids by store ids (`moved`) in every live row.
    #[cfg(test)]
    pub fn remap(&mut self, moved: &FxHashMap<u64, u64>) -> Result<(), BudgetFailure> {
        self.remap_with(moved, false)
    }

    /// [`remap`](Self::remap), charging the work beside the closure before it is
    /// allocated and failing past the limit. The closure is unusable after an error.
    pub fn try_remap(&mut self, moved: &FxHashMap<u64, u64>) -> Result<(), BudgetFailure> {
        self.remap_with(moved, true)
    }

    fn remap_with(
        &mut self,
        moved: &FxHashMap<u64, u64>,
        strict: bool,
    ) -> Result<(), BudgetFailure> {
        if moved.is_empty() {
            return Ok(());
        }
        let budget = self.graph.budget().clone();
        if let Some(d) = &mut self.defaults {
            d.remap(moved, &budget, strict)?;
        }
        let m = |x: u64| moved.get(&x).copied().unwrap_or(x);
        // the facts that move, in a buffer charged before each growth
        self.graph.remap_records(moved);
        let fact = size_of::<(Triple, bool, u32)>();
        let mut held = Held::new(&budget);
        let mut hit: Vec<(Triple, bool, u32)> = Vec::new();
        for x in self
            .live()
            .filter(|(t, _)| t.iter().any(|x| moved.contains_key(x)))
        {
            if hit.len() == hit.capacity() {
                let cap = hit.capacity();
                let new = (cap * 2).max(4);
                if strict {
                    held.try_grow(new * fact)?;
                } else {
                    held.grow(new * fact)?;
                }
                hit.reserve_exact(new - hit.len());
                held.shrink(cap * fact);
            }
            hit.push((x.0, x.1, self.graph.position(&x.0).expect("live row")));
        }
        for (t, _, _) in &hit {
            if let Some(r) = self.graph.position(t) {
                self.set_flag(r, false);
            }
            self.graph.kill(t)?;
        }
        for (t, flag, src) in hit {
            let n = [m(t[0]), m(t[1]), m(t[2])];
            match self.graph.position(&n) {
                Some(r) => {
                    if flag {
                        self.set_flag_with(r, true, strict)?;
                    }
                }
                None => {
                    if strict {
                        self.graph.try_add_batch([n])?;
                    } else {
                        self.graph.add_batch([n]);
                    }
                    let r = self.graph.len() - 1;
                    self.set_flag_with(r, flag, strict)?;
                    self.graph.move_record(src, r)?;
                }
            }
        }
        Ok(())
    }

    /// Rebuild the derived tier without its dead rows when they are a quarter of it or
    /// more. The new tier is built beside the old one, charged as it grows; with
    /// `strict`, failing past the limit (the closure is unusable then).
    pub fn compact_if_needed(&mut self, strict: bool) -> Result<(), BudgetFailure> {
        let g = &self.graph;
        let rows = (g.len() - g.offset()) as usize;
        if (g.dead_rows() as usize) * 4 < rows {
            return Ok(());
        }
        let budget = g.budget().clone();
        let n = g.live();
        let mut held = Held::new(&budget);
        let list = n * size_of::<(Triple, bool)>() + n.div_ceil(64) * size_of::<u64>();
        if strict {
            held.try_grow(list)?;
        } else {
            held.grow(list)?;
        }
        let live: Vec<(Triple, bool)> = self.live().collect();
        let mut graph = g.try_like(live.len(), &budget, strict)?;
        if strict {
            graph.try_add_batch(live.iter().map(|x| x.0))?;
        } else {
            graph.add_batch(live.iter().map(|x| x.0));
        }
        let first = graph.offset();
        for (r, (_, b)) in live.iter().enumerate() {
            if *b {
                graph.set_flag_with(first + r as u32, true, strict)?;
            }
        }
        graph.copy_records(g)?;
        self.graph = graph;
        drop(live);
        drop(held);
        self.settle()?;
        Ok(())
    }
}

/// What an update changed.
#[derive(Debug, Default)]
pub(crate) struct Update {
    /// facts removed from the closure (an insertion may have derived some of them again)
    pub deleted: Vec<Triple>,
    /// rows from this one on were added
    pub added_from: u32,
    /// facts whose provability was searched for
    pub checked: u64,
    /// rule instances the deletion visited (see [`Bound`])
    pub visited: u64,
    /// effective visit bound used when deletion ran
    pub max_visits: Option<u64>,
    /// the most the deletion was seen to hold beside what the run held when it started
    pub held_beside: usize,
    /// effective scratch memory bound used when deletion ran
    pub max_held: Option<usize>,
    /// semi-naive iterations of the insertion
    pub iterations: usize,
    /// the wall time of the deletion and of the insertion, in microseconds
    pub delete_micros: u64,
    pub insert_micros: u64,
    /// the charge of the update's buffers that remain, `deleted` among them
    pub held: Option<Held>,
}

impl Update {
    /// The facts added to the closure.
    pub fn added<'a>(&self, c: &'a Closure) -> impl Iterator<Item = Triple> + 'a {
        let g = &c.graph;
        (self.added_from..g.len())
            .filter(|&r| g.alive(r))
            .map(|r| g.triple(r))
    }
}

fn cancelled(limits: &Limits) -> bool {
    limits
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Relaxed))
}

/// A call that an update makes before it deletes anything (see [`update`]).
pub(crate) type BeforeDelete<'a> = &'a mut dyn FnMut(&mut Closure, &Bound) -> anyhow::Result<()>;

/// Bring `c` from the closure of the old explicit facts to that of the new ones:
/// `removed` explicit facts are no longer explicit, `inserted` ones are. The base tier of
/// `c` holds the new explicit facts already: the inserted ones and not the removed ones,
/// except for explicit facts the store does not hold, such as default geometries, which
/// the derived tier holds flagged.
///
/// The update is one pass of the fixed-point operator of F13 §4.3 in exact mode, with
/// [`TierProgram`] as its program and the closure's derived tier as its store
/// ([`TierStore`]).
///
/// Returns [`Fallback`] (as the error) when the rules read RDF lists and a list fact is
/// derivation. The closure is unusable after any error.
///
/// `before_delete` is called once the closure holds every fact of the previous closure
/// and the removed explicit facts as candidates, before anything is deleted: the
/// witnesses of [`crate::witness`] read there which facts the removed ones reach.
pub(crate) fn update<'a>(
    c: &mut Closure,
    rules: &'a [CRule],
    limits: &'a Limits,
    inserted: &'a [Triple],
    removed: &'a [Triple],
    before_delete: Option<BeforeDelete<'a>>,
) -> anyhow::Result<Update> {
    update_with(c, rules, limits, inserted, removed, before_delete, None)
}

/// [`update`] of the closure of a lowered program with relations (item 839's plan,
/// §12.2). `rules` are the program's lowered rules, and `rebuild` is its relation part
/// when `c` lacks its relation facts, as a closure read back from the dataset does.
///
/// The relation facts are rebuilt once the removed facts are candidates, over the
/// previous closure and the inserted facts, which the base tier already holds. Every
/// rebuilt fact that depends on a removed fact is then a consequence of it, so the
/// deletion stays exact, and the insertion evaluates from the first rebuilt row, so every
/// rule instance with a relation premise is evaluated and the triples that relation facts
/// support through inserted facts are derived. A part whose rules make terms falls back,
/// since a rebuild would make other blank nodes than the stored ones.
pub(crate) fn update_with<'a>(
    c: &mut Closure,
    rules: &'a [CRule],
    limits: &'a Limits,
    inserted: &'a [Triple],
    removed: &'a [Triple],
    before_delete: Option<BeforeDelete<'a>>,
    rebuild: Option<&'a crate::ir::Program>,
) -> anyhow::Result<Update> {
    update_with_moved(
        c,
        rules,
        limits,
        inserted,
        removed,
        &[],
        false,
        before_delete,
        rebuild,
    )
}

/// Telemetry from an attempted incremental pass that fell back or failed mid-way.
#[derive(Clone, Debug, Default)]
pub(crate) struct AttemptedWork {
    pub checked: u64,
    pub visited: u64,
    pub max_visits: Option<u64>,
    pub held_beside: usize,
    pub max_held: Option<usize>,
    pub delete_micros: u64,
    pub insert_micros: u64,
    pub peak_bytes: u64,
}

/// [`update_with`], also carrying `moved` (triples whose graph membership changed across
/// multiple input graphs without changing the triple union) and `multi_graph` (whether
/// the run reads more than one configured input graph, even if some are now empty).
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_with_moved<'a>(
    c: &mut Closure,
    rules: &'a [CRule],
    limits: &'a Limits,
    inserted: &'a [Triple],
    removed: &'a [Triple],
    moved: &'a [Triple],
    multi_graph: bool,
    before_delete: Option<BeforeDelete<'a>>,
    rebuild: Option<&'a crate::ir::Program>,
) -> anyhow::Result<Update> {
    update_with_bounds(
        c,
        rules,
        limits,
        inserted,
        removed,
        moved,
        multi_graph,
        before_delete,
        rebuild,
        None,
        None,
        None,
    )
}

/// [`update_with_moved`] with optional overrides of the deletion visit and scratch memory
/// bounds from [`crate::contract::DerivationLimits`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_with_bounds<'a>(
    c: &mut Closure,
    rules: &'a [CRule],
    limits: &'a Limits,
    inserted: &'a [Triple],
    removed: &'a [Triple],
    moved: &'a [Triple],
    multi_graph: bool,
    before_delete: Option<BeforeDelete<'a>>,
    rebuild: Option<&'a crate::ir::Program>,
    max_deletion_visits: Option<u64>,
    max_deletion_held_bytes: Option<usize>,
    attempted_out: Option<&mut AttemptedWork>,
) -> anyhow::Result<Update> {
    let budget = &limits.budget;
    let mut cx = TierCx {
        rules,
        limits,
        inserted,
        removed,
        moved,
        multi_graph,
        before_delete,
        rebuild,
        max_deletion_visits,
        max_deletion_held_bytes,
        out: Update::default(),
        started: std::time::Instant::now(),
    };
    let mut attempted_out = attempted_out;
    let changes = {
        let store = TierStore::new(c, budget);
        let mut fp = FixedPoint::with_store(TierProgram::default(), store);
        match fp.advance(&mut cx, None) {
            Ok(ch) => {
                if let Some(work) = attempted_out.as_deref_mut() {
                    work.checked = cx.out.checked;
                    work.visited = cx.out.visited;
                    work.max_visits = cx.out.max_visits;
                    work.held_beside = cx.out.held_beside;
                    work.max_held = cx.out.max_held;
                    work.delete_micros = cx.out.delete_micros;
                    work.insert_micros = cx.out.insert_micros;
                    work.peak_bytes = work.peak_bytes.max(budget.peak() as u64);
                }
                ch
            }
            Err(e) => {
                if let Some(work) = attempted_out.as_deref_mut() {
                    work.checked = cx.out.checked;
                    work.visited = cx.out.visited;
                    work.max_visits = cx.out.max_visits;
                    work.held_beside = cx.out.held_beside;
                    work.max_held = cx.out.max_held;
                    work.delete_micros = if cx.out.delete_micros > 0 {
                        cx.out.delete_micros
                    } else {
                        cx.started.elapsed().as_micros() as u64
                    };
                    work.insert_micros = cx.out.insert_micros;
                    if let Some(d) = &fp.program.del {
                        work.checked = work.checked.max(d.search.checked);
                        if let Some(b) = &d.bound {
                            work.visited = work.visited.max(b.visits());
                            work.max_visits = Some(b.max_visits());
                            work.held_beside = work.held_beside.max(b.peak_held());
                            work.max_held = Some(b.max_held());
                        }
                    }
                    work.peak_bytes = work.peak_bytes.max(budget.peak() as u64);
                }
                return Err(e);
            }
        }
    };
    let mut out = cx.out;
    // the operator released its charge of the changes with the pass, and they stay
    // allocated until the removed facts are copied out of them
    let copy_deleted = (|| -> anyhow::Result<Held> {
        let change_bytes = changes.capacity() * size_of::<Change<Triple>>();
        let mut held = Held::try_new(budget, change_bytes)?;
        // the removed facts stay with the update, charged before their buffer is allocated;
        // a fact over-deleted during operator maintenance and re-derived in saturation stays
        // alive in `c` and is not reported as deleted
        let n = changes
            .iter()
            .filter(|ch| ch.weight < 0 && c.graph.position(&ch.fact).is_none())
            .count();
        held.try_grow(n * size_of::<Triple>())?;
        out.deleted.reserve_exact(n);
        out.deleted.extend(
            changes
                .iter()
                .filter(|ch| ch.weight < 0 && c.graph.position(&ch.fact).is_none())
                .map(|ch| ch.fact),
        );
        drop(changes);
        held.shrink(change_bytes);
        Ok(held)
    })();
    if let Some(work) = attempted_out {
        work.peak_bytes = work.peak_bytes.max(budget.peak() as u64);
    }
    out.held = Some(copy_deleted?);
    Ok(out)
}

/// What one update of a closure reads, and what it reports, as the context of a
/// [`TierProgram`].
pub(crate) struct TierCx<'a> {
    rules: &'a [CRule],
    limits: &'a Limits,
    inserted: &'a [Triple],
    removed: &'a [Triple],
    /// triples that moved between multiple input graphs while staying in the union
    moved: &'a [Triple],
    /// whether the run reads more than one configured input graph
    multi_graph: bool,
    before_delete: Option<BeforeDelete<'a>>,
    /// the relation part of a program whose closure lacks its relation facts (item 839),
    /// which the update rebuilds first
    rebuild: Option<&'a crate::ir::Program>,
    max_deletion_visits: Option<u64>,
    max_deletion_held_bytes: Option<usize>,
    /// what the update reports, filled as its stages end
    out: Update,
    /// when the current stage started
    started: std::time::Instant,
}

/// The derived tier of a closure as the store of the fixed-point operator.
///
/// The facts it holds are the live rows of the derived tier: the derived facts, the
/// removed explicit facts held as candidates, and the flagged rows. The base tier's
/// facts are not held here, and the program reads them in its own evaluation. The
/// operator's reservations are charged to the run's budget through one [`Held`], which
/// returns what it kept unused when the update ends.
pub(crate) struct TierStore<'a> {
    pub c: &'a mut Closure,
    held: Mutex<Held>,
}

impl<'a> TierStore<'a> {
    pub fn new(c: &'a mut Closure, budget: &Arc<Budget>) -> TierStore<'a> {
        TierStore {
            c,
            held: Mutex::new(Held::new(budget)),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        // a panic while the lock was held leaves a count that is still the charge
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl FactStore<Triple, ()> for TierStore<'_> {
    type Error = anyhow::Error;

    fn contains(&self, f: &Triple) -> bool {
        self.c.graph.position(f).is_some()
    }

    fn record(&self, f: &Triple) -> Option<()> {
        self.contains(f).then_some(())
    }

    fn len(&self) -> usize {
        self.c.graph.live()
    }

    fn for_each(&self, visit: &mut dyn FnMut(&Triple, &())) {
        let g = &self.c.graph;
        for r in g.offset()..g.len() {
            if g.alive(r) {
                visit(&g.triple(r), &());
            }
        }
    }

    fn bytes(&self) -> u64 {
        self.c.heap_bytes() as u64
    }

    fn insert(&mut self, f: Triple, _r: ()) -> anyhow::Result<bool> {
        if self.contains(&f) {
            return Ok(false);
        }
        Ok(self.c.graph.try_add_batch([f])? > 0)
    }

    fn set_record(&mut self, _f: Triple, _r: ()) -> anyhow::Result<()> {
        Ok(())
    }

    fn remove(&mut self, f: &Triple) -> anyhow::Result<bool> {
        Ok(self.c.graph.kill(f)?)
    }

    fn clear(&mut self) -> anyhow::Result<()> {
        let mut live = Held::try_new(self.c.graph.budget(), self.len() * size_of::<Triple>())?;
        let mut all = Vec::with_capacity(self.len());
        self.for_each(&mut |t, _| all.push(*t));
        for t in &all {
            self.c.graph.kill(t)?;
        }
        drop(all);
        live.shrink(live.bytes());
        Ok(())
    }

    fn reserve(&self, bytes: u64) -> anyhow::Result<()> {
        let n = usize::try_from(bytes).map_err(|_| anyhow::anyhow!("a reservation past usize"))?;
        Ok(self.held().try_grow(n)?)
    }

    fn release(&self, bytes: u64) {
        let mut h = self.held();
        let n = usize::try_from(bytes).unwrap_or(usize::MAX).min(h.bytes());
        h.shrink(n);
    }
}

/// The reasoner's rules over a closure as a program of the fixed-point operator in exact
/// mode: the backward/forward algorithm of the module's documentation, with the
/// operator running its rounds.
///
/// [`Program::prepare`] flags the inserted facts the derived tier holds, moves the
/// removed explicit facts into the derived tier as candidates, and calls the witness
/// hook. The first frontier is the removed explicit facts. [`Program::prove_batch`] is
/// one round of [`Search::prove`], in parallel through [`prove_all`], under the bound of
/// [`Bound`], [`Program::consequences_batch`] at the old snapshot is [`consequences`] of
/// the dead facts, and a removal kills the row. [`Program::saturate`] appends the inserted
/// facts that no row holds as flagged rows, runs the rules semi-naively from them, and
/// drops the inserted facts the base tier holds from the derived tier, and
/// [`Program::saturated`] lists the live rows it added.
///
/// The operator's changes are those of the derived tier's live rows, as the update
/// reported them before: a removed fact that no longer follows is a removal, and a row
/// that the insertion added and that is live at its end is an addition. A derived fact
/// that becomes explicit leaves the derived tier for the base tier without a change.
#[derive(Default)]
pub(crate) struct TierProgram<'a> {
    /// the deletion's state, made by `prepare` when facts were removed and dropped when
    /// the pass ends
    del: Option<Deletion>,
    /// Records whose heads survived exact reproof. They must no longer
    /// be used to skip a broken premise on the next deletion.
    invalidated: Vec<u32>,
    /// the first row the insertion added
    start: u32,
    /// the first row of the rebuilt relation facts, from which the insertion evaluates,
    /// and the triples the rebuild derived, which the insertion's limit of inferred
    /// triples counts
    rebuilt: Option<(u32, usize)>,
    /// whether the rules read RDF lists
    lists: bool,
    /// whether the deletion removed an RDF list fact
    list_deleted: bool,
    /// indexed explicit RDF list triples removed by this update, for O(1) membership
    /// checks in `consequences_batch`
    removed_lists: FxHashSet<Triple>,
    /// budget charge for `removed_lists`
    removed_lists_held: Option<Held>,
    /// explicit RDF lists whose members changed in this update (F16 §7.3)
    changed_lists: Option<ChangedLists>,
    /// live derived facts produced by list-reading rules over old list members before a
    /// list change, added to the first deletion frontier
    list_frontier: Vec<Triple>,
    /// budget charge for `list_frontier`
    list_frontier_held: Option<Held>,
    /// facts deleted during Phase 1 whose proof search encountered an unproved live fact
    /// of an operator-governed predicate, checked for 1-step revival after saturation
    overdeleted_touching_op: Vec<Triple>,
    /// budget charge for `overdeleted_touching_op` and `invalidated`
    overdeleted_held: Option<Held>,
    _store: PhantomData<TierStore<'a>>,
}

/// What the deletion of one update keeps across its rounds.
struct Deletion {
    plans: Plans,
    bodies: BodyIndex,
    /// the plans' charge
    _plans_held: Held,
    /// operator-maintained transitive and equivalence relations for this deletion
    ops: Option<DeletionOps>,
    /// Starts with witness preparation, or in the first round without witnesses.
    bound: Option<Bound>,
    /// visits counted during metered preparation (list tracking and operator detection),
    /// carried forward into `bound` when the proof phase starts
    prep_visits: u64,
    /// peak memory held above the preparation baseline during metered preparation
    prep_peak_held: usize,
    search: Search,
    abort: AtomicBool,
}

/// Explicit RDF list heads whose member sequences changed between the old and new
/// snapshots, with their old and new member lists and indexed removed list triples
/// (F16 §7.3).
struct ChangedLists {
    heads: Vec<u64>,
    old_members: FxHashMap<u64, Option<Arc<[u64]>>>,
    old_held: Held,
    new_members: FxHashMap<u64, Option<Arc<[u64]>>>,
    _new_held: Held,
    removed_lists: FxHashSet<Triple>,
    removed_lists_held: Held,
}

impl ChangedLists {
    /// Drop `old_members` and release its budget charge once `eval_list_rules_old`
    /// has built the deletion frontier.
    fn drop_old(&mut self) {
        self.old_members = FxHashMap::default();
        let n = self.old_held.bytes();
        self.old_held.shrink(n);
    }
}

impl TierProgram<'_> {
    fn deletion(&mut self) -> anyhow::Result<&mut Deletion> {
        self.del
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("a deletion round of an update that removed nothing"))
    }
}

impl<'a> Program for TierProgram<'a> {
    type Fact = Triple;
    type Record = ();
    type Cx<'c> = TierCx<'c>;
    type Error = anyhow::Error;
    type Store = TierStore<'a>;

    const EXACT: bool = true;

    fn batch_len(&self) -> usize {
        // a round is one batch: its searches are independent and run in parallel
        usize::MAX
    }

    fn premises(
        &self,
        _f: &Triple,
        _r: &(),
        _out: &mut Sink<'_, Triple, anyhow::Error>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn axioms(
        &mut self,
        _cx: &mut TierCx<'_>,
        _store: &TierStore<'a>,
        _out: &mut Sink<'_, (Triple, ()), anyhow::Error>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("a closure is built by a full run, not by the fixed-point operator")
    }

    fn consequences(
        &mut self,
        cx: &mut TierCx<'_>,
        store: &TierStore<'a>,
        w: Which,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
        out: &mut Sink<'_, (Triple, ()), anyhow::Error>,
    ) -> anyhow::Result<()> {
        self.consequences_batch(cx, store, w, std::slice::from_ref(f), held, out)
    }

    fn consequences_batch(
        &mut self,
        cx: &mut TierCx<'_>,
        store: &TierStore<'a>,
        w: Which,
        facts: &[Triple],
        _held: &dyn Fn(&Triple) -> bool,
        out: &mut Sink<'_, (Triple, ()), anyhow::Error>,
    ) -> anyhow::Result<()> {
        if !matches!(w, Which::Old) {
            anyhow::bail!("an update inserts through its own saturation");
        }
        let c: &Closure = store.c;
        let (first, rest) = (c.terms.rdf_first, c.terms.rdf_rest);
        let is_list = |t: &Triple| t[1] == first || t[1] == rest;
        if self.lists {
            for (i, t) in facts.iter().enumerate() {
                if i.is_multiple_of(32) {
                    check_dispatch(cx.limits)?;
                }
                if is_list(t) {
                    #[cfg(test)]
                    c.graph.list_probe.record_removed_list_check();
                    if !self.removed_lists.contains(t) {
                        self.list_deleted = true;
                        break;
                    }
                }
            }
        }
        let d = self.deletion()?;
        let Some(bound) = d.bound.as_ref() else {
            anyhow::bail!("the consequences of facts that no round decided");
        };
        // A derived premise can still be live while its last support is
        // being retracted. In particular, a cycle through an unrecorded
        // operator proof need not reach this head a second time. Only
        // explicit survivors and axioms can bypass the backward search.
        let broken = |t: &Triple| -> anyhow::Result<bool> {
            let Some((schema, bindings)) = c.graph.record(t) else {
                return Ok(true);
            };
            for u in crate::tier::records::premises(schema, bindings) {
                if !c.explicit_held(&u) || !c.graph.try_contains(&u)? {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        consequences_into(
            c,
            cx.rules,
            &d.plans,
            &d.bodies,
            facts,
            cx.limits,
            Some(bound),
            &mut |t| {
                if broken(&t)? {
                    out.push((t, ()))
                } else {
                    Ok(())
                }
            },
        )?;
        if let Some(ops) = d.ops.as_mut() {
            let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
            ops.consequences(
                facts,
                &c.graph,
                &c.terms,
                &cx.limits.budget,
                cx.limits.cancel.as_deref(),
                &mut visit,
                &mut |t| out.push((t, ())),
            )?;
        }
        Ok(())
    }

    fn prove(
        &mut self,
        cx: &mut TierCx<'_>,
        store: &TierStore<'a>,
        f: &Triple,
        held: &dyn Fn(&Triple) -> bool,
    ) -> anyhow::Result<Option<()>> {
        let mut v = Vec::with_capacity(1);
        self.prove_batch(cx, store, std::slice::from_ref(f), held, &mut v)?;
        Ok(v.pop().flatten())
    }

    fn prove_batch(
        &mut self,
        cx: &mut TierCx<'_>,
        store: &TierStore<'a>,
        facts: &[Triple],
        _held: &dyn Fn(&Triple) -> bool,
        out: &mut Vec<Option<()>>,
    ) -> anyhow::Result<()> {
        let c: &Closure = store.c;
        #[cfg(test)]
        let _probe_guard = c
            .graph
            .list_probe
            .enter_phase(crate::graph::ListProbePhase::Proof);
        let limits = cx.limits;
        let budget = &limits.budget;
        let explicit_lists = self.lists;
        let list_override = self.changed_lists.as_ref().map(|cl| &cl.new_members);
        let (first, rest) = (c.terms.rdf_first, c.terms.rdf_rest);
        let is_list = |t: &Triple| t[1] == first || t[1] == rest;
        let Some(Deletion {
            plans,
            ops,
            bound,
            prep_visits,
            prep_peak_held,
            search,
            abort,
            ..
        }) = self.del.as_mut()
        else {
            anyhow::bail!("a deletion round of an update that removed nothing");
        };
        let overdeleted = &mut self.overdeleted_touching_op;
        let overdeleted_held = self
            .overdeleted_held
            .get_or_insert_with(|| Held::new(budget));
        // after the plans and the first frontier, as the deletion starts
        let bound = &*bound.get_or_insert_with(|| {
            Bound::for_closure_carrying_with(
                c,
                budget,
                *prep_visits,
                *prep_peak_held,
                cx.max_deletion_visits,
                cx.max_deletion_held_bytes,
            )
        });
        // Resolve the explicit-edge traversal modes for any operator
        // predicates in this round before parallel search starts.
        if let Some(ops) = ops.as_mut() {
            let mut preds_held = Held::new(budget);
            let mut preds: Vec<u64> = Vec::new();
            for t in facts {
                if !preds.contains(&t[1]) && ops.is_governed(t[1], &c.graph)? {
                    push_charged(&mut preds, t[1], &mut preds_held)?;
                }
            }
            let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
            for q in preds {
                ops.ensure_pred(q, &c.graph, budget, limits.cancel.as_deref(), &mut visit)?;
            }
            drop(preds_held);
        }
        let out_start = out.len();
        let ops_ref = ops.as_ref();
        if rayon::current_num_threads() > 1 && facts.len() >= PAR_SEARCH {
            // the searches of a round are independent: see `prove_all`
            prove_all(
                c,
                cx.rules,
                plans,
                ops_ref,
                explicit_lists,
                list_override,
                abort,
                limits,
                bound,
                search,
                facts,
                out,
            )?;
        } else {
            let scx = Cx {
                c,
                rules: cx.rules,
                plans,
                ops: ops_ref,
                explicit_lists,
                list_override,
                abort,
                cancel: limits.cancel.as_deref(),
                budget,
                bound,
                known: None,
            };
            for &t in facts {
                let proved = search.prove(&scx, t);
                if let Some(e) = search.err.take() {
                    return Err(e);
                }
                out.push(proved.then_some(()));
            }
            // the round's blocks are not kept until the next round
            search.memo = Memo::default();
        }
        for (&t, v) in facts.iter().zip(&out[out_start..]) {
            if v.is_some()
                && c.graph.tier().records.is_some()
                && let Some(row) = c.graph.position(&t)
            {
                push_charged(&mut self.invalidated, row, overdeleted_held)?;
                bound.add(0)?;
            }
            if v.is_none() && search.unprovable_touched_op.contains(&t) {
                push_charged(overdeleted, t, overdeleted_held)?;
                bound.add(0)?;
            }
            if explicit_lists && v.is_some() && is_list(&t) && !c.explicit_held(&t) {
                return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                    detail: "the rules read RDF lists that are derived".into(),
                })
                .into());
            }
        }
        Ok(())
    }

    fn broken(
        &mut self,
        _cx: &mut TierCx<'_>,
        _store: &TierStore<'a>,
        _recorded: &dyn Fn(&Triple) -> Option<()>,
        _out: &mut Sink<'_, Triple, anyhow::Error>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn added(
        &mut self,
        _cx: &mut TierCx<'_>,
        _store: &TierStore<'a>,
        _held: &dyn Fn(&Triple) -> bool,
        _out: &mut Sink<'_, (Triple, ()), anyhow::Error>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn prepare(&mut self, cx: &mut TierCx<'_>, store: &mut TierStore<'a>) -> anyhow::Result<()> {
        let c = &mut *store.c;
        let (rules, budget) = (cx.rules, &cx.limits.budget);
        self.lists = rules.iter().any(engine::reads_lists);
        let (first, rest) = (c.terms.rdf_first, c.terms.rdf_rest);
        let is_list = |t: &Triple| t[1] == first || t[1] == rest;
        if self.lists {
            let g = &c.graph;
            for p in [first, rest] {
                let rows = g.cands(None, Some(p), None, 0, g.len());
                if rows
                    .iter()
                    .any(|r| g.alive(r) && g.triple(r)[1] == p && !c.flagged(r))
                {
                    return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                        detail: "the rules read RDF lists that are derived".into(),
                    })
                    .into());
                }
            }
        }
        // the closure, the run's changes and the maintenance state are charged to the run
        // before they are used, also when nothing is inserted
        budget.check()?;
        // the inserted facts the derived tier holds are explicit from the start, as the
        // base tier's copies of them are
        for t in cx.inserted {
            if let Some(r) = c.graph.position(t) {
                c.set_flag_with(r, true, true)?;
            }
        }
        // ---- deletion
        cx.started = std::time::Instant::now();
        // the removed facts that were in the base tier: they join the derived tier as
        // candidates, and stay there when they still follow
        let back_held = Held::try_new(budget, std::mem::size_of_val(cx.removed))?;
        let mut back: Vec<Triple> = Vec::with_capacity(cx.removed.len());
        for t in cx.removed {
            match c.graph.position(t) {
                Some(r) => c.set_flag(r, false),
                None => back.push(*t),
            }
        }
        c.graph.try_add_batch(back)?;
        drop(back_held);
        if let Some(part) = cx.rebuild {
            let lowered = part
                .lower_without_existentials(budget)
                .map_err(crate::ir::lower::LowerError::into_anyhow)?;
            if lowered
                .strata
                .iter()
                .flatten()
                .any(|r| crate::ir::rebuild::makes_terms(r, &c.terms))
            {
                return Err(
                    Fallback(crate::contract::FallbackReason::RelationRebuildBlocked {
                        detail: "the relation facts make new terms and are not kept".into(),
                    })
                    .into(),
                );
            }
            drop(lowered);
            let lo = c.graph.len();
            crate::ir::rebuild::rebuild_relations(&mut c.graph, part, &c.terms, cx.limits)?;
            // the triples the rebuild derived, which the insertion's limit counts; its
            // relation rows have their bound in the rebuild's own run
            self.rebuilt = Some((lo, c.graph.inferred_since(lo)));
        }
        let mut prep_bound = None;
        if let Some(f) = cx.before_delete.as_mut() {
            let b = Bound::for_closure_carrying_with(
                c,
                budget,
                0,
                0,
                cx.max_deletion_visits,
                cx.max_deletion_held_bytes,
            );
            let prepared = f(c, &b);
            // A refusal here precedes creation of Deletion. Preserve the work even
            // for a moved quad that never enters the proof frontier.
            cx.out.visited = b.visits();
            cx.out.held_beside = b.peak_held();
            if !cx.removed.is_empty() || !cx.moved.is_empty() {
                cx.out.max_visits = Some(b.max_visits());
                cx.out.max_held = Some(b.max_held());
            }
            prepared?;
            prep_bound = Some(b);
        }
        // Per-list tracking (F16 §7.3): when explicit RDF list triples changed, find every
        // list head whose member sequence changed and seed the first deletion frontier
        // with the live derived heads that list-reading rules produced over the old lists.
        if self.lists {
            check_list_moves(c, cx.moved, cx.limits)?;
        }
        if self.lists
            && (any_checked(cx.inserted, cx.limits, is_list)?
                || any_checked(cx.removed, cx.limits, is_list)?)
        {
            #[cfg(test)]
            let _probe_guard = c
                .graph
                .list_probe
                .enter_phase(crate::graph::ListProbePhase::Prepare);
            let b = prep_bound.get_or_insert_with(|| {
                Bound::for_closure_carrying_with(
                    c,
                    budget,
                    0,
                    0,
                    cx.max_deletion_visits,
                    cx.max_deletion_held_bytes,
                )
            });
            let mut changed =
                changed_lists(c, cx.inserted, cx.removed, cx.multi_graph, cx.limits, b)?;
            if !changed.removed_lists.is_empty() {
                self.removed_lists = std::mem::take(&mut changed.removed_lists);
                let mut held = Held::new(budget);
                std::mem::swap(&mut held, &mut changed.removed_lists_held);
                self.removed_lists_held = Some(held);
            }
            if !changed.heads.is_empty() {
                let (frontier, frontier_held) =
                    eval_list_rules_old(c, rules, &changed, cx.limits, b)?;
                self.list_frontier = frontier;
                self.list_frontier_held = Some(frontier_held);
            }
            changed.drop_old();
            if !changed.new_members.is_empty() {
                self.changed_lists = Some(changed);
            }
        }
        if !cx.removed.is_empty() || !self.list_frontier.is_empty() {
            let ops = if cx.limits.closures {
                let b = prep_bound.get_or_insert_with(|| {
                    Bound::for_closure_carrying_with(
                        c,
                        budget,
                        0,
                        0,
                        cx.max_deletion_visits,
                        cx.max_deletion_held_bytes,
                    )
                });
                let mut visit = |n: u64| b.add(n).map_err(anyhow::Error::from);
                DeletionOps::detect(
                    rules,
                    &c.graph,
                    &c.terms,
                    budget,
                    cx.limits.cancel.as_deref(),
                    &mut visit,
                )?
            } else {
                None
            };
            let (plans, plans_held) = Plans::charged(&mut c.graph, rules, budget, |ri| {
                ops.as_ref().is_some_and(|o| o.replaces(ri))
            })?;
            // F16 §7.3 cost estimate against item 798's visit bound (replaces
            // LARGE_DELETION): estimate non-operator join visits from removed predicates
            // and closure fan-out before running backward searches, while `plans_held`
            // remains charged for the live `Plans` allocation.
            if !cx.removed.is_empty() {
                let max_visits = cx
                    .max_deletion_visits
                    .unwrap_or_else(|| Bound::max_visits_for(c));
                let est = estimate_deletion_visits(c, rules, &plans, cx.removed, cx.limits)?;
                if est > max_visits {
                    return Err(
                        Fallback(crate::contract::FallbackReason::VisitBoundExceeded {
                            visited: est,
                            limit: max_visits,
                            estimated: true,
                        })
                        .into(),
                    );
                }
            }
            let (prep_visits, prep_peak_held) = prep_bound
                .as_ref()
                .map_or((0, 0), |b| (b.visits(), b.peak_held()));
            self.del = Some(Deletion {
                bodies: c.deletion_index(rules, &plans, cx.limits)?,
                plans,
                _plans_held: plans_held,
                ops,
                bound: if cx.before_delete.is_some() {
                    prep_bound
                } else {
                    None
                },
                prep_visits,
                prep_peak_held,
                search: Search::new(budget),
                abort: AtomicBool::new(false),
            });
        }
        Ok(())
    }

    fn frontier(
        &mut self,
        cx: &mut TierCx<'_>,
        _store: &TierStore<'a>,
        out: &mut Sink<'_, Triple, anyhow::Error>,
    ) -> anyhow::Result<()> {
        for t in cx.removed {
            out.push(*t)?;
        }
        for t in &self.list_frontier {
            out.push(*t)?;
        }
        Ok(())
    }

    fn saturate(&mut self, cx: &mut TierCx<'_>, store: &mut TierStore<'a>) -> anyhow::Result<bool> {
        let c = &mut *store.c;
        let limits = cx.limits;
        let (rules, budget) = (cx.rules, &limits.budget);
        let mut dirty_preds: Option<(FxHashSet<u64>, Held)> = None;
        let mut saved_plans: Option<(Plans, Held)> = None;
        if let Some(d) = self.del.as_ref()
            && c.graph.tier().records.is_some()
        {
            let held = self
                .overdeleted_held
                .get_or_insert_with(|| Held::new(budget));
            repair_records(
                c,
                std::mem::take(&mut self.invalidated),
                held,
                rules,
                d,
                limits,
            )?;
        }
        if let Some(d) = self.del.take() {
            cx.out.checked = d.search.checked;
            if let Some(b) = &d.bound {
                cx.out.visited = b.visits();
                cx.out.max_visits = Some(b.max_visits());
                cx.out.held_beside = b.peak_held();
                cx.out.max_held = Some(b.max_held());
            } else {
                cx.out.visited = d.prep_visits;
                cx.out.held_beside = d.prep_peak_held;
            }
            c.remember_bodies(d.bodies);
            if let Some(ops) = d.ops {
                dirty_preds = Some(ops.take_dirty_preds());
            }
            // Only keep plans for `revive_overdeleted` if at least one unproved
            // operator-governed fact touched during Phase 1 actually survived deletion at
            // a row `< start` (otherwise `engine::run_from_with_dirty` handles everything).
            let needs_revive = !self.overdeleted_touching_op.is_empty()
                && d.search
                    .op_facts_touched
                    .iter()
                    .any(|w| c.graph.position(w).is_some());
            if needs_revive {
                saved_plans = Some((d.plans, d._plans_held));
            } else {
                self.overdeleted_touching_op = Vec::new();
                self.overdeleted_held = None;
            }
            if cancelled(limits) {
                anyhow::bail!("reasoning cancelled");
            }
            if self.list_deleted {
                return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                    detail: "a derived RDF list fact was removed".into(),
                })
                .into());
            }
        }
        self.removed_lists = FxHashSet::default();
        self.removed_lists_held = None;
        let (first, rest) = (c.terms.rdf_first, c.terms.rdf_rest);
        let is_list = |t: &Triple| t[1] == first || t[1] == rest;
        // ---- insertion
        cx.out.delete_micros = cx.started.elapsed().as_micros() as u64;
        cx.started = std::time::Instant::now();
        let inserted = cx.inserted;
        let start = c.graph.len();
        self.start = start;
        cx.out.added_from = start;
        let mut held = Held::try_new(budget, std::mem::size_of_val(inserted))?;
        let fresh: Vec<Triple> = inserted
            .iter()
            .filter(|t| c.graph.position(t).is_none())
            .copied()
            .collect();
        c.graph.try_add_batch(fresh)?;
        for r in start..c.graph.len() {
            c.set_flag_with(r, true, true)?;
        }
        // Every derived fact admitted after the explicit inserted rows (list replay,
        // semi-naive saturation, and over-deleted revival) counts against one shared
        // `max_inferred` allowance from `inferred_origin`.
        let inferred_origin = c.graph.len();
        let narrowed;
        let eff_limits = match self.rebuilt {
            None => limits,
            Some((_, facts)) => {
                narrowed = Limits {
                    max_iterations: limits.max_iterations,
                    max_inferred: limits.max_inferred.saturating_sub(facts),
                    cancel: limits.cancel.clone(),
                    deadline: limits.deadline,
                    progress: limits.progress.clone(),
                    budget: limits.budget.clone(),
                    closures: limits.closures,
                    magic: None,
                    sampled_planning: limits.sampled_planning,
                    relations: limits.relations,
                    chase_mode: limits.chase_mode,
                };
                &narrowed
            }
        };
        // Per-list tracking (F16 §7.3): evaluate list-reading rules for changed explicit
        // lists using their new member sequences so newly enabled instances enter `start..`.
        if let Some(changed) = self.changed_lists.take()
            && !changed.heads.is_empty()
        {
            let reuse_new_members =
                replay_new_members_valid(c, start, inferred_origin, eff_limits)?;
            eval_list_rules_new(
                c,
                rules,
                &changed,
                reuse_new_members,
                eff_limits,
                inferred_origin,
            )?;
        }
        budget.check()?;
        // after a rebuild, the relation facts are new to the rules too, and the rebuilt
        // facts count against the limit of inferred facts with the insertion's
        let from = self.rebuilt.map_or(start, |(lo, ..)| lo.min(start));
        let has_dirty = dirty_preds.as_ref().is_some_and(|(s, _)| !s.is_empty());
        if c.graph.len() > from || has_dirty {
            let run_res = engine::run_from_with_dirty(
                &mut c.graph,
                rules,
                &c.terms,
                eff_limits,
                Some(from),
                None,
                engine::Origin {
                    base_len: Some(inferred_origin),
                    iterations: 0,
                    lists: None,
                    same_as_compression: None,
                    compact_sym_trans: None,
                    record_base: 0,
                },
                dirty_preds.take(),
            );
            let o = match run_res {
                Ok(o) => o,
                Err(e) if e.is::<crate::closure::Restart>() => {
                    return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                        detail: "an RDF list fact was derived".into(),
                    })
                    .into());
                }
                Err(e) => return Err(e),
            };
            cx.out.iterations = o.iterations;
            // If any Phase-1 deleted fact failed its proof after encountering a surviving
            // unproved operator-governed fact (mixed R_other + operator derivation), check
            // 1-step revival over the now-reclosed closure and saturate until quiescent.
            if let Some((plans, _plans_held)) = saved_plans.take() {
                revive_overdeleted(
                    c,
                    rules,
                    &plans,
                    eff_limits,
                    inferred_origin,
                    &mut self.overdeleted_touching_op,
                    &mut cx.out.iterations,
                )?;
                self.overdeleted_touching_op = Vec::new();
                self.overdeleted_held = None;
            }
            if self.lists && cx.out.added(c).any(|t| is_list(&t) && !c.explicit_held(&t)) {
                return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                    detail: "an RDF list fact was derived".into(),
                })
                .into());
            }
        } else if let Some((plans, _plans_held)) = saved_plans.take() {
            if let Some((dirty, dirty_held)) = dirty_preds.take() {
                drop(dirty);
                drop(dirty_held);
            }
            revive_overdeleted(
                c,
                rules,
                &plans,
                eff_limits,
                inferred_origin,
                &mut self.overdeleted_touching_op,
                &mut cx.out.iterations,
            )?;
            if self.lists && cx.out.added(c).any(|t| is_list(&t) && !c.explicit_held(&t)) {
                return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                    detail: "an RDF list fact was derived".into(),
                })
                .into());
            }
        } else if let Some((dirty, dirty_held)) = dirty_preds.take() {
            drop(dirty);
            drop(dirty_held);
        }
        // the inserted facts that the base tier holds leave the derived tier, found with
        // one sorted pass over the base tier
        held.try_grow(std::mem::size_of_val(inserted) + inserted.len())?;
        let mut ins: Vec<Triple> = inserted.to_vec();
        ins.sort_unstable();
        ins.dedup();
        let in_base = match c.graph.base() {
            Some(b) => b.contains_sorted(&ins)?,
            None => vec![false; ins.len()],
        };
        for (t, _) in ins.iter().zip(in_base).filter(|x| x.1) {
            if let Some(r) = c.graph.position(t) {
                c.set_flag(r, false);
                c.graph.kill(t)?;
            }
        }
        drop(ins);
        drop(held);
        cx.out.insert_micros = cx.started.elapsed().as_micros() as u64;
        Ok(true)
    }

    fn saturated(
        &mut self,
        _cx: &mut TierCx<'_>,
        store: &TierStore<'a>,
        out: &mut Sink<'_, Triple, anyhow::Error>,
    ) -> anyhow::Result<()> {
        let g = &store.c.graph;
        for r in self.start..g.len() {
            if g.alive(r) {
                out.push(g.triple(r))?;
            }
        }
        Ok(())
    }

    fn pass_end(&mut self, cx: &mut TierCx<'_>) -> anyhow::Result<()> {
        if let Some(d) = self.del.take() {
            cx.out.checked = cx.out.checked.max(d.search.checked);
            if let Some(b) = &d.bound {
                cx.out.visited = cx.out.visited.max(b.visits());
                cx.out.max_visits = Some(b.max_visits());
                cx.out.held_beside = cx.out.held_beside.max(b.peak_held());
                cx.out.max_held = Some(b.max_held());
            } else {
                cx.out.visited = cx.out.visited.max(d.prep_visits);
                cx.out.held_beside = cx.out.held_beside.max(d.prep_peak_held);
            }
        }
        self.removed_lists = FxHashSet::default();
        self.removed_lists_held = None;
        self.changed_lists = None;
        self.list_frontier.clear();
        self.list_frontier_held = None;
        self.overdeleted_touching_op.clear();
        self.overdeleted_held = None;
        Ok(())
    }

    fn annotate(
        &mut self,
        _cx: &mut TierCx<'_>,
        _store: &TierStore<'a>,
        _mode: Provenance,
        _f: &Triple,
        _r: &(),
        _premises: &[&Ann],
    ) -> anyhow::Result<Ann> {
        anyhow::bail!("the reasoner's maintenance keeps no annotations")
    }

    fn tick(&mut self, cx: &mut TierCx<'_>) -> anyhow::Result<()> {
        if cancelled(cx.limits) {
            anyhow::bail!("reasoning cancelled");
        }
        Ok(())
    }

    fn save(&self, w: &mut Writer, f: &Triple, _r: &()) -> sparkles_core::Result<()> {
        for x in f {
            w.u64(*x);
        }
        Ok(())
    }

    fn load(&self, r: &mut Reader) -> sparkles_core::Result<(Triple, ())> {
        Ok(([r.u64()?, r.u64()?, r.u64()?], ()))
    }
}

/// Refill broken instances from grounded alternatives after the deletion
/// rounds. Clear every broken record first. Accepting an instance merely
/// because its immediate premises survive could create a cycle of records.
fn repair_records(
    c: &mut Closure,
    mut rows: Vec<u32>,
    held: &mut Held,
    rules: &[CRule],
    d: &Deletion,
    limits: &Limits,
) -> anyhow::Result<()> {
    let Some(bound) = d.bound.as_ref() else {
        return Ok(());
    };
    // Operator proofs can skip the deletion frontier entirely. Check the
    // final live rows once per affected predicate, including losses after
    // the operator switched to a single full scan.
    if let (Some(ops), Some(records)) = (&d.ops, &c.graph.tier().records) {
        let g = &c.graph;
        for pred in ops.dirty_preds() {
            let (cands, spill) =
                g.try_cands_charged(None, Some(pred), None, g.offset(), g.len(), held)?;
            bound.add(0)?;
            for row in cands.iter() {
                check_dispatch(limits)?;
                bound.add(1)?;
                if !g.alive(row) || g.triple(row)[1] != pred {
                    continue;
                }
                let Some((schema, bindings)) = records.get((row - g.offset()) as usize) else {
                    continue;
                };
                for premise in crate::tier::records::premises(schema, bindings) {
                    bound.add(1)?;
                    if !g.try_contains(&premise)? {
                        push_charged(&mut rows, row, held)?;
                        bound.add(0)?;
                        break;
                    }
                }
            }
            held.shrink(spill);
        }
    }
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_unstable();
    rows.dedup();
    for &row in &rows {
        c.graph.forget_record(row);
    }
    // Deletion plans omit the rules replaced by closure operators. The
    // record needs an actual grounded instance even for an operator proof.
    let complete;
    let _plans_held;
    let plans = if d.ops.is_some() {
        (complete, _plans_held) = Plans::charged(&mut c.graph, rules, &limits.budget, |_| false)?;
        bound.add(0)?;
        &complete
    } else {
        &d.plans
    };
    let mut memo = Memo::default();
    for row in rows {
        check_dispatch(limits)?;
        if !c.graph.alive(row) || c.flagged(row) {
            continue;
        }
        let t = c.graph.triple(row);
        for (ri, hi) in plans.heads(t[1]) {
            let rule = &rules[ri];
            let Some((steps, pre)) = &plans.back[ri][hi] else {
                continue;
            };
            if !crate::tier::records::recordable(rule) {
                continue;
            }
            let _held = Held::try_new(&limits.budget, rule.nvars * 16)?;
            let Some(mut b) = bind_head(rule, hi, pre, t) else {
                continue;
            };
            let mut found = None;
            let mut failure = None;
            {
                let mut sink = |body: &[Triple], implicit: &[Triple], vals: &[u64]| {
                    if !implicit.is_empty() {
                        return true;
                    }
                    match grounded(c, body, limits, bound) {
                        Ok(true) => found = Some(vals.to_vec()),
                        Ok(false) => return true,
                        Err(e) => failure = Some(e),
                    }
                    false
                };
                let mut ev = Eval::new(
                    &c.graph,
                    &c.terms,
                    rule,
                    steps,
                    c.graph.len(),
                    &d.abort,
                    limits.cancel.as_deref(),
                    usize::MAX,
                    Mode::Instances {
                        head: hi,
                        target: t,
                        sink: &mut sink,
                    },
                    &limits.budget,
                );
                ev.lend_memo(memo);
                ev.run(0, &mut b, None);
                memo = ev.take_memo();
                if let Some(e) = ev.err.take() {
                    return Err(e);
                }
            }
            if let Some(e) = failure {
                return Err(e);
            }
            if let Some(vals) = found {
                c.graph.record_instance(row, ri, &vals)?;
                bound.add(0)?;
                break;
            }
        }
    }
    Ok(())
}

/// Existing records are acyclic by construction. Every path of a replacement
/// must end at an explicit input or an axiom, without crossing a missing row.
fn grounded(c: &Closure, body: &[Triple], limits: &Limits, bound: &Bound) -> anyhow::Result<bool> {
    bound.add(1)?;
    let mut held = Held::new(&limits.budget);
    let mut seen = FxHashSet::default();
    let mut pending = Vec::new();
    for &t in body {
        if c.graph.position(&t).is_some() {
            push_charged(&mut pending, t, &mut held)?;
        }
    }
    while let Some(t) = pending.pop() {
        check_dispatch(limits)?;
        if !insert_set_charged(&mut seen, t, &mut held)? {
            continue;
        }
        bound.add(1)?;
        let Some((schema, vals)) = c.graph.record(&t) else {
            return Ok(false);
        };
        for parent in crate::tier::records::premises(schema, vals) {
            if c.graph.position(&parent).is_some() {
                push_charged(&mut pending, parent, &mut held)?;
            } else if !c.graph.try_contains(&parent)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// How many facts DRed would delete before deriving the survivors again: every fact with
/// a derivation that uses a removed explicit fact, transitively. For measurements; the
/// closure is unusable afterwards.
#[cfg(any(test, feature = "bench-internals"))]
pub(crate) fn dred_overdeletion(
    c: &mut Closure,
    rules: &[CRule],
    limits: &Limits,
    removed: &[Triple],
) -> anyhow::Result<usize> {
    // the removed facts of the base tier, as derived facts that are deleted first
    let back: Vec<Triple> = removed
        .iter()
        .filter(|t| c.graph.position(t).is_none())
        .copied()
        .collect();
    c.graph.add_batch(back);
    let (plans, _held) = Plans::charged(&mut c.graph, rules, &limits.budget, |_| false)?;
    let bodies = BodyIndex::new(rules, &plans, limits)?;
    let mut gone: FxHashSet<Triple> = FxHashSet::default();
    let mut frontier: Vec<Triple> = removed
        .iter()
        .filter(|t| c.graph.position(t).is_some() && gone.insert(**t))
        .copied()
        .collect();
    while !frontier.is_empty() {
        let (next, _held) = consequences(c, rules, &plans, &bodies, &frontier, limits, None)?;
        for t in &frontier {
            c.graph.kill(t)?;
        }
        frontier = next
            .into_iter()
            .filter(|t| c.graph.position(t).is_some() && gone.insert(*t))
            .collect();
    }
    Ok(gone.len())
}

// ------------------------------------------------------------------ plans ----

/// A plan that starts with the variables of a rule head bound, and those variables.
pub(crate) type BackPlan = (Vec<Step>, Vec<usize>);

/// The plans an update evaluates with, made once per update.
pub(crate) struct Plans {
    /// per rule and head: the plan with the head's variables bound (those that some atom
    /// binds), and those variables
    pub(crate) back: Vec<Vec<Option<BackPlan>>>,
    /// heads by constant predicate: (rule, head)
    pub(crate) by_pred: FxHashMap<u64, Vec<(usize, usize)>>,
    /// heads with a variable predicate
    pub(crate) any_pred: Vec<(usize, usize)>,
    /// per rule and atom: the plan that starts with that atom
    pub(crate) forward: Vec<Vec<Option<Vec<Step>>>>,
    /// an estimate of the plans' heap
    pub(crate) bytes: usize,
}

impl Plans {
    #[cfg(test)]
    pub(crate) fn new(g: &mut Graph, rules: &[CRule]) -> Result<Plans, BudgetFailure> {
        Self::new_without(g, rules, |_| false)
    }

    /// Build forward and backward plans for every rule for which `skip(ri)` is false.
    #[cfg(test)]
    pub(crate) fn new_without(
        g: &mut Graph,
        rules: &[CRule],
        skip: impl Fn(usize) -> bool,
    ) -> Result<Plans, BudgetFailure> {
        Self::charged(g, rules, &Budget::new(None), skip).map(|(p, _)| p)
    }

    /// A rule has one forward plan per atom, each as long as its entire body.
    /// Admit each vector before allocation, including the planner's linear scratch.
    pub(crate) fn charged(
        g: &mut Graph,
        rules: &[CRule],
        budget: &Arc<Budget>,
        skip: impl Fn(usize) -> bool,
    ) -> Result<(Plans, Held), BudgetFailure> {
        let mut held = Held::try_new(
            budget,
            rules.len().saturating_mul(
                size_of::<Vec<Option<BackPlan>>>() + size_of::<Vec<Option<Vec<Step>>>>(),
            ),
        )?;
        let mut p = Plans {
            back: Vec::with_capacity(rules.len()),
            by_pred: FxHashMap::default(),
            any_pred: Vec::new(),
            forward: Vec::with_capacity(rules.len()),
            bytes: 0,
        };
        let all = |r: &CRule| vec![(0, g.len()); r.atoms.len()];
        for (ri, r) in rules.iter().enumerate() {
            if skip(ri) {
                p.back.push(Vec::new());
                p.forward.push(Vec::new());
                continue;
            }
            let body = r.atoms.len() + r.builtins.len();
            let steps = body.saturating_mul(size_of::<Step>());
            let _scratch = Held::try_new(
                budget,
                r.atoms
                    .len()
                    .saturating_mul(size_of::<(u32, u32)>())
                    .saturating_add(2 * r.nvars)
                    .saturating_add(body.saturating_mul(2 * size_of::<usize>())),
            )?;
            held.try_grow(r.head.len().saturating_mul(size_of::<Option<BackPlan>>()))?;
            held.try_grow(r.atoms.len().saturating_mul(size_of::<Option<Vec<Step>>>()))?;
            let ranges = all(r);
            let mut in_atoms = vec![false; r.nvars];
            for a in &r.atoms {
                for s in [a.s, a.p, a.o] {
                    if let Slot::Var(v) = s {
                        in_atoms[v] = true;
                    }
                }
            }
            let mut heads = Vec::with_capacity(r.head.len());
            for (hi, h) in r.head.iter().enumerate() {
                let CHead::Triple(s, pr, o) = h else {
                    heads.push(None);
                    continue;
                };
                let mut vars = [0; 3];
                let mut n = 0;
                for slot in [s, pr, o] {
                    if let Slot::Var(v) = slot
                        && in_atoms[*v]
                        && !vars[..n].contains(v)
                    {
                        vars[n] = *v;
                        n += 1;
                    }
                }
                let pre = &mut vars[..n];
                pre.sort_unstable();
                held.try_grow(steps)?;
                if let Some(plan) = engine::plan_with(r, &ranges, Some(g), None, pre) {
                    held.try_grow(std::mem::size_of_val(pre))?;
                    match pr {
                        Slot::Const(c) => {
                            reserve_map_charged(&mut p.by_pred, c, &mut held)?;
                            push_charged(p.by_pred.entry(*c).or_default(), (ri, hi), &mut held)?;
                        }
                        _ => push_charged(&mut p.any_pred, (ri, hi), &mut held)?,
                    }
                    heads.push(Some((plan, pre.to_vec())));
                } else {
                    held.shrink(steps);
                    heads.push(None);
                }
            }
            p.back.push(heads);
            let mut forward = Vec::with_capacity(r.atoms.len());
            for d in 0..r.atoms.len() {
                held.try_grow(steps)?;
                let plan = engine::plan_with(r, &ranges, Some(g), Some(d), &[]);
                if plan.is_none() {
                    held.shrink(steps);
                }
                forward.push(plan);
            }
            p.forward.push(forward);
        }
        // the indexes the plans use
        let (mut need_s, mut need_o) = (false, false);
        for (ri, r) in rules.iter().enumerate() {
            let _scratch = Held::try_new(budget, if r.nvars > 16 { r.nvars } else { 0 })?;
            let plans = p.back[ri]
                .iter()
                .flatten()
                .map(|(s, pre)| (s, pre.as_slice()))
                .chain(p.forward[ri].iter().flatten().map(|s| (s, &[][..])));
            for (steps, pre) in plans {
                let (s, o) = engine::index_needs_with(r, steps, pre);
                need_s |= s;
                need_o |= o;
            }
        }
        p.bytes = held.bytes();
        if need_s {
            g.ensure_index(true, true)?;
        }
        if need_o {
            g.ensure_index(false, true)?;
        }
        Ok((p, held))
    }

    pub(crate) fn heads(&self, p: u64) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.by_pred
            .get(&p)
            .into_iter()
            .flatten()
            .chain(&self.any_pred)
            .copied()
    }
}

/// Enabled first atoms for deletion and witness user searches.
pub(crate) struct BodyIndex {
    by_pred: FxHashMap<u64, Vec<(usize, usize)>>,
    wildcard: Vec<(usize, usize)>,
    _held: Held,
}

fn check_dispatch(limits: &Limits) -> anyhow::Result<()> {
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    Ok(())
}

impl BodyIndex {
    /// Verify every indexed atom and the total cardinality against
    /// freshly planned rules. A graph change can alter the join order
    /// without changing any first-atom predicate or wildcard.
    pub(crate) fn covers(
        &self,
        rules: &[CRule],
        plans: &Plans,
        limits: &Limits,
    ) -> anyhow::Result<bool> {
        let mut indexed = 0usize;
        for (predicate, entries) in self
            .by_pred
            .iter()
            .map(|(&p, v)| (Some(p), v))
            .chain(std::iter::once((None, &self.wildcard)))
        {
            for &(ri, d) in entries {
                if indexed.is_multiple_of(32) {
                    check_dispatch(limits)?;
                }
                indexed += 1;
                if !plans
                    .forward
                    .get(ri)
                    .and_then(|v| v.get(d))
                    .is_some_and(Option::is_some)
                {
                    return Ok(false);
                }
                let current = match rules[ri].atoms[d].p {
                    Slot::Const(p) => Some(p),
                    _ => None,
                };
                if current != predicate {
                    return Ok(false);
                }
            }
        }
        let mut enabled = 0;
        for row in &plans.forward {
            check_dispatch(limits)?;
            enabled += row.iter().flatten().count();
        }
        Ok(enabled == indexed)
    }

    pub(crate) fn matching(&self, p: u64) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.by_pred
            .get(&p)
            .into_iter()
            .flatten()
            .chain(&self.wildcard)
            .copied()
    }

    pub(crate) fn new(rules: &[CRule], plans: &Plans, limits: &Limits) -> anyhow::Result<Self> {
        let mut held = Held::new(&limits.budget);
        let mut by_pred = FxHashMap::default();
        let mut wildcard = Vec::new();
        for (ri, forward) in plans.forward.iter().enumerate() {
            check_dispatch(limits)?;
            for (d, plan) in forward.iter().enumerate() {
                if d.is_multiple_of(32) {
                    check_dispatch(limits)?;
                }
                if plan.is_none() {
                    continue;
                }
                let bucket = match rules[ri].atoms[d].p {
                    Slot::Const(p) => {
                        reserve_map_charged(&mut by_pred, &p, &mut held)?;
                        by_pred.entry(p).or_default()
                    }
                    _ => &mut wildcard,
                };
                push_charged(bucket, (ri, d), &mut held)?;
            }
        }
        Ok(Self {
            by_pred,
            wildcard,
            _held: held,
        })
    }
}

#[cfg(any(test, feature = "bench-internals"))]
fn consequences(
    c: &Closure,
    rules: &[CRule],
    plans: &Plans,
    bodies: &BodyIndex,
    dead: &[Triple],
    limits: &Limits,
    bound: Option<&Bound>,
) -> anyhow::Result<(Vec<Triple>, Held)> {
    let mut out = Vec::new();
    let mut held = Held::new(&limits.budget);
    consequences_into(c, rules, plans, bodies, dead, limits, bound, &mut |t| {
        Ok(push_charged(&mut out, t, &mut held)?)
    })?;
    Ok((out, held))
}

/// Stream predicate groups directly into the next wave. Count rejected rows
/// as well, even for a block with no matching rule and no wildcard.
fn route_rows<'a>(
    g: &Graph,
    bodies: &BodyIndex,
    rows: &'a mut [u32],
    tick: impl Fn() -> anyhow::Result<()>,
    mut emit: impl FnMut(&'a [u32], usize, usize) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let predicate = |&row: &u32| g.triple(row)[1];
    sparkles_budget::sort_checked_by(rows, &tick, |a, b| {
        tick()?;
        Ok(predicate(a).cmp(&predicate(b)))
    })?;
    let mut route = |group: &'a [u32], bucket: &[(usize, usize)]| {
        for &(ri, d) in bucket {
            for ids in group.chunks(32) {
                emit(ids, ri, d)?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    let mut start = 0;
    while start < rows.len() {
        tick()?;
        let p = predicate(&rows[start]);
        let mut end = start + 1;
        while end < rows.len() {
            tick()?;
            if predicate(&rows[end]) != p {
                break;
            }
            end += 1;
        }
        if let Some(bucket) = bodies.by_pred.get(&p) {
            route(&rows[start..end], bucket)?;
        }
        start = end;
    }
    route(rows, &bodies.wildcard)
}

/// Read the old state throughout. Route a bounded block of rows once and
/// borrow its predicate ranges, including the whole block for wildcards.
/// Eval unifies the subject and object as well as repeated variables.
#[allow(clippy::too_many_arguments)]
fn consequences_into(
    c: &Closure,
    rules: &[CRule],
    plans: &Plans,
    bodies: &BodyIndex,
    dead: &[Triple],
    limits: &Limits,
    bound: Option<&Bound>,
    push: &mut dyn FnMut(Triple) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let g = &c.graph;
    let abort = AtomicBool::new(false);
    let visit = |n: u64| -> anyhow::Result<()> {
        if let Some(b) = bound {
            b.add(n)?;
        }
        check_dispatch(limits)
    };
    // One counter for routing, ordering, grouping and consolidation. The
    // parallel evaluations use their own limits and report at each task end.
    let steps = std::cell::Cell::new(0u8);
    let tick = || {
        let n = steps.get().wrapping_add(1);
        steps.set(n);
        if n.is_multiple_of(32) {
            visit(0)?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let mut seen = FxHashSet::default();
    let mut held = Held::new(&limits.budget);
    let mut rows = Vec::new();
    type Output = (Vec<Triple>, Held, Option<anyhow::Error>);
    for block in dead.chunks(1024) {
        visit(0)?;
        rows.clear();
        for t in block {
            tick()?;
            if let Some(row) = g.position(t) {
                push_charged(&mut rows, row, &mut held)?;
            }
        }
        visit(0)?;
        if rows.is_empty() {
            continue;
        }
        let mut evaluate = |work: &[(usize, usize, &[u32])]| -> anyhow::Result<()> {
            let mut heads: Vec<Output> = work
                .par_iter()
                .map(|&(ri, d, ids)| {
                    let r = &rules[ri];
                    let steps = plans.forward[ri][d].as_ref().unwrap();
                    let mut ev = Eval::new(
                        g,
                        &c.terms,
                        r,
                        steps,
                        g.len(),
                        &abort,
                        limits.cancel.as_deref(),
                        usize::MAX,
                        Mode::Existing {
                            visit: Some(&visit),
                        },
                        &limits.budget,
                    );
                    ev.set_deadline(limits.deadline);
                    let mut b = vec![0u64; r.nvars];
                    ev.run(0, &mut b, Some(First::Rows(Cands::ids(ids))));
                    if ev.err.is_none()
                        && let Err(e) = visit(std::mem::take(&mut ev.visits))
                    {
                        ev.err = Some(e);
                        abort.store(true, Ordering::Relaxed);
                    }
                    let (out, h) = ev.take_out();
                    (out, h, ev.err.take())
                })
                .collect();
            if let Some(e) = preferred_error(heads.iter_mut().filter_map(|h| h.2.take())) {
                return Err(e);
            }
            visit(0)?;
            for (out, _charge, _) in heads {
                tick()?;
                for t in out {
                    tick()?;
                    if insert_set_charged(&mut seen, t, &mut held)? {
                        visit(0)?;
                        push(t)?;
                    }
                }
            }
            Ok(())
        };
        let mut wave = Held::new(&limits.budget);
        let mut tasks = Held::new(&limits.budget);
        let mut work = Vec::new();
        route_rows(g, bodies, &mut rows, tick, |ids, ri, d| {
            check_dispatch(limits)?;
            let bindings = rules[ri].nvars.saturating_mul(size_of::<u64>());
            wave.try_grow(size_of::<Output>().saturating_add(bindings))?;
            push_charged(&mut work, (ri, d, ids), &mut tasks)?;
            visit(0)?;
            if work.len() == 32 {
                evaluate(&work)?;
                work.clear();
                wave.shrink(wave.bytes());
            }
            Ok(())
        })?;
        if !work.is_empty() {
            evaluate(&work)?;
        }
    }
    visit(0)
}

/// The error that parallel work of the deletion returns: the first [`Fallback`], since a
/// part past the bound gives way to a full run, which may also avoid the other parts'
/// errors, or else the first error.
fn preferred_error(errs: impl Iterator<Item = anyhow::Error>) -> Option<anyhow::Error> {
    let mut first = None;
    for e in errs {
        if e.is::<Fallback>() {
            return Some(e);
        }
        first.get_or_insert(e);
    }
    first
}

// ------------------------------------------------------------------ proofs ----

/// The fewest facts a round of the deletion searches in parallel.
const PAR_SEARCH: usize = 2;

/// Search for other proofs of `facts`, the distinct facts of one round of the deletion,
/// in parallel, and push whether each has one to `out`, in the order of `facts`. `out`
/// has room for them. Each chunk's answers are charged to its search until they are
/// pushed.
///
/// The searches of one round see the same live facts, since the round deletes its
/// unprovable facts only after every search, and a search's answer does not depend on
/// what the others learned: a fact is proved from explicit facts only, and a fact is
/// unprovable when a search explored everything it reached without a proof. The
/// searches therefore split into chunks, each searched in order by a [`Search`] of its
/// own that also reads what `search` learned in earlier rounds, and what the chunks
/// learn joins `search` afterwards. The chunks repeat some work that one search would
/// share, and they read the base tier on every thread, which matters most when its
/// blocks are not decoded yet.
#[allow(clippy::too_many_arguments)]
fn prove_all(
    c: &Closure,
    rules: &[CRule],
    plans: &Plans,
    ops: Option<&DeletionOps>,
    explicit_lists: bool,
    list_override: Option<&FxHashMap<u64, Option<Arc<[u64]>>>>,
    abort: &AtomicBool,
    limits: &Limits,
    bound: &Bound,
    search: &mut Search,
    facts: &[Triple],
    out: &mut Vec<Option<()>>,
) -> anyhow::Result<()> {
    let budget = &limits.budget;
    let chunk = facts
        .len()
        .div_ceil(rayon::current_num_threads() * 4)
        .max(1);
    let mut parts: Vec<(Vec<bool>, Search)> = {
        let cx = Cx {
            c,
            rules,
            plans,
            ops,
            explicit_lists,
            list_override,
            abort,
            cancel: limits.cancel.as_deref(),
            budget,
            bound,
            known: Some(&*search),
        };
        facts
            .par_chunks(chunk)
            .map(|ch| {
                let mut s = Search::new(budget);
                // the chunk's answers, charged before they are allocated
                let mut found = Vec::new();
                match s.held.try_grow(ch.len() * size_of::<bool>()) {
                    Ok(()) => found.reserve_exact(ch.len()),
                    Err(e) => s.err = Some(e.into()),
                }
                for &t in ch {
                    if s.err.is_some() || abort.load(Ordering::Relaxed) {
                        break;
                    }
                    found.push(s.prove(&cx, t));
                }
                if s.err.is_some() {
                    abort.store(true, Ordering::Relaxed);
                }
                // the chunk's blocks go now, not when the whole round ends
                s.memo = Memo::default();
                (found, s)
            })
            .collect()
    };
    // the errors first, before anything is absorbed, whose growth could fail too
    if let Some(e) = preferred_error(parts.iter_mut().filter_map(|p| p.1.err.take())) {
        return Err(e);
    }
    for (found, s) in parts {
        out.extend(found.iter().map(|&p| p.then_some(())));
        // the answers' charge goes with the chunk's search
        drop(found);
        search.absorb(s)?;
    }
    if cancelled(limits) {
        anyhow::bail!("reasoning cancelled");
    }
    Ok(())
}

/// How deep the search recurses before it queues the facts it reaches instead.
const MAX_DEPTH: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// reached, rule instances not explored yet
    Fresh,
    /// its instances are being explored
    Open,
    /// every instance explored, no proof found (yet)
    Explored,
    Proved,
}

struct Node {
    t: Triple,
    state: State,
    /// the instances with this fact in the body
    uses: Vec<u32>,
}

struct Inst {
    head: u32,
    /// body facts not proved yet
    open: u32,
}

/// What a search reads.
struct Cx<'a> {
    c: &'a Closure,
    rules: &'a [CRule],
    plans: &'a Plans,
    /// operator-maintained closure relations for fast explicit-edge reachability proofs
    ops: Option<&'a DeletionOps>,
    /// read RDF lists only from explicit (`base` and flagged) rows
    explicit_lists: bool,
    /// precomputed new-snapshot explicit list members for affected heads
    list_override: Option<&'a FxHashMap<u64, Option<Arc<[u64]>>>>,
    abort: &'a AtomicBool,
    cancel: Option<&'a AtomicBool>,
    budget: &'a Arc<Budget>,
    /// the deletion's cost and its bound
    bound: &'a Bound,
    /// what the searches of earlier rounds learned, when this search is one of a round's
    /// parallel ones
    known: Option<&'a Search>,
}

/// Provability of facts among the live ones: what is known across the searches of one
/// update, and the state of the current search. Its buffers are charged to the run's
/// budget before they grow, and the first refusal stops the search.
struct Search {
    proved: FxHashSet<Triple>,
    unprovable: FxHashSet<Triple>,
    /// subset of `unprovable` whose failed proof encountered a live unproved fact of an
    /// operator-governed predicate (eligible for 1-step revival after saturation)
    unprovable_touched_op: FxHashSet<Triple>,
    /// live unproved operator-governed facts actually touched by failed proofs (used at
    /// saturation to skip `revive_overdeleted` when none survived Phase 1)
    op_facts_touched: FxHashSet<Triple>,
    /// operator-governed facts touched during the current search
    op_touched_now: Vec<Triple>,
    /// whether the search currently running encountered a live unproved operator fact
    touched_op_now: bool,
    /// reusable charged scratch workspace for directed explicit-edge reachability probes
    reach_scratch: ReachScratch,
    checked: u64,
    nodes: Vec<Node>,
    node_of: FxHashMap<Triple, u32>,
    insts: Vec<Inst>,
    queue: Vec<u32>,
    /// the buffers above and the nodes' lists of uses
    held: Held,
    /// of `held`: the nodes' lists of uses, freed when a search starts
    uses: usize,
    /// the first refusal, the first error of an evaluation, or the [`Fallback`] of a
    /// deletion past its bound
    err: Option<anyhow::Error>,
    /// the rule instances visited and not yet added to [`Cx::bound`]
    pending: u64,
    /// the base-tier blocks the search's evaluations read last, lent to each in turn:
    /// the blocks of a snapshot do not change, and the evaluations of one search read
    /// near each other
    memo: Memo,
}

/// The bytes of the allocation a vector of capacity `cap` with `len` elements of `elem`
/// bytes grows to when `add` more do not fit, or 0 when they fit (the standard
/// library's doubling rule).
fn vec_grown(cap: usize, len: usize, add: usize, elem: usize) -> usize {
    let want = len.saturating_add(add);
    if want <= cap {
        return 0;
    }
    let min = if elem == 1 {
        8
    } else if elem <= 1024 {
        4
    } else {
        1
    };
    want.max(cap.saturating_mul(2))
        .max(min)
        .saturating_mul(elem)
}

impl Search {
    fn new(budget: &Arc<Budget>) -> Search {
        Search {
            proved: FxHashSet::default(),
            unprovable: FxHashSet::default(),
            unprovable_touched_op: FxHashSet::default(),
            op_facts_touched: FxHashSet::default(),
            op_touched_now: Vec::new(),
            touched_op_now: false,
            reach_scratch: ReachScratch::new(budget),
            checked: 0,
            nodes: Vec::new(),
            node_of: FxHashMap::default(),
            insts: Vec::new(),
            queue: Vec::new(),
            held: Held::new(budget),
            uses: 0,
            err: None,
            pending: 0,
            memo: Memo::default(),
        }
    }

    /// Add the visits counted on their own to the deletion's; false when they pass its
    /// bound, and the search stops with the [`Fallback`].
    fn flush(&mut self, cx: &Cx<'_>) -> bool {
        match cx.bound.add(std::mem::take(&mut self.pending)) {
            Ok(()) => true,
            Err(f) => {
                self.err.get_or_insert(f.into());
                false
            }
        }
    }

    /// Whether `t` is proved by an operator's confirmed explicit edges; records any
    /// budget, bound, or cancellation error into `self.err`.
    fn proved_by_base(&mut self, cx: &Cx<'_>, t: &Triple) -> bool {
        let Some(ops) = cx.ops else {
            return false;
        };
        let bound = cx.bound;
        let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
        match ops.proved_by_base(
            t,
            &cx.c.graph,
            &cx.c.terms,
            &mut self.reach_scratch,
            cx.cancel,
            &mut visit,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.err.get_or_insert(e);
                false
            }
        }
    }

    /// Whether an active closure operator governs predicate `p`; records a failed read of
    /// its guard into `self.err`.
    fn is_governed(&mut self, cx: &Cx<'_>, p: u64) -> bool {
        let governed = cx
            .ops
            .map_or(Ok(false), |ops| ops.is_governed(p, &cx.c.graph));
        governed.unwrap_or_else(|e| {
            self.err.get_or_insert(e);
            false
        })
    }

    /// Record an operator-governed fact touched during the current search, charging
    /// growth before pushing.
    fn record_op_touched(&mut self, t: Triple) -> bool {
        let (cap, len) = (self.op_touched_now.capacity(), self.op_touched_now.len());
        let Some(old) = self.vec_growth(cap, len, 1, size_of::<Triple>()) else {
            return false;
        };
        self.op_touched_now.push(t);
        self.held.shrink(old);
        true
    }

    /// Whether this search, or the searches of earlier rounds, proved `t`.
    #[inline]
    fn is_proved(&self, cx: &Cx<'_>, t: &Triple) -> bool {
        self.proved.contains(t) || cx.known.is_some_and(|k| k.proved.contains(t))
    }

    /// Whether this search, or the searches of earlier rounds, found `t` unprovable.
    #[inline]
    fn is_unprovable(&self, cx: &Cx<'_>, t: &Triple) -> bool {
        self.unprovable.contains(t) || cx.known.is_some_and(|k| k.unprovable.contains(t))
    }

    #[inline]
    fn is_unprovable_touched_op(&self, cx: &Cx<'_>, t: &Triple) -> bool {
        self.unprovable_touched_op.contains(t)
            || cx
                .known
                .is_some_and(|k| k.unprovable_touched_op.contains(t))
    }

    /// Take in what another search of the same round learned, charging the growth of
    /// the sets before it is allocated.
    fn absorb(&mut self, other: Search) -> Result<(), BudgetFailure> {
        let fact = size_of::<Triple>();
        for (mine, theirs) in [
            (&mut self.proved, &other.proved),
            (&mut self.unprovable, &other.unprovable),
            (
                &mut self.unprovable_touched_op,
                &other.unprovable_touched_op,
            ),
            (&mut self.op_facts_touched, &other.op_facts_touched),
        ] {
            let (cap, len) = (mine.capacity(), mine.len());
            let to = table_grown(cap, len, theirs.len());
            if to != cap {
                self.held.try_grow(table_bytes(to, fact))?;
                mine.reserve(theirs.len());
                self.held.shrink(table_bytes(cap, fact));
            }
            mine.extend(theirs.iter().copied());
        }
        self.checked += other.checked;
        Ok(())
    }

    /// Charge `n` bytes; false when they do not fit, and the search stops.
    fn charge(&mut self, n: usize) -> bool {
        if self.err.is_some() {
            return false;
        }
        match self.held.try_grow(n) {
            Ok(()) => true,
            Err(e) => {
                self.err = Some(e.into());
                false
            }
        }
    }

    /// The new allocation (charged) and the old one (to release once the elements are
    /// in) of a vector growing for `add` more elements: `Some((0, 0))` when they fit,
    /// `None` when the growth is refused.
    fn vec_growth(&mut self, cap: usize, len: usize, add: usize, elem: usize) -> Option<usize> {
        match vec_grown(cap, len, add, elem) {
            0 => Some(0),
            n if self.charge(n) => Some(cap * elem),
            _ => None,
        }
    }

    /// The same for a hash table with elements of `elem` bytes.
    fn table_growth(&mut self, cap: usize, len: usize, add: usize, elem: usize) -> Option<usize> {
        let to = table_grown(cap, len, add);
        if to == cap {
            return Some(0);
        }
        self.charge(table_bytes(to, elem))
            .then(|| table_bytes(cap, elem))
    }

    /// Whether a live fact follows from the explicit facts. A refusal leaves the answer
    /// false with `err` set, and the caller stops.
    fn prove(&mut self, cx: &Cx<'_>, t: Triple) -> bool {
        if self.err.is_some() {
            return false;
        }
        if self.is_proved(cx, &t) {
            return true;
        }
        if self.is_unprovable(cx, &t) {
            return false;
        }
        let Some(row) = cx.c.graph.position(&t) else {
            return false;
        };
        let fact = size_of::<Triple>();
        let fast = cx.c.flagged(row) || self.proved_by_base(cx, &t);
        if self.err.is_some() {
            return false;
        }
        if fast {
            let (cap, len) = (self.proved.capacity(), self.proved.len());
            let Some(old) = self.table_growth(cap, len, 1, fact) else {
                return false;
            };
            self.proved.insert(t);
            self.held.shrink(old);
            return true;
        }
        self.checked += 1;
        self.touched_op_now = false;
        self.op_touched_now.clear();
        self.nodes.clear();
        self.node_of.clear();
        self.insts.clear();
        self.queue.clear();
        self.held.shrink(std::mem::take(&mut self.uses));
        let Some(root) = self.node(t) else {
            return false;
        };
        self.expand(cx, root, root, 0);
        while self.err.is_none()
            && self.nodes[root as usize].state != State::Proved
            && let Some(n) = self.queue.pop()
        {
            if self.nodes[n as usize].state == State::Fresh {
                self.expand(cx, n, root, 0);
            }
        }
        if self.err.is_none() {
            self.flush(cx);
        }
        if self.err.is_some() {
            return false;
        }
        let proved = self.nodes[root as usize].state == State::Proved;
        // what the search learned, charged before it is kept
        let gained = self
            .nodes
            .iter()
            .filter(|n| n.state == State::Proved)
            .count();
        let lost = if proved { 0 } else { self.nodes.len() - gained };
        let touched = !proved && self.touched_op_now;
        let op_touched_n = if touched {
            self.op_touched_now.len()
        } else {
            0
        };
        let (pc, pl) = (self.proved.capacity(), self.proved.len());
        let (uc, ul) = (self.unprovable.capacity(), self.unprovable.len());
        let (tc, tl) = (
            self.unprovable_touched_op.capacity(),
            self.unprovable_touched_op.len(),
        );
        let (oc, ol) = (
            self.op_facts_touched.capacity(),
            self.op_facts_touched.len(),
        );
        let (pt, ut, tt, ot) = (
            table_grown(pc, pl, gained),
            table_grown(uc, ul, lost),
            if touched {
                table_grown(tc, tl, lost)
            } else {
                tc
            },
            if op_touched_n > 0 {
                table_grown(oc, ol, op_touched_n)
            } else {
                oc
            },
        );
        let new = if pt == pc { 0 } else { table_bytes(pt, fact) }
            + if ut == uc { 0 } else { table_bytes(ut, fact) }
            + if tt == tc { 0 } else { table_bytes(tt, fact) }
            + if ot == oc { 0 } else { table_bytes(ot, fact) };
        let old = if pt == pc { 0 } else { table_bytes(pc, fact) }
            + if ut == uc { 0 } else { table_bytes(uc, fact) }
            + if tt == tc { 0 } else { table_bytes(tc, fact) }
            + if ot == oc { 0 } else { table_bytes(oc, fact) };
        if !self.charge(new) {
            return false;
        }
        self.proved.reserve(gained);
        self.unprovable.reserve(lost);
        if touched {
            self.unprovable_touched_op.reserve(lost);
            if op_touched_n > 0 {
                self.op_facts_touched.reserve(op_touched_n);
                self.op_facts_touched
                    .extend(self.op_touched_now.iter().copied());
            }
        }
        self.held.shrink(old);
        for n in &self.nodes {
            match n.state {
                State::Proved => {
                    self.proved.insert(n.t);
                }
                // with no proof of the root, the search explored everything it reached
                _ if !proved => {
                    self.unprovable.insert(n.t);
                    if touched {
                        self.unprovable_touched_op.insert(n.t);
                    }
                }
                _ => {}
            }
        }
        proved
    }

    /// The node of `t`, made (and queued) when it is new; `None` when its room is
    /// refused.
    fn node(&mut self, t: Triple) -> Option<u32> {
        if let Some(&n) = self.node_of.get(&t) {
            return Some(n);
        }
        let n = self.nodes.len() as u32;
        let (nc, nl) = (self.nodes.capacity(), self.nodes.len());
        let a = self.vec_growth(nc, nl, 1, size_of::<Node>())?;
        let (qc, ql) = (self.queue.capacity(), self.queue.len());
        let b = self.vec_growth(qc, ql, 1, 4)?;
        let (mc, ml) = (self.node_of.capacity(), self.node_of.len());
        let c = self.table_growth(mc, ml, 1, size_of::<(Triple, u32)>())?;
        self.nodes.push(Node {
            t,
            state: State::Fresh,
            uses: Vec::new(),
        });
        self.node_of.insert(t, n);
        self.queue.push(n);
        self.held.shrink(a + b + c);
        Some(n)
    }

    /// Record that instance `inst` uses node `m`; false when the room is refused.
    fn used_by(&mut self, m: u32, inst: u32) -> bool {
        let u = &self.nodes[m as usize].uses;
        let (cap, len) = (u.capacity(), u.len());
        let grown = vec_grown(cap, len, 1, 4);
        if grown > 0 {
            if !self.charge(grown) {
                return false;
            }
            self.held.shrink(cap * 4);
            self.uses += grown - cap * 4;
        }
        self.nodes[m as usize].uses.push(inst);
        true
    }

    /// Room for one more instance; false when it is refused.
    fn room_for_instance(&mut self) -> bool {
        let (cap, len) = (self.insts.capacity(), self.insts.len());
        match self.vec_growth(cap, len, 1, size_of::<Inst>()) {
            Some(old) => {
                // the push follows at once
                self.held.shrink(old);
                true
            }
            None => false,
        }
    }

    fn mark_proved(&mut self, n: u32) {
        let mut stack = vec![n];
        while let Some(x) = stack.pop() {
            let node = &mut self.nodes[x as usize];
            if node.state == State::Proved {
                continue;
            }
            node.state = State::Proved;
            for i in std::mem::take(&mut node.uses) {
                let inst = &mut self.insts[i as usize];
                inst.open -= 1;
                if inst.open == 0 {
                    stack.push(inst.head);
                }
            }
        }
    }

    fn done(&self, n: u32, root: u32) -> bool {
        self.nodes[n as usize].state == State::Proved
            || self.nodes[root as usize].state == State::Proved
    }

    /// Explore the rule instances that derive node `n`, depth first.
    fn expand(&mut self, cx: &Cx<'_>, n: u32, root: u32, depth: u32) {
        self.nodes[n as usize].state = State::Open;
        let t = self.nodes[n as usize].t;
        let g = &cx.c.graph;
        let governed = self.is_governed(cx, t[1]);
        if self.err.is_some() {
            return;
        }
        if governed {
            self.touched_op_now = true;
            if !self.record_op_touched(t) {
                return;
            }
        }
        for (ri, hi) in cx.plans.heads(t[1]) {
            let Some((steps, pre)) = &cx.plans.back[ri][hi] else {
                continue;
            };
            let rule = &cx.rules[ri];
            let Some(mut b) = bind_head(rule, hi, pre, t) else {
                continue;
            };
            // a nested expansion takes a memo of its own meanwhile
            let memo = std::mem::take(&mut self.memo);
            let (failed, memo) = {
                let mut sink = |body: &[Triple], implicit: &[Triple], _: &[u64]| -> bool {
                    self.instance(cx, n, root, depth, body, implicit)
                };
                let mut ev = Eval::new(
                    g,
                    &cx.c.terms,
                    rule,
                    steps,
                    g.len(),
                    cx.abort,
                    cx.cancel,
                    usize::MAX,
                    Mode::Instances {
                        head: hi,
                        target: t,
                        sink: &mut sink,
                    },
                    cx.budget,
                );
                ev.set_explicit_lists(cx.explicit_lists);
                ev.set_list_override(cx.list_override);
                ev.lend_memo(memo);
                ev.run(0, &mut b, None);
                (ev.err.take(), ev.take_memo())
            };
            self.memo = memo;
            if let Some(e) = failed {
                self.err.get_or_insert(e);
            }
            if self.err.is_some() {
                break;
            }
            if self.done(n, root) || cx.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                break;
            }
        }
        let node = &mut self.nodes[n as usize];
        if node.state == State::Open {
            node.state = State::Explored;
        }
    }

    /// One instance deriving node `n`; returns false to stop exploring `n`.
    fn instance(
        &mut self,
        cx: &Cx<'_>,
        n: u32,
        root: u32,
        depth: u32,
        matched: &[Triple],
        implicit: &[Triple],
    ) -> bool {
        if self.err.is_some() {
            return false;
        }
        self.pending += 1;
        if self.pending >= VISIT_BATCH && !self.flush(cx) {
            return false;
        }
        let t = self.nodes[n as usize].t;
        let body = matched.iter().chain(implicit).copied();
        let mut facts: smallvec::SmallVec<[Triple; 4]> = smallvec::SmallVec::new();
        for u in body {
            // an instance that uses its own head or an unprovable fact proves nothing
            if u == t {
                return true;
            }
            if self.is_unprovable(cx, &u) {
                if self.is_unprovable_touched_op(cx, &u) {
                    self.touched_op_now = true;
                }
                let governed = self.is_governed(cx, u[1]);
                if self.err.is_some() {
                    return false;
                }
                if governed {
                    self.touched_op_now = true;
                    if !self.record_op_touched(u) {
                        return false;
                    }
                }
                return true;
            }
            // a body fact the derived tier does not hold is from the base tier
            if self.is_proved(cx, &u) || cx.c.explicit_held(&u) {
                continue;
            }
            let by_base = self.proved_by_base(cx, &u);
            if self.err.is_some() {
                return false;
            }
            if by_base {
                continue;
            }
            facts.push(u);
        }
        if !self.room_for_instance() {
            return false;
        }
        let inst = self.insts.len() as u32;
        self.insts.push(Inst { head: n, open: 0 });
        let mut open = 0;
        let mut fresh: smallvec::SmallVec<[u32; 4]> = smallvec::SmallVec::new();
        for u in facts {
            let known = self.node_of.contains_key(&u);
            let Some(m) = self.node(u) else {
                return false;
            };
            if self.nodes[m as usize].state == State::Proved {
                continue;
            }
            if !known {
                fresh.push(m);
            }
            open += 1;
            if !self.used_by(m, inst) {
                return false;
            }
        }
        self.insts[inst as usize].open = open;
        if open == 0 {
            self.mark_proved(n);
            return false;
        }
        if depth < MAX_DEPTH {
            for m in fresh {
                if self.nodes[m as usize].state == State::Fresh {
                    self.expand(cx, m, root, depth + 1);
                }
                if self.done(n, root) {
                    return false;
                }
            }
        }
        true
    }
}

// ---------------------------------------------------- per-list & cost helpers ----

/// Push `x` onto `v`, charging any reallocation to `held` before it occurs.
pub(crate) fn push_charged<T>(v: &mut Vec<T>, x: T, held: &mut Held) -> Result<(), BudgetFailure> {
    let (cap, len) = (v.capacity(), v.len());
    let grown = vec_grown(cap, len, 1, size_of::<T>());
    if grown > 0 {
        held.try_grow(grown)?;
        v.reserve_exact((grown / size_of::<T>()) - len);
        held.shrink(cap * size_of::<T>());
    }
    v.push(x);
    Ok(())
}

/// Insert `x` into `set`, charging any table growth to `held` before it occurs.
pub(crate) fn insert_set_charged<T: Eq + std::hash::Hash>(
    set: &mut FxHashSet<T>,
    x: T,
    held: &mut Held,
) -> Result<bool, BudgetFailure> {
    if set.contains(&x) {
        return Ok(false);
    }
    let (cap, len) = (set.capacity(), set.len());
    let to = table_grown(cap, len, 1);
    if to != cap {
        held.try_grow(table_bytes(to, size_of::<T>()))?;
        set.reserve(1);
        held.shrink(table_bytes(cap, size_of::<T>()));
    }
    Ok(set.insert(x))
}

/// Reserve room in `map` for key `k` if absent, charging any table growth before it occurs.
pub(crate) fn reserve_map_charged<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    k: &K,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if map.contains_key(k) {
        return Ok(());
    }
    let (cap, len) = (map.capacity(), map.len());
    let to = table_grown(cap, len, 1);
    if to != cap {
        held.try_grow(table_bytes(to, size_of::<(K, V)>()))?;
        map.reserve(1);
        held.shrink(table_bytes(cap, size_of::<(K, V)>()));
    }
    Ok(())
}

/// A moved list cell can change the first value in graph order even though
/// the union has no insertion or deletion to replay.
pub(crate) fn check_list_moves(
    c: &Closure,
    moved: &[Triple],
    limits: &Limits,
) -> anyhow::Result<()> {
    if any_checked(moved, limits, |t| {
        t[1] == c.terms.rdf_first || t[1] == c.terms.rdf_rest
    })? {
        return Err(Fallback(crate::contract::FallbackReason::ListMutation {
            detail: "an RDF list moved across input graphs".into(),
        })
        .into());
    }
    Ok(())
}

/// Like `slice.iter().any(pred)`, polling cancellation every [`VISIT_BATCH`] elements so
/// a long prefix without matches cannot delay cancellation.
fn any_checked<T>(
    slice: &[T],
    limits: &Limits,
    mut pred: impl FnMut(&T) -> bool,
) -> anyhow::Result<bool> {
    const MASK: usize = (VISIT_BATCH as usize) - 1;
    for (i, item) in slice.iter().enumerate() {
        if i & MASK == 0 && cancelled(limits) {
            anyhow::bail!("reasoning cancelled");
        }
        if pred(item) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `changed.new_members` (computed in `prepare` against `base` plus flagged rows
/// before `fresh` was appended in `saturate`) remains exact for list-rule replay over
/// `start..end`. Polls [`Limits::stopped`] at bounded intervals so a long fresh insertion
/// or bulk list edit cannot delay cancellation or deadlines.
fn replay_new_members_valid(
    c: &Closure,
    start: u32,
    end: u32,
    limits: &Limits,
) -> anyhow::Result<bool> {
    replay_new_members_valid_with(c, start, end, limits, |_| {})
}

fn replay_new_members_valid_with(
    c: &Closure,
    start: u32,
    end: u32,
    limits: &Limits,
    mut on_row: impl FnMut(u32),
) -> anyhow::Result<bool> {
    const MASK: usize = (VISIT_BATCH as usize) - 1;
    const BASE_PROBE_POLL: usize = 64;
    let (first, rest) = (c.terms.rdf_first, c.terms.rdf_rest);
    let is_list = |t: &Triple| t[1] == first || t[1] == rest;
    match c.graph.base() {
        Some(base) => {
            let mut valid = true;
            let mut bmemo = Memo::default();
            let mut err: Option<anyhow::Error> = None;
            let mut probes = 0usize;
            for (i, r) in (start..end).enumerate() {
                if i & MASK == 0 && limits.stopped() {
                    err = Some(limits.stop_error());
                    break;
                }
                on_row(r);
                let t = c.graph.triple(r);
                if is_list(&t) {
                    probes += 1;
                    if probes >= BASE_PROBE_POLL {
                        probes = 0;
                        if limits.stopped() {
                            err = Some(limits.stop_error());
                            break;
                        }
                    }
                    match base.contains_with(&mut bmemo, &t) {
                        Ok(true) => {}
                        Ok(false) => {
                            valid = false;
                            break;
                        }
                        Err(e) => {
                            err = Some(e);
                            break;
                        }
                    }
                }
            }
            base.add_scans(bmemo.scans);
            if let Some(e) = err {
                return Err(e);
            }
            Ok(valid)
        }
        None => {
            for (i, r) in (start..end).enumerate() {
                if i & MASK == 0 && limits.stopped() {
                    return Err(limits.stop_error());
                }
                on_row(r);
                if is_list(&c.graph.triple(r)) {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

/// List-head slots (`args[0]`) read by list builtins in `r`.
fn list_head_slots(r: &CRule) -> Vec<Slot> {
    use crate::builtins::BuiltinKind as B;
    let mut out = Vec::new();
    for b in &r.builtins {
        if matches!(
            b.kind,
            B::ListMember
                | B::ListContains
                | B::ListNotContains
                | B::ListLength
                | B::ListEntry
                | B::ListForAll
        ) && let Some(&s) = b.args.first()
            && !out.contains(&s)
        {
            out.push(s);
        }
    }
    out
}

/// Summary of removed `rdf:first` or `rdf:rest` objects for one list cell: the lowest
/// removed object id and whether more than one distinct object was removed.
#[derive(Clone, Copy)]
struct RemovedObj {
    min: u64,
    multi: bool,
}

fn record_removed_obj(
    map: &mut FxHashMap<u64, RemovedObj>,
    cell: u64,
    obj: u64,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    reserve_map_charged(map, &cell, held)?;
    map.entry(cell)
        .and_modify(|e| {
            if obj != e.min {
                e.multi = true;
                if obj < e.min {
                    e.min = obj;
                }
            }
        })
        .or_insert(RemovedObj {
            min: obj,
            multi: false,
        });
    Ok(())
}

/// Per-cell lookup caches shared across affected heads during `changed_lists` so a
/// shared list tail (including one whose `rdf:first`/`rdf:rest` values were all removed
/// and now sit as unflagged rows in `c.graph`) is scanned at most once per snapshot.
#[derive(Default)]
struct ListCellCache {
    new_first: FxHashMap<u64, Option<u64>>,
    new_rest: FxHashMap<u64, Option<u64>>,
    old_first: FxHashMap<u64, Option<u64>>,
    old_rest: FxHashMap<u64, Option<u64>>,
}

/// Walk an explicit RDF list at `head` in the current snapshot with memory charging,
/// cancellation polling, per-cell caching, and visit counting against `visit`.
#[allow(clippy::too_many_arguments)]
fn new_explicit_list(
    g: &Graph,
    memo: &mut Memo,
    head: u64,
    first: u64,
    rest: u64,
    nil: u64,
    cache: &mut ListCellCache,
    cache_held: &mut Held,
    limits: &Limits,
    visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
) -> anyhow::Result<Option<Vec<u64>>> {
    const MAX_LEN: usize = 1 << 20;
    let mut held = Held::new(&limits.budget);
    let mut out: Vec<u64> = Vec::new();
    let mut seen: FxHashSet<u64> = FxHashSet::default();
    let mut cur = head;
    let mut pending: u64 = 0;
    let first_obj = |memo: &mut Memo,
                     s: u64,
                     p: u64,
                     cell_cache: &mut FxHashMap<u64, Option<u64>>,
                     cache_held: &mut Held,
                     pending: &mut u64,
                     visit: &mut dyn FnMut(u64) -> anyhow::Result<()>|
     -> anyhow::Result<Option<u64>> {
        if let Some(&cached) = cell_cache.get(&s) {
            return Ok(cached);
        }
        if let Some(b) = g.base() {
            let mut found = None;
            let mut base_meter = |n: u64| -> anyhow::Result<()> {
                visit(n)?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            b.for_each_with_metered(memo, Some(s), Some(p), None, &mut base_meter, |t| {
                found = Some(t[2]);
                false
            })?;
            if found.is_some() {
                reserve_map_charged(cell_cache, &s, cache_held)?;
                cell_cache.insert(s, found);
                return Ok(found);
            }
        }
        let mut best: Option<(u32, u64)> = None;
        for i in g.cands(Some(s), Some(p), None, g.offset(), g.len()).iter() {
            *pending += 1;
            if *pending >= VISIT_BATCH {
                visit(std::mem::take(pending))?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            if g.alive(i) && g.flagged(i) {
                let t = g.triple(i);
                if t[0] == s && t[1] == p && best.is_none_or(|(bi, _)| i < bi) {
                    best = Some((i, t[2]));
                }
            }
        }
        let res = best.map(|(_, o)| o);
        reserve_map_charged(cell_cache, &s, cache_held)?;
        cell_cache.insert(s, res);
        Ok(res)
    };
    while cur != nil {
        pending += 1;
        if pending >= VISIT_BATCH {
            visit(std::mem::take(&mut pending))?;
            if cancelled(limits) {
                anyhow::bail!("reasoning cancelled");
            }
        }
        if !insert_set_charged(&mut seen, cur, &mut held)? || out.len() > MAX_LEN {
            if pending > 0 {
                visit(pending)?;
            }
            return Ok(None);
        }
        let Some(f) = first_obj(
            memo,
            cur,
            first,
            &mut cache.new_first,
            cache_held,
            &mut pending,
            visit,
        )?
        else {
            if pending > 0 {
                visit(pending)?;
            }
            return Ok(None);
        };
        push_charged(&mut out, f, &mut held)?;
        let Some(r) = first_obj(
            memo,
            cur,
            rest,
            &mut cache.new_rest,
            cache_held,
            &mut pending,
            visit,
        )?
        else {
            if pending > 0 {
                visit(pending)?;
            }
            return Ok(None);
        };
        cur = r;
    }
    if pending > 0 {
        visit(pending)?;
    }
    Ok(Some(out))
}

/// Read an explicit RDF list at `head` as it existed BEFORE the update: `base` + flagged
/// rows, minus `inserted_list`, plus `removed_first`/`removed_rest`. Returns `Err(Fallback)`
/// if a branching list cell changed across multiple input graphs where the old graph
/// rank of competing objects cannot be determined from union deltas alone.
#[allow(clippy::too_many_arguments)]
fn old_explicit_list(
    g: &Graph,
    memo: &mut Memo,
    head: u64,
    first: u64,
    rest: u64,
    nil: u64,
    inserted_list: &FxHashSet<Triple>,
    removed_first: &FxHashMap<u64, RemovedObj>,
    removed_rest: &FxHashMap<u64, RemovedObj>,
    multi_graph: bool,
    cache: &mut ListCellCache,
    cache_held: &mut Held,
    limits: &Limits,
    visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
) -> anyhow::Result<Option<Vec<u64>>> {
    const MAX_LEN: usize = 1 << 20;
    let find_obj = |memo: &mut Memo,
                    s: u64,
                    p: u64,
                    rem: &FxHashMap<u64, RemovedObj>,
                    cell_cache: &mut FxHashMap<u64, Option<u64>>,
                    cache_held: &mut Held,
                    pending: &mut u64,
                    visit: &mut dyn FnMut(u64) -> anyhow::Result<()>|
     -> anyhow::Result<Option<u64>> {
        if let Some(&cached) = cell_cache.get(&s) {
            return Ok(cached);
        }
        let rem_entry = rem.get(&s).copied();
        let rem_o = rem_entry.map(|r| r.min);
        if let Some(b) = g.base() {
            let is_multi = multi_graph || b.passes() > 1;
            if is_multi && rem_entry.is_some_and(|r| r.multi) {
                return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                    detail: "a branching RDF list changed across multiple input graphs".into(),
                })
                .into());
            }
            let mut base_o = None;
            let mut base_meter = |n: u64| -> anyhow::Result<()> {
                visit(n)?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            b.for_each_with_metered(memo, Some(s), Some(p), None, &mut base_meter, |t| {
                if !inserted_list.contains(&t) {
                    base_o = Some(t[2]);
                    return false;
                }
                true
            })?;
            let resolved = match (base_o, rem_o) {
                (Some(bo), Some(ro)) => {
                    if is_multi {
                        return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                            detail: "a branching RDF list changed across multiple input graphs"
                                .into(),
                        })
                        .into());
                    }
                    // For a single input graph, `Base::for_each_with(Some(s), Some(p), None)`
                    // scans `Perm::Gspo`, yielding objects in ascending id order.
                    Some(bo.min(ro))
                }
                (Some(bo), None) => Some(bo),
                (None, Some(ro)) => Some(ro),
                (None, None) => None,
            };
            if resolved.is_some() {
                reserve_map_charged(cell_cache, &s, cache_held)?;
                cell_cache.insert(s, resolved);
                return Ok(resolved);
            }
        }
        let mut best: Option<(u32, u64)> = None;
        for i in g.cands(Some(s), Some(p), None, g.offset(), g.len()).iter() {
            *pending += 1;
            if *pending >= VISIT_BATCH {
                visit(std::mem::take(pending))?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            if g.alive(i) && g.flagged(i) {
                let t = g.triple(i);
                if t[0] == s
                    && t[1] == p
                    && !inserted_list.contains(&t)
                    && best.is_none_or(|(bi, _)| i < bi)
                {
                    best = Some((i, t[2]));
                }
            }
        }
        let res = best.map(|(_, o)| o).or(rem_o);
        reserve_map_charged(cell_cache, &s, cache_held)?;
        cell_cache.insert(s, res);
        Ok(res)
    };
    let mut held = Held::new(&limits.budget);
    let mut out: Vec<u64> = Vec::new();
    let mut cur = head;
    let mut seen: FxHashSet<u64> = FxHashSet::default();
    let mut pending: u64 = 0;
    while cur != nil {
        pending += 1;
        if pending >= VISIT_BATCH {
            visit(std::mem::take(&mut pending))?;
            if cancelled(limits) {
                anyhow::bail!("reasoning cancelled");
            }
        }
        if !insert_set_charged(&mut seen, cur, &mut held)? || out.len() > MAX_LEN {
            if pending > 0 {
                visit(pending)?;
            }
            return Ok(None);
        }
        let Some(f) = find_obj(
            memo,
            cur,
            first,
            removed_first,
            &mut cache.old_first,
            cache_held,
            &mut pending,
            visit,
        )?
        else {
            if pending > 0 {
                visit(pending)?;
            }
            return Ok(None);
        };
        push_charged(&mut out, f, &mut held)?;
        let Some(r) = find_obj(
            memo,
            cur,
            rest,
            removed_rest,
            &mut cache.old_rest,
            cache_held,
            &mut pending,
            visit,
        )?
        else {
            if pending > 0 {
                visit(pending)?;
            }
            return Ok(None);
        };
        cur = r;
    }
    if pending > 0 {
        visit(pending)?;
    }
    Ok(Some(out))
}

/// Find every explicit RDF list head whose member sequence changed between the old and
/// new snapshots, walking backward along `rdf:rest` in both snapshots (F16 §7.3).
fn changed_lists(
    c: &Closure,
    inserted: &[Triple],
    removed: &[Triple],
    multi_graph: bool,
    limits: &Limits,
    bound: &Bound,
) -> anyhow::Result<ChangedLists> {
    let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
    changed_lists_metered(c, inserted, removed, multi_graph, limits, &mut visit)
}

fn changed_lists_metered(
    c: &Closure,
    inserted: &[Triple],
    removed: &[Triple],
    multi_graph: bool,
    limits: &Limits,
    visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
) -> anyhow::Result<ChangedLists> {
    if cancelled(limits) {
        anyhow::bail!("reasoning cancelled");
    }
    let budget = &limits.budget;
    let (first, rest, nil) = (c.terms.rdf_first, c.terms.rdf_rest, c.terms.rdf_nil);
    let is_list = |t: &Triple| t[1] == first || t[1] == rest;
    let mut work_held = Held::new(budget);
    let mut old_held = Held::new(budget);
    let mut new_held = Held::new(budget);
    let mut removed_lists_held = Held::new(budget);
    let mut heads: Vec<u64> = Vec::new();
    let mut old_members: FxHashMap<u64, Option<Arc<[u64]>>> = FxHashMap::default();
    let mut new_members: FxHashMap<u64, Option<Arc<[u64]>>> = FxHashMap::default();
    let mut removed_lists: FxHashSet<Triple> = FxHashSet::default();
    let g = &c.graph;
    let mut memo = Memo::default();
    {
        let mut inserted_list: FxHashSet<Triple> = FxHashSet::default();
        let mut removed_first: FxHashMap<u64, RemovedObj> = FxHashMap::default();
        let mut removed_rest: FxHashMap<u64, RemovedObj> = FxHashMap::default();
        let mut removed_rev_rest: FxHashMap<u64, Vec<u64>> = FxHashMap::default();
        let mut affected: FxHashSet<u64> = FxHashSet::default();
        let mut queue: Vec<u64> = Vec::new();
        let mut cell_cache = ListCellCache::default();
        let mut pending: u64 = 0;
        for &t in inserted {
            pending += 1;
            if pending >= VISIT_BATCH {
                visit(std::mem::take(&mut pending))?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            if !is_list(&t) {
                continue;
            }
            insert_set_charged(&mut inserted_list, t, &mut work_held)?;
            if insert_set_charged(&mut affected, t[0], &mut work_held)? {
                push_charged(&mut queue, t[0], &mut work_held)?;
            }
        }
        for &t in removed {
            pending += 1;
            if pending >= VISIT_BATCH {
                visit(std::mem::take(&mut pending))?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            if !is_list(&t) {
                continue;
            }
            insert_set_charged(&mut removed_lists, t, &mut removed_lists_held)?;
            if t[1] == first {
                record_removed_obj(&mut removed_first, t[0], t[2], &mut work_held)?;
            } else {
                record_removed_obj(&mut removed_rest, t[0], t[2], &mut work_held)?;
                reserve_map_charged(&mut removed_rev_rest, &t[2], &mut work_held)?;
                push_charged(
                    removed_rev_rest.entry(t[2]).or_default(),
                    t[0],
                    &mut work_held,
                )?;
            }
            if insert_set_charged(&mut affected, t[0], &mut work_held)? {
                push_charged(&mut queue, t[0], &mut work_held)?;
            }
        }
        visit(std::mem::take(&mut pending))?;
        if cancelled(limits) {
            anyhow::bail!("reasoning cancelled");
        }
        while let Some(cell) = queue.pop() {
            pending += 1;
            if pending >= VISIT_BATCH {
                visit(std::mem::take(&mut pending))?;
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            if let Some(base) = g.base() {
                let mut err: Option<anyhow::Error> = None;
                let mut base_meter = |n: u64| -> anyhow::Result<()> {
                    visit(n)?;
                    if cancelled(limits) {
                        anyhow::bail!("reasoning cancelled");
                    }
                    Ok(())
                };
                base.for_each_with_metered(
                    &mut memo,
                    None,
                    Some(rest),
                    Some(cell),
                    &mut base_meter,
                    |t| match insert_set_charged(&mut affected, t[0], &mut work_held) {
                        Ok(true) => match push_charged(&mut queue, t[0], &mut work_held) {
                            Ok(()) => true,
                            Err(e) => {
                                err = Some(e.into());
                                false
                            }
                        },
                        Ok(false) => true,
                        Err(e) => {
                            err = Some(e.into());
                            false
                        }
                    },
                )?;
                if let Some(e) = err {
                    return Err(e);
                }
            }
            for r in g
                .cands(None, Some(rest), Some(cell), g.offset(), g.len())
                .iter()
            {
                pending += 1;
                if pending >= VISIT_BATCH {
                    visit(std::mem::take(&mut pending))?;
                    if cancelled(limits) {
                        anyhow::bail!("reasoning cancelled");
                    }
                }
                if g.alive(r) && g.flagged(r) {
                    let t = g.triple(r);
                    if t[1] == rest
                        && t[2] == cell
                        && insert_set_charged(&mut affected, t[0], &mut work_held)?
                    {
                        push_charged(&mut queue, t[0], &mut work_held)?;
                    }
                }
            }
            if let Some(prevs) = removed_rev_rest.get(&cell) {
                for &p in prevs {
                    pending += 1;
                    if pending >= VISIT_BATCH {
                        visit(std::mem::take(&mut pending))?;
                        if cancelled(limits) {
                            anyhow::bail!("reasoning cancelled");
                        }
                    }
                    if insert_set_charged(&mut affected, p, &mut work_held)? {
                        push_charged(&mut queue, p, &mut work_held)?;
                    }
                }
            }
        }
        if pending > 0 {
            visit(std::mem::take(&mut pending))?;
        }
        for &h in &affected {
            if cancelled(limits) {
                anyhow::bail!("reasoning cancelled");
            }
            let new_m = new_explicit_list(
                g,
                &mut memo,
                h,
                first,
                rest,
                nil,
                &mut cell_cache,
                &mut work_held,
                limits,
                visit,
            )?;
            let old_m = old_explicit_list(
                g,
                &mut memo,
                h,
                first,
                rest,
                nil,
                &inserted_list,
                &removed_first,
                &removed_rest,
                multi_graph,
                &mut cell_cache,
                &mut work_held,
                limits,
                visit,
            )?;
            let same = old_m == new_m;
            if !same {
                push_charged(&mut heads, h, &mut new_held)?;
            }
            let new_bytes = new_m
                .as_ref()
                .map_or(0, |v| v.len() * size_of::<u64>() + 16);
            new_held.try_grow(new_bytes)?;
            reserve_map_charged(&mut new_members, &h, &mut new_held)?;
            let new_rc = new_m.map(Arc::<[u64]>::from);
            reserve_map_charged(&mut old_members, &h, &mut old_held)?;
            let old_rc = if same {
                new_rc.clone()
            } else {
                let old_bytes = old_m
                    .as_ref()
                    .map_or(0, |v| v.len() * size_of::<u64>() + 16);
                old_held.try_grow(old_bytes)?;
                old_m.map(Arc::<[u64]>::from)
            };
            new_members.insert(h, new_rc);
            old_members.insert(h, old_rc);
            visit(0)?;
        }
    }
    if let Some(base) = g.base() {
        base.add_scans(memo.scans);
    }
    drop(work_held);
    heads.sort_unstable();
    heads.dedup();
    Ok(ChangedLists {
        heads,
        old_members,
        old_held,
        new_members,
        _new_held: new_held,
        removed_lists,
        removed_lists_held,
    })
}

/// Evaluate list-reading rules over `changed.old_members` to find live derived heads that
/// depended on a changed explicit RDF list and must enter the first deletion frontier.
fn eval_list_rules_old(
    c: &Closure,
    rules: &[CRule],
    changed: &ChangedLists,
    limits: &Limits,
    bound: &Bound,
) -> anyhow::Result<(Vec<Triple>, Held)> {
    let g = &c.graph;
    let abort = AtomicBool::new(false);
    let mut out_held = Held::new(&limits.budget);
    let mut seen_held = Held::new(&limits.budget);
    let mut out: Vec<Triple> = Vec::new();
    let mut seen: FxHashSet<Triple> = FxHashSet::default();
    let visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
    let visit: &engine::Visit<'_> = &visit;
    for r in rules {
        if !engine::reads_lists(r) {
            continue;
        }
        let ranges = vec![(0, g.len()); r.atoms.len()];
        for slot in list_head_slots(r) {
            match slot {
                Slot::Var(lv) => {
                    let Some(steps) = engine::plan_with(r, &ranges, Some(g), None, &[lv]) else {
                        continue;
                    };
                    let mut ev = Eval::new(
                        g,
                        &c.terms,
                        r,
                        &steps,
                        g.len(),
                        &abort,
                        limits.cancel.as_deref(),
                        usize::MAX,
                        Mode::Existing { visit: Some(visit) },
                        &limits.budget,
                    );
                    ev.set_explicit_lists(true);
                    ev.set_list_override(Some(&changed.old_members));
                    let mut b = vec![0u64; r.nvars];
                    for &h in &changed.heads {
                        if cancelled(limits) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        b[lv] = h;
                        ev.run(0, &mut b, None);
                        if let Some(e) = ev.err.take() {
                            return Err(e);
                        }
                        if ev.visits > 0 {
                            bound.add(std::mem::take(&mut ev.visits))?;
                        }
                    }
                    let (found, _h) = ev.take_out();
                    for t in found {
                        if g.position(&t).is_some_and(|row| !c.flagged(row))
                            && insert_set_charged(&mut seen, t, &mut seen_held)?
                        {
                            push_charged(&mut out, t, &mut out_held)?;
                        }
                    }
                    bound.add(0)?;
                }
                Slot::Const(h) if changed.heads.binary_search(&h).is_ok() => {
                    let Some(steps) = engine::plan_with(r, &ranges, Some(g), None, &[]) else {
                        continue;
                    };
                    let mut ev = Eval::new(
                        g,
                        &c.terms,
                        r,
                        &steps,
                        g.len(),
                        &abort,
                        limits.cancel.as_deref(),
                        usize::MAX,
                        Mode::Existing { visit: Some(visit) },
                        &limits.budget,
                    );
                    ev.set_explicit_lists(true);
                    ev.set_list_override(Some(&changed.old_members));
                    let mut b = vec![0u64; r.nvars];
                    ev.run(0, &mut b, None);
                    if let Some(e) = ev.err.take() {
                        return Err(e);
                    }
                    if ev.visits > 0 {
                        bound.add(std::mem::take(&mut ev.visits))?;
                    }
                    let (found, _h) = ev.take_out();
                    for t in found {
                        if g.position(&t).is_some_and(|row| !c.flagged(row))
                            && insert_set_charged(&mut seen, t, &mut seen_held)?
                        {
                            push_charged(&mut out, t, &mut out_held)?;
                        }
                    }
                    bound.add(0)?;
                }
                _ => {}
            }
        }
    }
    drop(seen);
    drop(seen_held);
    Ok((out, out_held))
}

/// Evaluate list-reading rules for `changed.heads` using the new explicit RDF lists and
/// merge any newly derived facts into `c.graph`, deduplicating across rules before
/// counting distinct new rows against `limits.max_inferred` from `inferred_origin`.
fn eval_list_rules_new(
    c: &mut Closure,
    rules: &[CRule],
    changed: &ChangedLists,
    reuse_new_members: bool,
    limits: &Limits,
    inferred_origin: u32,
) -> anyhow::Result<()> {
    let abort = AtomicBool::new(false);
    let mut fresh_held = Held::new(&limits.budget);
    let mut fresh: Vec<Triple> = Vec::new();
    {
        let g = &c.graph;
        #[cfg(test)]
        let _probe_guard = g
            .list_probe
            .enter_phase(crate::graph::ListProbePhase::Replay);
        let already = g.inferred_since(inferred_origin);
        // relation rows count against their own bound, not the limit of triples
        let already_rows = g.relation_rows(inferred_origin);
        let row_bound = crate::graph::relation_row_bound(limits.max_inferred);
        let mut fresh_rows = 0usize;
        let mut seen_held = Held::new(&limits.budget);
        let mut seen: FxHashSet<Triple> = FxHashSet::default();
        let mut memo = Memo::default();
        for r in rules {
            if !engine::reads_lists(r) {
                continue;
            }
            let ranges = vec![(0, g.len()); r.atoms.len()];
            for slot in list_head_slots(r) {
                let rule_name = &r.name;
                let mut admit = |t: Triple| -> anyhow::Result<()> {
                    if g.position(&t).is_some() {
                        return Ok(());
                    }
                    if let Some(base) = g.base()
                        && base.contains_with(&mut memo, &t)?
                    {
                        return Ok(());
                    }
                    if !insert_set_charged(&mut seen, t, &mut seen_held)? {
                        return Ok(());
                    }
                    if crate::ir::lower::is_key(t[1]) {
                        if already_rows.saturating_add(fresh_rows) >= row_bound {
                            return Err(crate::InferredLimitExceeded {
                                limit: limits.max_inferred,
                                context: format!(
                                    " (relation rows of rule '{rule_name}' past their bound of {row_bound})"
                                ),
                            }
                            .into());
                        }
                        fresh_rows += 1;
                    } else if already.saturating_add(fresh.len() - fresh_rows)
                        >= limits.max_inferred
                    {
                        return Err(crate::InferredLimitExceeded {
                            limit: limits.max_inferred,
                            context: format!(" (in rule '{rule_name}')"),
                        }
                        .into());
                    }
                    push_charged(&mut fresh, t, &mut fresh_held)?;
                    Ok(())
                };
                match slot {
                    Slot::Var(lv) => {
                        let Some(steps) = engine::plan_with(r, &ranges, Some(g), None, &[lv])
                        else {
                            continue;
                        };
                        let mut ev = Eval::new(
                            g,
                            &c.terms,
                            r,
                            &steps,
                            g.len(),
                            &abort,
                            limits.cancel.as_deref(),
                            usize::MAX,
                            Mode::NewSink { sink: &mut admit },
                            &limits.budget,
                        );
                        ev.set_explicit_lists(true);
                        if reuse_new_members {
                            ev.set_list_override(Some(&changed.new_members));
                        }
                        ev.set_deadline(limits.deadline);
                        let mut b = vec![0u64; r.nvars];
                        for &h in &changed.heads {
                            if limits.stopped() {
                                return Err(limits.stop_error());
                            }
                            b[lv] = h;
                            ev.run(0, &mut b, None);
                            if let Some(e) = ev.err.take() {
                                return Err(e);
                            }
                            if limits.stopped() {
                                return Err(limits.stop_error());
                            }
                        }
                    }
                    Slot::Const(h) if changed.heads.binary_search(&h).is_ok() => {
                        let Some(steps) = engine::plan_with(r, &ranges, Some(g), None, &[]) else {
                            continue;
                        };
                        let mut ev = Eval::new(
                            g,
                            &c.terms,
                            r,
                            &steps,
                            g.len(),
                            &abort,
                            limits.cancel.as_deref(),
                            usize::MAX,
                            Mode::NewSink { sink: &mut admit },
                            &limits.budget,
                        );
                        ev.set_explicit_lists(true);
                        if reuse_new_members {
                            ev.set_list_override(Some(&changed.new_members));
                        }
                        ev.set_deadline(limits.deadline);
                        let mut b = vec![0u64; r.nvars];
                        ev.run(0, &mut b, None);
                        if let Some(e) = ev.err.take() {
                            return Err(e);
                        }
                        if limits.stopped() {
                            return Err(limits.stop_error());
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(base) = g.base() {
            base.add_scans(memo.scans);
        }
    }
    if !fresh.is_empty() {
        c.graph.try_add_batch(fresh)?;
    }
    drop(fresh_held);
    Ok(())
}

/// Estimate rule-instance visits for a deletion from the removed triples matching each
/// non-operator rule's constant `(s, p, o)` slots and the closure's fan-out (`plans`),
/// to compare against item 798's visit bound (F16 §7.3, replacing `LARGE_DELETION`).
/// Only keys required by active compiled patterns are indexed, and all projection tables
/// are charged to `limits.budget` before growth.
fn estimate_deletion_visits(
    c: &Closure,
    rules: &[CRule],
    plans: &Plans,
    removed: &[Triple],
    limits: &Limits,
) -> anyhow::Result<u64> {
    let g = &c.graph;
    let hi = g.len();
    let total_facts = g.offset() as u64 + g.live() as u64;
    if total_facts == 0 || removed.is_empty() {
        return Ok(0);
    }
    let mut held = Held::new(&limits.budget);
    let mut by_p: FxHashMap<u64, u64> = FxHashMap::default();
    let mut by_ps: FxHashMap<(u64, u64), u64> = FxHashMap::default();
    let mut by_po: FxHashMap<(u64, u64), u64> = FxHashMap::default();
    let mut by_pso: FxHashMap<Triple, u64> = FxHashMap::default();
    let mut by_s: FxHashMap<u64, u64> = FxHashMap::default();
    let mut by_o: FxHashMap<u64, u64> = FxHashMap::default();
    let mut by_so: FxHashMap<(u64, u64), u64> = FxHashMap::default();
    let mut register_pattern = |s: Slot, p: Slot, o: Slot| -> Result<(), BudgetFailure> {
        match (s, p, o) {
            (Slot::Const(ks), Slot::Const(kp), Slot::Const(ko)) => {
                let k = [ks, kp, ko];
                reserve_map_charged(&mut by_pso, &k, &mut held)?;
                by_pso.entry(k).or_insert(0);
            }
            (Slot::Const(ks), Slot::Const(kp), _) => {
                let k = (kp, ks);
                reserve_map_charged(&mut by_ps, &k, &mut held)?;
                by_ps.entry(k).or_insert(0);
            }
            (_, Slot::Const(kp), Slot::Const(ko)) => {
                let k = (kp, ko);
                reserve_map_charged(&mut by_po, &k, &mut held)?;
                by_po.entry(k).or_insert(0);
            }
            (_, Slot::Const(kp), _) => {
                reserve_map_charged(&mut by_p, &kp, &mut held)?;
                by_p.entry(kp).or_insert(0);
            }
            (Slot::Const(ks), _, Slot::Const(ko)) => {
                let k = (ks, ko);
                reserve_map_charged(&mut by_so, &k, &mut held)?;
                by_so.entry(k).or_insert(0);
            }
            (Slot::Const(ks), _, _) => {
                reserve_map_charged(&mut by_s, &ks, &mut held)?;
                by_s.entry(ks).or_insert(0);
            }
            (_, _, Slot::Const(ko)) => {
                reserve_map_charged(&mut by_o, &ko, &mut held)?;
                by_o.entry(ko).or_insert(0);
            }
            _ => {}
        }
        Ok(())
    };
    for (ri, r) in rules.iter().enumerate() {
        if !plans.forward[ri].is_empty() {
            for (d, a) in r.atoms.iter().enumerate() {
                if plans.forward[ri][d].is_some() {
                    register_pattern(a.s, a.p, a.o)?;
                }
            }
        }
        for (hi_head, h) in r.head.iter().enumerate() {
            if plans.back[ri].get(hi_head).is_some_and(Option::is_some)
                && let CHead::Triple(s, p, o) = *h
            {
                register_pattern(s, p, o)?;
            }
        }
    }
    for (idx, &t) in removed.iter().enumerate() {
        if (idx & (VISIT_BATCH as usize - 1)) == 0 && cancelled(limits) {
            anyhow::bail!("reasoning cancelled");
        }
        let [s, p, o] = t;
        if !by_p.is_empty()
            && let Some(cnt) = by_p.get_mut(&p)
        {
            *cnt += 1;
        }
        if !by_ps.is_empty()
            && let Some(cnt) = by_ps.get_mut(&(p, s))
        {
            *cnt += 1;
        }
        if !by_po.is_empty()
            && let Some(cnt) = by_po.get_mut(&(p, o))
        {
            *cnt += 1;
        }
        if !by_pso.is_empty()
            && let Some(cnt) = by_pso.get_mut(&t)
        {
            *cnt += 1;
        }
        if !by_s.is_empty()
            && let Some(cnt) = by_s.get_mut(&s)
        {
            *cnt += 1;
        }
        if !by_o.is_empty()
            && let Some(cnt) = by_o.get_mut(&o)
        {
            *cnt += 1;
        }
        if !by_so.is_empty()
            && let Some(cnt) = by_so.get_mut(&(s, o))
        {
            *cnt += 1;
        }
    }
    let total_removed = removed.len() as u64;
    let count_matching = |s: Slot, p: Slot, o: Slot| -> u64 {
        match (s, p, o) {
            (Slot::Const(ks), Slot::Const(kp), Slot::Const(ko)) => {
                by_pso.get(&[ks, kp, ko]).copied().unwrap_or(0)
            }
            (Slot::Const(ks), Slot::Const(kp), _) => by_ps.get(&(kp, ks)).copied().unwrap_or(0),
            (_, Slot::Const(kp), Slot::Const(ko)) => by_po.get(&(kp, ko)).copied().unwrap_or(0),
            (_, Slot::Const(kp), _) => by_p.get(&kp).copied().unwrap_or(0),
            (Slot::Const(ks), _, Slot::Const(ko)) => by_so.get(&(ks, ko)).copied().unwrap_or(0),
            (Slot::Const(ks), _, _) => by_s.get(&ks).copied().unwrap_or(0),
            (_, _, Slot::Const(ko)) => by_o.get(&ko).copied().unwrap_or(0),
            _ => total_removed,
        }
    };
    let dist_p = g.distinct_predicates().max(1) as u64;
    let dist_s = g.distinct_subjects().max(1) as u64;
    let dist_o = g.distinct_objects().max(1) as u64;
    let avg_p = total_facts.div_ceil(dist_p).max(1);

    let max_nvars = rules.iter().map(|r| r.nvars).max().unwrap_or(0);
    if max_nvars > 16 {
        held.try_grow(max_nvars * size_of::<bool>())?;
    }
    let mut var_bound: smallvec::SmallVec<[bool; 16]> = smallvec::smallvec![false; max_nvars];
    if var_bound.spilled() && var_bound.capacity() > max_nvars {
        held.try_grow((var_bound.capacity() - max_nvars) * size_of::<bool>())?;
    }

    let plan_fanout = |var_bound: &mut [bool],
                       r: &CRule,
                       steps: &[Step],
                       skip_atom: Option<usize>,
                       pre: &[usize]|
     -> u64 {
        let bound = &mut var_bound[..r.nvars];
        bound.fill(false);
        let bind = |s: Slot, b: &mut [bool]| {
            if let Slot::Var(v) = s {
                b[v] = true;
            }
        };
        if let Some(d) = skip_atom {
            let a = &r.atoms[d];
            bind(a.s, bound);
            bind(a.p, bound);
            bind(a.o, bound);
        }
        for &v in pre {
            bound[v] = true;
        }
        let is_bound = |s: Slot, b: &[bool]| match s {
            Slot::Const(_) => true,
            Slot::Var(v) => b[v],
            Slot::Any => false,
        };
        let mut fanout = 1u64;
        for step in steps {
            let atom = match *step {
                Step::Atom { atom, .. } => atom,
                Step::Builtin(bi) => {
                    for &v in &r.builtins[bi].outputs {
                        bound[v] = true;
                    }
                    continue;
                }
            };
            if skip_atom == Some(atom) {
                continue;
            }
            let a = &r.atoms[atom];
            let sb = is_bound(a.s, bound);
            let ob = is_bound(a.o, bound);
            let est = match a.p {
                Slot::Const(p) => {
                    let n = g.count_p(p, 0, hi) as u64;
                    if n == 0 {
                        return 0;
                    }
                    let (ds, do_) = g.pstats(p);
                    match (sb, ob) {
                        (true, true) => 1,
                        (true, false) => n.div_ceil(ds.max(1) as u64).max(1),
                        (false, true) => n.div_ceil(do_.max(1) as u64).max(1),
                        (false, false) => n,
                    }
                }
                Slot::Var(vp) if bound[vp] => match (sb, ob) {
                    (true, true) => 1,
                    (true, false) => avg_p.div_ceil(dist_s).max(1),
                    (false, true) => avg_p.div_ceil(dist_o).max(1),
                    (false, false) => avg_p,
                },
                _ => match (sb, ob) {
                    (true, true) => 1,
                    (true, false) => total_facts.div_ceil(dist_s).max(1),
                    (false, true) => total_facts.div_ceil(dist_o).max(1),
                    (false, false) => total_facts,
                },
            };
            fanout = fanout.saturating_mul(est);
            bind(a.s, bound);
            bind(a.p, bound);
            bind(a.o, bound);
        }
        fanout
    };

    let mut total = 0u64;
    // 1. Forward consequence fan-out for non-operator rules matching removed triples.
    for (ri, r) in rules.iter().enumerate() {
        if plans.forward[ri].is_empty() {
            continue;
        }
        for (d, a) in r.atoms.iter().enumerate() {
            let Some(steps) = plans.forward[ri][d].as_deref() else {
                continue;
            };
            let count = count_matching(a.s, a.p, a.o);
            if count == 0 {
                continue;
            }
            let f = plan_fanout(&mut var_bound, r, steps, Some(d), &[]);
            total = total.saturating_add(count.saturating_mul(f));
        }
    }
    // 2. Backward proof fan-out for non-operator rule heads matching removed triples.
    let mut add_head = |ri: usize, hi_head: usize| {
        let Some((steps, pre)) = plans.back[ri][hi_head].as_ref() else {
            return;
        };
        let CHead::Triple(hs, hp, ho) = rules[ri].head[hi_head] else {
            return;
        };
        let count = count_matching(hs, hp, ho);
        if count == 0 {
            return;
        }
        let f = plan_fanout(&mut var_bound, &rules[ri], steps, None, pre);
        total = total.saturating_add(count.saturating_mul(f));
    };
    for list in plans.by_pred.values() {
        for &(ri, hi_head) in list {
            add_head(ri, hi_head);
        }
    }
    for &(ri, hi_head) in &plans.any_pred {
        add_head(ri, hi_head);
    }
    Ok(total)
}

/// Re-derive any fact deleted during Phase 1 after its proof search touched a surviving
/// unproved fact of an operator-governed predicate, once saturation has re-closed the
/// operator relations. Repeats until quiescent, respecting `limits.max_inferred` from
/// `inferred_origin` and cumulative `limits.max_iterations`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn revive_overdeleted(
    c: &mut Closure,
    rules: &[CRule],
    plans: &Plans,
    limits: &Limits,
    inferred_origin: u32,
    candidates: &mut Vec<Triple>,
    iterations: &mut usize,
) -> anyhow::Result<()> {
    candidates.sort_unstable();
    candidates.dedup();
    let abort = AtomicBool::new(false);
    loop {
        // A failed read must not keep a candidate: the store may hold it as an explicit
        // fact, which the derived tier must not hold as well.
        let mut failed = None;
        candidates.retain(|t| {
            failed.is_none()
                && match c.graph.try_contains(t) {
                    Ok(held) => !held,
                    Err(e) => {
                        failed = Some(e);
                        false
                    }
                }
        });
        if let Some(e) = failed {
            return Err(e.context("reading the input graphs"));
        }
        if candidates.is_empty() {
            break;
        }
        let mut revived_held = Held::new(&limits.budget);
        let mut revived: Vec<Triple> = Vec::new();
        {
            let g = &c.graph;
            let already = g.inferred_since(inferred_origin);
            // relation rows count against their own bound, not the limit of triples
            let already_rows = g.relation_rows(inferred_origin);
            let row_bound = crate::graph::relation_row_bound(limits.max_inferred);
            let mut revived_rows = 0usize;
            for &t in candidates.iter() {
                if cancelled(limits) {
                    anyhow::bail!("reasoning cancelled");
                }
                let mut found = false;
                for (ri, hi) in plans.heads(t[1]) {
                    let Some((steps, pre)) = &plans.back[ri][hi] else {
                        continue;
                    };
                    let rule = &rules[ri];
                    let Some(mut b) = bind_head(rule, hi, pre, t) else {
                        continue;
                    };
                    let failed = {
                        let mut sink = |_: &[Triple], _: &[Triple], _: &[u64]| -> bool {
                            found = true;
                            false
                        };
                        let mut ev = Eval::new(
                            g,
                            &c.terms,
                            rule,
                            steps,
                            g.len(),
                            &abort,
                            limits.cancel.as_deref(),
                            usize::MAX,
                            Mode::Instances {
                                head: hi,
                                target: t,
                                sink: &mut sink,
                            },
                            &limits.budget,
                        );
                        ev.run(0, &mut b, None);
                        ev.err.take()
                    };
                    if let Some(e) = failed {
                        return Err(e);
                    }
                    if found {
                        break;
                    }
                }
                if found {
                    if crate::ir::lower::is_key(t[1]) {
                        if already_rows.saturating_add(revived_rows) >= row_bound {
                            return Err(crate::InferredLimitExceeded {
                                limit: limits.max_inferred,
                                context: format!(
                                    " (reviving over-deleted relation rows past their bound of {row_bound})"
                                ),
                            }
                            .into());
                        }
                        revived_rows += 1;
                    } else if already.saturating_add(revived.len() - revived_rows)
                        >= limits.max_inferred
                    {
                        return Err(crate::InferredLimitExceeded {
                            limit: limits.max_inferred,
                            context: " (reviving over-deleted facts)".into(),
                        }
                        .into());
                    }
                    push_charged(&mut revived, t, &mut revived_held)?;
                }
            }
        }
        if revived.is_empty() {
            break;
        }
        let start = c.graph.len();
        c.graph.try_add_batch(revived)?;
        drop(revived_held);
        let o = match engine::run_from(
            &mut c.graph,
            rules,
            &c.terms,
            limits,
            Some(start),
            None,
            engine::Origin {
                base_len: Some(inferred_origin),
                iterations: *iterations,
                lists: None,
                same_as_compression: None,
                compact_sym_trans: None,
                record_base: 0,
            },
        ) {
            Ok(o) => o,
            Err(e) if e.is::<crate::closure::Restart>() => {
                return Err(Fallback(crate::contract::FallbackReason::ListMutation {
                    detail: "an RDF list fact was derived".into(),
                })
                .into());
            }
            Err(e) => return Err(e),
        };
        *iterations = o.iterations;
    }
    Ok(())
}

pub(crate) const INLINE_HEAD_BINDINGS: usize = 16;

/// Bindings of rule `ri`'s head `hi` unified with `t` (only the variables in `pre`), or
/// `None` when a constant differs.
pub(crate) fn bind_head(
    rule: &CRule,
    hi: usize,
    pre: &[usize],
    t: Triple,
) -> Option<smallvec::SmallVec<[u64; INLINE_HEAD_BINDINGS]>> {
    let CHead::Triple(s, p, o) = &rule.head[hi] else {
        return None;
    };
    let mut b = smallvec::smallvec![0u64; rule.nvars];
    for (slot, v) in [(s, t[0]), (p, t[1]), (o, t[2])] {
        match *slot {
            Slot::Const(c) if c != v => return None,
            Slot::Var(x) if pre.contains(&x) => {
                if b[x] != 0 && b[x] != v {
                    return None;
                }
                b[x] = v;
            }
            _ => {}
        }
    }
    Some(b)
}

#[test]
fn cached_deletion_routes_follow_the_budget_and_reject_disabled_atoms() {
    use sparkles_core::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    let terms = Terms::new(store.snapshot());
    let rules = tests::compiled(
        "@prefix ex: <http://ex.org/>.
[r: (?x ex:p ?y) -> (?x ex:q ?y)]",
        &terms,
    );
    let mut graph = Graph::default();
    graph
        .try_add_batch((10_000..20_000).map(|i| [i, 3, 4]))
        .unwrap();
    let mut c = Closure::new(graph, terms).unwrap();
    let mut limits = tests::limits();
    limits.budget = c.graph.budget().clone();
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let index = c.deletion_index(&rules, &plans, &limits).unwrap();
    let bytes = index._held.bytes();
    let previous = index.by_pred.values().next().unwrap().as_ptr();
    let before = c.heap_bytes();
    c.remember_bodies(index);
    assert!(bytes > 0);
    assert_eq!(c.heap_bytes(), before + bytes);
    let budget = Budget::unlimited();
    c.set_budget(&budget).unwrap();
    assert_eq!(budget.used(), c.heap_bytes());
    limits.budget = budget;
    let kept = c.deletion_index(&rules, &plans, &limits).unwrap();
    assert_eq!(kept.by_pred.values().next().unwrap().as_ptr(), previous);
    c.remember_bodies(kept);
    let skipped = Plans::new_without(&mut c.graph, &rules, |_| true).unwrap();
    let rebuilt = c.deletion_index(&rules, &skipped, &limits).unwrap();
    assert!(rebuilt.by_pred.is_empty());
    assert_eq!(c.routing_bytes(), 0);
}

#[cfg(test)]
#[path = "incremental_tests.rs"]
pub(crate) mod tests;
