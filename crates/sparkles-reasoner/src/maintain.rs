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
use diagnostic_summary::read_saved;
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
use sparkles_core::access::triples::support::{Registration, Supports};
use sparkles_core::history::At;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::store::{Chunk, DiffOp, DiffOptions, Generation, Snapshot, Store};
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod support;

struct ProofSlot(Mutex<CacheSlot>);

impl std::ops::Deref for ProofSlot {
    type Target = Mutex<CacheSlot>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl CacheSlot {
    fn take_kept(&mut self) -> Option<Kept> {
        let kept = self.kept.take()?;
        if let Some(registration) = &kept.registration {
            registration.set_provider(None);
        }
        Some(kept)
    }

    fn install(&mut self, slot: &Arc<ProofSlot>, k: Kept) -> Option<Kept> {
        if let Some(registration) = &k.registration {
            // Restored witnesses can accelerate maintenance, but the sidecar
            // does not establish derivations. Withhold the entire provider,
            // including reviewed proofs, until a fresh build replaces them.
            let trusted = k
                .witnesses
                .as_ref()
                .is_none_or(Witnesses::can_authorize_visibility);
            let provider: Arc<dyn Supports> = slot.clone();
            registration.set_provider(trusted.then_some(&provider));
        }
        self.kept.replace(k)
    }
}

struct CacheSlot {
    kept: Option<Kept>,
    /// the state of the last `shacl-af` run: a run of either kind replaces the other's
    shacl: Option<ShaclEntry>,
    generation: u64,
}

/// The closure of a dataset's last materialization, kept in memory for the next run.
///
/// The closure keeps its derived facts in memory and reads the explicit facts from the
/// snapshot of its commit. A run that updates the closure takes it out and puts the new
/// one back after its commit. Retention is bounded by both `max_bytes`
/// ([`DEFAULT_CACHE_BYTES`] by default) and `max_triples` ([`DEFAULT_CACHE_TRIPLES`]).
pub struct Cache {
    kept: Arc<ProofSlot>,
    max_triples: AtomicUsize,
    max_bytes: AtomicUsize,
    retained_parent: Option<crate::ParentHandle>,
    /// the state one run over an isolated overlay starts from (see [`Cache::for_overlay`])
    seed: Option<Seed>,
    #[cfg(test)]
    on_take_detached: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// The materialization that a run over an isolated overlay updates: the overlay's first
/// state, which holds its inferred graph, and its generalized facts, which no graph holds.
struct Seed {
    base: Arc<Snapshot>,
    digest: u64,
    /// the input graphs, sorted
    inputs: Vec<GraphRef>,
    keys: Vec<Keys>,
    /// the charge of `keys`, declared after them so that they drop first
    _held: Held,
}

/// Default byte budget for retained closures in [`Cache`] (256 MiB).
pub const DEFAULT_CACHE_BYTES: usize = 256 << 20;

/// Default triple-count ceiling of [`Cache::new`].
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

/// One rule instance for a fact of a retained materialization. Variables
/// follow the compiled rule's slot order. Premises may themselves be derived.
#[derive(Debug, Clone)]
pub struct FactDerivation {
    pub commit: u64,
    pub rule: String,
    pub bindings: Vec<Term>,
    pub premises: Vec<oxrdf::Triple>,
}

/// The derivation of `t` that the records of `c`, the closure of `commit`, hold (see
/// [`Cache::derivation`]).
pub(crate) fn recorded_derivation(
    c: &Closure,
    commit: u64,
    t: &oxrdf::Triple,
) -> anyhow::Result<Option<FactDerivation>> {
    let id = |term: &Term| c.terms.lookup_id(term);
    let (Some(s), Some(p), Some(o)) = (
        id(&t.subject.clone().into()),
        id(&t.predicate.clone().into()),
        id(&t.object),
    ) else {
        return Ok(None);
    };
    let fact = [s, p, o];
    if c.graph.position(&fact).is_none_or(|row| c.flagged(row)) {
        return Ok(None);
    }
    let Some((schema, bindings)) = c.graph.live_record(&fact)? else {
        return Ok(None);
    };
    let premise = |[s, p, o]: Triple| {
        let subject = match c.terms.term(s)? {
            Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(n) => oxrdf::NamedOrBlankNode::BlankNode(n),
            _ => return None,
        };
        let Term::NamedNode(predicate) = c.terms.term(p)? else {
            return None;
        };
        Some(oxrdf::Triple::new(subject, predicate, c.terms.term(o)?))
    };
    let premises: Option<Vec<_>> = crate::tier::records::premises(schema, bindings)
        .map(premise)
        .collect();
    let values: Option<Vec<_>> = bindings.iter().map(|&v| c.terms.term(v)).collect();
    Ok(premises
        .zip(values)
        .map(|(premises, bindings)| FactDerivation {
            commit,
            rule: schema.name.to_string(),
            bindings,
            premises,
        }))
}

impl Default for Cache {
    fn default() -> Cache {
        Cache::new(DEFAULT_CACHE_TRIPLES)
    }
}

impl Cache {
    /// A cache that keeps closures of at most `max_triples` derived facts (0 keeps
    /// none), additionally bounded by [`DEFAULT_CACHE_BYTES`].
    pub fn new(max_triples: usize) -> Cache {
        Cache {
            kept: Arc::new(ProofSlot(Mutex::new(CacheSlot {
                kept: None,
                shacl: None,
                generation: 0,
            }))),
            max_triples: AtomicUsize::new(max_triples),
            max_bytes: AtomicUsize::new(DEFAULT_CACHE_BYTES),
            retained_parent: None,
            seed: None,
            #[cfg(test)]
            on_take_detached: Mutex::new(None),
        }
    }

