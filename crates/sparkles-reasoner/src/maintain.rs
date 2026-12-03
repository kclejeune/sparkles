//! Where an incremental run finds the previous closure, and what it keeps for the next.
//!
//! The explicit facts are the union of the input graphs (the default graph unless the run
//! names others). A closure holds them as its base tier, read from the store, and keeps
//! only the derived facts in memory. The previous closure comes from memory when the
//! caller keeps a [`Cache`] (the server does), and otherwise from the dataset: the
//! inferred graph as of the previous run, recovered from its state now and the commit
//! diff since, plus the derived facts that are not valid RDF. Those generalized facts (a literal subject, a
//! blank node predicate) are never written to the inferred graph but can take part in
//! derivations, so a persistent dataset keeps them in `reasoning-generalized.bin`, bound
//! to the run's commit and rules by `reasoning-generalized.json`.

mod diagnostic_summary;
pub use diagnostic_summary::{literal_typings_controlled, literal_typings_controlled_guarded};

use crate::INFERRED_GRAPH;
use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_capacity};
use crate::diagnostics::LiteralTypings;
use crate::facts::Base;
use crate::graph::{Graph, Triple};
use crate::incremental::{Closure, Fallback};
use crate::inputs::GraphRef;
use crate::terms::Terms;
use crate::witness::Witnesses;
use oxrdf::vocab::rdf;
use oxrdf::{GraphName, Literal, NamedNode, Term};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::history::At;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::store::{Chunk, DiffOp, DiffOptions, Generation, Snapshot, Store};
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct CacheSlot {
    kept: Option<Kept>,
    generation: u64,
}

/// The closure of a dataset's last materialization, kept in memory for the next run.
///
/// The closure keeps its derived facts in memory and reads the explicit facts from the
/// snapshot of its commit. A run that updates the closure takes it out and puts the new
/// one back after its commit. Only closures of at most `max_triples` derived facts are
/// kept.
pub struct Cache {
    kept: Mutex<CacheSlot>,
    max_triples: AtomicUsize,
    retained_parent: Option<crate::ParentHandle>,
    #[cfg(test)]
    on_take_detached: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Default of [`Cache::new`]'s limit.
pub const DEFAULT_CACHE_TRIPLES: usize = 10_000_000;

/// The witnesses of one fact of a kept closure (spec F18 §7.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactWitnesses {
    /// the commit whose closure holds the fact
    pub commit: u64,
    /// the minimal kept witnesses, smallest first, and whether others may exist
    /// (`truncated`). `count` is the number of kept witnesses.
    pub annotation: sparkles_incremental::Annotation,
}

impl Default for Cache {
    fn default() -> Cache {
        Cache::new(DEFAULT_CACHE_TRIPLES)
    }
}

impl Cache {
    /// A cache that keeps closures of at most `max_triples` derived facts (0 keeps
    /// none).
    pub fn new(max_triples: usize) -> Cache {
        Cache {
            kept: Mutex::new(CacheSlot {
                kept: None,
                generation: 0,
            }),
            max_triples: AtomicUsize::new(max_triples),
            retained_parent: None,
            #[cfg(test)]
            on_take_detached: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn on_take_detached(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_take_detached.lock() = Some(Box::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn is_locked(&self) -> bool {
        self.kept.is_locked()
    }

    #[cfg(test)]
    pub(crate) fn kept_snap_strong_count(&self) -> Option<usize> {
        self.kept
            .lock()
            .kept
            .as_ref()
            .map(|k| Arc::strong_count(&k.closure.terms.snap))
    }

    /// Charge closures kept in this cache to `parent` instead of holding no retained pool credit.
    pub fn with_retained_parent(mut self, parent: Option<crate::ParentHandle>) -> Cache {
        self.retained_parent = parent;
        self
    }

    pub(crate) fn retained_parent(&self) -> Option<crate::ParentHandle> {
        self.retained_parent.clone()
    }

    /// Change the limit (a kept closure over it is dropped at the next run).
    pub fn set_max_triples(&self, n: usize) {
        self.max_triples.store(n, Ordering::Relaxed);
    }

    /// The largest closure kept, in derived facts.
    pub(crate) fn limit(&self) -> usize {
        self.max_triples.load(Ordering::Relaxed)
    }

    /// Drop the kept closure.
    pub fn clear(&self) {
        self.clear_at_generation(None);
    }

    /// Identify the cache state observed while ordering a facade clear under the writer.
    #[doc(hidden)]
    pub fn generation(&self) -> u64 {
        self.kept.lock().generation
    }

    /// A delayed clear may discard the entry it observed, keeping a replacement
    /// installed by a newer run. Compare and detach under the same cache lock.
    #[doc(hidden)]
    pub fn clear_at_generation(&self, observed: Option<u64>) {
        let old = {
            let mut slot = self.kept.lock();
            if observed.is_some_and(|generation| generation != slot.generation) {
                return;
            }
            slot.generation = slot.generation.wrapping_add(1);
            slot.kept.take()
        };
        drop(old);
    }

    /// The witnesses of `t` in the kept closure: `None` when no closure with witnesses
    /// is kept (see [`crate::ReasonOptions::witnesses`]) or `t` is not one of its facts.
    /// An asserted fact that no rule derives has its own quad as its witness.
    pub fn witnesses(&self, t: &oxrdf::Triple) -> Option<FactWitnesses> {
        let slot = self.kept.lock();
        let k = slot.kept.as_ref()?;
        let w = k.witnesses.as_ref()?;
        let id = |x: &Term| {
            sparkles_core::id::inline_id(x)
                .or_else(|| k.snap.lookup_term(x))
                .map(|i| i.0)
        };
        let f = [
            id(&t.subject.clone().into())?,
            id(&t.predicate.clone().into())?,
            id(&t.object)?,
        ];
        Some(FactWitnesses {
            commit: k.commit,
            annotation: w.report_of(&k.closure, &f)?,
        })
    }

    /// The facts of the kept closure whose kept witnesses name the input quad `key`,
    /// those that a protection hiding that quad has to check first (spec F18 §7.1).
    /// `None` when no closure with witnesses is kept. Generalized facts, which are not
    /// RDF triples, are left out.
    pub fn witness_dependents(
        &self,
        key: &sparkles_incremental::FactKey,
    ) -> Option<(u64, Vec<oxrdf::Triple>)> {
        let slot = self.kept.lock();
        let k = slot.kept.as_ref()?;
        let w = k.witnesses.as_ref()?;
        let terms = &k.closure.terms;
        let out = w
            .dependents(key)
            .into_iter()
            .filter_map(|t| {
                let s = match terms.term(t[0])? {
                    Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                    Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                    _ => return None,
                };
                let Term::NamedNode(p) = terms.term(t[1])? else {
                    return None;
                };
                Some(oxrdf::Triple::new(s, p, terms.term(t[2])?))
            })
            .collect();
        Some((k.commit, out))
    }

    /// What the witnesses of the kept closure hold, when it has them.
    pub fn witness_report(&self) -> Option<crate::WitnessReport> {
        let slot = self.kept.lock();
        slot.kept
            .as_ref()?
            .witnesses
            .as_ref()
            .map(|w| w.report.clone())
    }

    /// Derived facts in the kept closure, and the commit it belongs to.
    pub fn kept(&self) -> Option<(usize, u64)> {
        self.kept
            .lock()
            .kept
            .as_ref()
            .map(|k| (k.closure.graph.live(), k.commit))
    }

    /// Epoch of the kept closure, when one is held in memory.
    pub fn epoch(&self) -> Option<crate::contract::DerivationEpoch> {
        self.kept
            .lock()
            .kept
            .as_ref()
            .map(|k| crate::contract::DerivationEpoch::from_snapshot(&k.snap, k.branch_id))
    }

    /// Take the kept closure out for a run that wants the closure of `want`. A closure of
    /// another dataset, branch, commit or generation, or for other rules or input graphs,
    /// is of no use to the run: unless `preserve_on_mismatch` is set (strict
    /// `IncrementalOnly` refusals), it is dropped, and the run does not fail for its
    /// memory. One the run can use is taken only when its heap fits `budget`, and is
    /// charged there; one that does not fit stays for a later run, and the result is the
    /// error.
    fn take_for(&self, budget: &Arc<Budget>, want: &Want<'_>, preserve_on_mismatch: bool) -> Taken {
        let (taken, taken_gen, mismatch) = {
            let mut slot = self.kept.lock();
            let Some(kept) = slot.kept.as_ref() else {
                return Taken::None;
            };
            if kept.dataset_id != want.dataset_id
                || kept.branch_id != want.branch_id
                || kept.commit != want.since
                || !Arc::ptr_eq(&kept.snap.generation, want.generation)
            {
                if preserve_on_mismatch {
                    (None, 0, Some(Taken::None))
                } else {
                    slot.generation = slot.generation.wrapping_add(1);
                    (slot.kept.take(), 0, Some(Taken::None))
                }
            } else if kept.digest != want.digest {
                if preserve_on_mismatch {
                    (None, 0, Some(Taken::RulesChanged))
                } else {
                    slot.generation = slot.generation.wrapping_add(1);
                    (slot.kept.take(), 0, Some(Taken::RulesChanged))
                }
            } else if kept.inputs != want.inputs {
                if preserve_on_mismatch {
                    (None, 0, Some(Taken::InputsChanged))
                } else {
                    slot.generation = slot.generation.wrapping_add(1);
                    (slot.kept.take(), 0, Some(Taken::InputsChanged))
                }
            } else {
                let generation = slot.generation;
                (slot.kept.take(), generation, None)
            }
        };
        if let Some(outcome) = mismatch {
            drop(taken);
            return outcome;
        }
        let Some(mut kept) = taken else {
            return Taken::None;
        };
        // Hold aside witnesses the run will not update so the transfer does not charge
        // them, while preserving them if admission is refused and the entry is restored.
        let excluded_witnesses = if kept.witnesses.as_ref().map(Witnesses::max) != want.witnesses {
            kept.witnesses.take()
        } else {
            None
        };
        #[cfg(test)]
        if let Some(hook) = self.on_take_detached.lock().take() {
            hook();
        }
        let old_retained = kept.closure.graph.budget().clone();
        let before_used = old_retained.used();
        if preserve_on_mismatch {
            old_retained.pause_trim(true);
        }
        if let Err(e) = kept.transfer_budget(budget) {
            if preserve_on_mismatch {
                old_retained.pause_trim(false);
            }
            if let Some(w) = excluded_witnesses {
                kept.witnesses = Some(w);
            }
            self.restore_at_generation_inner(kept, taken_gen, false);
            return Taken::Refused(
                e.with_context(" (taking the closure kept in memory)".into())
                    .into(),
            );
        }
        if preserve_on_mismatch {
            let released = before_used.saturating_sub(old_retained.used());
            let retained_credit = Held::try_new_exact(&old_retained, released)
                .expect("prior retained credit remained reserved while trim was paused");
            old_retained.pause_trim(false);
            Taken::Kept(Box::new(TakenKept {
                kept,
                slot_generation: taken_gen,
                retained_credit: Some(retained_credit),
                excluded_witnesses,
            }))
        } else {
            drop(excluded_witnesses);
            Taken::Kept(Box::new(TakenKept {
                kept,
                slot_generation: taken_gen,
                retained_credit: None,
                excluded_witnesses: None,
            }))
        }
    }

    fn slot_matches_empty(&self, expected_gen: u64) -> bool {
        let slot = self.kept.lock();
        slot.generation == expected_gen && slot.kept.is_none()
    }

    fn restore_at_generation(&self, k: Kept, expected_gen: u64) -> bool {
        self.restore_at_generation_inner(k, expected_gen, true)
    }

    fn restore_at_generation_inner(&self, k: Kept, expected_gen: u64, check_limit: bool) -> bool {
        if check_limit && k.closure.graph.live() > self.max_triples.load(Ordering::Relaxed) {
            drop(k);
            return false;
        }
        let displaced = {
            let mut slot = self.kept.lock();
            if slot.generation == expected_gen && slot.kept.is_none() {
                slot.kept = Some(k);
                None
            } else {
                Some(k)
            }
        };
        let restored = displaced.is_none();
        drop(displaced);
        restored
    }

    fn put(&self, k: Kept) {
        if k.closure.graph.live() > self.max_triples.load(Ordering::Relaxed) {
            drop(k);
            return;
        }
        let old = {
            let mut slot = self.kept.lock();
            slot.generation = slot.generation.wrapping_add(1);
            slot.kept.replace(k)
        };
        drop(old);
    }
}

/// The state a run needs the kept closure to be the materialization of.
struct Want<'a> {
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    since: u64,
    generation: &'a Arc<Generation>,
    digest: u64,
    inputs: &'a [GraphRef],
    /// the bound of witnesses the run keeps: kept witnesses with another bound are of no
    /// use to it
    witnesses: Option<usize>,
}

/// A kept entry detached by [`Cache::take_for`], carrying its slot generation token and,
/// when rollback preservation is active, its already-reserved retained credit and any
/// prior witnesses excluded from the active run.
struct TakenKept {
    kept: Kept,
    slot_generation: u64,
    retained_credit: Option<Held>,
    excluded_witnesses: Option<Witnesses>,
}

/// What [`Cache::take_for`] found.
enum Taken {
    /// no closure is kept, or one of another dataset, branch, commit or generation
    None,
    /// the kept closure is for other rules
    RulesChanged,
    /// the kept closure is for other input graphs
    InputsChanged,
    /// the kept closure does not fit the budget, and stays
    Refused(anyhow::Error),
    Kept(Box<TakenKept>),
}

pub(crate) struct Kept {
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    /// the commit the closure is the materialization of
    commit: u64,
    digest: u64,
    /// the input graphs, sorted
    inputs: Vec<GraphRef>,
    /// the snapshot at `commit`
    snap: Arc<Snapshot>,
    closure: Closure,
    /// the witnesses of the closure's facts, when the run kept them
    witnesses: Option<Witnesses>,
    generalized: FxHashSet<Triple>,
    /// the generalized facts as saved with the dataset for `commit`
    saved: Option<SavedMeta>,
    /// `true` when this entry was reconstructed from RDF triples after an abort and
    /// therefore lacks internal relation facts; the next incremental pass must rebuild
    /// relation facts from the program's relation part before deletion.
    needs_relation_rebuild: bool,
    /// retained charge for `generalized`, declared after it so payload drops first
    generalized_held: Held,
}

impl Kept {
    /// Atomically validate, reserve once on `budget`, and commit credit for the closure,
    /// its witnesses, and its generalized facts without dropping a probe reservation.
    fn transfer_budget(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        let mut prepared = Held::new(budget);
        self.transfer_budget_using(budget, &mut prepared)?;
        debug_assert_eq!(prepared.bytes(), 0);
        drop(prepared);
        Ok(())
    }

    /// Like [`transfer_budget`](Self::transfer_budget), consuming already-reserved credit
    /// from `prepared` on `budget` before requesting any additional bytes from `budget`.
    fn transfer_budget_using(
        &mut self,
        budget: &Arc<Budget>,
        prepared: &mut Held,
    ) -> Result<(), BudgetFailure> {
        debug_assert!(Arc::ptr_eq(prepared.budget(), budget));
        let closure_plan = self.closure.plan_budget_transfer(budget)?;
        let witness_plan = match &self.witnesses {
            Some(w) => w.plan_budget_transfer(budget)?,
            None => None,
        };
        let gen_source = self.generalized_held.budget().clone();
        let gen_plan = if Arc::ptr_eq(&gen_source, budget) {
            None
        } else {
            let bytes = set_bytes(&self.generalized);
            if bytes != 0
                && gen_source.parent().is_some()
                && budget.parent().is_some()
                && gen_source.domain() != budget.domain()
            {
                return Err(BudgetFailure::parent(
                    sparkles_budget::ParentRefused::ForeignDomain,
                ));
            }
            Some(bytes)
        };
        let total = closure_plan
            .total
            .checked_add(witness_plan.unwrap_or(0))
            .and_then(|n| n.checked_add(gen_plan.unwrap_or(0)))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        if total > prepared.bytes() {
            let extra = Held::try_new_exact(budget, total - prepared.bytes())?;
            prepared.absorb(extra);
        }
        self.closure
            .apply_budget_transfer(closure_plan, budget, prepared);
        if let Some(w) = self.witnesses.as_mut() {
            w.apply_budget_transfer(witness_plan, prepared);
        }
        if let Some(gen_bytes) = gen_plan {
            let old_gen = std::mem::replace(&mut self.generalized_held, prepared.split(gen_bytes));
            drop(old_gen);
        }
        Ok(())
    }
}

/// Receipt allowing [`Cache`] restoration on a pre-commit abort or strict refusal after
/// a kept closure was taken out for in-place update.
pub(crate) struct PriorCacheReceipt {
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    commit: u64,
    digest: u64,
    inputs: Vec<GraphRef>,
    snap: Arc<Snapshot>,
    generalized_keys: Vec<[Vec<u8>; 3]>,
    witnesses: Option<Witnesses>,
    saved: Option<SavedMeta>,
    /// Slot generation observed when the prior entry was detached from `Cache`.
    slot_generation: u64,
    /// Already-reserved retained credit held on the prior entry's retained budget so
    /// rollback succeeds even when a shared retained parent is contended.
    retained_credit: Option<Held>,
}

/// Restore a prior in-memory cache entry at `receipt.snap` after an aborted update or
/// pre-commit verification failure so a subsequent strict retry stays usable, preserving
/// witnesses, marking internal relation facts for rebuild, leaving `closure.defaults`
/// as `None` so `default_geometry_changes` reconstructs both synthetic GeoSPARQL defaults
/// and their explicit flags on the next incremental run, reusing the reserved retained
/// credit, and respecting `receipt.slot_generation`.
pub(crate) fn restore_prior(cache: Option<&Cache>, mut receipt: PriorCacheReceipt) {
    let Some(cache) = cache else {
        return;
    };
    if !cache.slot_matches_empty(receipt.slot_generation) {
        return;
    }
    let unlimited = Budget::unlimited();
    let Ok(terms) = Terms::new_in(receipt.snap.clone(), &unlimited) else {
        return;
    };
    let mut generalized = FxHashSet::default();
    for k in &receipt.generalized_keys {
        let Ok(s) = terms.try_id_for_key(&k[0]) else {
            return;
        };
        let Ok(p) = terms.try_id_for_key(&k[1]) else {
            return;
        };
        let Ok(o) = terms.try_id_for_key(&k[2]) else {
            return;
        };
        generalized.insert([s, p, o]);
    }
    let ids = input_ids(&receipt.snap, None, &receipt.inputs);
    let Ok(mut closure) = reconstruct(
        &receipt.snap,
        terms,
        &Changes::default(),
        &generalized,
        &ids,
        &unlimited,
    ) else {
        return;
    };
    if closure.settle().is_err() {
        return;
    }
    let _ = closure.graph.ensure_index(true, true);
    let _ = closure.graph.ensure_index(false, true);
    let (kept_budget, mut prepared) = match receipt.retained_credit.take() {
        Some(credit) => (credit.budget().clone(), credit),
        None => {
            let b = Budget::retained(None, cache.retained_parent());
            let h = Held::new(&b);
            (b, h)
        }
    };
    let Ok(closure_plan) = closure.plan_budget_transfer(&kept_budget) else {
        return;
    };
    let witness_plan = match &receipt.witnesses {
        Some(w) => match w.plan_budget_transfer(&kept_budget) {
            Ok(plan) => plan,
            Err(_) => return,
        },
        None => None,
    };
    let gen_bytes = set_bytes(&generalized);
    let Some(total) = closure_plan
        .total
        .checked_add(witness_plan.unwrap_or(0))
        .and_then(|n| n.checked_add(gen_bytes))
    else {
        return;
    };
    if total > prepared.bytes() {
        let Ok(extra) = Held::try_new_exact(&kept_budget, total - prepared.bytes()) else {
            return;
        };
        prepared.absorb(extra);
    }
    closure.apply_budget_transfer(closure_plan, &kept_budget, &mut prepared);
    if let Some(w) = receipt.witnesses.as_mut() {
        w.apply_budget_transfer(witness_plan, &mut prepared);
    }
    let generalized_held = prepared.split(gen_bytes);
    drop(prepared);
    let _ = cache.restore_at_generation(
        Kept {
            dataset_id: receipt.dataset_id,
            branch_id: receipt.branch_id,
            commit: receipt.commit,
            digest: receipt.digest,
            inputs: receipt.inputs,
            snap: receipt.snap,
            closure,
            witnesses: receipt.witnesses,
            generalized,
            saved: receipt.saved,
            needs_relation_rebuild: true,
            generalized_held,
        },
        receipt.slot_generation,
    );
}

/// Park an unmutated [`TakenKept`] back into `cache` after migrating its budget charges
/// off the aborted run's work budget onto the reserved retained budget, respecting the
/// detached slot generation token.
fn return_unmutated(cache: Option<&Cache>, mut taken: TakenKept) {
    let Some(cache) = cache else {
        return;
    };
    if !cache.slot_matches_empty(taken.slot_generation) {
        return;
    }
    if let Some(w) = taken.excluded_witnesses.take() {
        taken.kept.witnesses = Some(w);
    }
    let (kept_budget, mut prepared) = match taken.retained_credit.take() {
        Some(credit) => (credit.budget().clone(), credit),
        None => {
            let b = Budget::retained(None, cache.retained_parent());
            let h = Held::new(&b);
            (b, h)
        }
    };
    if taken
        .kept
        .transfer_budget_using(&kept_budget, &mut prepared)
        .is_ok()
    {
        drop(prepared);
        let _ = cache.restore_at_generation(taken.kept, taken.slot_generation);
    }
}

/// The changes of the union of the input graphs and of the inferred graph between two
/// commits, as ids of the later one (or local ids for terms it lacks).
#[derive(Default)]
pub(crate) struct Changes {
    pub base_added: Vec<Triple>,
    pub base_removed: Vec<Triple>,
    /// with several input graphs, the triples that an input graph gained or lost while
    /// the union kept or lacked them: their place in a scan of the base tier changed
    pub base_moved: Vec<Triple>,
    pub inferred_added: Vec<Triple>,
    pub inferred_removed: Vec<Triple>,
}

/// The previous closure, ready for an update.
pub(crate) struct Previous {
    pub closure: Closure,
    /// the witnesses of the previous closure, when they are kept with it in memory
    pub witnesses: Option<Witnesses>,
    pub generalized: FxHashSet<Triple>,
    pub changes: Changes,
    /// `memory` or `store`
    pub source: &'static str,
    /// the generalized facts as the dataset keeps them, when read from it
    pub saved: Option<SavedMeta>,
    /// the charge of the changes and the generalized facts
    pub held: Held,
    /// rollback receipt when the closure was taken from an in-memory [`Cache`]
    pub prior_receipt: Option<PriorCacheReceipt>,
    /// `true` when internal relation facts must be rebuilt before deletion
    pub needs_relation_rebuild: bool,
}

/// Find the closure of the materialization at commit `since`, and the changes from
/// there to `snap`.
/// The changes from commit `since` to `snap`, read before the writer lock is taken (the
/// commit diff takes it): from the commit diff, or from the deltas of the closure kept
/// for `since` when the diff cannot reach it (in-memory datasets keep no log). `Err`
/// says why neither can.
pub(crate) fn changes(
    store: &Store,
    since: u64,
    snap: &Arc<Snapshot>,
    cache: Option<&Cache>,
    inputs: &[GraphRef],
    budget: &Arc<Budget>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> anyhow::Result<Result<RawChanges, String>> {
    let admission = Staging::new(budget, cancel);
    // the log of the snapshot's generation gives the changes as its ids, without their
    // terms; other histories give them as terms
    match logged_ids(store, since, snap, inputs, &admission) {
        Ok(Some(raw)) => return Ok(Ok(admission.finish(raw))),
        Ok(None) => {}
        Err(e) => admission.refuse(&e)?,
    }
    drop(admission);
    let admission = Staging::new(budget, cancel);
    let e = match logged_changes(store, since, snap.commit, inputs, &admission) {
        Ok(raw) => return Ok(Ok(admission.finish(raw))),
        Err(e) => {
            admission.refuse(&e)?;
            e
        }
    };
    drop(admission);
    match kept_changes(store, since, snap, cache, inputs, budget, cancel)? {
        Some(raw) => Ok(raw),
        None => Ok(Err(format!(
            "commit {since} cannot be compared with the head: {e:#}"
        ))),
    }
}

fn refuse_staging_error(error: &anyhow::Error) -> anyhow::Result<()> {
    if let Some(error) = BudgetFailure::from_anyhow(error) {
        return Err(error.into());
    }
    match error.downcast_ref::<sparkles_core::Error>() {
        Some(sparkles_core::Error::BudgetExceeded(b)) => {
            Err(sparkles_core::Error::BudgetExceeded(*b).into())
        }
        Some(sparkles_core::Error::Cancelled) => Err(sparkles_core::Error::Cancelled.into()),
        _ => Ok(()),
    }
}

struct Staging {
    held: std::cell::RefCell<Held>,
    opts: DiffOptions,
    /// The run's own limit refused a charge. The diff callbacks can only return a
    /// core error, so the run's error is kept here for [`Staging::refuse`].
    local_refusal: std::cell::RefCell<Option<crate::budget::MemoryExceeded>>,
}

impl Staging {
    fn new(budget: &Arc<Budget>, cancel: Option<&Arc<std::sync::atomic::AtomicBool>>) -> Self {
        Self {
            held: std::cell::RefCell::new(Held::new(budget)),
            opts: DiffOptions {
                cancel: cancel.cloned(),
                ..Default::default()
            },
            local_refusal: std::cell::RefCell::new(None),
        }
    }

    /// Whether a failed staging attempt must fail the run. A refusal of the run's
    /// own limit fails it with the run's memory error, as other charges of the run do.
    fn refuse(&self, error: &anyhow::Error) -> anyhow::Result<()> {
        if let Some(local) = self.local_refusal.borrow_mut().take() {
            return Err(BudgetFailure::Local(local).into());
        }
        refuse_staging_error(error)
    }

    fn admit(&self, bytes: u64) -> sparkles_core::Result<()> {
        let mut held = self.held.borrow_mut();
        held.try_grow(bytes as usize).map_err(|error| match error {
            BudgetFailure::Local(local) => {
                let limit = local.limit;
                self.local_refusal.borrow_mut().get_or_insert(local);
                sparkles_core::Error::BudgetExceeded(sparkles_core::error::Budget {
                    kind: sparkles_core::error::BudgetKind::Memory,
                    limit: limit as u64,
                    requested: (held.budget().used() as u64).saturating_add(bytes),
                })
            }
            error => crate::query::memory_error(error, "staging materialization changes"),
        })
    }

    fn release(&self, bytes: u64) {
        self.held.borrow_mut().shrink(bytes as usize);
    }

    fn finish(self, data: RawChangeData) -> RawChanges {
        RawChanges {
            data,
            held: self.held.into_inner(),
        }
    }
}

pub(crate) struct RawChanges {
    data: RawChangeData,
    held: Held,
}

/// The changes from `since` to `snap` from the deltas of the closure kept for `since`,
/// when it is kept and `snap` is of the same generation. This takes no lock.
pub(crate) fn kept_changes(
    store: &Store,
    since: u64,
    snap: &Arc<Snapshot>,
    cache: Option<&Cache>,
    inputs: &[GraphRef],
    budget: &Arc<Budget>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> anyhow::Result<Option<Result<RawChanges, String>>> {
    let old = cache.and_then(|c| {
        let slot = c.kept.lock();
        slot.kept
            .as_ref()
            .filter(|k| {
                k.dataset_id == store.dataset_id()
                    && k.branch_id == store.branch_id()
                    && k.commit == since
                    && Arc::ptr_eq(&k.snap.generation, &snap.generation)
            })
            .map(|k| k.snap.clone())
    });
    let Some(old) = old else {
        return Ok(None);
    };
    let admission = Staging::new(budget, cancel);
    match delta_changes(&old, snap, inputs, &admission) {
        Ok(raw) => Ok(Some(Ok(admission.finish(raw)))),
        Err(e) => {
            admission.refuse(&e)?;
            Ok(Some(Err(e.to_string())))
        }
    }
}

/// The heap of a set of facts.
fn set_bytes(s: &FxHashSet<Triple>) -> usize {
    table_bytes(s.capacity(), size_of::<Triple>())
}

impl Changes {
    fn heap_bytes(&self) -> usize {
        (self.base_added.capacity()
            + self.base_removed.capacity()
            + self.base_moved.capacity()
            + self.inferred_added.capacity()
            + self.inferred_removed.capacity())
            * size_of::<Triple>()
    }
}

/// Find the closure of the materialization at commit `since`, for an update with the
/// `raw` changes from there to `snap`, charged to `budget`. Its base tier is the input
/// graphs of `snap`, `ids` in the order the run resolved them.
///
/// A closure kept in memory for this dataset, commit, generation, rules and inputs is
/// taken out of the cache only when its heap fits the budget, and otherwise stays there
/// and this run fails. A kept closure for another state is dropped. Once taken, the
/// closure is changed by the run, so a run that fails later drops it. A closure read
/// from the store is charged before each buffer is allocated.
#[allow(clippy::too_many_arguments)]
pub(crate) fn previous(
    store: &Store,
    snap: &Arc<Snapshot>,
    since: u64,
    digest: u64,
    inputs: &[GraphRef],
    run_ids: &[Id],
    cache: Option<&Cache>,
    raw: Result<RawChanges, String>,
    budget: &Arc<Budget>,
    witnesses: Option<usize>,
    preserve_cache_on_mismatch: bool,
) -> anyhow::Result<Previous> {
    let dataset_id = store.dataset_id();
    let branch_id = store.branch_id();
    let rules_changed = || Fallback(crate::contract::FallbackReason::ProgramChanged);
    let inputs_changed = || Fallback(crate::contract::FallbackReason::InputsChanged);
    let ids = input_ids(snap, None, inputs);
    let want = Want {
        dataset_id,
        branch_id,
        since,
        generation: &snap.generation,
        digest,
        inputs,
        witnesses,
    };
    let kept = match cache.map_or(Taken::None, |c| {
        c.take_for(budget, &want, preserve_cache_on_mismatch)
    }) {
        Taken::None => None,
        Taken::RulesChanged => return Err(rules_changed().into()),
        Taken::InputsChanged => return Err(inputs_changed().into()),
        Taken::Refused(e) => return Err(e),
        Taken::Kept(k) => Some(*k),
    };
    if let Some(taken) = kept {
        let raw = match raw {
            Ok(r) => r,
            Err(reason) => {
                if preserve_cache_on_mismatch {
                    return_unmutated(cache, taken);
                }
                return Err(
                    Fallback(crate::contract::FallbackReason::DeltaUnavailable { reason }).into(),
                );
            }
        };
        let cloned_witnesses = if preserve_cache_on_mismatch && taken.excluded_witnesses.is_none() {
            match taken.kept.witnesses.as_ref() {
                Some(w) => match w.try_clone_with_budget(budget) {
                    Ok(copy) => Some(copy),
                    Err(e) => {
                        return_unmutated(cache, taken);
                        return Err(e.into());
                    }
                },
                None => None,
            }
        } else {
            None
        };
        let TakenKept {
            kept: k,
            slot_generation,
            retained_credit,
            excluded_witnesses,
        } = taken;
        let Kept {
            dataset_id: kept_ds,
            branch_id: kept_branch,
            commit: kept_commit,
            digest: kept_digest,
            inputs: kept_inputs,
            snap: kept_snap,
            mut closure,
            mut witnesses,
            mut generalized,
            saved,
            needs_relation_rebuild,
            generalized_held,
        } = k;
        let mut held = generalized_held;
        let prior_receipt = preserve_cache_on_mismatch.then(|| {
            let generalized_keys: Vec<[Vec<u8>; 3]> = generalized
                .iter()
                .filter_map(|t| {
                    Some([
                        closure.terms.key_of(t[0])?,
                        closure.terms.key_of(t[1])?,
                        closure.terms.key_of(t[2])?,
                    ])
                })
                .collect();
            PriorCacheReceipt {
                dataset_id: kept_ds,
                branch_id: kept_branch,
                commit: kept_commit,
                digest: kept_digest,
                inputs: kept_inputs,
                snap: kept_snap,
                generalized_keys,
                witnesses: excluded_witnesses.or(cloned_witnesses),
                saved: saved.clone(),
                slot_generation,
                retained_credit,
            }
        });
        let moved = match closure.terms.rebase(snap.clone()) {
            Ok(m) => m,
            Err(e) => {
                if let Some(r) = prior_receipt {
                    restore_prior(cache, r);
                }
                return Err(e.into());
            }
        };
        if let Err(e) = closure.remap(&moved) {
            if let Some(r) = prior_receipt {
                restore_prior(cache, r);
            }
            return Err(e.into());
        }
        if let Some(w) = witnesses.as_mut() {
            w.remap(&moved);
        }
        let old_lookups = match closure.set_inputs(snap.clone(), run_ids) {
            Ok(l) => l,
            Err(e) => {
                if let Some(r) = prior_receipt {
                    restore_prior(cache, r);
                }
                return Err(e);
            }
        };
        if let Err(e) = remap_set(&mut generalized, &moved, None) {
            if let Some(r) = prior_receipt {
                restore_prior(cache, r);
            }
            return Err(e.into());
        }
        if let Err(e) = held.set(set_bytes(&generalized)) {
            if let Some(r) = prior_receipt {
                restore_prior(cache, r);
            }
            return Err(e.into());
        }
        let changes = match raw.resolve(&closure.terms, snap, &ids, &mut held) {
            Ok(c) => c,
            Err(e) => {
                if let Some(r) = prior_receipt {
                    restore_prior(cache, r);
                }
                return Err(e);
            }
        };
        // the remembered lookups follow the changes: with one input graph they take them
        // in, and with several the answers they touch are dropped
        if let Some(mut l) = old_lookups {
            let single = closure.graph.base().is_some_and(|b| b.one_graph());
            if single {
                l.update(
                    &changes.base_added,
                    &changes.base_removed,
                    crate::facts::rank,
                );
            } else {
                l.forget(
                    changes
                        .base_added
                        .iter()
                        .chain(&changes.base_removed)
                        .chain(&changes.base_moved),
                );
            }
            closure.put_lookups(l);
        }
        if let Err(e) = closure.settle().and_then(|()| budget.check()) {
            if let Some(r) = prior_receipt {
                restore_prior(cache, r);
            }
            return Err(e.into());
        }
        return Ok(Previous {
            closure,
            witnesses,
            generalized,
            changes,
            source: "memory",
            saved,
            held,
            prior_receipt,
            needs_relation_rebuild,
        });
    }
    let Some(root) = store.root() else {
        return Err(Fallback(crate::contract::FallbackReason::NoPriorState {
            since,
            detail: "no closure of the previous run is kept in memory".into(),
        })
        .into());
    };
    let (meta, keys) = match read_saved(root, dataset_id, since, digest)? {
        Saved::Found(meta, _) if meta.input_graphs() != inputs => {
            return Err(inputs_changed().into());
        }
        Saved::Found(meta, keys) => (meta, keys),
        Saved::OtherRules => return Err(rules_changed().into()),
        Saved::Missing => {
            return Err(Fallback(crate::contract::FallbackReason::NoPriorState {
                since,
                detail: format!("no closure state is saved for commit {since}"),
            })
            .into());
        }
    };
    let raw = raw
        .map_err(|reason| Fallback(crate::contract::FallbackReason::DeltaUnavailable { reason }))?;
    let terms = Terms::new_in(snap.clone(), budget)?;
    let mut held = Held::new(budget);
    let changes = raw.resolve(&terms, snap, &ids, &mut held)?;
    held.try_grow(table_bytes(table_capacity(keys.len()), size_of::<Triple>()))?;
    let generalized: FxHashSet<Triple> = keys
        .iter()
        .map(|k| {
            let id = |b: &[u8]| terms.try_id_for_key(b);
            Ok([id(&k[0])?, id(&k[1])?, id(&k[2])?])
        })
        .collect::<Result<_, BudgetFailure>>()?;
    held.set(changes.heap_bytes() + set_bytes(&generalized))?;
    budget.check()?;
    let closure = reconstruct(snap, terms, &changes, &generalized, run_ids, budget)?;
    Ok(Previous {
        closure,
        witnesses: None,
        generalized,
        changes,
        source: "store",
        saved: Some(meta),
        held,
        prior_receipt: None,
        needs_relation_rebuild: true,
    })
}

/// Replace ids that moved in `s`. The rebuilt set is charged to `held` before it is
/// built, beside the old one, and released once the old one is dropped.
fn remap_set(
    s: &mut FxHashSet<Triple>,
    moved: &FxHashMap<u64, u64>,
    held: Option<&mut Held>,
) -> Result<(), BudgetFailure> {
    if moved.is_empty() || !s.iter().flatten().any(|x| moved.contains_key(x)) {
        return Ok(());
    }
    let bytes = table_bytes(table_capacity(s.len()), size_of::<Triple>());
    let held = match held {
        Some(h) => {
            h.try_grow(bytes)?;
            Some(h)
        }
        None => None,
    };
    let m = |x: u64| moved.get(&x).copied().unwrap_or(x);
    *s = s.iter().map(|t| [m(t[0]), m(t[1]), m(t[2])]).collect();
    if let Some(h) = held {
        h.shrink(bytes);
    }
    Ok(())
}

/// The closure as of the previous run, over the input graphs of `snap` (`inputs`, in the
/// order the run resolved them): the inferred graph then and the generalized facts, as
/// its derived tier. A fact the input graphs held then is not a derived fact, so the
/// facts of the inferred graph are probed against the input graphs in one sorted pass.
fn reconstruct(
    snap: &Arc<Snapshot>,
    terms: Terms,
    ch: &Changes,
    generalized: &FxHashSet<Triple>,
    inputs: &[Id],
    budget: &Arc<Budget>,
) -> anyhow::Result<Closure> {
    let base = Arc::new(Base::new(snap.clone(), inputs)?);
    let inferred = snap.lookup_iri(INFERRED_GRAPH);
    let m = match inferred {
        Some(g) => snap.count(Perm::Gspo, &[g.0])? as usize,
        None => 0,
    };
    let fact = size_of::<Triple>();
    let n = m + ch.inferred_removed.len();
    // the facts read, the result of their probe, and the sets of changed facts
    let held = Held::try_new(
        budget,
        n * (fact + 1)
            + table_bytes(table_capacity(ch.inferred_added.len()), fact)
            + table_bytes(table_capacity(ch.base_added.len()), fact)
            + table_bytes(table_capacity(ch.base_removed.len()), fact),
    )?;
    let mut derived: Vec<Triple> = Vec::with_capacity(n);
    if let Some(g) = inferred {
        let skip: FxHashSet<Triple> = ch.inferred_added.iter().copied().collect();
        snap.scan(Perm::Gspo, &[g.0], |c| {
            match c {
                Chunk::Block(b, s, e) => derived.extend(
                    (s..e)
                        .map(|i| [b.cols[1][i], b.cols[2][i], b.cols[3][i]])
                        .filter(|t| !skip.contains(t)),
                ),
                Chunk::Row(k) => {
                    let t = [k[1], k[2], k[3]];
                    if !skip.contains(&t) {
                        derived.push(t);
                    }
                }
            }
            Ok(true)
        })?;
    }
    derived.extend(&ch.inferred_removed);
    derived.sort_unstable();
    derived.dedup();
    // a fact the input graphs held at the previous run is explicit there: one they hold
    // now that was not added since, or one removed since
    let now = base.contains_sorted(&derived)?;
    let added: FxHashSet<Triple> = ch.base_added.iter().copied().collect();
    let removed: FxHashSet<Triple> = ch.base_removed.iter().copied().collect();
    let mut i = 0;
    derived.retain(|t| {
        let then = (now[i] && !added.contains(t)) || removed.contains(t);
        i += 1;
        !then
    });
    drop((now, added, removed));
    let mut graph = Graph::try_with_base_capacity(base, derived.len() + generalized.len(), budget)?;
    graph.try_add_batch(derived)?;
    graph.try_add_batch(generalized.iter().copied())?;
    drop(held);
    Closure::new(graph, terms)
}

/// Changes as the commit diff reports them, or as ids of one generation.
enum RawChangeData {
    Quads {
        /// the changes of each input graph
        base: Vec<(DiffOp, oxrdf::Quad)>,
        inferred: Vec<(DiffOp, oxrdf::Quad)>,
        /// whether there is more than one input graph: a triple then joins or leaves the
        /// union only when no other input graph holds it
        union: bool,
        source: crate::contract::DeltaSource,
    },
    Ids {
        changes: Changes,
        source: crate::contract::DeltaSource,
        /// generation UID whose ID space `changes` belongs to (`None` only when empty)
        generation_uid: Option<u64>,
    },
}

impl RawChanges {
    pub(crate) fn budget(&self) -> Arc<Budget> {
        self.held.budget().clone()
    }

    /// How these changes were obtained.
    pub(crate) fn source(&self) -> crate::contract::DeltaSource {
        match &self.data {
            RawChangeData::Quads { source, .. } | RawChangeData::Ids { source, .. } => {
                source.clone()
            }
        }
    }

    /// Triples added to the input graphs (pre-union upper bound for quad diffs).
    pub(crate) fn base_added(&self) -> usize {
        match &self.data {
            RawChangeData::Ids { changes, .. } => changes.base_added.len(),
            RawChangeData::Quads { base, .. } => {
                base.iter().filter(|(op, _)| *op == DiffOp::Add).count()
            }
        }
    }

    /// Triples removed from the input graphs.
    pub(crate) fn base_removed(&self) -> usize {
        match &self.data {
            RawChangeData::Ids { changes, .. } => changes.base_removed.len(),
            RawChangeData::Quads { base, .. } => {
                base.iter().filter(|(op, _)| *op == DiffOp::Remove).count()
            }
        }
    }

    /// Triples moved between input graphs without changing the union.
    pub(crate) fn base_moved(&self) -> usize {
        match &self.data {
            RawChangeData::Ids { changes, .. } => changes.base_moved.len(),
            RawChangeData::Quads { .. } => 0,
        }
    }

    /// The changes as ids of `terms`, whose snapshot is `snap`; `inputs` are the ids of
    /// the input graphs in it.
    fn resolve(
        self,
        terms: &Terms,
        snap: &Snapshot,
        inputs: &[Id],
        held: &mut Held,
    ) -> anyhow::Result<Changes> {
        let RawChanges {
            data,
            held: mut staged,
        } = self;
        let changes = match data {
            RawChangeData::Ids {
                changes,
                generation_uid,
                ..
            } => {
                if let Some(gen_uid) = generation_uid
                    && gen_uid != snap.generation.uid
                {
                    return Err(Fallback(crate::contract::FallbackReason::DeltaUnavailable {
                        reason: "storage generation changed while reading commit ID delta".into(),
                    })
                    .into());
                }
                changes
            }
            RawChangeData::Quads {
                base,
                inferred,
                union,
                ..
            } => {
                let id = |t: Term| terms.id_for(&t);
                let triple = |q: oxrdf::Quad| -> Result<Triple, BudgetFailure> {
                    Ok([
                        id(q.subject.into())?,
                        id(q.predicate.into())?,
                        id(q.object)?,
                    ])
                };
                let mut c = Changes::default();
                if union {
                    // per triple, the graphs whose change the diff reports, and whether
                    // the triple was added there
                    let mut by_triple: FxHashMap<Triple, Vec<(Option<Id>, bool)>> =
                        FxHashMap::default();
                    for (op, q) in base {
                        let g = match &q.graph_name {
                            GraphName::NamedNode(n) => snap.lookup_iri(n.as_str()),
                            _ => Some(Id::DEFAULT_GRAPH),
                        };
                        by_triple
                            .entry(triple(q)?)
                            .or_default()
                            .push((g, op == DiffOp::Add));
                    }
                    union_changes(by_triple, snap, inputs, &mut c)?;
                } else {
                    for (op, q) in base {
                        match op {
                            DiffOp::Add => c.base_added.push(triple(q)?),
                            DiffOp::Remove => c.base_removed.push(triple(q)?),
                        }
                    }
                }
                for (op, q) in inferred {
                    match op {
                        DiffOp::Add => c.inferred_added.push(triple(q)?),
                        DiffOp::Remove => c.inferred_removed.push(triple(q)?),
                    }
                }
                c
            }
        };
        staged.try_set(changes.heap_bytes())?;
        held.try_merge(&mut staged)?;
        Ok(changes)
    }
}

/// The changes of the union of several input graphs. `by_triple` holds, for each triple
/// that changed in an input graph, the graphs whose change was reported (`None` for a graph
/// the snapshot no longer names) and whether the triple was added there. A triple joins or
/// leaves the union only when no other input graph holds it, and otherwise moved.
fn union_changes(
    by_triple: FxHashMap<Triple, Vec<(Option<Id>, bool)>>,
    snap: &Snapshot,
    inputs: &[Id],
    c: &mut Changes,
) -> anyhow::Result<()> {
    for (t, changed) in by_triple {
        union_change(t, changed.iter().copied(), snap, inputs, c)?.push(t);
    }
    Ok(())
}

fn union_change<'a>(
    t: Triple,
    changed: impl Iterator<Item = (Option<Id>, bool)> + Clone,
    snap: &Snapshot,
    inputs: &[Id],
    c: &'a mut Changes,
) -> anyhow::Result<&'a mut Vec<Triple>> {
    let stored = t
        .iter()
        .all(|&x| Id(x).tag() != sparkles_core::id::Tag::Local);
    let (mut before, mut after) = (false, false);
    for &g in inputs {
        let now = stored && snap.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), g])?;
        after |= now;
        before |= match changed.clone().find(|(cg, _)| *cg == Some(g)) {
            Some((_, added)) => !added,
            None => now,
        };
    }
    // a graph the snapshot no longer names held the triple before when the diff
    // removed it there
    before |= changed.clone().any(|(cg, added)| cg.is_none() && !added);
    Ok(match (before, after) {
        (false, true) => &mut c.base_added,
        (true, false) => &mut c.base_removed,
        _ => &mut c.base_moved,
    })
}