    /// A cache for one incremental run over an isolated overlay store, whose state `base`
    /// holds the inferred graph of the materialization at `commit` of `store` and the
    /// same quads in the graphs `inputs`. The run updates that materialization from the
    /// changes since `base`, and the cache keeps nothing afterwards.
    ///
    /// The generalized facts come from the closure that `live` keeps for the commit, which
    /// stays there and serves other readers, or else from what a persistent dataset saved
    /// for it. `None` when neither has them for these rules. `max_memory` and `parent`
    /// bound and charge the copy, and `check` stops it.
    #[doc(hidden)]
    pub fn for_overlay(
        store: &Store,
        commit: u64,
        live: Option<&Cache>,
        (profile, extras): (&crate::Profile, &crate::Extras),
        (base, mut inputs): (Arc<Snapshot>, Vec<GraphRef>),
        (max_memory, parent): (Option<usize>, Option<crate::ParentHandle>),
        check: &dyn Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Cache>> {
        let digest = crate::maintenance_digest(profile, extras, false);
        let budget = Budget::for_run(max_memory, parent);
        let mut held = Held::new(&budget);
        let kept = match live {
            Some(live) => live.generalized_keys(store, commit, digest, &mut held, check)?,
            None => None,
        };
        let keys = match (kept, store.root()) {
            (Some(keys), _) => keys,
            (None, None) => return Ok(None),
            (None, Some(root)) => {
                match read_saved(root, store.dataset_id(), commit, digest, &budget, check)? {
                    Saved::Found(_, keys, read) => {
                        held = read;
                        keys
                    }
                    Saved::OtherRules | Saved::Missing => return Ok(None),
                }
            }
        };
        check()?;
        inputs.sort();
        inputs.dedup();
        let mut cache = Cache::new(0).with_max_bytes(0);
        cache.seed = Some(Seed {
            base,
            digest,
            inputs,
            keys,
            _held: held,
        });
        Ok(Some(cache))
    }

    /// The generalized facts of the closure kept for `commit` and the rules `digest`, as
    /// term keys, without taking the closure. The slot's lock covers a copy of the fact
    /// ids and of the terms local to the closure. The store's terms are read after it.
    fn generalized_keys(
        &self,
        store: &Store,
        commit: u64,
        digest: u64,
        held: &mut Held,
        check: &dyn Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Vec<Keys>>> {
        let mut local: FxHashMap<u64, Option<Vec<u8>>> = FxHashMap::default();
        let (snap, facts) = {
            let slot = self.kept.lock();
            let Some(k) = slot.kept.as_ref().filter(|k| {
                k.dataset_id == store.dataset_id()
                    && k.branch_id == store.branch_id()
                    && k.commit == commit
                    && k.digest == digest
            }) else {
                return Ok(None);
            };
            held.try_grow(k.generalized.len().saturating_mul(size_of::<Triple>()))?;
            let mut facts: Vec<Triple> = Vec::with_capacity(k.generalized.len());
            for (i, fact) in k.generalized.iter().enumerate() {
                if i.is_multiple_of(1024) {
                    check()?;
                }
                for &id in fact {
                    if Id(id).tag() == sparkles_core::id::Tag::Local && !local.contains_key(&id) {
                        let key = k.closure.terms.key_of(id);
                        held.try_grow(96 + key.as_ref().map_or(0, Vec::len))?;
                        local.insert(id, key);
                    }
                }
                facts.push(*fact);
            }
            (k.snap.clone(), facts)
        };
        held.try_grow(facts.len().saturating_mul(size_of::<Keys>()))?;
        let mut keys = Vec::with_capacity(facts.len());
        for (i, fact) in facts.iter().enumerate() {
            if i.is_multiple_of(1024) {
                check()?;
            }
            let key = |id: u64| match Id(id).tag() {
                sparkles_core::id::Tag::Local => local.get(&id).cloned().flatten(),
                sparkles_core::id::Tag::Vocab | sparkles_core::id::Tag::Delta => {
                    snap.key(Id(id)).map(|k| k.into_owned())
                }
                _ => snap.term(Id(id)).map(|t| sparkles_core::id::term_key(&t)),
            };
            // A fact with a term that has no key, such as a relation row, is internal to
            // the closure, and the run derives it again as it does from saved facts.
            if let (Some(s), Some(p), Some(o)) = (key(fact[0]), key(fact[1]), key(fact[2])) {
                held.try_grow(s.capacity() + p.capacity() + o.capacity())?;
                keys.push([s, p, o]);
            }
        }
        Ok(Some(keys))
    }

    /// Set the retained byte ceiling for this cache (0 keeps none).
    pub fn with_max_bytes(self, max_bytes: usize) -> Cache {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
        self
    }

    /// Update the retained byte ceiling (a kept closure over it is dropped on the next run).
    pub fn set_max_bytes(&self, bytes: usize) {
        self.max_bytes.store(bytes, Ordering::Relaxed);
    }

    /// The largest closure kept, in estimated heap bytes.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes.load(Ordering::Relaxed)
    }

    fn fits_bytes(&self, retained_bytes: usize) -> bool {
        let max_bytes = self.max_bytes.load(Ordering::Relaxed);
        max_bytes > 0 && retained_bytes <= max_bytes
    }

    fn fits(&self, live: usize, retained_bytes: usize) -> bool {
        live <= self.max_triples.load(Ordering::Relaxed) && self.fits_bytes(retained_bytes)
    }

    #[cfg(test)]
    pub(crate) fn has_shacl_entry(&self) -> bool {
        self.kept.lock().shacl.is_some()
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
            (slot.take_kept(), slot.shacl.take())
        };
        drop(old);
    }

    /// The triples the rules of the kept `shacl-af` state infer, and the commit it
    /// belongs to, when one is kept.
    #[doc(hidden)]
    pub fn shacl_kept(&self) -> Option<(usize, u64)> {
        let slot = self.kept.lock();
        let e = slot.shacl.as_ref()?;
        match &e.state {
            ShaclState::Kept(k) => Some((k.inferred_len(), e.commit)),
            ShaclState::Blocked(_) => None,
        }
    }

    /// Return the commit and one support from the cached rule instances.
    /// No rule search or witness antichain is required. Only callers allowed
    /// to read the whole input may use this. Missing records return `None`.
    /// The instance, memory and cancellation limits apply to the traversal.
    pub fn why(
        &self,
        t: &oxrdf::Triple,
        opts: &crate::explain::ExplainOptions,
    ) -> anyhow::Result<Option<(u64, sparkles_incremental::prov::Witness)>> {
        let slot = self.kept.lock();
        let Some(k) = slot.kept.as_ref() else {
            return Ok(None);
        };
        crate::explain::budget_errors(crate::explain::recorded_witness(&k.closure, t, opts))
            .map(|w| w.map(|w| (k.commit, w)))
    }

    /// Read a recorded derivation without searching. Returns `None` for
    /// explicit facts, missing records and non-RDF premises, and an error when
    /// a premise cannot be looked up in the store. Like `witnesses`,
    /// this requires access to the whole cached input, including its schema.
    pub fn derivation(&self, t: &oxrdf::Triple) -> anyhow::Result<Option<FactDerivation>> {
        let slot = self.kept.lock();
        match slot.kept.as_ref() {
            Some(k) => recorded_derivation(&k.closure, k.commit, t),
            None => Ok(None),
        }
    }

    /// The witnesses of `t` in the kept closure: `None` when no closure with witnesses
    /// is kept (see [`crate::ReasonOptions::witnesses`]) or `t` is not one of its facts.
    /// An asserted fact that no rule derives has its own quad as its witness, and an error
    /// means that the store could not be read to find it.
    /// The caller owns the report and its temporary keys. Reading an
    /// assertion never requests additional retained cache credit.
    pub fn witnesses(&self, t: &oxrdf::Triple) -> anyhow::Result<Option<FactWitnesses>> {
        use sparkles_core::id::{inline_id, term_key};
        // Prepare the lookup keys before taking the slot. Reuse them for
        // asserted facts outside the index, including large literals.
        let subject = t.subject.clone().into();
        let predicate = t.predicate.clone().into();
        let terms = [&subject, &predicate, &t.object];
        let keys = terms.map(term_key);
        let slot = self.kept.lock();
        let Some(k) = slot.kept.as_ref() else {
            return Ok(None);
        };
        let Some(w) = k.witnesses.as_ref() else {
            return Ok(None);
        };
        let id = |i: usize| {
            let term = terms[i];
            if matches!(term, Term::BlankNode(_)) {
                k.snap.lookup_term(term)
            } else {
                inline_id(term).or_else(|| k.snap.lookup_key(&keys[i]))
            }
        };
        let (Some(s), Some(p), Some(o)) = (id(0), id(1), id(2)) else {
            return Ok(None);
        };
        let annotation = w.report_with_keys(&k.closure, &[s.0, p.0, o.0], &keys)?;
        Ok(annotation.map(|annotation| FactWitnesses {
            commit: k.commit,
            annotation,
        }))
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
    /// is of no use to the run. Unless `preserve_on_mismatch` is set for rollback,
    /// it is dropped, and the run does not fail for its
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
                    (slot.take_kept(), 0, Some(Taken::None))
                }
            } else if kept.digest != want.digest {
                if preserve_on_mismatch {
                    (None, 0, Some(Taken::RulesChanged))
                } else {
                    slot.generation = slot.generation.wrapping_add(1);
                    (slot.take_kept(), 0, Some(Taken::RulesChanged))
                }
            } else if kept.inputs != want.inputs {
                if preserve_on_mismatch {
                    (None, 0, Some(Taken::InputsChanged))
                } else {
                    slot.generation = slot.generation.wrapping_add(1);
                    (slot.take_kept(), 0, Some(Taken::InputsChanged))
                }
            } else {
                let generation = slot.generation;
                (slot.take_kept(), generation, None)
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

    fn restore_at_generation_inner(&self, k: Kept, expected_gen: u64, check_triples: bool) -> bool {
        let bytes = k.retained_bytes();
        let fits = if check_triples {
            self.fits(k.closure.graph.live(), bytes)
        } else {
            self.fits_bytes(bytes)
        };
        if !fits {
            drop(k);
            return false;
        }
        let displaced = {
            let mut slot = self.kept.lock();
            if slot.generation == expected_gen && slot.kept.is_none() {
                slot.install(&self.kept, k);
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
        if !self.fits(k.closure.graph.live(), k.retained_bytes()) {
            drop(k);
            return;
        }
        let old = {
            let mut slot = self.kept.lock();
            slot.generation = slot.generation.wrapping_add(1);
            (slot.install(&self.kept, k), slot.shacl.take())
        };
        drop(old);
    }

    /// Take the kept `shacl-af` state out for a run that wants the state of `want`, as
    /// [`Cache::take_for`] takes a closure. A state of another dataset, branch, commit or
    /// generation, or for other rules or input graphs, is dropped unless
    /// `preserve_on_mismatch` is set. The reason why the rules cannot be maintained stays.
    fn take_shacl(&self, want: &Want<'_>, preserve_on_mismatch: bool) -> ShaclTaken {
        let (dropped, outcome) = {
            let mut slot = self.kept.lock();
            let Some(e) = slot.shacl.as_ref() else {
                return ShaclTaken::None;
            };
            let mismatch = if e.dataset_id != want.dataset_id
                || e.branch_id != want.branch_id
                || e.commit != want.since
                || !Arc::ptr_eq(&e.snap.generation, want.generation)
            {
                Some(ShaclTaken::None)
            } else if e.digest != want.digest {
                Some(ShaclTaken::RulesChanged)
            } else if e.inputs != want.inputs {
                Some(ShaclTaken::InputsChanged)
            } else if !self.fits_bytes(shacl_entry_bytes(&e.inputs, &e.state)) {
                slot.generation = slot.generation.wrapping_add(1);
                let evicted = slot.shacl.take();
                drop(slot);
                drop(evicted);
                return ShaclTaken::None;
            } else if let ShaclState::Blocked(r) = &e.state {
                return ShaclTaken::Blocked(r.clone());
            } else {
                None
            };
            match mismatch {
                Some(outcome) if preserve_on_mismatch => return outcome,
                Some(outcome) => {
                    slot.generation = slot.generation.wrapping_add(1);
                    (slot.shacl.take(), outcome)
                }
                None => {
                    let slot_generation = slot.generation;
                    let entry = slot.shacl.take().expect("checked above");
                    (
                        None,
                        ShaclTaken::Kept(Box::new(TakenShacl {
                            entry,
                            slot_generation,
                        })),
                    )
                }
            }
        };
        drop(dropped);
        outcome
    }
}

/// The state a `shacl-af` run kept in a [`Cache`] for the next run.
struct ShaclEntry {
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    /// the commit the state is the materialization of
    commit: u64,
    digest: u64,
    /// the input graphs, sorted
    inputs: Vec<GraphRef>,
    /// the snapshot at `commit`
    snap: Arc<Snapshot>,
    state: ShaclState,
    /// the retained charge of `state`, declared after it so that the state drops first
    _held: Option<Held>,
}

/// What a `shacl-af` run keeps for the next one.
pub(crate) enum ShaclState {
    /// the inferences of each rule at each focus node, for a maintained run
    Kept(Box<crate::shacl_af::Kept>),
    /// why the rules cannot be maintained
    Blocked(String),
}

/// A kept `shacl-af` state taken out of a [`Cache`], with the slot generation it was taken
/// at, so that a run that does not change it can put it back.
pub(crate) struct TakenShacl {
    entry: ShaclEntry,
    slot_generation: u64,
}

impl TakenShacl {
    /// The state, unchanged, for the checks a run makes before it changes a state.
    pub(crate) fn kept(&self) -> &crate::shacl_af::Kept {
        match &self.entry.state {
            ShaclState::Kept(k) => k,
            ShaclState::Blocked(_) => unreachable!("a blocked state is never taken"),
        }
    }

    /// The state, for a run that changes it: its retained charge is released, and the run
    /// charges it while it runs.
    pub(crate) fn into_kept(self) -> crate::shacl_af::Kept {
        let ShaclEntry { state, _held, .. } = self.entry;
        drop(_held);
        match state {
            ShaclState::Kept(k) => *k,
            ShaclState::Blocked(_) => unreachable!("a blocked state is never taken"),
        }
    }
}

/// What [`take_shacl`] found.
pub(crate) enum ShaclTaken {
    /// no state is kept, or one of another dataset, branch, commit or generation
    None,
    /// the kept state is for other rules
    RulesChanged,
    /// the kept state is for other input graphs
    InputsChanged,
    /// the previous run's rules cannot be maintained, for this reason
    Blocked(String),
    Kept(Box<TakenShacl>),
}

/// Take the `shacl-af` state kept for commit `since` of `snap`'s generation, the rules
/// of `digest` and the input graphs `inputs` out of `cache`.
pub(crate) fn take_shacl(
    store: &Store,
    cache: Option<&Cache>,
    snap: &Arc<Snapshot>,
    since: u64,
    digest: u64,
    inputs: &[GraphRef],
    preserve_on_mismatch: bool,
) -> ShaclTaken {
    let Some(cache) = cache else {
        return ShaclTaken::None;
    };
    let want = Want {
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        since,
        generation: &snap.generation,
        digest,
        inputs,
        witnesses: None,
    };
    cache.take_shacl(&want, preserve_on_mismatch)
}

/// Put a taken `shacl-af` state that a run did not change back into `cache`, unless
/// another run changed the slot since it was taken or the entry now exceeds the cache's
/// retention limits.
pub(crate) fn restore_shacl(cache: Option<&Cache>, taken: TakenShacl) {
    let Some(cache) = cache else {
        return;
    };
    let bytes = shacl_entry_bytes(&taken.entry.inputs, &taken.entry.state);
    let fits = match &taken.entry.state {
        ShaclState::Kept(k) => cache.fits(k.inferred_len(), bytes),
        ShaclState::Blocked(_) => cache.fits_bytes(bytes),
    };
    if !fits {
        drop(taken);
        return;
    }
    let displaced = {
        let mut slot = cache.kept.lock();
        if slot.generation == taken.slot_generation && slot.kept.is_none() && slot.shacl.is_none() {
            slot.shacl = Some(taken.entry);
            None
        } else {
            Some(taken)
        }
    };
    drop(displaced);
}

/// Keep what a `shacl-af` run keeps for the next one in `cache` after the run's commit,
/// while the commit kept the generation (a commit that rebuilt it changed every id the
/// state holds). A state of more inferred triples than the cache keeps, or one that does
/// not fit the cache's retained budget, is not kept. Whether it was kept.
#[allow(clippy::too_many_arguments)]
pub(crate) fn keep_shacl(
    store: &Store,
    cache: Option<&Cache>,
    receipt: &sparkles_core::commit::Receipt,
    before: &Arc<Snapshot>,
    committed_snap: &Arc<Snapshot>,
    digest: u64,
    inputs: &[GraphRef],
    mut state: ShaclState,
) -> bool {
    let Some(cache) = cache else {
        return false;
    };
    // commit_with_snapshot returns the unchanged store base on a no-op.
    // The evaluation view can carry the writer's local-only tier policy.
    let snap = committed_snap.clone();
    if snap.commit != receipt.commit.seq || !Arc::ptr_eq(&snap.generation, &before.generation) {
        return false;
    }
    let total_bytes = shacl_entry_bytes(inputs, &state);
    let fits = match &state {
        ShaclState::Kept(k) => cache.fits(k.inferred_len(), total_bytes),
        ShaclState::Blocked(_) => cache.fits_bytes(total_bytes),
    };
    if !fits {
        return false;
    }
    // Drop any stale entry first so replacing it does not hold both against the parent pool.
    cache.clear();
    let retained = Budget::retained(Some(cache.max_bytes()), cache.retained_parent());
    let held = match Held::try_new_exact(&retained, total_bytes) {
        Ok(h) => {
            if let ShaclState::Kept(k) = &mut state {
                k.snap = snap.clone();
                // the cache's charge takes over from the run's
                drop(k.held.take());
            }
            Some(h)
        }
        Err(e) => {
            tracing::warn!("the kept shacl-af state did not fit the retained budget: {e}");
            return false;
        }
    };
    let entry = ShaclEntry {
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        commit: receipt.commit.seq,
        digest,
        inputs: inputs.to_vec(),
        snap,
        state,
        _held: held,
    };
    let old = {
        let mut slot = cache.kept.lock();
        slot.generation = slot.generation.wrapping_add(1);
        (slot.take_kept(), slot.shacl.replace(entry))
    };
    drop(old);
    true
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

fn graph_refs_bytes(inputs: &[GraphRef]) -> usize {
    inputs
        .len()
        .saturating_mul(std::mem::size_of::<GraphRef>())
        .saturating_add(
            inputs
                .iter()
                .map(|g| match g {
                    GraphRef::Default => 0,
                    GraphRef::Named(s) => s.len(),
                })
                .fold(0usize, usize::saturating_add),
        )
}

fn saved_meta_bytes(saved: &SavedMeta) -> usize {
    std::mem::size_of::<SavedMeta>()
        .saturating_add(saved.dataset_id.len())
        .saturating_add(saved.rules.len())
        .saturating_add(saved.checksum.len())
        .saturating_add(saved.log_checksum.len())
        .saturating_add(saved.inputs.as_deref().map_or(0, graph_refs_bytes))
}

fn kept_metadata_bytes(inputs: &[GraphRef], saved: Option<&SavedMeta>) -> usize {
    graph_refs_bytes(inputs).saturating_add(saved.map_or(0, saved_meta_bytes))
}

fn shacl_entry_bytes(inputs: &[GraphRef], state: &ShaclState) -> usize {
    let state_bytes = match state {
        ShaclState::Kept(k) => k.heap_bytes(),
        ShaclState::Blocked(reason) => {
            std::mem::size_of::<ShaclEntry>().saturating_add(reason.len())
        }
    };
    state_bytes.saturating_add(graph_refs_bytes(inputs))
}

pub(crate) struct Kept {
    registration: Option<Registration>,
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
    saved: Option<Arc<SavedMeta>>,
    /// retained charge for `generalized`, declared after it so payload drops first
    generalized_held: Held,
    /// retained charge for owned metadata (`inputs` + `saved`), declared after payloads
    metadata_held: Held,
}

impl Kept {
    /// Complete retained byte charge: closure heap, witnesses, generalized facts, and owned
    /// metadata (`inputs` and `saved`).
    fn retained_bytes(&self) -> usize {
        self.closure
            .heap_bytes()
            .saturating_add(self.witnesses.as_ref().map_or(0, Witnesses::heap_bytes))
            .saturating_add(self.generalized_held.bytes())
            .saturating_add(kept_metadata_bytes(&self.inputs, self.saved.as_deref()))
    }

    /// Atomically validate, reserve once on `budget`, and commit credit for the closure,
    /// its witnesses, and its generalized facts without dropping a probe reservation.
    fn transfer_budget(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        let mut prepared = Held::new(budget);
        self.transfer_budget_using(budget, &mut prepared, false)?;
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
        include_metadata: bool,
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
            let bytes = self.generalized_held.bytes();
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
        let meta_plan = if !include_metadata || Arc::ptr_eq(self.metadata_held.budget(), budget) {
            None
        } else {
            let meta_source = self.metadata_held.budget().clone();
            let bytes = self.metadata_held.bytes();
            if bytes != 0
                && meta_source.parent().is_some()
                && budget.parent().is_some()
                && meta_source.domain() != budget.domain()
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
            .and_then(|n| n.checked_add(meta_plan.unwrap_or(0)))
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
        if let Some(meta_bytes) = meta_plan {
            let old_meta = std::mem::replace(&mut self.metadata_held, prepared.split(meta_bytes));
            drop(old_meta);
        }
        Ok(())
    }
}

/// The original entry stays admitted beside the working copy until commit.
/// Rollback returns its exact dictionary, rows and witnesses without a scan.
pub(crate) struct PriorCacheReceipt(Box<TakenKept>);

pub(crate) fn restore_prior(cache: Option<&Cache>, receipt: PriorCacheReceipt) {
    return_unmutated(cache, *receipt.0);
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
    if !cache.fits(taken.kept.closure.graph.live(), taken.kept.retained_bytes()) {
        return;
    }
    let (kept_budget, mut prepared) = match taken.retained_credit.take() {
        Some(credit) => (credit.budget().clone(), credit),
        None => {
            let b = Budget::retained(Some(cache.max_bytes()), cache.retained_parent());
            let h = Held::new(&b);
            (b, h)
        }
    };
    if taken
        .kept
        .transfer_budget_using(&kept_budget, &mut prepared, true)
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
    pub saved: Option<Arc<SavedMeta>>,
    /// The table can outlive the input changes through publication.
    pub generalized_held: Held,
    _changes_held: Held,
    /// rollback receipt when the closure was taken from an in-memory [`Cache`]
    pub prior_receipt: Option<PriorCacheReceipt>,
}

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

    fn check(&self) -> sparkles_core::Result<()> {
        if self
            .opts
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(sparkles_core::Error::Cancelled);
        }
        Ok(())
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
        let of = |dataset_id: uuid::Uuid, branch_id: uuid::Uuid, commit: u64, s: &Snapshot| {
            dataset_id == store.dataset_id()
                && branch_id == store.branch_id()
                && commit == since
                && Arc::ptr_eq(&s.generation, &snap.generation)
        };
        slot.kept
            .as_ref()
            .filter(|k| of(k.dataset_id, k.branch_id, k.commit, &k.snap))
            .map(|k| k.snap.clone())
            .or_else(|| {
                slot.shacl
                    .as_ref()
                    .filter(|e| of(e.dataset_id, e.branch_id, e.commit, &e.snap))
                    .map(|e| e.snap.clone())
            })
            .or_else(|| {
                c.seed
                    .as_ref()
                    .map(|s| &s.base)
                    .filter(|s| of(s.dataset_id, s.branch_id, s.commit, s))
                    .cloned()
            })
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

/// Keep the old table charged until its replacement is live. Deletions can
/// lower the reported capacity without releasing any of its buckets.
pub(crate) fn insert_generalized(
    set: &mut FxHashSet<Triple>,
    held: &mut Held,
    t: Triple,
) -> Result<bool, BudgetFailure> {
    if set.len() < set.capacity() {
        return Ok(set.insert(t));
    }
    if set.contains(&t) {
        return Ok(false);
    }
    let needed = set
        .len()
        .checked_add(1)
        .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
    let bytes = table_bytes(table_capacity(needed), size_of::<Triple>());
    let next = Held::try_new_exact(held.budget(), bytes)?;
    // An implicit resize after deletions can double the physical table.
    // Build at the admitted capacity even when the old table has tombstones.
    let mut fresh = FxHashSet::with_capacity_and_hasher(needed, Default::default());
    fresh.extend(set.drain());
    fresh.insert(t);
    *set = fresh;
    *held = next;
    debug_assert_eq!(held.bytes(), set_bytes(set));
    Ok(true)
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
/// and this run fails. Runs that request rollback leave mismatched entries in place
/// and keep a receipt for restoring a matching entry on a pre-commit abort. Other
/// runs discard mismatches and drop the mutated closure on failure. A closure read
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
    opts: &crate::ReasonOptions,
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
        Taken::Kept(k) => Some(k),
    };
    if let Some(taken) = kept {
        let raw = match raw {
            Ok(r) => r,
            Err(reason) => {
                if preserve_cache_on_mismatch {
                    return_unmutated(cache, *taken);
                }
                return Err(
                    Fallback(crate::contract::FallbackReason::DeltaUnavailable { reason }).into(),
                );
            }
        };
        // The working copy drops before this guard on every error, including
        // any temporary reference it holds to the original base tier.
        let mut guard = crate::CacheRestoreGuard::new(cache);
        let (mut closure, mut witnesses, mut generalized_held, mut generalized, saved) =
            if preserve_cache_on_mismatch {
                let k = &mut guard.receipt.insert(PriorCacheReceipt(taken)).0.kept;
                let closure = k.closure.try_copy_for_update(budget, opts)?;
                let held = Held::try_new_exact(
                    budget,
                    table_bytes(table_capacity(k.generalized.len()), size_of::<Triple>()),
                )?;
                let mut generalized =
                    FxHashSet::with_capacity_and_hasher(k.generalized.len(), Default::default());
                for (i, &t) in k.generalized.iter().enumerate() {
                    if i.is_multiple_of(32) {
                        crate::check_run_controls(opts)?;
                    }
                    generalized.insert(t);
                }
                crate::check_run_controls(opts)?;
                let witnesses = k
                    .witnesses
                    .as_ref()
                    .map(|w| w.try_clone_with_budget(budget))
                    .transpose()?;
                (closure, witnesses, held, generalized, k.saved.clone())
            } else {
                let k = taken.kept;
                (
                    k.closure,
                    k.witnesses,
                    k.generalized_held,
                    k.generalized,
                    k.saved,
                )
            };
        crate::check_run_controls(opts)?;
        let moved = closure.terms.rebase(snap.clone())?;
        closure.try_remap(&moved)?;
        if let Some(w) = witnesses.as_mut() {
            w.remap(&moved);
        }
        let old_lookups = closure.set_inputs(snap.clone(), run_ids)?;
        remap_set(&mut generalized, &moved, &mut generalized_held)?;
        let mut changes_held = Held::new(budget);
        let changes = raw.resolve(&closure.terms, snap, &ids, &mut changes_held)?;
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
        closure.try_settle()?;
        budget.check()?;
        return Ok(Previous {
            closure,
            witnesses,
            generalized,
            changes,
            source: "memory",
            saved,
            generalized_held,
            _changes_held: changes_held,
            prior_receipt: guard.receipt.take(),
        });
    }
    let seed = cache
        .and_then(|c| c.seed.as_ref())
        .filter(|s| s.base.dataset_id == dataset_id && s.base.commit == since);
    let root = store.root();
    let check = || crate::check_run_controls(opts);
    // Declared before the facts, so that the charge outlives them.
    let mut read_held = None;
    let mut read = Vec::new();
    let (meta, keys) = if let Some(seed) = seed {
        if seed.digest != digest {
            return Err(rules_changed().into());
        }
        if seed.inputs != inputs {
            return Err(inputs_changed().into());
        }
        (None, &seed.keys)
    } else {
        let Some(root) = root else {
            return Err(Fallback(crate::contract::FallbackReason::NoPriorState {
                since,
                detail: "no closure of the previous run is kept in memory".into(),
            })
            .into());
        };
        match read_saved(root, dataset_id, since, digest, budget, &check)? {
            Saved::Found(meta, ..) if meta.input_graphs() != inputs => {
                return Err(inputs_changed().into());
            }
            Saved::Found(meta, keys, held) => {
                read_held = Some(held);
                read = keys;
                (Some(meta), &read)
            }
            Saved::OtherRules => return Err(rules_changed().into()),
            Saved::Missing => {
                return Err(Fallback(crate::contract::FallbackReason::NoPriorState {
                    since,
                    detail: format!("no closure state is saved for commit {since}"),
                })
                .into());
            }
        }
    };
    let raw = raw
        .map_err(|reason| Fallback(crate::contract::FallbackReason::DeltaUnavailable { reason }))?;
    let terms = Terms::new_in(snap.clone(), budget)?;
    let mut changes_held = Held::new(budget);
    let changes = raw.resolve(&terms, snap, &ids, &mut changes_held)?;
    let generalized_held = Held::try_new_exact(
        budget,
        table_bytes(table_capacity(keys.len()), size_of::<Triple>()),
    )?;
    let mut generalized = FxHashSet::with_capacity_and_hasher(keys.len(), Default::default());
    for (i, k) in keys.iter().enumerate() {
        if i.is_multiple_of(1024) {
            check()?;
        }
        // Literals that ids hold inline and blank nodes are not in the vocabulary, so
        // their keys are decoded. A local id in place of theirs would leave the fact out
        // of joins and deletions.
        let id = |b: &[u8]| -> anyhow::Result<u64> {
            if !matches!(b.first(), Some(b'"' | b'_')) {
                return terms.try_id_for_key_controlled(b, check);
            }
            let (term, scratch) = crate::terms::decode_key_controlled(b, budget)?;
            let id = terms.try_id_for_controlled(&term, check);
            drop(term);
            drop(scratch);
            id
        };
        generalized.insert([id(&k[0])?, id(&k[1])?, id(&k[2])?]);
    }
    drop(read);
    drop(read_held);
    budget.check()?;
    let closure = reconstruct(snap, terms, &changes, &generalized, run_ids, budget, &check)?;
    let witnesses = witnesses.zip(root).and_then(|(max, root)| {
        crate::witness::persist::Scope {
            store,
            snap,
            commit: since,
            rules: digest,
            inputs,
        }
        .load(
            root,
            max,
            budget,
            opts.cancel.as_deref(),
            &closure,
            &changes,
        )
        .ok()
    });
    Ok(Previous {
        closure,
        witnesses,
        generalized,
        changes,
        source: "store",
        saved: meta.map(Arc::new),
        generalized_held,
        _changes_held: changes_held,
        prior_receipt: None,
    })
}

/// Rebuild the set beside the original. Transfer the replacement charge
/// to the caller after the old table has been freed.
fn remap_set(
    s: &mut FxHashSet<Triple>,
    moved: &FxHashMap<u64, u64>,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if moved.is_empty() || !s.iter().flatten().any(|x| moved.contains_key(x)) {
        return Ok(());
    }
    let bytes = table_bytes(table_capacity(s.len()), size_of::<Triple>());
    let next = Held::try_new_exact(held.budget(), bytes)?;
    let m = |x: u64| moved.get(&x).copied().unwrap_or(x);
    *s = s.iter().map(|t| [m(t[0]), m(t[1]), m(t[2])]).collect();
    *held = next;
    Ok(())
}

/// The facts probed against the input graphs between two polls of a rebuild.
const PROBE_STEP: usize = 1 << 18;

/// The closure as of the previous run, over the input graphs of `snap` (`inputs`, in the
/// order the run resolved them): the inferred graph then and the generalized facts, as
/// its derived tier. A fact the input graphs held then is not a derived fact, so the
/// facts of the inferred graph are probed against the input graphs in one sorted pass.
/// `check` stops it.
fn reconstruct(
    snap: &Arc<Snapshot>,
    terms: Terms,
    ch: &Changes,
    generalized: &FxHashSet<Triple>,
    inputs: &[Id],
    budget: &Arc<Budget>,
    check: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<Closure> {
    check()?;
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
        let mut stopped = None;
        let mut rows = 0usize;
        snap.scan(Perm::Gspo, &[g.0], |c| {
            let poll = matches!(c, Chunk::Block(..)) || rows.is_multiple_of(1024);
            rows += 1;
            if poll && let Err(error) = check() {
                stopped = Some(error);
                return Ok(false);
            }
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
        if let Some(error) = stopped {
            return Err(error);
        }
    }
    derived.extend(&ch.inferred_removed);
    derived.sort_unstable();
    derived.dedup();
    check()?;
    // a fact the input graphs held at the previous run is explicit there: one they hold
    // now that was not added since, or one removed since
    let mut now = Vec::with_capacity(derived.len());
    for part in derived.chunks(PROBE_STEP) {
        check()?;
        now.extend(base.contains_sorted(part)?);
    }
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
    let mut stopped = None;
    let mut polled = |(i, t): (usize, Triple)| {
        if stopped.is_none()
            && i.is_multiple_of(1024)
            && let Err(error) = check()
        {
            stopped = Some(error);
        }
        stopped.is_none().then_some(t)
    };
    graph.try_add_batch(derived.into_iter().enumerate().map_while(&mut polled))?;
    graph.try_add_batch(
        generalized
            .iter()
            .copied()
            .enumerate()
            .map_while(&mut polled),
    )?;
    if let Some(error) = stopped {
        return Err(error);
    }
    check()?;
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

    /// The changes as ids of `snap`, whose input graphs are `inputs`, with their charge.
    /// A term the snapshot lacks gets a local id.
    pub(crate) fn resolve_in(
        self,
        snap: &Arc<Snapshot>,
        inputs: &[Id],
    ) -> anyhow::Result<(Changes, Held)> {
        let budget = self.budget();
        let terms = Terms::new_in(snap.clone(), &budget)?;
        let mut held = Held::new(&budget);
        let changes = self.resolve(&terms, snap, inputs, &mut held)?;
        Ok((changes, held))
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
            stage.check()?;
            let out = match (Some(q[3]) == inferred, added) {
                (true, true) => &mut c.inferred_added,
                (true, false) => &mut c.inferred_removed,
                (false, true) => &mut c.base_added,
                (false, false) => &mut c.base_removed,
            };
            push_logged_change(out, [q[0].0, q[1].0, q[2].0], stage)?;
        }
    } else {
        for group in sparkles_shacl::incremental::graph_changes(&mut found) {
            stage.check()?;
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
///
/// Over one base generation a quad's presence differs between two snapshots only when
/// one delta inserts it and the other does not, or one deletes it and the other does
/// not. So the candidates are the keys of the insert/insert and delete/delete
/// differences, walked per input graph and for the inferred graph over their GSPO key
/// ranges. The walk passes over the key-set leaves the two deltas share, so a run after
/// one small commit reads the leaves that commit copied and not every key the deltas
/// accumulated since the generation began.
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
    // An inferred graph that is also an input counts as an input, as its quads are base facts then.
    let extra_inferred = inferred.filter(|g| ids.binary_search(g).is_err());
    let cancelled = || {
        stage
            .opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    };
    if cancelled() {
        return Err(sparkles_core::Error::Cancelled.into());
    }
    let mut c = Changes::default();
    let mut seen: FxHashSet<[u64; 4]> = FxHashSet::default();
    let mut seen_base: FxHashSet<Triple> = FxHashSet::default();
    let mut visit = |k: &[u64; 4], base: bool| -> anyhow::Result<()> {
        // a quad can differ in both the inserted and the deleted keys
        if seen.contains(k) {
            return Ok(());
        }
        stage.admit(256)?;
        seen.insert(*k);
        let q = Perm::Gspo.to_quad(k);
        let t = [q[0].0, q[1].0, q[2].0];
        if base {
            if !seen_base.insert(t) {
                return Ok(());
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
            return Ok(());
        }
        match (old.contains(&q)?, new.contains(&q)?) {
            (false, true) => c.inferred_added.push(t),
            (true, false) => c.inferred_removed.push(t),
            _ => {}
        }
        Ok(())
    };
    let mut failed: Option<anyhow::Error> = None;
    let graph_count = ids.len() + usize::from(extra_inferred.is_some());
    let delta_total = old.delta.ins[i]
        .len()
        .saturating_add(new.delta.ins[i].len())
        .saturating_add(old.delta.del[i].len())
        .saturating_add(new.delta.del[i].len());
    if graph_count > delta_total {
        // When many graphs are watched but the total delta is small, a single walk with
        // binary-search graph filtering avoids seeking an empty range per watched graph.
        let lo = [0u64; 4];
        let hi = [u64::MAX; 4];
        for (a, b) in [
            (&old.delta.ins[i], &new.delta.ins[i]),
            (&old.delta.del[i], &new.delta.del[i]),
        ] {
            let done = a.symmetric_difference_range_cancellable(b, &lo, &hi, &cancelled, |k| {
                let g = Id(k[0]);
                let base = if ids.binary_search(&g).is_ok() {
                    true
                } else if extra_inferred == Some(g) {
                    false
                } else {
                    return true;
                };
                match visit(k, base) {
                    Ok(()) => true,
                    Err(e) => {
                        failed = Some(e);
                        false
                    }
                }
            });
            if let Some(e) = failed.take() {
                return Err(e);
            }
            if !done {
                return Err(sparkles_core::Error::Cancelled.into());
            }
        }
    } else {
        let graphs = ids
            .iter()
            .map(|g| (*g, true))
            .chain(extra_inferred.map(|g| (g, false)));
        for (g, base) in graphs {
            let lo = [g.0, 0, 0, 0];
            let hi = [g.0, u64::MAX, u64::MAX, u64::MAX];
            for (a, b) in [
                (&old.delta.ins[i], &new.delta.ins[i]),
                (&old.delta.del[i], &new.delta.del[i]),
            ] {
                let done = a.symmetric_difference_range_cancellable(b, &lo, &hi, &cancelled, |k| {
                    match visit(k, base) {
                        Ok(()) => true,
                        Err(e) => {
                            failed = Some(e);
                            false
                        }
                    }
                });
                if let Some(e) = failed.take() {
                    return Err(e);
                }
                if !done {
                    return Err(sparkles_core::Error::Cancelled.into());
                }
            }
        }
    }
    if cancelled() {
        return Err(sparkles_core::Error::Cancelled.into());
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
    registration: Option<Registration>,
    cache: Option<&Cache>,
    receipt: &sparkles_core::commit::Receipt,
    before: &Arc<Snapshot>,
    committed_snap: &Arc<Snapshot>,
    digest: u64,
    inputs: &[GraphRef],
    mut closure: Closure,
    mut witnesses: Option<Witnesses>,
    mut generalized: FxHashSet<Triple>,
    generalized_held: &mut Held,
    stored: &FxHashMap<u64, Id>,
    saved: Option<SavedMeta>,
) -> anyhow::Result<bool> {
    let Some(cache) = cache else {
        return Ok(false);
    };
    if let Some(w) = witnesses.as_mut() {
        w.pack();
    }
    let meta_bytes = kept_metadata_bytes(inputs, saved.as_ref());
    // Prefer retaining the closure when optional deletion routing would
    // take it over the cache ceiling, including after indexes are built.
    let trim_routing =
        |closure: &mut Closure, witnesses: &Option<Witnesses>, generalized: usize| {
            let other = witnesses
                .as_ref()
                .map_or(0, Witnesses::heap_bytes)
                .saturating_add(generalized)
                .saturating_add(meta_bytes);
            if !cache.fits_bytes(closure.heap_bytes().saturating_add(other)) {
                closure.drop_deletion_index();
            }
            closure.heap_bytes().saturating_add(other)
        };
    let early_bytes = trim_routing(&mut closure, &witnesses, generalized_held.bytes());
    if !cache.fits(closure.graph.live(), early_bytes) {
        return Ok(false);
    }
    // As in keep_shacl, retain the store view even when the run wrote nothing.
    let snap = committed_snap.clone();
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
    remap_set(&mut generalized, &moved, generalized_held)?;
    closure.try_settle()?;
    budget.check_peak()?;
    closure.compact_if_needed(true)?;
    closure.graph.pack_records()?;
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
    if saved.is_some()
        && let (Some(root), Some(w)) = (store.root(), witnesses.as_ref())
    {
        let scope = crate::witness::persist::Scope {
            store,
            snap: &snap,
            commit: snap.commit,
            rules: digest,
            inputs,
        };
        if let Err(error) = scope.save(root, w) {
            tracing::debug!("skipping optional proof checkpoint: {error}");
        }
    }
    // Drop any obsolete kept entry before migrating onto the cache's retained budget so
    // replacing a closure does not incur a 2x retained-pool peak or leave a stale entry
    // pinned when the new closure does not fit.
    cache.clear();
    // Migrate off the run's transient work budget onto the cache's retained budget so
    // finishing a materialization returns work-pool credit to exact 0 and the next
    // incremental run does not double-charge the closure across two work budgets.
    // The run that evicts or takes the closure releases it under its own deferral.
    let kept_budget = Budget::retained(Some(cache.max_bytes()), cache.retained_parent());
    trim_routing(&mut closure, &witnesses, generalized_held.bytes());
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
    let gen_bytes = generalized_held.bytes();
    let Some(total) = closure_plan
        .total
        .checked_add(witness_plan.unwrap_or(0))
        .and_then(|n| n.checked_add(gen_bytes))
        .and_then(|n| n.checked_add(meta_bytes))
    else {
        tracing::warn!("kept closure size overflowed retained budget");
        return Ok(false);
    };
    if !cache.fits(closure.graph.live(), total) {
        return Ok(false);
    }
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
    let metadata_held = prepared.split(meta_bytes);
    debug_assert_eq!(prepared.bytes(), 0);
    drop(prepared);
    cache.put(Kept {
        registration,
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        commit: receipt.commit.seq,
        digest,
        inputs: inputs.to_vec(),
        snap,
        closure,
        witnesses,
        generalized,
        saved: saved.map(Arc::new),
        generalized_held,
        metadata_held,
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
    /// the facts as term keys, with their charge
    Found(SavedMeta, Vec<Keys>, Held),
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
        for f in [
            SAVED_META,
            SAVED_BIN,
            SAVED_LOG,
            crate::witness::persist::FILE,
        ] {
            let _ = std::fs::remove_file(root.join(f));
        }
    }
}

#[cfg(test)]
#[path = "maintain_tests.rs"]
mod tests;