/// The ids of the input graphs in `snap` (or in `other`, for a graph only it names).
pub(crate) fn input_ids(snap: &Snapshot, other: Option<&Snapshot>, inputs: &[GraphRef]) -> Vec<Id> {
    let mut ids: Vec<Id> = inputs
        .iter()
        .filter_map(|g| match g {
            GraphRef::Default => Some(Id::DEFAULT_GRAPH),
            GraphRef::Named(n) => snap
                .lookup_iri(n)
                .or_else(|| other.and_then(|o| o.lookup_iri(n))),
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn push_logged_change(
    out: &mut Vec<Triple>,
    triple: Triple,
    stage: &Staging,
) -> Result<(), sparkles_core::Error> {
    if out.len() == out.capacity() {
        let slot = size_of::<Triple>();
        let old = out.capacity();
        let capacity = sparkles_budget::sizes::vec_grown(old, out.len(), 1, slot);
        stage.admit((capacity * slot) as u64)?;
        out.reserve_exact(capacity - out.len());
        stage.release((old * slot) as u64);
    }
    out.push(triple);
    Ok(())
}

/// The changes from commit `since` to `snap` as ids of `snap`, from the log of its
/// generation, when that log holds every commit between them (see
/// [`Store::changed_ids`]). The log holds ids, so this reads no term, where the commit
/// diff of [`logged_changes`] turns every changed quad into terms that
/// [`RawChangeData::resolve`] then looks up again.
fn logged_ids(
    store: &Store,
    since: u64,
    snap: &Snapshot,
    inputs: &[GraphRef],
    stage: &Staging,
) -> anyhow::Result<Option<RawChangeData>> {
    let ids = input_ids(snap, None, inputs);
    let inferred = snap.lookup_iri(INFERRED_GRAPH);
    if inferred.is_some_and(|g| ids.contains(&g)) {
        return Ok(None);
    }
    let mut graphs = ids.clone();
    graphs.extend(inferred);
    let Some(mut found) = store.changed_ids_metered(
        since,
        snap,
        &graphs,
        &stage.opts,
        Some(&|bytes| stage.admit(bytes)),
        &|bytes| stage.release(bytes),
    )?
    else {
        return Ok(None);
    };
    let mut c = Changes::default();
    let found_bytes = (found.capacity() * size_of::<([Id; 4], bool)>()) as u64;
    if ids.len() <= 1 {
        for &(q, added) in &found {
            let out = match (Some(q[3]) == inferred, added) {
                (true, true) => &mut c.inferred_added,
                (true, false) => &mut c.inferred_removed,
                (false, true) => &mut c.base_added,
                (false, false) => &mut c.base_removed,
            };
            push_logged_change(out, [q[0].0, q[1].0, q[2].0], stage)?;
        }
    } else {
        found.sort_unstable_by_key(|(q, _)| [q[0], q[1], q[2], q[3]]);
        for group in found.chunk_by(|(a, _), (b, _)| a[..3] == b[..3]) {
            let q = group[0].0;
            let t = [q[0].0, q[1].0, q[2].0];
            if let Some((_, added)) = group.iter().find(|(q, _)| Some(q[3]) == inferred) {
                let out = if *added {
                    &mut c.inferred_added
                } else {
                    &mut c.inferred_removed
                };
                push_logged_change(out, t, stage)?;
            }
            let changed = group
                .iter()
                .filter_map(|(q, added)| (Some(q[3]) != inferred).then_some((Some(q[3]), *added)));
            if changed.clone().next().is_some() {
                let out = union_change(t, changed, snap, &ids, &mut c)?;
                push_logged_change(out, t, stage)?;
            }
        }
    }
    drop(found);
    stage.release(found_bytes);
    Ok(Some(RawChangeData::Ids {
        changes: c,
        source: crate::contract::DeltaSource::CommitLogIds,
        generation_uid: Some(snap.generation.uid),
    }))
}

/// The changes between two commits from the store's commit diff.
fn logged_changes(
    store: &Store,
    since: u64,
    head: u64,
    inputs: &[GraphRef],
    stage: &Staging,
) -> anyhow::Result<RawChangeData> {
    if since == head {
        return Ok(RawChangeData::Ids {
            changes: Changes::default(),
            source: crate::contract::DeltaSource::CommitDiffQuads,
            generation_uid: None,
        });
    }
    let diff = |g: GraphName| -> anyhow::Result<Vec<(DiffOp, oxrdf::Quad)>> {
        let o = DiffOptions {
            graph: Some(g),
            ..stage.opts.clone()
        };
        let d = store.diff_with_admission(
            &At::Commit(since),
            &At::Commit(head),
            &o,
            Some(&|bytes| stage.admit(bytes)),
        )?;
        for (_, keys) in d.keys() {
            stage.admit(512 + keys.iter().map(|key| key.len() as u64 * 8).sum::<u64>())?;
        }
        Ok(d.iter().collect())
    };
    let mut base = Vec::new();
    for g in inputs {
        base.extend(diff(match g {
            GraphRef::Default => GraphName::DefaultGraph,
            GraphRef::Named(n) => GraphName::NamedNode(NamedNode::new_unchecked(n.as_str())),
        })?);
    }
    Ok(RawChangeData::Quads {
        base,
        inferred: diff(GraphName::NamedNode(NamedNode::new_unchecked(
            INFERRED_GRAPH,
        )))?,
        union: inputs.len() > 1,
        source: crate::contract::DeltaSource::CommitDiffQuads,
    })
}

/// The changes between two snapshots of one generation, from their deltas.
fn delta_changes(
    old: &Snapshot,
    new: &Snapshot,
    inputs: &[GraphRef],
    stage: &Staging,
) -> anyhow::Result<RawChangeData> {
    let i = Perm::Gspo.index();
    let inferred = new
        .lookup_iri(INFERRED_GRAPH)
        .or_else(|| old.lookup_iri(INFERRED_GRAPH));
    let ids = input_ids(new, Some(old), inputs);
    // whether a triple is in one of the input graphs of a snapshot
    let in_union = |s: &Snapshot, t: &Triple| -> anyhow::Result<bool> {
        for g in &ids {
            if s.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), *g])? {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let mut c = Changes::default();
    let mut seen: FxHashSet<[u64; 4]> = FxHashSet::default();
    let mut seen_base: FxHashSet<Triple> = FxHashSet::default();
    for set in [
        &old.delta.ins[i],
        &old.delta.del[i],
        &new.delta.ins[i],
        &new.delta.del[i],
    ] {
        for k in set.iter() {
            let base = ids.binary_search(&Id(k[0])).is_ok();
            if !(base || inferred.is_some_and(|g| g.0 == k[0])) || seen.contains(k) {
                continue;
            }
            stage.admit(256)?;
            seen.insert(*k);
            if seen.len().is_multiple_of(1024)
                && stage
                    .opts
                    .cancel
                    .as_ref()
                    .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
            {
                return Err(sparkles_core::Error::Cancelled.into());
            }
            let q = Perm::Gspo.to_quad(k);
            let t = [q[0].0, q[1].0, q[2].0];
            if base {
                if !seen_base.insert(t) {
                    continue;
                }
                match (in_union(old, &t)?, in_union(new, &t)?) {
                    (false, true) => c.base_added.push(t),
                    (true, false) => c.base_removed.push(t),
                    _ if ids.len() > 1 => {
                        // a graph's change that the union does not show
                        for g in &ids {
                            let q = [Id(t[0]), Id(t[1]), Id(t[2]), *g];
                            if old.contains(&q)? != new.contains(&q)? {
                                c.base_moved.push(t);
                                break;
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            match (old.contains(&q)?, new.contains(&q)?) {
                (false, true) => c.inferred_added.push(t),
                (true, false) => c.inferred_removed.push(t),
                _ => {}
            }
        }
    }
    Ok(RawChangeData::Ids {
        changes: c,
        source: crate::contract::DeltaSource::SnapshotDeltas,
        generation_uid: Some(new.generation.uid),
    })
}

/// Keep the closure after the run's commit: in the cache, while the commit kept the
/// generation (a commit that rebuilt it changed every id), with the local ids the commit
/// stored replaced by their store ids.
#[allow(clippy::too_many_arguments)]
pub(crate) fn keep(
    store: &Store,
    cache: Option<&Cache>,
    receipt: &sparkles_core::commit::Receipt,
    before: &Arc<Snapshot>,
    committed_snap: &Arc<Snapshot>,
    digest: u64,
    inputs: &[GraphRef],
    mut closure: Closure,
    mut witnesses: Option<Witnesses>,
    mut generalized: FxHashSet<Triple>,
    stored: &FxHashMap<u64, Id>,
    saved: Option<SavedMeta>,
) -> anyhow::Result<bool> {
    let Some(cache) = cache else {
        return Ok(false);
    };
    if closure.graph.live() > cache.max_triples.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let snap = if receipt.committed {
        committed_snap.clone()
    } else {
        before.clone()
    };
    if snap.commit != receipt.commit.seq || !Arc::ptr_eq(&snap.generation, &before.generation) {
        return Ok(false);
    }
    // the work after the commit is charged to the run, strictly: a closure that does
    // not fit is not kept
    let budget = closure.graph.budget().clone();
    let stored: FxHashMap<u64, u64> = stored.iter().map(|(l, id)| (*l, id.0)).collect();
    let moved = closure.terms.rebase_with(snap.clone(), stored)?;
    closure.try_remap(&moved)?;
    if let Some(w) = witnesses.as_mut() {
        w.remap(&moved);
    }
    // the input graphs of the commit, which are those the run read
    let ids = match closure.graph.base() {
        Some(b) => b.graph_ids(),
        None => return Ok(false),
    };
    let old_lookups = closure.set_inputs(snap.clone(), &ids)?;
    // the commit changed only the inferred graph, so the remembered lookups hold when
    // the inputs leave it out, and are dropped otherwise
    if let Some(l) = old_lookups
        && !snap
            .lookup_iri(INFERRED_GRAPH)
            .is_some_and(|g| ids.contains(&g))
    {
        closure.put_lookups(l);
    }
    let mut held = Held::new(&budget);
    remap_set(&mut generalized, &moved, Some(&mut held))?;
    drop(held);
    closure.try_settle()?;
    budget.check_peak()?;
    closure.compact_if_needed(true)?;
    // the searches for other proofs look facts up by subject and by object: build those
    // indexes now, after the commit, rather than in the next run
    closure.graph.ensure_index(true, true)?;
    closure.graph.ensure_index(false, true)?;
    // room for the rows of the next small runs, so that they do not wait for the rows to
    // be copied and the triple index rehashed
    let live = closure.graph.live();
    closure
        .graph
        .try_reserve_rows((live / 64).max(1024), (live / 16).max(4096))?;
    budget.check_peak()?;
    // Drop any obsolete kept entry before migrating onto the cache's retained budget so
    // replacing a closure does not incur a 2x retained-pool peak or leave a stale entry
    // pinned when the new closure does not fit.
    cache.clear();
    // Migrate off the run's transient work budget onto the cache's retained budget so
    // finishing a materialization returns work-pool credit to exact 0 and the next
    // incremental run does not double-charge the closure across two work budgets.
    // The run that evicts or takes the closure releases it under its own deferral.
    let kept_budget = Budget::retained(None, cache.retained_parent());
    let closure_plan = match closure.plan_budget_transfer(&kept_budget) {
        Ok(plan) => plan,
        Err(e) => {
            tracing::warn!("kept closure did not fit retained budget: {e}");
            return Ok(false);
        }
    };
    let witness_plan = match &witnesses {
        Some(w) => match w.plan_budget_transfer(&kept_budget) {
            Ok(plan) => plan,
            Err(e) => {
                tracing::warn!("kept closure witnesses did not fit retained budget: {e}");
                return Ok(false);
            }
        },
        None => None,
    };
    let gen_bytes = set_bytes(&generalized);
    let Some(total) = closure_plan
        .total
        .checked_add(witness_plan.unwrap_or(0))
        .and_then(|n| n.checked_add(gen_bytes))
    else {
        tracing::warn!("kept closure size overflowed retained budget");
        return Ok(false);
    };
    let mut prepared = match Held::try_new_exact(&kept_budget, total) {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!("kept closure did not fit retained budget: {e}");
            return Ok(false);
        }
    };
    closure.apply_budget_transfer(closure_plan, &kept_budget, &mut prepared);
    if let Some(w) = witnesses.as_mut() {
        w.apply_budget_transfer(witness_plan, &mut prepared);
    }
    let generalized_held = prepared.split(gen_bytes);
    debug_assert_eq!(prepared.bytes(), 0);
    drop(prepared);
    cache.put(Kept {
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        commit: receipt.commit.seq,
        digest,
        inputs: inputs.to_vec(),
        snap,
        closure,
        witnesses,
        generalized,
        saved,
        needs_relation_rebuild: false,
        generalized_held,
    });
    Ok(true)
}

// ------------------------------------------------------------ saved state ----
//
// `reasoning-generalized.bin` holds the generalized facts of one run, and
// `reasoning-generalized.log` the facts later incremental runs added (`+`) and removed
// (`-`), so that a run that changes a few of them appends a few records. The `.json`
// binds both to the commit and the rules of the last run: the checksum of the `.bin`,
// and the length and checksum of the part of the log that belongs to it. The `.bin` is
// written again once the log is longer than the `.bin`.

const SAVED_BIN: &str = "reasoning-generalized.bin";
const SAVED_LOG: &str = "reasoning-generalized.log";
const SAVED_META: &str = "reasoning-generalized.json";
const MAGIC: &[u8] = b"SPKGEN1\n";

/// What `reasoning-generalized.json` records.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedMeta {
    dataset_id: String,
    commit: u64,
    /// the rules digest, hex
    rules: String,
    /// facts in the `.bin`
    triples: u64,
    /// size and FNV-1a of the `.bin`, hex
    bytes: u64,
    checksum: String,
    /// the length and FNV-1a of the log's records that belong to the `.bin`
    #[serde(default)]
    log_bytes: u64,
    #[serde(default)]
    log_checksum: String,
    /// the input graphs, sorted (absent: the default graph alone)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inputs: Option<Vec<GraphRef>>,
}

impl SavedMeta {
    fn input_graphs(&self) -> Vec<GraphRef> {
        self.inputs
            .clone()
            .unwrap_or_else(|| vec![GraphRef::Default])
    }
}

/// The generalized facts a run added and removed.
#[derive(Default)]
pub(crate) struct GeneralizedChanges {
    pub added: Vec<Triple>,
    pub removed: Vec<Triple>,
}

pub(crate) fn fnv(bytes: &[u8], mut h: u64) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

pub(crate) const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

type Keys = [Vec<u8>; 3];

enum Saved {
    Found(SavedMeta, Vec<Keys>),
    /// saved for the commit, with other rules
    OtherRules,
    Missing,
}

fn put_keys(out: &mut Vec<u8>, k: &Keys) {
    for x in k {
        out.extend((x.len() as u32).to_le_bytes());
        out.extend(x);
    }
}

/// The metadata of the generalized facts saved for the materialization at `commit` of
/// the dataset `dataset_id`, whatever its rules.
fn saved_meta(root: &Path, dataset_id: uuid::Uuid, commit: u64) -> Option<SavedMeta> {
    let m = std::fs::read(root.join(SAVED_META)).ok()?;
    let meta = serde_json::from_slice::<SavedMeta>(&m).ok()?;
    (meta.dataset_id == dataset_id.to_string() && meta.commit == commit).then_some(meta)
}

/// A reader that hashes what it reads and counts it.
struct Hashing<R> {
    r: R,
    h: u64,
    n: u64,
}

impl<R: std::io::Read> std::io::Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.r.read(buf)?;
        self.h = fnv(&buf[..n], self.h);
        self.n += n as u64;
        Ok(n)
    }
}

impl<R: std::io::Read> Hashing<R> {
    fn new(r: R) -> Self {
        Hashing {
            r,
            h: FNV_START,
            n: 0,
        }
    }

    /// The next three length-prefixed keys, each at most what is left before `end`.
    fn keys(&mut self, end: u64) -> Option<Keys> {
        use std::io::Read as _;
        let mut t: Keys = Default::default();
        for k in &mut t {
            let mut len = [0u8; 4];
            self.read_exact(&mut len).ok()?;
            let len = u32::from_le_bytes(len) as u64;
            if len > end.saturating_sub(self.n) {
                return None;
            }
            k.resize(len as usize, 0);
            self.read_exact(k).ok()?;
        }
        Some(t)
    }

    fn checksum(&self) -> String {
        format!("{:016x}", self.h)
    }
}

/// Read the generalized facts that `meta` describes in one pass over the saved files,
/// without holding them: `f(true, keys)` for each fact of the `.bin`, then `f(added,
/// keys)` for each record of the log that belongs to it. Returns whether the files are
/// consistent with `meta`. The checksums are known only at the end, so on `false` the
/// caller drops what it collected.
fn scan_saved(root: &Path, meta: &SavedMeta, mut f: impl FnMut(bool, Keys)) -> bool {
    use std::io::Read as _;
    let Ok(file) = std::fs::File::open(root.join(SAVED_BIN)) else {
        return false;
    };
    if file.metadata().map(|m| m.len()).ok() != Some(meta.bytes) {
        return false;
    }
    let mut r = Hashing::new(std::io::BufReader::new(file.take(meta.bytes)));
    let mut head = [0u8; 16];
    if r.read_exact(&mut head).is_err() || &head[..8] != MAGIC {
        return false;
    }
    if u64::from_le_bytes(head[8..16].try_into().expect("8 bytes")) != meta.triples {
        return false;
    }
    for _ in 0..meta.triples {
        let Some(k) = r.keys(meta.bytes) else {
            return false;
        };
        f(true, k);
    }
    // the facts end the file
    let mut rest = [0u8; 1];
    if !matches!(r.read(&mut rest), Ok(0)) || r.n != meta.bytes || r.checksum() != meta.checksum {
        return false;
    }
    if meta.log_bytes == 0 {
        return true;
    }
    let Ok(log) = std::fs::File::open(root.join(SAVED_LOG)) else {
        return false;
    };
    let mut r = Hashing::new(std::io::BufReader::new(log.take(meta.log_bytes)));
    while r.n < meta.log_bytes {
        let mut op = [0u8; 1];
        if r.read_exact(&mut op).is_err() {
            return false;
        }
        let Some(k) = r.keys(meta.log_bytes) else {
            return false;
        };
        match op[0] {
            b'+' => f(true, k),
            b'-' => f(false, k),
            _ => return false,
        }
    }
    r.n == meta.log_bytes && r.checksum() == meta.log_checksum
}

/// The generalized facts saved for the materialization at `commit`, as term keys.
fn read_saved(
    root: &Path,
    dataset_id: uuid::Uuid,
    commit: u64,
    digest: u64,
) -> anyhow::Result<Saved> {
    let Some(meta) = saved_meta(root, dataset_id, commit) else {
        return Ok(Saved::Missing);
    };
    if meta.rules != format!("{digest:016x}") {
        return Ok(Saved::OtherRules);
    }
    let mut set: FxHashSet<Keys> = FxHashSet::default();
    let consistent = scan_saved(root, &meta, |added, k| {
        if added {
            set.insert(k);
        } else {
            set.remove(&k);
        }
    });
    Ok(if consistent {
        Saved::Found(meta, set.into_iter().collect())
    } else {
        Saved::Missing
    })
}

/// The literal typings among the generalized facts of the materialization at `commit` of
/// `store`'s dataset (see [`LiteralTypings`]): from the closure that `cache` keeps for
/// that commit, or else from the generalized facts a persistent dataset saved for it.
/// `None` when neither has them. The typings are read whatever the rules of the
/// materialization were, so a caller that reports them checks that its rules are sound
/// for OWL 2.
///
/// The reader collects distinct datatype ids from the cache and copies rule-local
/// datatype keys only for supported ranges. It resolves store vocabulary ids and
/// decodes terms outside the lock. It copies candidate subjects and their rule-local
/// keys only for supported ranges in the same cache generation. Literal value-space
/// checks run outside the lock.
/// Nothing is kept between calls, and an in-memory dataset has no typings while a run has
/// its closure out of the cache.
pub fn literal_typings(
    store: &Store,
    commit: u64,
    cache: Option<&Cache>,
) -> anyhow::Result<Option<LiteralTypings>> {
    if let Some(cache) = cache
        && let Some(typings) = diagnostic_summary::literal_typings_cached(store, commit, cache)?
    {
        return Ok(Some(typings));
    }
    saved(store, commit)
}

/// The literal typings that a persistent dataset saved for `commit`.
fn saved(store: &Store, commit: u64) -> anyhow::Result<Option<LiteralTypings>> {
    let Some(root) = store.root() else {
        return Ok(None);
    };
    Ok(saved_typings(root, store.dataset_id(), commit)
        .map(|facts| LiteralTypings { commit, facts }))
}

/// The literal typings among the generalized facts a persistent dataset saved for the
/// materialization at `commit`, whatever its rules, read in one pass over the saved
/// files that keeps only the typings. `None` when no consistent state is saved for that
/// commit.
fn saved_typings(
    root: &Path,
    dataset_id: uuid::Uuid,
    commit: u64,
) -> Option<Vec<(Literal, NamedNode)>> {
    let meta = saved_meta(root, dataset_id, commit)?;
    let ty_key = sparkles_core::id::iri_key(rdf::TYPE.as_str());
    let ty_term = Term::NamedNode(rdf::TYPE.into_owned());
    let mut found: FxHashMap<Keys, (Literal, NamedNode)> = FxHashMap::default();
    let consistent = scan_saved(root, &meta, |added, k| {
        if !added {
            found.remove(&k);
        } else if k[1] == ty_key && k[0].first() == Some(&b'"') {
            let (s, o) = (
                sparkles_core::id::key_to_term(&k[0]),
                sparkles_core::id::key_to_term(&k[2]),
            );
            if let Some(x) = LiteralTypings::violation(&s, &ty_term, &o) {
                found.insert(k, x);
            }
        }
    });
    consistent.then(|| found.into_values().collect())
}

/// Replace a file by renaming a new one over it. Nothing is synced: after a crash, a
/// state file that is missing, torn or of another commit only makes the next run a full
/// one (the commit and the checksums are checked on reading).
fn write_atomic(root: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = root.join(format!("{name}.tmp"));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    drop(f);
    std::fs::rename(&tmp, root.join(name))
}

/// Save the generalized facts of the materialization at the run's commit. With `prev`,
/// the saved state the run started from, and the run's changes, only those changes are
/// appended to the log.
pub(crate) fn save(
    store: &Store,
    receipt: &sparkles_core::commit::Receipt,
    digest: u64,
    inputs: &[GraphRef],
    terms: &Terms,
    generalized: &FxHashSet<Triple>,
    prev: Option<(&SavedMeta, &GeneralizedChanges)>,
) -> anyhow::Result<Option<SavedMeta>> {
    let Some(root) = store.root() else {
        return Ok(None);
    };
    let keys = |t: &Triple| -> Option<Keys> {
        Some([
            terms.key_of(t[0])?,
            terms.key_of(t[1])?,
            terms.key_of(t[2])?,
        ])
    };
    let mut meta = match prev {
        Some((m, ch)) if m.log_bytes < m.bytes.max(1 << 20) => {
            let mut rec = Vec::new();
            for (op, ts) in [(b'-', &ch.removed), (b'+', &ch.added)] {
                for k in ts.iter().filter_map(keys) {
                    rec.push(op);
                    put_keys(&mut rec, &k);
                }
            }
            let mut m = m.clone();
            if !rec.is_empty() {
                // drop what a run that never saved its metadata appended
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(root.join(SAVED_LOG))?;
                f.set_len(m.log_bytes)?;
                use std::io::Seek as _;
                f.seek(std::io::SeekFrom::End(0))?;
                f.write_all(&rec)?;
                let h = match m.log_bytes {
                    0 => FNV_START,
                    _ => u64::from_str_radix(&m.log_checksum, 16)?,
                };
                m.log_bytes += rec.len() as u64;
                m.log_checksum = format!("{:016x}", fnv(&rec, h));
            }
            m
        }
        _ => {
            let mut bin = MAGIC.to_vec();
            let n_at = bin.len();
            bin.extend(0u64.to_le_bytes());
            let mut n = 0u64;
            for k in generalized.iter().filter_map(keys) {
                put_keys(&mut bin, &k);
                n += 1;
            }
            bin[n_at..n_at + 8].copy_from_slice(&n.to_le_bytes());
            write_atomic(root, SAVED_BIN, &bin)?;
            let _ = std::fs::remove_file(root.join(SAVED_LOG));
            SavedMeta {
                dataset_id: String::new(),
                commit: 0,
                rules: String::new(),
                triples: n,
                bytes: bin.len() as u64,
                checksum: format!("{:016x}", fnv(&bin, FNV_START)),
                log_bytes: 0,
                log_checksum: String::new(),
                inputs: None,
            }
        }
    };
    meta.inputs = (inputs != [GraphRef::Default]).then(|| inputs.to_vec());
    meta.dataset_id = store.dataset_id().to_string();
    meta.commit = receipt.commit.seq;
    meta.rules = format!("{digest:016x}");
    write_atomic(root, SAVED_META, &serde_json::to_vec_pretty(&meta)?)?;
    Ok(Some(meta))
}

/// Remove the saved state (the inferred graph was cleared).
pub(crate) fn remove_saved(store: &Store) {
    if let Some(root) = store.root() {
        for f in [SAVED_META, SAVED_BIN, SAVED_LOG] {
            let _ = std::fs::remove_file(root.join(f));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_ids_admits_multigraph_conversion_after_the_wal_rows_fit() {
        use sparkles_core::sparql::update::update;
        use std::cell::Cell;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            sparkles_core::store::StoreOptions {
                bulk_threshold: 10_000,
                ..Default::default()
            },
        )
        .unwrap();
        let since = store.snapshot().commit;
        let mut text = String::from("INSERT DATA {");
        for (graph, nodes) in [("urn:g1", 0..1300), ("urn:g2", 1100..1500)] {
            text.push_str(&format!("GRAPH <{graph}> {{ "));
            for i in nodes {
                text.push_str(&format!("<urn:s{i}> <urn:p> 1 ."));
            }
            text.push_str(" }");
        }
        text.push('}');
        update(&store, &text, &Default::default()).unwrap();
        let snapshot = store.snapshot();
        let inputs = [
            GraphRef::Named("urn:g1".into()),
            GraphRef::Named("urn:g2".into()),
        ];
        let live = Cell::new(0);
        let peak = Cell::new(0);
        let found = store
            .changed_ids_metered(
                since,
                &snapshot,
                &input_ids(&snapshot, None, &inputs),
                &Default::default(),
                Some(&|bytes| {
                    live.set(live.get() + bytes);
                    peak.set(peak.get().max(live.get()));
                    Ok(())
                }),
                &|bytes| live.set(live.get() - bytes),
            )
            .unwrap()
            .unwrap();
        assert_eq!(found.len(), 1700);
        let limited = Budget::new(Some(peak.get() as usize + 4096));
        let stage = Staging::new(&limited, None);
        let found = store
            .changed_ids_metered(
                since,
                &snapshot,
                &input_ids(&snapshot, None, &inputs),
                &Default::default(),
                Some(&|bytes| stage.admit(bytes)),
                &|bytes| stage.release(bytes),
            )
            .unwrap()
            .unwrap();
        // A sibling can take shared budget after the WAL table is freed but
        // while the returned ID vector still overlaps the conversion.
        let sibling = Held::try_new_exact(&limited, limited.available() - 64).unwrap();
        let mut converted = Vec::new();
        let q = found[0].0;
        let error =
            push_logged_change(&mut converted, [q[0].0, q[1].0, q[2].0], &stage).unwrap_err();
        assert!(matches!(error, sparkles_core::Error::BudgetExceeded(b)
            if b.kind == sparkles_core::error::BudgetKind::Memory));
        assert_eq!(converted.capacity(), 0);
        drop((found, sibling, stage));

        let wide = Budget::new(None);
        let stage = Staging::new(&wide, None);
        let RawChangeData::Ids { changes, .. } =
            logged_ids(&store, since, &snapshot, &inputs, &stage)
                .unwrap()
                .unwrap()
        else {
            panic!("expected ID changes");
        };
        assert_eq!(changes.base_added.len(), 1500);
        assert_eq!(stage.held.borrow().bytes(), changes.heap_bytes());
    }

    fn key(s: &str) -> Keys {
        [s.as_bytes().to_vec(), b"p".to_vec(), b"o".to_vec()]
    }

    /// A `.bin` whose header gives `count` facts.
    fn bin(facts: &[Keys], count: u64) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(count.to_le_bytes());
        for k in facts {
            put_keys(&mut out, k);
        }
        out
    }

    fn record(out: &mut Vec<u8>, op: u8, k: &Keys) {
        out.push(op);
        put_keys(out, k);
    }

    fn checksum(bytes: &[u8]) -> String {
        format!("{:016x}", fnv(bytes, FNV_START))
    }

    /// Write the files and a description that matches them, with `log_bytes` claimed for
    /// the log, and scan them: whether they are accepted, and the facts passed on.
    fn scan(bin: &[u8], triples: u64, log: &[u8], log_bytes: u64) -> (bool, Vec<(bool, Keys)>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SAVED_BIN), bin).unwrap();
        std::fs::write(dir.path().join(SAVED_LOG), log).unwrap();
        let meta = SavedMeta {
            dataset_id: String::new(),
            commit: 1,
            rules: String::new(),
            triples,
            bytes: bin.len() as u64,
            checksum: checksum(bin),
            log_bytes,
            log_checksum: checksum(&log[..(log_bytes as usize).min(log.len())]),
            inputs: None,
        };
        let mut seen = Vec::new();
        let ok = scan_saved(dir.path(), &meta, |added, k| seen.push((added, k)));
        (ok, seen)
    }

    /// The saved generalized facts are read back when they are consistent, and refused
    /// when a key is longer than the file, a log record has an unknown op, the count of
    /// facts is wrong or the log is shorter than its description.
    #[test]
    fn corrupt_saved_files_are_refused() {
        let (a, b) = (key("a"), key("b"));
        let good = bin(&[a.clone(), b.clone()], 2);
        let mut log = Vec::new();
        record(&mut log, b'-', &a);
        record(&mut log, b'+', &key("c"));
        let n = log.len() as u64;
        let (ok, seen) = scan(&good, 2, &log, n);
        assert!(ok);
        assert_eq!(
            seen,
            vec![
                (true, a.clone()),
                (true, b.clone()),
                (false, a.clone()),
                (true, key("c"))
            ]
        );

        // a key whose length prefix passes the end of the `.bin`, before it allocates
        let mut long = MAGIC.to_vec();
        long.extend(1u64.to_le_bytes());
        long.extend(0xFFFF_FFF0u32.to_le_bytes());
        long.extend(b"abc");
        let (ok, seen) = scan(&long, 1, &[], 0);
        assert!(!ok && seen.is_empty());
        // and of the log
        let mut bad = vec![b'+'];
        bad.extend(0xFFFF_FFF0u32.to_le_bytes());
        bad.extend(b"abc");
        assert!(!scan(&good, 2, &bad, bad.len() as u64).0);

        // an unknown op
        let mut bad = Vec::new();
        record(&mut bad, b'*', &a);
        assert!(!scan(&good, 2, &bad, bad.len() as u64).0);

        // a header that disagrees with the description, and a count past the facts
        assert!(!scan(&good, 3, &log, n).0);
        assert!(!scan(&bin(&[a.clone(), b.clone()], 3), 3, &log, n).0);
        // a count short of the facts leaves bytes the description does not cover
        assert!(!scan(&bin(&[a.clone(), b.clone()], 1), 1, &log, n).0);

        // a log shorter than its description, and one cut inside a record
        assert!(!scan(&good, 2, &log, n + 5).0);
        assert!(!scan(&good, 2, &log[..log.len() - 2], n - 2).0);
    }

    #[test]
    fn r4_p2_rollback_respects_slot_generation_and_preserves_contended_retained_credit() {
        use sparkles_core::sparql::pool::QueryPool;
        use sparkles_core::store::StoreOptions;

        let load = |store: &Store, ttl: &str| {
            let mut txn = store.write();
            let mut labels = std::collections::HashMap::new();
            let full = format!(
                "@prefix ex: <http://ex.org/> .\n\
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n{ttl}"
            );
            for quad in oxttl::TurtleParser::new().for_reader(full.as_bytes()) {
                let t = quad.unwrap();
                let q = oxrdf::Quad::new(t.subject, t.predicate, t.object, GraphName::DefaultGraph);
                let enc = txn.encode_quad(&q, &mut labels).unwrap();
                txn.insert(enc).unwrap();
            }
            txn.commit().unwrap();
        };

        let store = Store::in_memory(StoreOptions::default());
        load(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

        let retained_cap: u64 = 512 << 10;
        let pool = QueryPool::with_retained_capacity(8 << 20, retained_cap).unwrap();
        let retained_parent = pool.retained_parent();
        let cache = Cache::default().with_retained_parent(Some(retained_parent.clone()));
        let profile = crate::Profile::RdfsSimple;
        let extras = crate::Extras::default();
        let digest = crate::rules_digest(&profile, &extras);
        let inputs = vec![GraphRef::Default];
        let opts = crate::ReasonOptions::default();

        // Seed cache at commit c1.
        let r1 = crate::materialize_incremental(
            &store,
            &profile,
            &extras,
            crate::Incremental {
                since: None,
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        let c1 = r1.receipt.unwrap().commit.seq;
        assert_eq!(cache.kept().map(|(_, c)| c), Some(c1));
        assert!(pool.domain_stats().retained_reserved > 0);

        // 1. `return_unmutated` with a contended shared retained parent (0 free bytes) succeeds
        //    when the slot generation still matches.
        let snap1 = store.snapshot();
        let run_ids = input_ids(&snap1, None, &inputs);
        let work_budget = Budget::new(None);
        let err_res = previous(
            &store,
            &snap1,
            c1,
            digest,
            &inputs,
            &run_ids,
            Some(&cache),
            Err("simulated delta unavailable".into()),
            &work_budget,
            None,
            true,
        );
        assert!(err_res.is_err());
        assert_eq!(
            cache.kept().map(|(_, c)| c),
            Some(c1),
            "return_unmutated must restore unmutated entry on matching generation"
        );

        // Test `return_unmutated` directly while all remaining retained headroom is claimed,
        // and verify it refuses to restore after an intervening `cache.clear()`.
        let want = Want {
            dataset_id: store.dataset_id(),
            branch_id: store.branch_id(),
            since: c1,
            generation: &snap1.generation,
            digest,
            inputs: &inputs,
            witnesses: None,
        };
        let Taken::Kept(taken) = cache.take_for(&work_budget, &want, true) else {
            panic!("expected cached closure");
        };
        let free_now = retained_cap.saturating_sub(pool.domain_stats().retained_reserved);
        let hog = retained_parent.reserve(free_now).unwrap();
        assert_eq!(pool.domain_stats().retained_reserved, retained_cap);
        return_unmutated(Some(&cache), *taken);
        assert_eq!(
            cache.kept().map(|(_, c)| c),
            Some(c1),
            "return_unmutated must keep entry even with 0 free retained bytes"
        );
        drop(hog);

        let Taken::Kept(taken_stale) = cache.take_for(&work_budget, &want, true) else {
            panic!("expected cached closure");
        };
        cache.clear();
        return_unmutated(Some(&cache), *taken_stale);
        assert!(
            cache.kept().is_none(),
            "return_unmutated must not resurrect an entry after cache.clear() advanced slot generation"
        );
        assert_eq!(pool.domain_stats().retained_reserved, 0);

        // 2. Re-seed at c1, take out via `previous` to get `PriorCacheReceipt`, advance cache
        //    to a newer commit c2 (advancing slot generation), then call `restore_prior`:
        //    it MUST NOT overwrite the newer c2 entry.
        let r1b = crate::materialize_incremental(
            &store,
            &profile,
            &extras,
            crate::Incremental {
                since: None,
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        let c1b = r1b.receipt.unwrap().commit.seq;
        load(&store, "ex:y a ex:B .");
        let snap2 = store.snapshot();
        let raw = changes(
            &store,
            c1b,
            &snap2,
            Some(&cache),
            &inputs,
            &work_budget,
            None,
        )
        .unwrap();
        let run_ids2 = input_ids(&snap2, None, &inputs);
        let mut prev = previous(
            &store,
            &snap2,
            c1b,
            digest,
            &inputs,
            &run_ids2,
            Some(&cache),
            raw,
            &work_budget,
            None,
            true,
        )
        .unwrap();
        let receipt_c1 = prev.prior_receipt.take().expect("prior receipt");
        drop(prev);

        // Install a newer entry at c2 into `cache` (slot generation advances).
        let r2 = crate::materialize_incremental(
            &store,
            &profile,
            &extras,
            crate::Incremental {
                since: None,
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        let c2 = r2.receipt.unwrap().commit.seq;
        assert!(c2 > c1b);
        let gen_c2 = cache.generation();
        assert_eq!(cache.kept().map(|(_, c)| c), Some(c2));

        // Stale rollback from c1 must NOT overwrite c2 or change its generation.
        restore_prior(Some(&cache), receipt_c1);
        assert_eq!(
            cache.kept().map(|(_, c)| c),
            Some(c2),
            "restore_prior must not overwrite a newer cache generation"
        );
        assert_eq!(cache.generation(), gen_c2);

        // Clearing the cache releases all retained credit cleanly back to 0.
        cache.clear();
        assert_eq!(pool.domain_stats().retained_reserved, 0);
        assert_eq!(pool.granted(), 0);
    }
}
