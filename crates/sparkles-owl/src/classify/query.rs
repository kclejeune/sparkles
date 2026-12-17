//! What the saturated contexts of a run say about one class: its equivalent classes, its
//! superclasses and subclasses, direct and all, and its instances. A DL query asks this
//! of a fresh class defined as equivalent to its class expression.

use super::Saturation;
use super::index::{BOTTOM, Ex, Node, TOP};
use crate::model::*;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_budget::{MemoryLease, Owned, ParentHandle};
use std::fmt;
use std::ops::Deref;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

/// A cached payload paired with its optional [`MemoryLease`].
///
/// [`Owned`] guarantees the payload (including any outer `Box`) is dropped and
/// deallocated before its [`MemoryLease`] returns credit to its parent.
enum CachedEntry<T> {
    Unpooled(T),
    Pooled(Owned<T>),
}

impl<T> CachedEntry<T> {
    fn new(value: T, lease: Option<MemoryLease>) -> Self {
        match lease {
            Some(lease) => Self::Pooled(lease.attach(value)),
            None => Self::Unpooled(value),
        }
    }

    fn get(&self) -> &T {
        match self {
            Self::Unpooled(v) => v,
            Self::Pooled(o) => o.get(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for CachedEntry<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unpooled(v) => f.debug_tuple("Unpooled").field(v).finish(),
            Self::Pooled(o) => f
                .debug_struct("Pooled")
                .field("value", o.get())
                .field("reserved", &o.reserved())
                .finish(),
        }
    }
}

/// Cached top and inferred-bottom closures for [`Saturation::describe`], matching the
/// taxonomy's equivalence-inferred bottom propagation and upward top lifting.
#[derive(Debug)]
pub(super) struct QueryClosure {
    pub(super) top: FxHashSet<Ex>,
    pub(super) bottom: FxHashSet<Ex>,
}

impl QueryClosure {
    fn retained_bytes(&self) -> usize {
        [self.top.capacity(), self.bottom.capacity()]
            .into_iter()
            .map(|capacity| super::dl_clause::hash_table_bytes(capacity, size_of::<Ex>()))
            .fold(0usize, usize::saturating_add)
    }
}

/// Result of querying or publishing the cached [`QueryClosure`] without performing any
/// transient fallback computation.
enum CachedClosureState<'a> {
    Cached(&'a QueryClosure),
    Busy,
    Refused,
}

/// Either a budget-admitted cached [`QueryClosure`] or a transient per-call closure when
/// retention is disallowed/refused or another caller is currently publishing the closure.
pub(super) enum ClosureRef<'a> {
    Cached(&'a QueryClosure),
    Transient(QueryClosure),
}

impl Deref for ClosureRef<'_> {
    type Target = QueryClosure;

    fn deref(&self) -> &QueryClosure {
        match self {
            Self::Cached(c) => c,
            Self::Transient(c) => c,
        }
    }
}

/// A name in the interner, the reverse index's canonical aliases, or the
/// certified ABox type-row mapping.
#[derive(Clone, Copy, Debug)]
enum IndRef {
    Interned(u32),
    Alias(u32),
    Twin(u32),
}

/// Compact CSR reverse taxonomy and instance index amortized across repeated
/// [`Saturation::describe`] calls on one saturated state.
#[derive(Debug)]
struct ReverseIndex {
    /// Visible met classes for `!consistent` runs.
    inconsistent_classes: Vec<Ex>,
    /// Satisfiable met classes with a saturated context (`named_subsumers == Some((false, _))`).
    satisfiable_classes: Vec<Ex>,
    /// Unsatisfiable met classes (`unsatisfiable(e)`).
    unsatisfiable_classes: Vec<Ex>,
    /// Visible, satisfiable, non-reduction-prefix classes in `closure.top`.
    visible_top: Vec<Ex>,
    /// CSR offsets indexed by `class_id` (`0..=num_classes`) into `sub_data`.
    sub_offsets: Vec<usize>,
    /// Flat reverse subsumption lists: for each non-top met class `s`, all distinct
    /// satisfiable met classes `e != s` whose saturated row contains `s`.
    sub_data: Vec<Ex>,
    /// Deduplicated, IRI-sorted table of all met individuals (and non-hub canonical aliases)
    /// that have a saturated context.
    all_individuals: Vec<IndRef>,
    /// Heap-owned canonical alias IRIs that are not interned in `interner.individuals`.
    alias_names: Vec<NamedIndividual>,
    /// Sorted, deduplicated indices into `all_individuals` whose nominal context is
    /// unsatisfiable (and therefore an instance of every class).
    bottom_individuals: Vec<u32>,
    /// CSR offsets indexed by `class_id` (`0..=num_classes`) into `inst_data`.
    inst_offsets: Vec<usize>,
    /// Flat reverse instance lists: for each non-top met class `s`, sorted, deduplicated
    /// indices into `all_individuals` whose satisfiable nominal context contains `s`.
    inst_data: Vec<u32>,
    /// Retained heap bytes accounted for this index (excluding [`QueryClosure`]).
    retained_bytes: usize,
}

impl ReverseIndex {
    fn sub_slice(&self, class_id: u32) -> &[Ex] {
        let id = class_id as usize;
        if id + 1 < self.sub_offsets.len() {
            &self.sub_data[self.sub_offsets[id]..self.sub_offsets[id + 1]]
        } else {
            &[]
        }
    }

    fn inst_slice(&self, class_id: u32) -> &[u32] {
        let id = class_id as usize;
        if id + 1 < self.inst_offsets.len() {
            &self.inst_data[self.inst_offsets[id]..self.inst_offsets[id + 1]]
        } else {
            &[]
        }
    }

    fn compute_retained_bytes(&self) -> usize {
        let vec_bytes = size_of::<Self>()
            .saturating_add(
                self.inconsistent_classes
                    .capacity()
                    .saturating_mul(size_of::<Ex>()),
            )
            .saturating_add(
                self.satisfiable_classes
                    .capacity()
                    .saturating_mul(size_of::<Ex>()),
            )
            .saturating_add(
                self.unsatisfiable_classes
                    .capacity()
                    .saturating_mul(size_of::<Ex>()),
            )
            .saturating_add(self.visible_top.capacity().saturating_mul(size_of::<Ex>()))
            .saturating_add(
                self.sub_offsets
                    .capacity()
                    .saturating_mul(size_of::<usize>()),
            )
            .saturating_add(self.sub_data.capacity().saturating_mul(size_of::<Ex>()))
            .saturating_add(
                self.all_individuals
                    .capacity()
                    .saturating_mul(size_of::<IndRef>()),
            )
            .saturating_add(
                self.alias_names
                    .capacity()
                    .saturating_mul(size_of::<NamedIndividual>()),
            )
            .saturating_add(
                self.bottom_individuals
                    .capacity()
                    .saturating_mul(size_of::<u32>()),
            )
            .saturating_add(
                self.inst_offsets
                    .capacity()
                    .saturating_mul(size_of::<usize>()),
            )
            .saturating_add(self.inst_data.capacity().saturating_mul(size_of::<u32>()));
        let alias_str_bytes: usize = self.alias_names.iter().map(|i| i.as_str().len()).sum();
        vec_bytes.saturating_add(alias_str_bytes)
    }
}

const CACHE_UNBUILT: u8 = 0;
const CACHE_BUILDING: u8 = 1;
const CACHE_BUILT: u8 = 2;
const CACHE_REFUSED: u8 = 3;

/// Per-saturation query caches and lazy reverse index state, cleared whenever a new
/// saturation run begins, finishes, or invalidates.
#[derive(Debug, Default)]
pub(super) struct QueryCache {
    closure_state: AtomicU8,
    closure: OnceLock<CachedEntry<QueryClosure>>,
    seen_describe: AtomicBool,
    rev_state: AtomicU8,
    reverse: OnceLock<CachedEntry<Box<ReverseIndex>>>,
    #[cfg(test)]
    closure_admitted_peak: AtomicUsize,
    #[cfg(test)]
    admitted_peak: AtomicUsize,
}

impl QueryCache {
    fn closure_bytes(&self) -> usize {
        if self.closure_state.load(Ordering::Acquire) == CACHE_BUILT {
            self.closure
                .get()
                .map_or(0, |entry| entry.get().retained_bytes())
        } else {
            0
        }
    }

    fn reverse_bytes(&self) -> usize {
        if self.rev_state.load(Ordering::Acquire) == CACHE_BUILT {
            self.reverse
                .get()
                .map_or(0, |entry| entry.get().retained_bytes)
        } else {
            0
        }
    }
}

/// Shared live-memory ledger linking a completed run's [`QueryBudget`] on [`Saturation`]
/// with its [`AdmittedClassification`](super::AdmittedClassification) so deferred
/// coverage/unmapped passes, resident closures, and lazy reverse-index construction
/// account for each other's simultaneous live bytes against `Limits::max_memory` without
/// holding any lock across caller callbacks or pool operations.
#[derive(Debug, Default)]
pub(crate) struct SharedQueryLedger {
    state: parking_lot::Mutex<LedgerState>,
}

#[derive(Debug, Default)]
struct LedgerState {
    closure_live: usize,
    rev_live: usize,
    admitted_extra: usize,
}

impl SharedQueryLedger {
    pub(crate) fn cache_live(&self) -> usize {
        let st = self.state.lock();
        st.closure_live.saturating_add(st.rev_live)
    }

    #[cfg(test)]
    pub(crate) fn closure_live(&self) -> usize {
        self.state.lock().closure_live
    }

    #[cfg(test)]
    pub(crate) fn rev_live(&self) -> usize {
        self.state.lock().rev_live
    }

    #[cfg(test)]
    pub(crate) fn admitted_extra(&self) -> usize {
        self.state.lock().admitted_extra
    }

    pub(crate) fn set_closure_live(&self, bytes: usize) {
        self.state.lock().closure_live = bytes;
    }

    pub(crate) fn set_rev_live(&self, bytes: usize) {
        self.state.lock().rev_live = bytes;
    }

    pub(crate) fn clear_cache_live(&self) {
        let mut st = self.state.lock();
        st.closure_live = 0;
        st.rev_live = 0;
    }

    pub(crate) fn set_admitted_extra(&self, bytes: usize) {
        self.state.lock().admitted_extra = bytes;
    }

    /// Atomically checks `base_memory + st.admitted_extra + st.rev_live + bytes <= max_memory`
    /// and reserves `st.closure_live = bytes`, returning the previous `closure_live`.
    fn try_reserve_closure(
        &self,
        base_memory: usize,
        bytes: usize,
        max_memory: Option<usize>,
    ) -> Option<usize> {
        let mut st = self.state.lock();
        let total = base_memory
            .checked_add(st.admitted_extra)?
            .checked_add(st.rev_live)?
            .checked_add(bytes)?;
        if max_memory.is_some_and(|max| total > max) {
            return None;
        }
        let prev = st.closure_live;
        st.closure_live = bytes;
        Some(prev)
    }

    /// Atomically checks `base_memory + st.admitted_extra + st.closure_live + next_rev_live <= max_memory`
    /// and reserves `st.rev_live = next_rev_live`, returning the previous `rev_live`.
    fn try_reserve_rev(
        &self,
        base_memory: usize,
        next_rev_live: usize,
        max_memory: Option<usize>,
    ) -> Option<usize> {
        let mut st = self.state.lock();
        let total = base_memory
            .checked_add(st.admitted_extra)?
            .checked_add(st.closure_live)?
            .checked_add(next_rev_live)?;
        if max_memory.is_some_and(|max| total > max) {
            return None;
        }
        let prev = st.rev_live;
        st.rev_live = next_rev_live;
        Some(prev)
    }

    /// Atomically checks `admitted_peak + st.closure_live + st.rev_live <= max_memory` and
    /// reserves `st.admitted_extra = next_admitted_extra`, returning
    /// `(combined_peak, prev_admitted_extra)`.
    pub(crate) fn try_reserve_admitted(
        &self,
        admitted_peak: usize,
        next_admitted_extra: usize,
        max_memory: Option<usize>,
    ) -> Option<(usize, usize)> {
        let mut st = self.state.lock();
        let cache = st.closure_live.checked_add(st.rev_live)?;
        let combined = admitted_peak.checked_add(cache)?;
        if max_memory.is_some_and(|max| combined > max) {
            return None;
        }
        let prev = st.admitted_extra;
        st.admitted_extra = next_admitted_extra;
        Some((combined, prev))
    }
}

/// Pool admission policy for lazy query caches on a completed [`Saturation`].
#[derive(Clone)]
pub(super) enum PoolPolicy {
    /// The originating run had no pool `charge` callback and no owned parent handle.
    Unpooled,
    /// The originating run supplied a one-way `Limits::charge` callback without an owned
    /// [`ParentHandle`]; lazy retention is refused so an independently shrunk or released
    /// external grant can never be bypassed or double-debited.
    ExternalUnowned,
    /// An explicit owned [`ParentHandle`] backs every retained closure and reverse-index
    /// byte with a real [`MemoryLease`] released on refusal, eviction, or drop.
    OwnedParent(ParentHandle),
}

/// Memory budget and pool ownership state for lazy query caches (`QueryClosure` and
/// `ReverseIndex`).
///
/// [`QueryBudget::Disabled`] is distinct from an unbounded [`QueryBudget::Active`] run so
/// an uninitialized, in-flight, or errored saturation (even one that retained a clean
/// saturation before a late poll or coverage error) never silently retains unlimited
/// caches.
#[derive(Default)]
pub(super) enum QueryBudget {
    #[default]
    Disabled,
    Active {
        base_memory: usize,
        max_memory: Option<usize>,
        had_external_charge: bool,
        pool: PoolPolicy,
        ledger: Arc<SharedQueryLedger>,
    },
}

impl Drop for QueryBudget {
    fn drop(&mut self) {
        if let QueryBudget::Active { ledger, .. } = self {
            ledger.clear_cache_live();
        }
    }
}

impl QueryBudget {
    pub(super) fn disabled() -> Self {
        Self::Disabled
    }

    pub(super) fn active(
        base_memory: usize,
        max_memory: Option<usize>,
        had_external_charge: bool,
        owned_parent: Option<ParentHandle>,
    ) -> (Self, Arc<SharedQueryLedger>) {
        let ledger = Arc::new(SharedQueryLedger::default());
        let pool = match owned_parent {
            Some(parent) => PoolPolicy::OwnedParent(parent),
            None if had_external_charge => PoolPolicy::ExternalUnowned,
            None => PoolPolicy::Unpooled,
        };
        (
            Self::Active {
                base_memory,
                max_memory,
                had_external_charge,
                pool,
                ledger: ledger.clone(),
            },
            ledger,
        )
    }

    pub(super) fn update_base_memory(&mut self, new_base: usize) {
        if let Self::Active { base_memory, .. } = self {
            *base_memory = new_base;
        }
    }

    pub(super) fn set_owned_parent(&mut self, parent: Option<ParentHandle>) {
        if let Self::Active {
            had_external_charge,
            pool,
            ..
        } = self
        {
            *pool = match parent {
                Some(p) => PoolPolicy::OwnedParent(p),
                None if *had_external_charge => PoolPolicy::ExternalUnowned,
                None => PoolPolicy::Unpooled,
            };
        }
    }

    pub(super) fn clear_cache_live(&self) {
        if let Self::Active { ledger, .. } = self {
            ledger.clear_cache_live();
        }
    }

    pub(super) fn ledger(&self) -> Option<Arc<SharedQueryLedger>> {
        match self {
            Self::Active { ledger, .. } => Some(ledger.clone()),
            Self::Disabled => None,
        }
    }

    #[cfg(test)]
    fn is_enabled(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    fn set_slot_live(&self, slot: CacheSlot, bytes: usize) {
        if let Self::Active { ledger, .. } = self {
            match slot {
                CacheSlot::Closure => ledger.set_closure_live(bytes),
                CacheSlot::Reverse => ledger.set_rev_live(bytes),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum CacheSlot {
    Closure,
    Reverse,
}

/// Tracks simultaneous live and peak bytes during [`QueryClosure`] or [`ReverseIndex`]
/// construction, pre-admitting every allocation against [`SharedQueryLedger`] and an
/// owned [`MemoryLease`] (when pooled) before reserving memory, and releasing scratch and
/// rolling back only its own ledger slot on refusal or unwind.
struct CacheMeter<'a> {
    budget: &'a QueryBudget,
    slot: CacheSlot,
    live: usize,
    peak: usize,
    committed: bool,
    lease: Option<MemoryLease>,
}

impl Drop for CacheMeter<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.budget.set_slot_live(self.slot, 0);
        }
    }
}

impl<'a> CacheMeter<'a> {
    fn new(budget: &'a QueryBudget, slot: CacheSlot) -> Option<Self> {
        let QueryBudget::Active { pool, .. } = budget else {
            return None;
        };
        let lease = match pool {
            PoolPolicy::ExternalUnowned => return None,
            PoolPolicy::Unpooled => None,
            PoolPolicy::OwnedParent(parent) => Some(parent.reserve(0).ok()?),
        };
        Some(Self {
            budget,
            slot,
            live: 0,
            peak: 0,
            committed: false,
            lease,
        })
    }

    fn admit_add(&mut self, bytes: usize) -> bool {
        let QueryBudget::Active {
            base_memory,
            max_memory,
            ledger,
            ..
        } = self.budget
        else {
            return false;
        };
        let Some(next) = self.live.checked_add(bytes) else {
            return false;
        };
        let Some(prev) = (match self.slot {
            CacheSlot::Closure => ledger.try_reserve_closure(*base_memory, next, *max_memory),
            CacheSlot::Reverse => ledger.try_reserve_rev(*base_memory, next, *max_memory),
        }) else {
            return false;
        };
        if let Some(lease) = &mut self.lease {
            let Ok(needed_u64) = u64::try_from(next) else {
                self.budget.set_slot_live(self.slot, prev);
                return false;
            };
            if needed_u64 > lease.bytes() {
                let delta = needed_u64 - lease.bytes();
                struct Rollback<'b> {
                    budget: &'b QueryBudget,
                    slot: CacheSlot,
                    prev: usize,
                    active: bool,
                }
                impl Drop for Rollback<'_> {
                    fn drop(&mut self) {
                        if self.active {
                            self.budget.set_slot_live(self.slot, self.prev);
                        }
                    }
                }
                let mut rollback = Rollback {
                    budget: self.budget,
                    slot: self.slot,
                    prev,
                    active: true,
                };
                if lease.try_grow(delta).is_err() {
                    return false;
                }
                rollback.active = false;
            }
        }
        self.live = next;
        self.peak = self.peak.max(next);
        true
    }

    fn release(&mut self, bytes: usize) {
        self.live = self.live.saturating_sub(bytes);
        self.budget.set_slot_live(self.slot, self.live);
        if let Some(lease) = &mut self.lease {
            let target = self.live as u64;
            if lease.bytes() > target {
                let _ = lease.shrink(lease.bytes() - target);
            }
        }
    }

    fn try_vec_exact<T>(&mut self, len: usize) -> Option<Vec<T>> {
        if len == 0 {
            return Some(Vec::new());
        }
        let bytes = len.checked_mul(size_of::<T>())?;
        if !self.admit_add(bytes) {
            return None;
        }
        let mut v = Vec::new();
        if v.try_reserve_exact(len).is_err() {
            return None;
        }
        let cap = v.capacity();
        if cap > len {
            let extra = (cap - len).checked_mul(size_of::<T>())?;
            if !self.admit_add(extra) {
                return None;
            }
        }
        Some(v)
    }

    fn try_vec_filled<T: Copy>(&mut self, len: usize, value: T) -> Option<Vec<T>> {
        let mut v = self.try_vec_exact::<T>(len)?;
        v.resize(len, value);
        Some(v)
    }

    fn try_push_vec<T>(&mut self, v: &mut Vec<T>, value: T) -> Option<()> {
        if v.len() == v.capacity() {
            let old_bytes = v.capacity().saturating_mul(size_of::<T>());
            let new_bytes = super::dl_clause::vec_grow_bound(v)?;
            if !self.admit_add(new_bytes) {
                return None;
            }
            if v.try_reserve(1).is_err() {
                return None;
            }
            v.push(value);
            let actual_bytes = v.capacity().saturating_mul(size_of::<T>());
            let admitted = old_bytes.saturating_add(new_bytes);
            if actual_bytes < admitted {
                self.release(admitted - actual_bytes);
            } else if actual_bytes > admitted && !self.admit_add(actual_bytes - admitted) {
                return None;
            }
        } else {
            v.push(value);
        }
        Some(())
    }

    fn try_insert_set(&mut self, set: &mut FxHashSet<Ex>, value: Ex) -> Option<bool> {
        if set.contains(&value) {
            return Some(false);
        }
        if set.len() == set.capacity() {
            let old_cap = set.capacity();
            let old_bytes = super::dl_clause::hash_table_bytes(old_cap, size_of::<Ex>());
            let new_bytes = super::dl_clause::next_hash_table_bytes(old_cap, size_of::<Ex>())?;
            if !self.admit_add(new_bytes) {
                return None;
            }
            if set.try_reserve(1).is_err() {
                return None;
            }
            set.insert(value);
            let actual_bytes = super::dl_clause::hash_table_bytes(set.capacity(), size_of::<Ex>());
            let admitted = old_bytes.saturating_add(new_bytes);
            if actual_bytes < admitted {
                self.release(admitted - actual_bytes);
            } else if actual_bytes > admitted && !self.admit_add(actual_bytes - admitted) {
                return None;
            }
            Some(true)
        } else {
            Some(set.insert(value))
        }
    }

    fn commit(mut self, final_retained: usize) -> Option<(usize, Option<MemoryLease>)> {
        if final_retained > self.live {
            if !self.admit_add(final_retained - self.live) {
                return None;
            }
        } else if final_retained < self.live {
            self.release(self.live - final_retained);
        }
        self.peak = self.peak.max(final_retained);
        self.committed = true;
        Some((self.peak, self.lease.take()))
    }
}

fn merge_sorted_indices(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

/// What a run says about one class. Classes are sorted by IRI, and the class itself is
/// left out of every list. The superclasses include `owl:Thing`, and the subclasses
/// leave out `owl:Nothing` and the unsatisfiable classes, as the taxonomy's bottom node
/// leaves them out of every other node's descendants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Description {
    /// false when the class is unsatisfiable; its equivalent classes are then
    /// `owl:Nothing` and the other unsatisfiable classes, and every other list is empty
    pub satisfiable: bool,
    pub equivalents: Vec<Class>,
    pub superclasses: Vec<Class>,
    /// the superclasses with no other superclass below them
    pub direct_superclasses: Vec<Class>,
    pub subclasses: Vec<Class>,
    /// the subclasses with no other subclass above them
    pub direct_subclasses: Vec<Class>,
    /// the named individuals of the axioms whose type the class is
    pub instances: Vec<NamedIndividual>,
}

/// The realized named-class assertions of a saturated run.
///
/// Each entry in `types` pairs a genuine original named individual (excluding anonymous
/// witnesses and internal reduction names) with its sorted, deduplicated visible named
/// classes (including `owl:Thing` and its equivalents, excluding `owl:Nothing` and
/// unsatisfiable classes) when `consistent` is true. When `consistent` is false, `types`
/// lists each met named individual with an empty class list because every individual is
/// an instance of `owl:Nothing` and every class.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Realization {
    pub consistent: bool,
    pub types: Vec<(NamedIndividual, Vec<Class>)>,
}

impl Saturation {
    /// Visits the named object properties (`object`) or data properties of the last
    /// saturated run's role table, each with whether the table puts it under the bottom
    /// property and its named superproperties of the same kind, itself left out, in no
    /// order and possibly repeated (spec F24, roadmap item 1380). Every subsumption
    /// visited is entailed, since the role table closes the told `SubObjectPropertyOf`,
    /// `SubDataPropertyOf`, equivalence and inverse axioms, and the table is that told
    /// closure, so a subsumption that only follows from a property's emptiness through an
    /// unsatisfiable domain or range, or from a chain through a reflexive property, can be
    /// missing. A property no axiom of the last run mentions can be visited with no
    /// superproperties, so a caller filters the names by its ontology's signature.
    ///
    /// Nothing is copied or allocated: the visitor borrows the names, and allocates and
    /// accounts for what it keeps. `None` when no run has saturated its axioms, as for
    /// [`realization`](Saturation::realization), `Some(false)` when the visitor stopped
    /// the visit by returning false, and `Some(true)` otherwise.
    pub fn visit_property_hierarchy(
        &self,
        object: bool,
        visit: &mut dyn FnMut(&str, bool, &mut dyn Iterator<Item = &str>) -> bool,
    ) -> Option<bool> {
        use super::index::RoleName;
        if self.dirty {
            return None;
        }
        if let Some(split) = &self.split_answer {
            if let Some(roles) = &split.role_hierarchy {
                return Some(roles.visit(object, visit));
            }
            return Some(true);
        }
        let roles = &self.index.as_ref()?.roles;
        let names = &self.interner.roles;
        let keep = |s: &str| !self.reduced || !s.starts_with(super::dl_reduce::PREFIX);
        let named = |r: usize| -> Option<&str> {
            match names.get(r)? {
                RoleName::Object(p) if object && keep(p.as_str()) => Some(p.as_str()),
                RoleName::Data(p) if !object && keep(p.as_str()) => Some(p.as_str()),
                _ => None,
            }
        };
        for r in 0..names.len() {
            let Some(p) = named(r) else {
                continue;
            };
            let sup = roles.sup.get(r).map(Vec::as_slice).unwrap_or_default();
            let empty = roles.empty.get(r).copied().unwrap_or(false);
            let mut up = sup
                .iter()
                .filter(|&&s| s as usize != r)
                .filter_map(|&s| named(s as usize))
                .filter(|q| *q != p);
            if !visit(p, empty, &mut up) {
                return Some(false);
            }
        }
        Some(true)
    }

    /// Budget for a class description, including names, temporary hierarchy
    /// indexes and the two cached root closures.
    #[doc(hidden)]
    pub fn description_memory(&self) -> usize {
        if let Some(split) = &self.split_answer {
            return split.description_memory();
        }
        let interner = &self.interner;
        1024usize
            .saturating_add(interner.classes.name_bytes().saturating_mul(8))
            .saturating_add(interner.classes.len().saturating_mul(256))
            .saturating_add(interner.individuals.name_bytes().saturating_mul(4))
            .saturating_add(interner.individuals.len().saturating_mul(96))
            .saturating_add(interner.canon_bytes().saturating_mul(4))
            .saturating_add(self.type_copies.bytes.saturating_mul(4))
    }

    /// Attaches an owned [`sparkles_budget::ParentHandle`] to back lazy query caches
    /// (`QueryClosure` and `ReverseIndex`) on this saturation. Cached closures and
    /// reverse-index buffers hold real [`sparkles_budget::MemoryLease`]s that grow before
    /// allocation, shrink when construction scratch drops, and release back to `parent` on
    /// refusal, cache clear, reclassification, or drop.
    ///
    /// Pass `None` to detach the parent (clearing any leases held under it).
    pub fn set_query_cache_parent(&mut self, parent: Option<ParentHandle>) {
        self.clear_query_cache();
        self.query_cache_parent = parent.clone();
        self.query_budget.set_owned_parent(parent);
    }

    /// Heap added to the saturation by a description's cached closures and lazy reverse
    /// index.
    #[doc(hidden)]
    pub fn cached_description_bytes(&self) -> usize {
        self.query_cache
            .closure_bytes()
            .saturating_add(self.query_cache.reverse_bytes())
    }

    /// What the last run says about the class `c`, from its saturated contexts and
    /// without building a taxonomy. `None` when no run has saturated its axioms, as
    /// before the first run and after a run that stopped part way, and when `c` is not
    /// in their signature. The answer is that of the axioms the last run read, which
    /// the caller keeps unchanged until it asks.
    ///
    /// In an inconsistent ontology every class is unsatisfiable, so the answer is that
    /// of an unsatisfiable class, with every individual as an instance.
    pub fn describe(&self, c: &Class) -> Option<Description> {
        let mut d = self.describe_all(c)?;
        // an anonymous individual is a fresh individual of the run, which no answer names
        // (roadmap item 1281)
        d.instances.retain(|i| !super::index::is_anonymous(i));
        if self.reduced {
            // the names that item 805's reductions made up, such as the hub individual and
            // the classes of the keys, stay out of the answer
            let ours = |s: &str| !s.starts_with(super::dl_reduce::PREFIX);
            for v in [
                &mut d.equivalents,
                &mut d.superclasses,
                &mut d.direct_superclasses,
                &mut d.subclasses,
                &mut d.direct_subclasses,
            ] {
                v.retain(|k| ours(k.as_str()));
            }
            d.instances.retain(|i| ours(i.as_str()));
        }
        Some(d)
    }

    /// Realized named-class types for every met original named individual of the last
    /// saturated run, in one pass over the saturated nominal contexts.
    ///
    /// Returns `None` when no run has saturated its axioms (for example before the first
    /// run or after an incomplete stop that freed saturation state).
    pub fn realization(&self) -> Option<Realization> {
        if self.dirty {
            return None;
        }
        if let Some(split) = &self.split_answer {
            return Some(split.realization());
        }
        let _ = self.index.as_ref()?;
        // Reuse an already admitted description index without forcing its
        // construction for a single realization. The streaming visitor still
        // needs only one row of scratch. Ambiguous aliases and bottom contexts
        // keep the context-based path and its per-name selection semantics.
        if self.consistent
            && self.interner.canon.is_none()
            && !self.reduced
            && self.type_copies.names.is_empty()
            && self.query_cache.rev_state.load(Ordering::Acquire) == CACHE_BUILT
            && let Some(entry) = self.query_cache.reverse.get()
            && let Some(result) = self.indexed_realization(entry.get())
        {
            return Some(result);
        }
        let keep_name = |s: &str| !self.reduced || !s.starts_with(super::dl_reduce::PREFIX);
        let mut pairs: Vec<(Ex, NamedIndividual)> = self
            .met_individual_pairs()
            .into_iter()
            .filter(|(_, ind)| !super::index::is_anonymous(ind) && keep_name(ind.as_str()))
            .collect();
        pairs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        pairs.dedup_by(|a, b| a.1 == b.1);
        if !self.consistent {
            return Some(Realization {
                consistent: false,
                types: pairs.into_iter().map(|(_, i)| (i, Vec::new())).collect(),
            });
        }
        let closure = self.query_closure();
        let bottom = &closure.bottom;
        let top = &closure.top;
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || self.is_bottom(e);
        let class_of = |e: Ex| -> Option<Class> {
            match self.interner.nodes[e as usize] {
                Node::Class(id) if self.interner.met.get(id as usize).copied().unwrap_or(false) => {
                    let c = &self.interner.classes[id as usize];
                    keep_name(c.as_str()).then(|| c.clone())
                }
                Node::Top => Some(Class::thing()),
                _ => None,
            }
        };
        let mut top_classes: Vec<Class> = top
            .iter()
            .copied()
            .filter(|&e| !unsatisfiable(e))
            .filter_map(class_of)
            .collect();
        top_classes.push(Class::thing());
        top_classes.sort();
        top_classes.dedup();
        let mut by_ex: FxHashMap<Ex, Vec<Class>> = FxHashMap::default();
        let mut types = Vec::with_capacity(pairs.len());
        for (ex, ind) in pairs {
            let classes = by_ex.entry(ex).or_insert_with(|| {
                let mut cs = top_classes.clone();
                if let Some((false, subs)) = self.named_subsumers(ex) {
                    for s in subs {
                        if !unsatisfiable(s)
                            && let Some(c) = class_of(s)
                        {
                            cs.push(c);
                        }
                    }
                }
                cs.sort();
                cs.dedup();
                cs
            });
            types.push((ind, classes.clone()));
        }
        Some(Realization {
            consistent: true,
            types,
        })
    }

    fn indexed_realization(&self, rev: &ReverseIndex) -> Option<Realization> {
        if !rev.bottom_individuals.is_empty() || rev.all_individuals.is_empty() {
            return None;
        }
        let closure = self.query_closure();
        let mut types = Vec::with_capacity(rev.all_individuals.len());
        for &r in &rev.all_individuals {
            let ind = self.ind_ref_owned(r, &rev.alias_names);
            if super::index::is_anonymous(&ind) {
                return None;
            }
            let mut row = vec![Class::thing()];
            for &e in &rev.visible_top {
                if e != TOP {
                    row.push(self.class_of(e)?);
                }
            }
            types.push((ind, row));
        }
        for (id, offsets) in rev.inst_offsets.windows(2).enumerate() {
            if offsets[0] == offsets[1] {
                continue;
            }
            let ex = self.interner.get(&Node::Class(id as u32))?;
            if closure.bottom.contains(&ex) || self.is_bottom(ex) {
                continue;
            }
            for &idx in &rev.inst_data[offsets[0]..offsets[1]] {
                types[idx as usize]
                    .1
                    .push(self.interner.classes[id].clone());
            }
        }
        for (_, row) in &mut types {
            row.sort();
            row.dedup();
        }
        Some(Realization {
            consistent: true,
            types,
        })
    }

    /// Visits the realization of the last saturated run one named individual at a time,
    /// without copying names (roadmap item 1380): the visitor borrows the individual's
    /// IRI and its named types, `owl:Thing` among them, in no order and possibly
    /// repeated, which are the types [`realization`](Saturation::realization) answers. An
    /// individual met by several names is visited once per name, and in an inconsistent
    /// run every individual is visited with no types. The scratch is the named subsumers
    /// of one context and the classes equivalent to `owl:Thing`, which
    /// [`description_memory`](Saturation::description_memory) bounds, so a caller admits
    /// that and the rows it keeps. `None` when no run has saturated its axioms,
    /// `Some(None)` when the visitor stopped the visit by returning false, and else
    /// whether the run was consistent.
    pub fn visit_realization(
        &self,
        visit: &mut dyn FnMut(&str, &mut dyn Iterator<Item = &str>) -> bool,
    ) -> Option<Option<bool>> {
        if self.dirty {
            return None;
        }
        if let Some(split) = &self.split_answer {
            return Some(split.visit_realization(visit));
        }
        let _ = self.index.as_ref()?;
        let keep_name = |s: &str| !self.reduced || !s.starts_with(super::dl_reduce::PREFIX);
        let listed = |i: &NamedIndividual| !super::index::is_anonymous(i) && keep_name(i.as_str());
        if !self.consistent {
            let finished = self.visit_met_individuals(&mut |_, ind| {
                !listed(ind) || visit(ind.as_str(), &mut std::iter::empty())
            });
            return Some(finished.then_some(false));
        }
        let closure = self.query_closure();
        let bottom = &closure.bottom;
        let top = &closure.top;
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || self.is_bottom(e);
        let class_name = |e: Ex| -> Option<&str> {
            match self.interner.nodes[e as usize] {
                Node::Class(id) if self.interner.met.get(id as usize).copied().unwrap_or(false) => {
                    let c = self.interner.classes[id as usize].as_str();
                    keep_name(c).then_some(c)
                }
                Node::Top => Some(crate::vocab::OWL_THING),
                _ => None,
            }
        };
        let top_names: Vec<&str> = top
            .iter()
            .copied()
            .filter(|&e| !unsatisfiable(e))
            .filter_map(class_name)
            .collect();
        let finished = self.visit_met_individuals(&mut |ex, ind| {
            if !listed(ind) {
                return true;
            }
            let subs = match self.named_subsumers(ex) {
                Some((false, subs)) => subs,
                _ => Vec::new(),
            };
            let mut types = top_names
                .iter()
                .copied()
                .chain(std::iter::once(crate::vocab::OWL_THING))
                .chain(
                    subs.iter()
                        .copied()
                        .filter(|&s| !unsatisfiable(s))
                        .filter_map(class_name),
                );
            visit(ind.as_str(), &mut types)
        });
        Some(finished.then_some(true))
    }

    pub(super) fn has_context(&self, e: Ex) -> bool {
        self.worlds.contains_key(&e) || self.ctx.get(e as usize).and_then(|c| c.get()).is_some()
    }

    fn is_reduction_class(&self, e: Ex) -> bool {
        matches!(
            self.interner.nodes[e as usize],
            Node::Class(id)
                if self.interner.classes[id as usize]
                    .as_str()
                    .starts_with(super::dl_reduce::PREFIX)
        )
    }

    fn class_of(&self, e: Ex) -> Option<Class> {
        match self.interner.nodes[e as usize] {
            Node::Class(id) => Some(self.interner.classes[id as usize].clone()),
            Node::Top => Some(Class::thing()),
            Node::Bottom => Some(Class::nothing()),
            _ => None,
        }
    }

    fn ind_ref_str<'a>(&'a self, r: IndRef, alias_names: &'a [NamedIndividual]) -> &'a str {
        match r {
            IndRef::Interned(id) => self.interner.individuals[id as usize].as_str(),
            IndRef::Alias(id) => alias_names[id as usize].as_str(),
            IndRef::Twin(id) => self.type_copies.names[id as usize].0.as_str(),
        }
    }

    fn ind_ref_owned(&self, r: IndRef, alias_names: &[NamedIndividual]) -> NamedIndividual {
        match r {
            IndRef::Interned(id) => self.interner.individuals[id as usize].clone(),
            IndRef::Alias(id) => alias_names[id as usize].clone(),
            IndRef::Twin(id) => self.type_copies.names[id as usize].0.clone(),
        }
    }

    fn met_individual_pairs(&self) -> Vec<(Ex, NamedIndividual)> {
        let mut out: Vec<(Ex, NamedIndividual)> = Vec::new();
        self.visit_met_individuals(&mut |e, i| {
            out.push((e, i.clone()));
            true
        });
        out
    }

    /// An individual met only by declaration inherits exactly the universal types.
    /// An actual nominal still needs its own saturated context.
    fn individual_context(&self, id: u32) -> Option<Ex> {
        let e = self.interner.get(&Node::Nominal(id)).unwrap_or(TOP);
        self.has_context(e).then_some(e)
    }

    /// Visits each met named individual with its context, the
    /// certified twins and canonical individual aliases included, as [`met_individual_pairs`] lists them
    /// (`Self::met_individual_pairs`), without copying names. False when `f` stopped it.
    pub(super) fn visit_met_individuals(
        &self,
        f: &mut dyn FnMut(Ex, &NamedIndividual) -> bool,
    ) -> bool {
        self.try_visit_met_individuals(|| Ok(()), |e, i| f(e, i).then_some(()).ok_or(()))
            .is_ok()
    }

    /// Ticks even for filtered entries and aliases that have no context.
    pub(super) fn try_visit_met_individuals<E>(
        &self,
        mut tick: impl FnMut() -> Result<(), E>,
        mut visit: impl FnMut(Ex, &NamedIndividual) -> Result<(), E>,
    ) -> Result<(), E> {
        for (name, ex) in &self.type_copies.names {
            tick()?;
            visit(*ex, name)?;
        }
        for (i, m) in self.interner.met_individuals.iter().enumerate() {
            tick()?;
            if *m && let Some(e) = self.individual_context(i as u32) {
                visit(e, &self.interner.individuals[i])?;
            }
        }
        if let Some(canon) = &self.interner.canon {
            let hub = canon.generated_hub();
            for (alias, rep) in canon.iter() {
                tick()?;
                if hub != Some(alias)
                    && let Some(id) = self.interner.individuals.get(rep)
                    && self
                        .interner
                        .met_individuals
                        .get(id as usize)
                        .copied()
                        .unwrap_or(false)
                    && let Some(e) = self.individual_context(id)
                {
                    visit(e, alias)?;
                }
            }
        }
        Ok(())
    }

    /// [`Saturation::describe`] with every name of the run's axioms.
    fn describe_all(&self, c: &Class) -> Option<Description> {
        if self.dirty {
            return None;
        }
        if let Some(split) = &self.split_answer {
            return split.describe(c);
        }
        let _ = self.index.as_ref()?;
        let q = self.interner.class_ex(c)?;
        if q != TOP && q != BOTTOM && !self.interner.in_signature(c) {
            return None;
        }
        // Keep the single-call route low-cost without constructing the reverse index;
        // amortize the index lazily from the second description onward.
        if self.query_cache.seen_describe.swap(true, Ordering::AcqRel)
            && let Some(rev) = self.reverse_index()
        {
            return Some(self.describe_all_indexed(c, q, rev));
        }
        Some(self.describe_all_unindexed(c, q))
    }

    fn sorted_classes(mut v: Vec<Class>) -> Vec<Class> {
        v.sort();
        v.dedup();
        v
    }

    fn below_in(&self, a: Ex, b: Ex, top: &FxHashSet<Ex>, bottom: &FxHashSet<Ex>) -> bool {
        if b == TOP
            || a == b
            || top.contains(&b)
            || a == BOTTOM
            || bottom.contains(&a)
            || self.is_bottom(a)
        {
            return true;
        }
        if let Some((is_bot, subs)) = self.worlds.get(&a) {
            return *is_bot || subs.contains(&b);
        }
        self.ctx
            .get(a as usize)
            .and_then(|x| x.get())
            .is_some_and(|x| {
                let st = x.st.lock();
                st.bottom || st.subs.contains(&b)
            })
    }

    fn compute_equivalents_and_supers(
        &self,
        q: Ex,
        top: &FxHashSet<Ex>,
        bottom: &FxHashSet<Ex>,
        visible_top: Option<&[Ex]>,
        mut subsumers: Vec<Ex>,
    ) -> (Vec<Ex>, Vec<Ex>, Vec<Ex>) {
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || self.is_bottom(e);
        // Every satisfiable class reachable upward from owl:Thing is equivalent to
        // owl:Thing, including through hidden internal classes (item 1086).
        if let Some(vtop) = visible_top {
            subsumers.extend_from_slice(vtop);
        } else {
            for &e in top {
                let visible = match self.interner.nodes[e as usize] {
                    Node::Top => true,
                    Node::Class(id) => self.interner.met.get(id as usize).copied().unwrap_or(false),
                    _ => false,
                };
                if visible {
                    subsumers.push(e);
                }
            }
        }
        // Unsatisfiable classes stay at bottom even if an incomplete row named one.
        subsumers.retain(|&s| !unsatisfiable(s));
        if self.reduced {
            // the made-up classes of item 805's reductions take no part in the answer,
            // whose direct superclasses are those among the visible ones
            subsumers.retain(|&e| !self.is_reduction_class(e));
        }
        subsumers.sort_unstable();
        subsumers.dedup();
        let mut equivalents = Vec::new();
        let mut supers: Vec<Ex> = Vec::new();
        for s in subsumers {
            if s == q {
                continue;
            }
            if self.below_in(s, q, top, bottom) {
                equivalents.push(s);
            } else {
                supers.push(s);
            }
        }
        let direct_supers: Vec<Ex> = supers
            .iter()
            .copied()
            .filter(|&s| {
                !supers.iter().any(|&t| {
                    t != s && self.below_in(t, s, top, bottom) && !self.below_in(s, t, top, bottom)
                })
            })
            .collect();
        (equivalents, supers, direct_supers)
    }

    /// Computes direct subclasses among `subs_set` without holding two context locks at once.
    fn compute_direct_subclasses(&self, subs_set: &FxHashSet<Ex>) -> Vec<Ex> {
        if subs_set.is_empty() {
            return Vec::new();
        }
        let mut direct_subs = Vec::new();
        let mut parents = Vec::new();
        for &x in subs_set {
            parents.clear();
            let _ = self.visit_satisfiable_named_subsumers(
                x,
                || Ok::<(), std::convert::Infallible>(()),
                |y| {
                    if y != x && subs_set.contains(&y) {
                        parents.push(y);
                    }
                    Ok(())
                },
            );
            // Context lock on `x` is released before probing `raw_has_subsumer(y, x)`.
            if !parents.iter().any(|&y| !self.raw_has_subsumer(y, x)) {
                direct_subs.push(x);
            }
        }
        direct_subs
    }

    fn describe_all_unindexed(&self, c: &Class, q: Ex) -> Description {
        let classes =
            |es: &[Ex]| Self::sorted_classes(es.iter().filter_map(|&e| self.class_of(e)).collect());
        if !self.consistent {
            let mut eq: Vec<Class> = self
                .interner
                .met_classes()
                .filter_map(|e| self.class_of(e))
                .collect();
            eq.push(Class::thing());
            eq.push(Class::nothing());
            eq.retain(|k| k != c);
            let mut is: Vec<NamedIndividual> = self
                .met_individual_pairs()
                .into_iter()
                .map(|(_, i)| i)
                .collect();
            is.sort();
            is.dedup();
            return Description {
                satisfiable: false,
                equivalents: Self::sorted_classes(eq),
                instances: is,
                ..Default::default()
            };
        }
        let closure = self.query_closure();
        let bottom = &closure.bottom;
        let top = &closure.top;
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || self.is_bottom(e);
        let (raw_bottom, subsumers) = self
            .named_subsumers(q)
            .unwrap_or((q == BOTTOM, vec![q, TOP]));
        if raw_bottom || unsatisfiable(q) {
            let mut eq: Vec<Class> = self
                .interner
                .met_classes()
                .filter(|&e| unsatisfiable(e))
                .filter_map(|e| self.class_of(e))
                .collect();
            eq.push(Class::nothing());
            eq.retain(|k| k != c);
            return Description {
                satisfiable: false,
                equivalents: Self::sorted_classes(eq),
                ..Default::default()
            };
        }
        let (equivalents, supers, direct_supers) =
            self.compute_equivalents_and_supers(q, top, bottom, None, subsumers);
        let eq_set: FxHashSet<Ex> = equivalents.iter().copied().collect();
        let q_is_top = top.contains(&q);
        let mut subs_set: FxHashSet<Ex> = FxHashSet::default();
        for e in self.interner.met_classes() {
            if e == q || eq_set.contains(&e) || unsatisfiable(e) {
                continue;
            }
            if self.has_context(e) && (q_is_top || self.raw_has_subsumer(e, q)) {
                subs_set.insert(e);
            }
        }
        let direct_subs = self.compute_direct_subclasses(&subs_set);
        let mut instances: Vec<NamedIndividual> = self
            .met_individual_pairs()
            .into_iter()
            .filter(|(e, _)| self.below_in(*e, q, top, bottom))
            .map(|(_, i)| i)
            .collect();
        instances.sort();
        instances.dedup();
        Description {
            satisfiable: true,
            equivalents: classes(&equivalents),
            superclasses: classes(&supers),
            direct_superclasses: classes(&direct_supers),
            subclasses: classes(&subs_set.iter().copied().collect::<Vec<_>>()),
            direct_subclasses: classes(&direct_subs),
            instances,
        }
    }

    fn describe_all_indexed(&self, c: &Class, q: Ex, rev: &ReverseIndex) -> Description {
        let classes =
            |es: &[Ex]| Self::sorted_classes(es.iter().filter_map(|&e| self.class_of(e)).collect());
        if !self.consistent {
            let mut eq: Vec<Class> = Vec::with_capacity(rev.inconsistent_classes.len() + 2);
            for &e in &rev.inconsistent_classes {
                if let Some(k) = self.class_of(e) {
                    eq.push(k);
                }
            }
            eq.push(Class::thing());
            eq.push(Class::nothing());
            eq.retain(|k| k != c);
            let instances: Vec<NamedIndividual> = rev
                .all_individuals
                .iter()
                .map(|&r| self.ind_ref_owned(r, &rev.alias_names))
                .collect();
            return Description {
                satisfiable: false,
                equivalents: Self::sorted_classes(eq),
                instances,
                ..Default::default()
            };
        }
        let closure = self.query_closure();
        let bottom = &closure.bottom;
        let top = &closure.top;
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || self.is_bottom(e);
        let (raw_bottom, subsumers) = self
            .named_subsumers(q)
            .unwrap_or((q == BOTTOM, vec![q, TOP]));
        if raw_bottom || unsatisfiable(q) {
            let mut eq: Vec<Class> = Vec::with_capacity(rev.unsatisfiable_classes.len() + 1);
            for &e in &rev.unsatisfiable_classes {
                if let Some(k) = self.class_of(e) {
                    eq.push(k);
                }
            }
            eq.push(Class::nothing());
            eq.retain(|k| k != c);
            return Description {
                satisfiable: false,
                equivalents: Self::sorted_classes(eq),
                ..Default::default()
            };
        }
        let (equivalents, supers, direct_supers) =
            self.compute_equivalents_and_supers(q, top, bottom, Some(&rev.visible_top), subsumers);
        let eq_set: FxHashSet<Ex> = equivalents.iter().copied().collect();
        let q_is_top = top.contains(&q);
        let candidates: &[Ex] = if q_is_top {
            &rev.satisfiable_classes
        } else if let Node::Class(q_id) = self.interner.nodes[q as usize] {
            rev.sub_slice(q_id)
        } else {
            &[]
        };
        let mut subs_set: FxHashSet<Ex> = FxHashSet::default();
        if !candidates.is_empty() {
            subs_set.reserve(candidates.len());
            for &e in candidates {
                if e != q && !eq_set.contains(&e) {
                    subs_set.insert(e);
                }
            }
        }
        let direct_subs = self.compute_direct_subclasses(&subs_set);
        let instances: Vec<NamedIndividual> = if rev.all_individuals.is_empty() {
            Vec::new()
        } else if q_is_top {
            rev.all_individuals
                .iter()
                .map(|&r| self.ind_ref_owned(r, &rev.alias_names))
                .collect()
        } else {
            let direct = match self.interner.nodes[q as usize] {
                Node::Class(q_id) => rev.inst_slice(q_id),
                _ => &[],
            };
            if rev.bottom_individuals.is_empty() {
                direct
                    .iter()
                    .map(|&idx| {
                        self.ind_ref_owned(rev.all_individuals[idx as usize], &rev.alias_names)
                    })
                    .collect()
            } else {
                merge_sorted_indices(direct, &rev.bottom_individuals)
                    .into_iter()
                    .map(|idx| {
                        self.ind_ref_owned(rev.all_individuals[idx as usize], &rev.alias_names)
                    })
                    .collect()
            }
        };
        Description {
            satisfiable: true,
            equivalents: classes(&equivalents),
            superclasses: classes(&supers),
            direct_superclasses: classes(&direct_supers),
            subclasses: classes(&subs_set.iter().copied().collect::<Vec<_>>()),
            direct_subclasses: classes(&direct_subs),
            instances,
        }
    }

    /// Lazily constructs and caches the reverse taxonomy & instance index without blocking
    /// concurrent or reentrant descriptions (including calls made from inside a caller's
    /// parent reserve callback). Returns `None` while another caller is building or when
    /// the OWL memory budget refuses construction.
    fn reverse_index(&self) -> Option<&ReverseIndex> {
        match self.query_cache.rev_state.load(Ordering::Acquire) {
            CACHE_BUILT => return self.query_cache.reverse.get().map(|e| e.get().as_ref()),
            CACHE_BUILDING | CACHE_REFUSED => return None,
            CACHE_UNBUILT => {}
            _ => unreachable!(),
        }
        if self.consistent
            && self.query_cache.closure_state.load(Ordering::Acquire) == CACHE_BUILDING
        {
            return None;
        }
        if self
            .query_cache
            .rev_state
            .compare_exchange(
                CACHE_UNBUILT,
                CACHE_BUILDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return if self.query_cache.rev_state.load(Ordering::Acquire) == CACHE_BUILT {
                self.query_cache.reverse.get().map(|e| e.get().as_ref())
            } else {
                None
            };
        }
        struct BuildGuard<'a> {
            state: &'a AtomicU8,
            finished: bool,
        }
        impl Drop for BuildGuard<'_> {
            fn drop(&mut self) {
                if !self.finished {
                    self.state.store(CACHE_REFUSED, Ordering::Release);
                }
            }
        }
        let mut guard = BuildGuard {
            state: &self.query_cache.rev_state,
            finished: false,
        };
        let mut busy = false;
        match self.build_reverse_index_inner(&mut busy) {
            Some(entry) => {
                let _ = self.query_cache.reverse.set(entry);
                guard.finished = true;
                self.query_cache
                    .rev_state
                    .store(CACHE_BUILT, Ordering::Release);
                self.query_cache.reverse.get().map(|e| e.get().as_ref())
            }
            None => {
                guard.finished = true;
                self.query_cache.rev_state.store(
                    if busy { CACHE_UNBUILT } else { CACHE_REFUSED },
                    Ordering::Release,
                );
                None
            }
        }
    }

    /// Visits every distinct named subsumer (`Node::Class` or `Node::Top`) of a satisfiable
    /// context `e`, deduplicating `self.worlds` rows via `world_scratch` under `meter`.
    /// Returns `None` on memory refusal.
    fn visit_dedup_satisfiable_named_subsumers(
        &self,
        e: Ex,
        world_scratch: &mut Vec<Ex>,
        meter: &mut CacheMeter<'_>,
        mut f: impl FnMut(Ex),
    ) -> Option<Option<bool>> {
        if let Some((bottom, subs)) = self.worlds.get(&e) {
            if *bottom {
                return Some(Some(true));
            }
            world_scratch.clear();
            let needed = subs
                .iter()
                .filter(|&&s| matches!(self.interner.nodes[s as usize], Node::Class(_) | Node::Top))
                .count();
            let old_cap = world_scratch.capacity();
            if needed > old_cap {
                // Drop the empty old buffer before reserving the larger replacement so both
                // allocations never coexist above the admitted peak.
                let old_bytes = old_cap.saturating_mul(size_of::<Ex>());
                *world_scratch = Vec::new();
                meter.release(old_bytes);
                *world_scratch = meter.try_vec_exact(needed)?;
            }
            for &s in subs {
                if matches!(self.interner.nodes[s as usize], Node::Class(_) | Node::Top) {
                    world_scratch.push(s);
                }
            }
            world_scratch.sort_unstable();
            world_scratch.dedup();
            for &s in world_scratch.iter() {
                f(s);
            }
            return Some(Some(false));
        }
        let Ok(res) = self.visit_satisfiable_named_subsumers(
            e,
            || Ok::<(), std::convert::Infallible>(()),
            |s| {
                f(s);
                Ok(())
            },
        );
        Some(res)
    }

    #[cfg(test)]
    fn build_reverse_index(&self) -> Option<CachedEntry<Box<ReverseIndex>>> {
        let mut busy = false;
        self.build_reverse_index_inner(&mut busy)
    }

    fn build_reverse_index_inner(&self, busy: &mut bool) -> Option<CachedEntry<Box<ReverseIndex>>> {
        // Check budget eligibility before computing or caching closures so a disabled or
        // unowned-pool budget does zero extra work.
        let mut meter = CacheMeter::new(&self.query_budget, CacheSlot::Reverse)?;
        // When consistent, require an admitted cached `QueryClosure` without performing
        // any wasted transient closure computation when closure retention is refused or
        // currently being published by another caller.
        let closure = if self.consistent {
            match self.cached_query_closure() {
                CachedClosureState::Cached(c) => Some(c),
                CachedClosureState::Busy => {
                    *busy = true;
                    return None;
                }
                CachedClosureState::Refused => return None,
            }
        } else {
            None
        };
        if !meter.admit_add(size_of::<ReverseIndex>()) {
            return None;
        }

        // 1. Collect met individuals and non-hub canonical aliases with contexts.
        let mut raw_count = self.type_copies.names.len();
        let mut alias_count = 0usize;
        let mut alias_str_bytes = 0usize;
        for (i, &m) in self.interner.met_individuals.iter().enumerate() {
            if m && self.individual_context(i as u32).is_some() {
                raw_count += 1;
            }
        }
        if let Some(canon) = &self.interner.canon {
            let hub = canon.generated_hub();
            for (alias, rep) in canon.iter() {
                if hub.is_some_and(|h| h == alias) {
                    continue;
                }
                if let Some(id) = self.interner.individuals.get(rep)
                    && self
                        .interner
                        .met_individuals
                        .get(id as usize)
                        .copied()
                        .unwrap_or(false)
                    && self.individual_context(id).is_some()
                {
                    raw_count += 1;
                    if self.interner.individuals.get(alias).is_none() {
                        alias_count += 1;
                        alias_str_bytes = alias_str_bytes.checked_add(alias.as_str().len())?;
                    }
                }
            }
        }
        if alias_str_bytes > 0 && !meter.admit_add(alias_str_bytes) {
            return None;
        }
        let mut alias_names: Vec<NamedIndividual> = meter.try_vec_exact(alias_count)?;
        let mut raw_pairs: Vec<(Ex, IndRef)> = meter.try_vec_exact(raw_count)?;
        for (i, &(_, ex)) in self.type_copies.names.iter().enumerate() {
            raw_pairs.push((ex, IndRef::Twin(u32::try_from(i).ok()?)));
        }
        for (i, &m) in self.interner.met_individuals.iter().enumerate() {
            if m && let Some(e) = self.individual_context(i as u32) {
                raw_pairs.push((e, IndRef::Interned(i as u32)));
            }
        }
        if let Some(canon) = &self.interner.canon {
            let hub = canon.generated_hub();
            for (alias, rep) in canon.iter() {
                if hub.is_some_and(|h| h == alias) {
                    continue;
                }
                if let Some(id) = self.interner.individuals.get(rep)
                    && self
                        .interner
                        .met_individuals
                        .get(id as usize)
                        .copied()
                        .unwrap_or(false)
                    && let Some(e) = self.individual_context(id)
                {
                    let iref = match self.interner.individuals.get(alias) {
                        Some(aid) => IndRef::Interned(aid),
                        None => {
                            let aidx = u32::try_from(alias_names.len()).ok()?;
                            alias_names.push(alias.clone());
                            IndRef::Alias(aidx)
                        }
                    };
                    raw_pairs.push((e, iref));
                }
            }
        }
        let mut all_individuals: Vec<IndRef> = meter.try_vec_exact(raw_pairs.len())?;
        for &(_, r) in &raw_pairs {
            all_individuals.push(r);
        }
        all_individuals.sort_unstable_by(|&a, &b| {
            self.ind_ref_str(a, &alias_names)
                .cmp(self.ind_ref_str(b, &alias_names))
        });
        all_individuals.dedup_by(|a, b| {
            self.ind_ref_str(*a, &alias_names) == self.ind_ref_str(*b, &alias_names)
        });

        // 2. Inconsistent runs only need all met classes and deduplicated individuals.
        if !self.consistent {
            let raw_bytes = raw_pairs
                .capacity()
                .saturating_mul(size_of::<(Ex, IndRef)>());
            drop(raw_pairs);
            meter.release(raw_bytes);
            let cls_count = self.interner.met_classes().count();
            let mut inconsistent_classes: Vec<Ex> = meter.try_vec_exact(cls_count)?;
            inconsistent_classes.extend(self.interner.met_classes());
            let mut rev = ReverseIndex {
                inconsistent_classes,
                satisfiable_classes: Vec::new(),
                unsatisfiable_classes: Vec::new(),
                visible_top: Vec::new(),
                sub_offsets: Vec::new(),
                sub_data: Vec::new(),
                all_individuals,
                alias_names,
                bottom_individuals: Vec::new(),
                inst_offsets: Vec::new(),
                inst_data: Vec::new(),
                retained_bytes: 0,
            };
            rev.retained_bytes = rev.compute_retained_bytes();
            let boxed = Box::new(rev);
            let (peak, lease) = meter.commit(boxed.retained_bytes)?;
            #[cfg(test)]
            self.query_cache
                .admitted_peak
                .store(peak, Ordering::Release);
            let _ = peak;
            return Some(CachedEntry::new(boxed, lease));
        }

        let closure = closure.expect("consistent closure initialized");
        let top = &closure.top;
        let bottom = &closure.bottom;
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || self.is_bottom(e);

        // 3. Visible, satisfiable, non-reduction-prefix top classes (inspect IRI by reference).
        let is_visible_top = |&e: &Ex| -> bool {
            let allowed = match self.interner.nodes[e as usize] {
                Node::Top => true,
                Node::Class(id) => {
                    self.interner.met.get(id as usize).copied().unwrap_or(false)
                        && (!self.reduced
                            || !self.interner.classes[id as usize]
                                .as_str()
                                .starts_with(super::dl_reduce::PREFIX))
                }
                _ => false,
            };
            allowed && !unsatisfiable(e)
        };
        let vtop_count = top.iter().filter(|e| is_visible_top(e)).count();
        let mut visible_top: Vec<Ex> = meter.try_vec_exact(vtop_count)?;
        for &e in top {
            if is_visible_top(&e) {
                visible_top.push(e);
            }
        }

        // 4. Reverse subsumption CSR over met classes (2-pass exact pre-admission).
        let num_classes = self.interner.classes.len();
        let mut sub_offsets: Vec<usize> = if num_classes > 0 {
            meter.try_vec_filled(num_classes + 1, 0)?
        } else {
            Vec::new()
        };
        let mut world_scratch: Vec<Ex> = Vec::new();
        let mut sat_count = 0usize;
        let mut unsat_count = 0usize;
        for e in self.interner.met_classes() {
            if unsatisfiable(e) {
                unsat_count += 1;
                continue;
            }
            let visited = self.visit_dedup_satisfiable_named_subsumers(
                e,
                &mut world_scratch,
                &mut meter,
                |s| {
                    if s != e
                        && !top.contains(&s)
                        && let Node::Class(s_id) = self.interner.nodes[s as usize]
                        && self
                            .interner
                            .met
                            .get(s_id as usize)
                            .copied()
                            .unwrap_or(false)
                    {
                        sub_offsets[s_id as usize] += 1;
                    }
                },
            )?;
            if matches!(visited, Some(false)) {
                sat_count += 1;
            }
        }
        let mut total_sub_edges = 0usize;
        for slot in sub_offsets.iter_mut().take(num_classes) {
            let c = *slot;
            *slot = total_sub_edges;
            total_sub_edges = total_sub_edges.checked_add(c)?;
        }
        if num_classes > 0 {
            sub_offsets[num_classes] = total_sub_edges;
        }
        let mut satisfiable_classes: Vec<Ex> = meter.try_vec_exact(sat_count)?;
        let mut unsatisfiable_classes: Vec<Ex> = meter.try_vec_exact(unsat_count)?;
        let mut sub_data: Vec<Ex> = meter.try_vec_filled(total_sub_edges, 0)?;
        for e in self.interner.met_classes() {
            if unsatisfiable(e) {
                unsatisfiable_classes.push(e);
                continue;
            }
            let visited = self.visit_dedup_satisfiable_named_subsumers(
                e,
                &mut world_scratch,
                &mut meter,
                |s| {
                    if s != e
                        && !top.contains(&s)
                        && let Node::Class(s_id) = self.interner.nodes[s as usize]
                        && self
                            .interner
                            .met
                            .get(s_id as usize)
                            .copied()
                            .unwrap_or(false)
                    {
                        let pos = sub_offsets[s_id as usize];
                        sub_data[pos] = e;
                        sub_offsets[s_id as usize] = pos + 1;
                    }
                },
            )?;
            if matches!(visited, Some(false)) {
                satisfiable_classes.push(e);
            }
        }
        if num_classes > 0 {
            sub_offsets.copy_within(0..num_classes, 1);
            sub_offsets[0] = 0;
        }

        // 5. Reverse instance CSR over met individuals and canonical aliases (2-pass).
        let mut bottom_individuals: Vec<u32> = Vec::new();
        let mut inst_offsets: Vec<usize> = Vec::new();
        let mut inst_data: Vec<u32> = Vec::new();
        if !raw_pairs.is_empty() && num_classes > 0 {
            let mut ex_ind_pairs: Vec<(Ex, u32)> = meter.try_vec_exact(raw_pairs.len())?;
            for &(e, r) in &raw_pairs {
                let s = self.ind_ref_str(r, &alias_names);
                let idx = all_individuals
                    .binary_search_by(|&a| self.ind_ref_str(a, &alias_names).cmp(s))
                    .ok()?;
                ex_ind_pairs.push((e, u32::try_from(idx).ok()?));
            }
            let raw_bytes = raw_pairs
                .capacity()
                .saturating_mul(size_of::<(Ex, IndRef)>());
            drop(raw_pairs);
            meter.release(raw_bytes);
            ex_ind_pairs.sort_unstable();
            ex_ind_pairs.dedup();

            inst_offsets = meter.try_vec_filled(num_classes + 1, 0)?;
            let mut bot_ind_count = 0usize;
            let mut g_start = 0usize;
            while g_start < ex_ind_pairs.len() {
                let e = ex_ind_pairs[g_start].0;
                let mut g_end = g_start + 1;
                while g_end < ex_ind_pairs.len() && ex_ind_pairs[g_end].0 == e {
                    g_end += 1;
                }
                let group_len = g_end - g_start;
                if unsatisfiable(e) {
                    bot_ind_count = bot_ind_count.checked_add(group_len)?;
                } else {
                    let visited = self.visit_dedup_satisfiable_named_subsumers(
                        e,
                        &mut world_scratch,
                        &mut meter,
                        |s| {
                            if !top.contains(&s)
                                && let Node::Class(s_id) = self.interner.nodes[s as usize]
                                && self
                                    .interner
                                    .met
                                    .get(s_id as usize)
                                    .copied()
                                    .unwrap_or(false)
                            {
                                inst_offsets[s_id as usize] += group_len;
                            }
                        },
                    )?;
                    if matches!(visited, Some(true)) {
                        bot_ind_count = bot_ind_count.checked_add(group_len)?;
                    }
                }
                g_start = g_end;
            }
            let mut total_inst_edges = 0usize;
            for slot in inst_offsets.iter_mut().take(num_classes) {
                let c = *slot;
                *slot = total_inst_edges;
                total_inst_edges = total_inst_edges.checked_add(c)?;
            }
            inst_offsets[num_classes] = total_inst_edges;

            bottom_individuals = meter.try_vec_exact(bot_ind_count)?;
            inst_data = meter.try_vec_filled(total_inst_edges, 0)?;

            let mut g_start = 0usize;
            while g_start < ex_ind_pairs.len() {
                let e = ex_ind_pairs[g_start].0;
                let mut g_end = g_start + 1;
                while g_end < ex_ind_pairs.len() && ex_ind_pairs[g_end].0 == e {
                    g_end += 1;
                }
                let group = &ex_ind_pairs[g_start..g_end];
                if unsatisfiable(e) {
                    for &(_, idx) in group {
                        bottom_individuals.push(idx);
                    }
                } else {
                    let visited = self.visit_dedup_satisfiable_named_subsumers(
                        e,
                        &mut world_scratch,
                        &mut meter,
                        |s| {
                            if !top.contains(&s)
                                && let Node::Class(s_id) = self.interner.nodes[s as usize]
                                && self
                                    .interner
                                    .met
                                    .get(s_id as usize)
                                    .copied()
                                    .unwrap_or(false)
                            {
                                let pos = inst_offsets[s_id as usize];
                                for (offset, &(_, idx)) in group.iter().enumerate() {
                                    inst_data[pos + offset] = idx;
                                }
                                inst_offsets[s_id as usize] = pos + group.len();
                            }
                        },
                    )?;
                    if matches!(visited, Some(true)) {
                        for &(_, idx) in group {
                            bottom_individuals.push(idx);
                        }
                    }
                }
                g_start = g_end;
            }
            inst_offsets.copy_within(0..num_classes, 1);
            inst_offsets[0] = 0;

            let ex_ind_bytes = ex_ind_pairs
                .capacity()
                .saturating_mul(size_of::<(Ex, u32)>());
            drop(ex_ind_pairs);
            meter.release(ex_ind_bytes);

            bottom_individuals.sort_unstable();
            bottom_individuals.dedup();
            let mut any_dup = false;
            for id in 0..num_classes {
                let start = inst_offsets[id];
                let end = inst_offsets[id + 1];
                let slice = &mut inst_data[start..end];
                slice.sort_unstable();
                if slice.windows(2).any(|w| w[0] == w[1]) {
                    any_dup = true;
                }
            }
            if any_dup {
                let mut write = 0usize;
                let mut prev_start = 0usize;
                for id in 0..num_classes {
                    let start = prev_start;
                    let end = inst_offsets[id + 1];
                    prev_start = end;
                    inst_offsets[id] = write;
                    let mut last: Option<u32> = None;
                    for read in start..end {
                        let v = inst_data[read];
                        if last != Some(v) {
                            inst_data[write] = v;
                            write += 1;
                            last = Some(v);
                        }
                    }
                }
                inst_offsets[num_classes] = write;
                inst_data.truncate(write);
            }
        } else {
            let raw_bytes = raw_pairs
                .capacity()
                .saturating_mul(size_of::<(Ex, IndRef)>());
            drop(raw_pairs);
            meter.release(raw_bytes);
        }

        let scratch_bytes = world_scratch.capacity().saturating_mul(size_of::<Ex>());
        drop(world_scratch);
        meter.release(scratch_bytes);

        let mut rev = ReverseIndex {
            inconsistent_classes: Vec::new(),
            satisfiable_classes,
            unsatisfiable_classes,
            visible_top,
            sub_offsets,
            sub_data,
            all_individuals,
            alias_names,
            bottom_individuals,
            inst_offsets,
            inst_data,
            retained_bytes: 0,
        };
        rev.retained_bytes = rev.compute_retained_bytes();
        let boxed = Box::new(rev);
        let (peak, lease) = meter.commit(boxed.retained_bytes)?;
        #[cfg(test)]
        self.query_cache
            .admitted_peak
            .store(peak, Ordering::Release);
        let _ = peak;
        Some(CachedEntry::new(boxed, lease))
    }

    /// Queries or builds the cached [`QueryClosure`] with full pre-admission metering,
    /// without computing any transient fallback when caching is refused or busy.
    fn cached_query_closure(&self) -> CachedClosureState<'_> {
        match self.query_cache.closure_state.load(Ordering::Acquire) {
            CACHE_BUILT => {
                if let Some(entry) = self.query_cache.closure.get() {
                    return CachedClosureState::Cached(entry.get());
                }
            }
            CACHE_BUILDING => return CachedClosureState::Busy,
            CACHE_REFUSED => return CachedClosureState::Refused,
            CACHE_UNBUILT => {}
            _ => unreachable!(),
        }
        if self
            .query_cache
            .closure_state
            .compare_exchange(
                CACHE_UNBUILT,
                CACHE_BUILDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return match self.query_cache.closure_state.load(Ordering::Acquire) {
                CACHE_BUILT => {
                    if let Some(entry) = self.query_cache.closure.get() {
                        CachedClosureState::Cached(entry.get())
                    } else {
                        CachedClosureState::Refused
                    }
                }
                CACHE_BUILDING => CachedClosureState::Busy,
                _ => CachedClosureState::Refused,
            };
        }
        struct ClosureGuard<'a> {
            state: &'a AtomicU8,
            finished: bool,
        }
        impl Drop for ClosureGuard<'_> {
            fn drop(&mut self) {
                if !self.finished {
                    self.state.store(CACHE_REFUSED, Ordering::Release);
                }
            }
        }
        let mut guard = ClosureGuard {
            state: &self.query_cache.closure_state,
            finished: false,
        };
        match self.try_build_cached_closure() {
            Some(entry) => {
                let _ = self.query_cache.closure.set(entry);
                guard.finished = true;
                self.query_cache
                    .closure_state
                    .store(CACHE_BUILT, Ordering::Release);
                CachedClosureState::Cached(
                    self.query_cache
                        .closure
                        .get()
                        .expect("closure published above")
                        .get(),
                )
            }
            None => {
                guard.finished = true;
                self.query_cache
                    .closure_state
                    .store(CACHE_REFUSED, Ordering::Release);
                CachedClosureState::Refused
            }
        }
    }

    /// Top and inferred-bottom closures for the current saturated state.
    ///
    /// Pre-admits and meters every allocation on the cached path (`ledger.closure_live`
    /// plus its own [`MemoryLease`] when backed by an owned [`ParentHandle`]), shrinking
    /// the lease to exact physical hash-table bytes once scratch drops. Falls back to a
    /// transient closure when cache retention is disallowed, refused, or busy.
    pub(super) fn query_closure(&self) -> ClosureRef<'_> {
        match self.cached_query_closure() {
            CachedClosureState::Cached(c) => ClosureRef::Cached(c),
            CachedClosureState::Busy | CachedClosureState::Refused => {
                ClosureRef::Transient(self.compute_query_closure())
            }
        }
    }

    /// Builds a [`QueryClosure`] while pre-admitting every table, traversal stack,
    /// visited set, and scratch row buffer against [`CacheMeter`] before allocating,
    /// then shrinks its lease to the exact physical retained hash-table allocation.
    fn try_build_cached_closure(&self) -> Option<CachedEntry<QueryClosure>> {
        let mut meter = CacheMeter::new(&self.query_budget, CacheSlot::Closure)?;
        let bottom = self.compute_bottom_closure_metered(&mut meter)?;
        let top = self.compute_top_closure_metered(&bottom, &mut meter)?;
        let closure = QueryClosure { top, bottom };
        let retained = closure.retained_bytes();
        let (peak, lease) = meter.commit(retained)?;
        #[cfg(test)]
        self.query_cache
            .closure_admitted_peak
            .store(peak, Ordering::Release);
        let _ = peak;
        Some(CachedEntry::new(closure, lease))
    }

    fn fill_named_subsumers_metered(
        &self,
        e: Ex,
        scratch: &mut Vec<Ex>,
        meter: &mut CacheMeter<'_>,
    ) -> Option<bool> {
        scratch.clear();
        let needed = if let Some((_, subs)) = self.worlds.get(&e) {
            subs.iter()
                .filter(|&&s| matches!(self.interner.nodes[s as usize], Node::Class(_) | Node::Top))
                .count()
        } else if let Some(c) = self.ctx.get(e as usize).and_then(|c| c.get()) {
            let st = c.st.lock();
            st.subs
                .iter()
                .filter(|&&s| matches!(self.interner.nodes[s as usize], Node::Class(_) | Node::Top))
                .count()
        } else {
            return Some(false);
        };
        let old_cap = scratch.capacity();
        if needed > old_cap {
            let old_bytes = old_cap.saturating_mul(size_of::<Ex>());
            *scratch = Vec::new();
            meter.release(old_bytes);
            *scratch = meter.try_vec_exact(needed)?;
        }
        if let Some((_, subs)) = self.worlds.get(&e) {
            for &s in subs {
                if matches!(self.interner.nodes[s as usize], Node::Class(_) | Node::Top) {
                    scratch.push(s);
                }
            }
        } else if let Some(c) = self.ctx.get(e as usize).and_then(|c| c.get()) {
            let st = c.st.lock();
            for &s in st.subs.iter() {
                if matches!(self.interner.nodes[s as usize], Node::Class(_) | Node::Top) {
                    scratch.push(s);
                }
            }
        }
        Some(true)
    }

    fn fill_satisfiable_named_subsumers_metered(
        &self,
        e: Ex,
        scratch: &mut Vec<Ex>,
        meter: &mut CacheMeter<'_>,
    ) -> Option<Option<bool>> {
        scratch.clear();
        let mut needed = 0usize;
        let Ok(status) = self.visit_satisfiable_named_subsumers(
            e,
            || Ok::<(), std::convert::Infallible>(()),
            |_| {
                needed += 1;
                Ok(())
            },
        );
        if !matches!(status, Some(false)) {
            return Some(status);
        }
        let old_cap = scratch.capacity();
        if needed > old_cap {
            let old_bytes = old_cap.saturating_mul(size_of::<Ex>());
            *scratch = Vec::new();
            meter.release(old_bytes);
            *scratch = meter.try_vec_exact(needed)?;
        }
        let Ok(_) = self.visit_satisfiable_named_subsumers(
            e,
            || Ok::<(), std::convert::Infallible>(()),
            |s| {
                scratch.push(s);
                Ok(())
            },
        );
        Some(Some(false))
    }

    fn compute_bottom_closure_metered(&self, meter: &mut CacheMeter<'_>) -> Option<FxHashSet<Ex>> {
        let mut bottom = FxHashSet::default();
        let mut stack: Vec<Ex> = Vec::new();
        let mut row_scratch: Vec<Ex> = Vec::new();
        for e in self.interner.met_classes() {
            if self.is_bottom(e) && meter.try_insert_set(&mut bottom, e)? {
                meter.try_push_vec(&mut stack, e)?;
            }
        }
        while let Some(u) = stack.pop() {
            if !self.fill_named_subsumers_metered(u, &mut row_scratch, meter)? {
                continue;
            }
            for &b in &row_scratch {
                if self.is_visible_class(b)
                    && !bottom.contains(&b)
                    && self.raw_has_subsumer(b, u)
                    && meter.try_insert_set(&mut bottom, b)?
                {
                    meter.try_push_vec(&mut stack, b)?;
                }
            }
        }
        let row_bytes = row_scratch.capacity().saturating_mul(size_of::<Ex>());
        drop(row_scratch);
        meter.release(row_bytes);
        let stack_bytes = stack.capacity().saturating_mul(size_of::<Ex>());
        drop(stack);
        meter.release(stack_bytes);
        Some(bottom)
    }

    fn compute_top_closure_metered(
        &self,
        bottom: &FxHashSet<Ex>,
        meter: &mut CacheMeter<'_>,
    ) -> Option<FxHashSet<Ex>> {
        let mut top = FxHashSet::default();
        meter.try_insert_set(&mut top, TOP)?;
        let mut row_scratch: Vec<Ex> = Vec::new();
        if self.top_row_closed() {
            #[cfg(test)]
            top_closure_count_visit();
            if matches!(
                self.fill_satisfiable_named_subsumers_metered(TOP, &mut row_scratch, meter)?,
                Some(false)
            ) {
                for &e in &row_scratch {
                    if e == TOP || (!bottom.contains(&e) && !self.is_bottom(e)) {
                        meter.try_insert_set(&mut top, e)?;
                    }
                }
            }
            let row_bytes = row_scratch.capacity().saturating_mul(size_of::<Ex>());
            drop(row_scratch);
            meter.release(row_bytes);
            return Some(top);
        }
        let mut seen = FxHashSet::default();
        meter.try_insert_set(&mut seen, TOP)?;
        let mut stack: Vec<Ex> = Vec::new();
        #[cfg(test)]
        top_closure_count_visit();
        let seed_ok =
            self.fill_satisfiable_named_subsumers_metered(TOP, &mut row_scratch, meter)?;
        if matches!(seed_ok, Some(false)) {
            for &e in &row_scratch {
                if !bottom.contains(&e) && meter.try_insert_set(&mut seen, e)? {
                    meter.try_push_vec(&mut stack, e)?;
                }
            }
            while let Some(e) = stack.pop() {
                #[cfg(test)]
                top_closure_count_visit();
                let visited =
                    self.fill_satisfiable_named_subsumers_metered(e, &mut row_scratch, meter)?;
                match visited {
                    Some(true) => continue,
                    Some(false) => {
                        for &x in &row_scratch {
                            if !bottom.contains(&x) && meter.try_insert_set(&mut seen, x)? {
                                meter.try_push_vec(&mut stack, x)?;
                            }
                        }
                        meter.try_insert_set(&mut top, e)?;
                    }
                    None => {
                        meter.try_insert_set(&mut top, e)?;
                    }
                }
            }
        }
        let row_bytes = row_scratch.capacity().saturating_mul(size_of::<Ex>());
        drop(row_scratch);
        meter.release(row_bytes);
        let stack_bytes = stack.capacity().saturating_mul(size_of::<Ex>());
        drop(stack);
        meter.release(stack_bytes);
        let seen_bytes = super::dl_clause::hash_table_bytes(seen.capacity(), size_of::<Ex>());
        drop(seen);
        meter.release(seen_bytes);
        Some(top)
    }

    fn compute_query_closure(&self) -> QueryClosure {
        let bottom = self.compute_bottom_closure();
        let top = self.compute_top_closure(&bottom);
        QueryClosure { top, bottom }
    }

    /// Visible classes marked unsatisfiable or mutually subsuming with one, matching
    /// [`super::taxonomy::build`]'s inferred-bottom rule.
    fn compute_bottom_closure(&self) -> FxHashSet<Ex> {
        let mut bottom = FxHashSet::default();
        let mut stack: Vec<Ex> = Vec::new();
        for e in self.interner.met_classes() {
            if self.is_bottom(e) && bottom.insert(e) {
                stack.push(e);
            }
        }
        while let Some(u) = stack.pop() {
            let Some((_, subs)) = self.named_subsumers(u) else {
                continue;
            };
            for b in subs {
                if self.is_visible_class(b)
                    && !bottom.contains(&b)
                    && self.raw_has_subsumer(b, u)
                    && bottom.insert(b)
                {
                    stack.push(b);
                }
            }
        }
        bottom
    }

    /// `TOP` and every satisfiable `Node::Class` reachable upward from `TOP` through
    /// named subsumers, including through hidden internal classes (item 1086), stopping
    /// before both raw and equivalence-inferred unsatisfiable classes.
    fn compute_top_closure(&self, bottom: &FxHashSet<Ex>) -> FxHashSet<Ex> {
        let mut top = FxHashSet::default();
        top.insert(TOP);
        if self.top_row_closed() {
            #[cfg(test)]
            top_closure_count_visit();
            let _ = self.visit_satisfiable_named_subsumers(
                TOP,
                || Ok::<(), std::convert::Infallible>(()),
                |e| {
                    if e == TOP || !bottom.contains(&e) {
                        top.insert(e);
                    }
                    Ok(())
                },
            );
            top.retain(|&e| e == TOP || (!bottom.contains(&e) && !self.is_bottom(e)));
            return top;
        }
        let mut seen = FxHashSet::default();
        seen.insert(TOP);
        let mut stack: Vec<Ex> = Vec::new();
        #[cfg(test)]
        top_closure_count_visit();
        let seed_ok = self.visit_satisfiable_named_subsumers(
            TOP,
            || Ok::<(), std::convert::Infallible>(()),
            |e| {
                if !bottom.contains(&e) && seen.insert(e) {
                    stack.push(e);
                }
                Ok(())
            },
        );
        if !matches!(seed_ok, Ok(Some(false))) {
            return top;
        }
        while let Some(e) = stack.pop() {
            #[cfg(test)]
            top_closure_count_visit();
            let visited = self.visit_satisfiable_named_subsumers(
                e,
                || Ok::<(), std::convert::Infallible>(()),
                |x| {
                    if !bottom.contains(&x) && seen.insert(x) {
                        stack.push(x);
                    }
                    Ok(())
                },
            );
            match visited {
                Ok(Some(true)) => continue,
                Ok(Some(false)) | Ok(None) => {
                    top.insert(e);
                }
                Err(infallible) => match infallible {},
            }
        }
        top
    }
}

#[cfg(test)]
thread_local! {
    static TOP_CLOSURE_ROW_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn top_closure_count_visit() {
    TOP_CLOSURE_ROW_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn take_top_closure_row_visits() -> usize {
    TOP_CLOSURE_ROW_VISITS.with(|c| c.replace(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::{Classifier, Error, Limits, dl_reduce, index, measure_allocations};

    fn c(s: &str) -> Class {
        Class::new(format!("http://ex.org/{s}"))
    }

    #[test]
    fn describe_thing_on_dense_el_top_node_does_not_rescan_quadratically() {
        let n = 200usize;
        let mut axioms: Vec<Axiom> = (0..n)
            .map(|i| Axiom::sub_class_of(Class::thing(), c(&format!("C{i:04}"))))
            .collect();
        axioms.push(Axiom::sub_class_of(c("D"), Class::thing()));
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut k = Saturation::new();
        k.classify(&kinds, None, &Limits::default()).unwrap();

        let _ = take_top_closure_row_visits();
        let first = k.describe(&Class::thing()).unwrap();
        let first_visits = take_top_closure_row_visits();
        assert_eq!(first.equivalents.len(), n);
        assert_eq!(first.subclasses, vec![c("D")]);
        assert!(
            first_visits <= 1,
            "dense EL top node should read only TOP's row, visited {first_visits} rows"
        );

        for _ in 0..4 {
            let repeated = k.describe(&Class::thing()).unwrap();
            assert_eq!(repeated, first);
        }
        let repeat_visits = take_top_closure_row_visits();
        assert_eq!(
            repeat_visits, 0,
            "repeated describe(owl:Thing) should reuse cached top closure, visited {repeat_visits} rows"
        );
    }

    #[test]
    fn describe_caches_top_closure_and_invalidates_on_reclassify() {
        let a_ind = NamedIndividual::new("http://ex.org/a");
        let r = ObjectProperty::new("http://ex.org/r");
        let axioms = vec![
            Axiom::sub_class_of(
                Class::thing(),
                ClassExpression::ObjectOneOf([Individual::Named(a_ind.clone())].into()),
            ),
            Axiom::sub_class_of(Class::thing(), c("A")),
            Axiom::new(AxiomKind::ObjectPropertyAssertion(
                r.clone().into(),
                Individual::Named(a_ind.clone()),
                Individual::Named(a_ind),
            )),
            Axiom::sub_class_of(c("A"), ClassExpression::all(r, c("B"))),
            Axiom::sub_class_of(c("B"), c("C")),
        ];
        let limits = Limits {
            rooted: true,
            ..Limits::default()
        };
        let mut clf = Classifier::of(&axioms);
        clf.classify(&limits).unwrap();

        let _ = take_top_closure_row_visits();
        let d1 = clf.describe(&Class::thing()).unwrap();
        let first_visits = take_top_closure_row_visits();
        assert!(first_visits >= 1);
        assert_eq!(d1.equivalents, vec![c("A"), c("B"), c("C")]);

        for _ in 0..3 {
            assert_eq!(clf.describe(&Class::thing()).unwrap(), d1);
            assert!(
                clf.describe(&c("B"))
                    .unwrap()
                    .equivalents
                    .contains(&Class::thing())
            );
        }
        assert_eq!(
            take_top_closure_row_visits(),
            0,
            "repeated describe calls should reuse cached top closure"
        );

        // Mutating axioms and reclassifying must invalidate the cached top closure.
        let extra = Axiom::sub_class_of(c("C"), c("D"));
        clf.add(std::iter::once(&extra));
        clf.classify(&limits).unwrap();
        let d2 = clf.describe(&Class::thing()).unwrap();
        assert_eq!(d2.equivalents, vec![c("A"), c("B"), c("C"), c("D")]);
    }

    #[test]
    fn realization_matches_describe_across_el_horn_and_rooted_dl() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let r = ObjectProperty::new("http://ex.org/r");
        // Rooted DL ontology with disjunction, SameIndividual, universal restriction and top-equivalent class
        let axioms = vec![
            Axiom::sub_class_of(Class::thing(), c("TopEq")),
            Axiom::sub_class_of(c("A"), c("C")),
            Axiom::sub_class_of(c("B"), c("C")),
            Axiom::new(AxiomKind::ClassAssertion(
                ClassExpression::ObjectUnionOf([c("A").into(), c("B").into()].into()),
                Individual::Named(ind("i1")),
            )),
            Axiom::new(AxiomKind::SameIndividual(
                [Individual::Named(ind("i1")), Individual::Named(ind("i2"))].into(),
            )),
            Axiom::new(AxiomKind::ObjectPropertyAssertion(
                r.clone().into(),
                Individual::Named(ind("i1")),
                Individual::Named(ind("i3")),
            )),
            Axiom::sub_class_of(c("C"), ClassExpression::all(r, c("D"))),
            Axiom::sub_class_of(c("Unsat"), Class::nothing()),
        ];
        let mut clf = Classifier::of(&axioms);
        let out = clf.classify(&Limits::default()).unwrap();
        assert!(out.complete && out.consistent);
        let real = clf.realization().expect("realization");
        assert!(real.consistent);
        let by_ind: std::collections::BTreeMap<_, _> = real.types.into_iter().collect();
        for name in ["i1", "i2"] {
            let ts = &by_ind[&ind(name)];
            assert!(ts.contains(&Class::thing()), "{name}: {ts:?}");
            assert!(ts.contains(&c("TopEq")), "{name}: {ts:?}");
            assert!(ts.contains(&c("C")), "{name}: {ts:?}");
            assert!(!ts.contains(&c("Unsat")), "{name}: {ts:?}");
        }
        let ts3 = &by_ind[&ind("i3")];
        assert!(ts3.contains(&Class::thing()), "i3: {ts3:?}");
        assert!(ts3.contains(&c("TopEq")), "i3: {ts3:?}");
        assert!(ts3.contains(&c("D")), "i3: {ts3:?}");
        // Cross-check against describe() for every named class in the taxonomy
        for cls in out.taxonomy.classes() {
            if *cls == Class::nothing() {
                continue;
            }
            let desc = clf.describe(cls).unwrap();
            let from_real: Vec<NamedIndividual> = by_ind
                .iter()
                .filter(|(_, cs)| cs.contains(cls))
                .map(|(i, _)| i.clone())
                .collect();
            assert_eq!(from_real, desc.instances, "mismatch for class {cls:?}");
        }
    }

    #[test]
    fn realization_reports_inconsistent_ontology() {
        let ind = NamedIndividual::new("http://ex.org/a");
        let axioms = vec![
            Axiom::sub_class_of(c("A"), Class::nothing()),
            Axiom::new(AxiomKind::ClassAssertion(
                c("A").into(),
                Individual::Named(ind.clone()),
            )),
        ];
        let mut clf = Classifier::of(&axioms);
        let out = clf.classify(&Limits::default()).unwrap();
        assert!(!out.consistent);
        let real = clf.realization().expect("realization");
        assert!(!real.consistent);
        assert_eq!(real.types, vec![(ind, Vec::new())]);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReverseState {
        Unbuilt,
        Building,
        Built,
        Refused,
    }

    fn cache_state(atom: &AtomicU8) -> ReverseState {
        match atom.load(Ordering::Acquire) {
            CACHE_UNBUILT => ReverseState::Unbuilt,
            CACHE_BUILDING => ReverseState::Building,
            CACHE_BUILT => ReverseState::Built,
            CACHE_REFUSED => ReverseState::Refused,
            other => panic!("unexpected cache state {other}"),
        }
    }

    fn reverse_state(sat: &Saturation) -> ReverseState {
        cache_state(&sat.query_cache.rev_state)
    }

    fn closure_state(sat: &Saturation) -> ReverseState {
        cache_state(&sat.query_cache.closure_state)
    }

    /// Real capped `sparkles_budget::MemoryDomain` pool helper for tests.
    struct CappedPool {
        _domain: sparkles_budget::MemoryDomain,
        parent: ParentHandle,
        live: Arc<std::sync::atomic::AtomicU64>,
        peak: Arc<std::sync::atomic::AtomicU64>,
        limit: Arc<std::sync::atomic::AtomicU64>,
        reserve_calls: Arc<AtomicUsize>,
        release_calls: Arc<AtomicUsize>,
    }

    impl CappedPool {
        fn new(limit: usize) -> Self {
            let domain = sparkles_budget::MemoryDomain::new();
            let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let lim = Arc::new(std::sync::atomic::AtomicU64::new(limit as u64));
            let reserve_calls = Arc::new(AtomicUsize::new(0));
            let release_calls = Arc::new(AtomicUsize::new(0));
            let l_res = live.clone();
            let p_res = peak.clone();
            let lim_res = lim.clone();
            let rc_res = reserve_calls.clone();
            let l_rel = live.clone();
            let rel_calls = release_calls.clone();
            let parent = domain.parent(
                move |bytes| {
                    rc_res.fetch_add(1, Ordering::Relaxed);
                    let cap = lim_res.load(Ordering::Acquire);
                    let mut cur = l_res.load(Ordering::Acquire);
                    loop {
                        let next = cur
                            .checked_add(bytes)
                            .ok_or(sparkles_budget::ParentRefused::Overflow)?;
                        if next > cap {
                            return Err(sparkles_budget::ParentRefused::Limit {
                                limit: cap,
                                requested: bytes,
                                scope: sparkles_budget::Scope::Work,
                            });
                        }
                        match l_res.compare_exchange_weak(
                            cur,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => {
                                p_res.fetch_max(next, Ordering::AcqRel);
                                return Ok(());
                            }
                            Err(actual) => cur = actual,
                        }
                    }
                },
                move |bytes| {
                    rel_calls.fetch_add(1, Ordering::Relaxed);
                    let prev = l_rel.fetch_sub(bytes, Ordering::AcqRel);
                    assert!(
                        prev >= bytes,
                        "pool underflow releasing {bytes} from {prev}"
                    );
                },
            );
            Self {
                _domain: domain,
                parent,
                live,
                peak,
                limit: lim,
                reserve_calls,
                release_calls,
            }
        }

        fn parent(&self) -> ParentHandle {
            self.parent.clone()
        }

        fn live(&self) -> usize {
            self.live.load(Ordering::Acquire) as usize
        }

        fn peak(&self) -> usize {
            self.peak.load(Ordering::Acquire) as usize
        }

        fn set_limit(&self, limit: usize) {
            self.limit.store(limit as u64, Ordering::Release);
        }

        fn reserve_calls(&self) -> usize {
            self.reserve_calls.load(Ordering::Relaxed)
        }

        fn release_calls(&self) -> usize {
            self.release_calls.load(Ordering::Relaxed)
        }

        /// Returns a phase `MemoryLease` (held inside a `Mutex` so the test caller can
        /// shrink or drop it) together with a matching `Limits::charge` callback.
        fn phase_grant(&self) -> (Arc<parking_lot::Mutex<MemoryLease>>, PhaseCharge) {
            let lease = Arc::new(parking_lot::Mutex::new(
                self.parent.reserve(0).expect("zero reserve"),
            ));
            let l = lease.clone();
            let cb: PhaseCharge = Arc::new(move |bytes| {
                let Ok(b) = u64::try_from(bytes) else {
                    return false;
                };
                l.lock().try_grow(b).is_ok()
            });
            (lease, cb)
        }
    }

    type PhaseCharge = Arc<dyn Fn(usize) -> bool + Send + Sync>;

    /// Verbatim reference implementation of the original unindexed `describe_all` scan,
    /// used as an independent oracle for differential tests.
    fn describe_all_naive_oracle(sat: &Saturation, c: &Class) -> Option<Description> {
        if sat.dirty {
            return None;
        }
        if let Some(split) = &sat.split_answer {
            return split.describe(c);
        }
        let _ = sat.index.as_ref()?;
        let q = sat.interner.class_ex(c)?;
        if q != TOP && q != BOTTOM && !sat.interner.in_signature(c) {
            return None;
        }
        let class_of = |e: Ex| -> Option<Class> {
            match sat.interner.nodes[e as usize] {
                Node::Class(id) => Some(sat.interner.classes[id as usize].clone()),
                Node::Top => Some(Class::thing()),
                Node::Bottom => Some(Class::nothing()),
                _ => None,
            }
        };
        let sorted = |mut v: Vec<Class>| {
            v.sort();
            v.dedup();
            v
        };
        let named: Vec<(Ex, Class)> = sat
            .interner
            .met_classes()
            .filter_map(|e| class_of(e).map(|k| (e, k)))
            .collect();
        let individuals = || {
            let mut out: Vec<(Ex, NamedIndividual)> = sat
                .interner
                .met_individuals
                .iter()
                .enumerate()
                .filter(|(_, m)| **m)
                .filter_map(|(i, _)| {
                    sat.interner
                        .get(&Node::Nominal(i as u32))
                        .map(|e| (e, sat.interner.individuals[i].clone()))
                })
                .filter(|(e, _)| sat.named_subsumers(*e).is_some())
                .collect();
            if let Some(canon) = &sat.interner.canon {
                let hub = canon.generated_hub();
                for (alias, rep) in canon.iter() {
                    if hub.is_some_and(|h| h == alias) {
                        continue;
                    }
                    if let Some(id) = sat.interner.individuals.get(rep)
                        && sat
                            .interner
                            .met_individuals
                            .get(id as usize)
                            .copied()
                            .unwrap_or(false)
                        && let Some(e) = sat.interner.get(&Node::Nominal(id))
                        && sat.named_subsumers(e).is_some()
                    {
                        out.push((e, alias.clone()));
                    }
                }
            }
            out
        };
        if !sat.consistent {
            let mut eq: Vec<Class> = named.iter().map(|(_, k)| k.clone()).collect();
            eq.push(Class::thing());
            eq.push(Class::nothing());
            eq.retain(|k| k != c);
            let mut is: Vec<NamedIndividual> = individuals().into_iter().map(|(_, i)| i).collect();
            is.sort();
            is.dedup();
            return Some(Description {
                satisfiable: false,
                equivalents: sorted(eq),
                instances: is,
                ..Default::default()
            });
        }
        let closure = sat.compute_query_closure();
        let bottom = &closure.bottom;
        let top = &closure.top;
        let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || sat.is_bottom(e);
        let (raw_bottom, mut subsumers) = sat
            .named_subsumers(q)
            .unwrap_or((q == BOTTOM, vec![q, TOP]));
        if raw_bottom || unsatisfiable(q) {
            let mut eq: Vec<Class> = named
                .iter()
                .filter(|(e, _)| unsatisfiable(*e))
                .map(|(_, k)| k.clone())
                .collect();
            eq.push(Class::nothing());
            eq.retain(|k| k != c);
            return Some(Description {
                satisfiable: false,
                equivalents: sorted(eq),
                ..Default::default()
            });
        }
        for &e in top {
            let visible = match sat.interner.nodes[e as usize] {
                Node::Top => true,
                Node::Class(id) => sat.interner.met.get(id as usize).copied().unwrap_or(false),
                _ => false,
            };
            if visible {
                subsumers.push(e);
            }
        }
        subsumers.retain(|&s| !unsatisfiable(s));
        if sat.reduced {
            subsumers.retain(|&e| {
                class_of(e).is_none_or(|k| !k.as_str().starts_with(dl_reduce::PREFIX))
            });
        }
        subsumers.sort_unstable();
        subsumers.dedup();
        let below = |a: Ex, b: Ex| -> bool {
            if b == TOP || a == b || top.contains(&b) || unsatisfiable(a) {
                return true;
            }
            if let Some((bottom, subs)) = sat.worlds.get(&a) {
                return *bottom || subs.contains(&b);
            }
            sat.ctx
                .get(a as usize)
                .and_then(|x| x.get())
                .is_some_and(|x| {
                    let st = x.st.lock();
                    st.bottom || st.subs.contains(&b)
                })
        };
        let mut equivalents = Vec::new();
        let mut supers: Vec<Ex> = Vec::new();
        for s in subsumers {
            if s == q {
                continue;
            }
            if below(s, q) {
                equivalents.push(s);
            } else {
                supers.push(s);
            }
        }
        let direct_supers: Vec<Ex> = supers
            .iter()
            .copied()
            .filter(|&s| {
                !supers
                    .iter()
                    .any(|&t| t != s && below(t, s) && !below(s, t))
            })
            .collect();
        let mut subs: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
        let eq_set: FxHashSet<Ex> = equivalents.iter().copied().collect();
        for (e, _) in &named {
            if *e == q || eq_set.contains(e) || unsatisfiable(*e) {
                continue;
            }
            if let Some((false, ss)) = sat.named_subsumers(*e)
                && (top.contains(&q) || ss.contains(&q))
            {
                subs.insert(*e, ss);
            }
        }
        let direct_subs: Vec<Ex> = subs
            .iter()
            .filter(|(x, ss)| {
                !ss.iter()
                    .any(|y| y != *x && subs.get(y).is_some_and(|ys| !ys.contains(x)))
            })
            .map(|(x, _)| *x)
            .collect();
        let mut instances: Vec<NamedIndividual> = individuals()
            .into_iter()
            .filter(|(e, _)| below(*e, q))
            .map(|(_, i)| i)
            .collect();
        let classes = |es: &[Ex]| sorted(es.iter().filter_map(|e| class_of(*e)).collect());
        instances.sort();
        instances.dedup();
        Some(Description {
            satisfiable: true,
            equivalents: classes(&equivalents),
            superclasses: classes(&supers),
            direct_superclasses: classes(&direct_supers),
            subclasses: classes(&subs.keys().copied().collect::<Vec<_>>()),
            direct_subclasses: classes(&direct_subs),
            instances,
        })
    }

    fn describe_naive_oracle(sat: &Saturation, c: &Class) -> Option<Description> {
        let mut d = describe_all_naive_oracle(sat, c)?;
        d.instances.retain(|i| !index::is_anonymous(i));
        if sat.reduced {
            let ours = |s: &str| !s.starts_with(dl_reduce::PREFIX);
            for v in [
                &mut d.equivalents,
                &mut d.superclasses,
                &mut d.direct_superclasses,
                &mut d.subclasses,
                &mut d.direct_subclasses,
            ] {
                v.retain(|k| ours(k.as_str()));
            }
            d.instances.retain(|i| ours(i.as_str()));
        }
        Some(d)
    }

    /// Asserts 100% bit-exact parity of every field of `describe_all` and `describe`
    /// across every signature class, `owl:Thing`, `owl:Nothing`, and any `extra` classes,
    /// checking both the unindexed first-call path and the lazy reverse-indexed path.
    fn assert_full_parity(sat: &Saturation, extra: &[Class], expect_built: bool) {
        let mut targets: Vec<Class> = sat
            .interner
            .met_classes()
            .filter_map(|e| sat.class_of(e))
            .collect();
        targets.push(Class::thing());
        targets.push(Class::nothing());
        targets.extend(extra.iter().cloned());
        targets.sort();
        targets.dedup();

        // Check `describe_all` and `describe` across every target twice so the first valid
        // call exercises the unindexed route and all subsequent calls exercise the indexed
        // (or cleanly refused) route.
        for (i, cls) in targets.iter().enumerate() {
            let expected_all = describe_all_naive_oracle(sat, cls);
            let actual_all = sat.describe_all(cls);
            assert_eq!(
                actual_all, expected_all,
                "describe_all mismatch on pass 1 for {cls:?} (index {i})"
            );
            let expected = describe_naive_oracle(sat, cls);
            let actual = sat.describe(cls);
            assert_eq!(
                actual, expected,
                "describe mismatch on pass 1 for {cls:?} (index {i})"
            );
        }
        if expect_built {
            assert_eq!(
                reverse_state(sat),
                ReverseState::Built,
                "repeated descriptions should build the lazy reverse index"
            );
        }
        // Re-check every target from the built (or refused) state so the first target
        // (which ran unindexed on pass 1) is verified against the reverse index too.
        for cls in &targets {
            assert_eq!(
                sat.describe_all(cls),
                describe_all_naive_oracle(sat, cls),
                "describe_all mismatch on indexed pass for {cls:?}"
            );
            assert_eq!(
                sat.describe(cls),
                describe_naive_oracle(sat, cls),
                "describe mismatch on indexed pass for {cls:?}"
            );
        }
    }

    #[test]
    fn first_describe_stays_unindexed_and_second_builds_reverse_index() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let axioms = [
            Axiom::sub_class_of(c("Leaf"), c("Mid")),
            Axiom::sub_class_of(c("Mid"), c("Top")),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Leaf").into(),
                Individual::Named(ind("x")),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.saturate(&kinds, None, &Limits::default()).unwrap();

        assert_eq!(reverse_state(&sat), ReverseState::Unbuilt);
        assert_eq!(sat.cached_description_bytes(), 0);

        // Describing an unseen class returns None and must not arm or build the index.
        assert!(sat.describe(&c("NotInOntology")).is_none());
        assert_eq!(reverse_state(&sat), ReverseState::Unbuilt);
        assert!(!sat.query_cache.seen_describe.load(Ordering::Acquire));

        let unindexed = sat.realization().unwrap();
        // First valid describe uses the low-cost unindexed path without building ReverseIndex.
        let first = sat.describe(&c("Top")).unwrap();
        assert_eq!(Some(first.clone()), describe_naive_oracle(&sat, &c("Top")));
        assert_eq!(reverse_state(&sat), ReverseState::Unbuilt);
        let closure_only_bytes = sat.cached_description_bytes();

        // Second valid describe lazily builds the reverse index and reuses it thereafter.
        let second = sat.describe(&c("Mid")).unwrap();
        assert_eq!(Some(second), describe_naive_oracle(&sat, &c("Mid")));
        assert_eq!(reverse_state(&sat), ReverseState::Built);
        assert_eq!(
            sat.indexed_realization(sat.reverse_index().unwrap()),
            Some(unindexed.clone())
        );
        assert_eq!(sat.realization(), Some(unindexed));
        let with_rev_bytes = sat.cached_description_bytes();
        assert!(
            with_rev_bytes > closure_only_bytes,
            "cached_description_bytes ({with_rev_bytes}) must include reverse index above closure ({closure_only_bytes})"
        );
        let rev_ptr = std::ptr::from_ref(
            sat.query_cache
                .reverse
                .get()
                .expect("expected built reverse index")
                .get()
                .as_ref(),
        );

        // Subsequent calls reuse the exact same cached ReverseIndex instance.
        assert_eq!(sat.describe(&c("Top")).unwrap(), first);
        let rev_ptr_after = std::ptr::from_ref(
            sat.query_cache
                .reverse
                .get()
                .expect("expected built reverse index")
                .get()
                .as_ref(),
        );
        assert_eq!(rev_ptr, rev_ptr_after);
        assert_full_parity(&sat, &[c("NotInOntology")], true);
    }

    #[test]
    fn differential_parity_consistent_el_horn_dl_top_bottom_equivalences() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let r = ObjectProperty::new("http://ex.org/r");
        let axioms = vec![
            // Top equivalence chain
            Axiom::sub_class_of(Class::thing(), c("TopEq1")),
            Axiom::sub_class_of(c("TopEq1"), c("TopEq2")),
            // Diamond with equivalent cliques at middle and direct-subclass levels
            Axiom::sub_class_of(c("Mid1"), c("Root")),
            Axiom::equivalent_classes([c("Mid1").into(), c("Mid2").into()]),
            Axiom::sub_class_of(c("Side"), c("Root")),
            Axiom::sub_class_of(c("ChildA"), c("Mid1")),
            Axiom::equivalent_classes([c("ChildA").into(), c("ChildB").into()]),
            Axiom::sub_class_of(c("GrandChild"), c("ChildA")),
            Axiom::sub_class_of(c("GrandChild"), c("Side")),
            // Disjunction & universal restriction for indirect types
            Axiom::sub_class_of(c("Branch1"), c("UnionSuper")),
            Axiom::sub_class_of(c("Branch2"), c("UnionSuper")),
            Axiom::sub_class_of(
                c("UnionSuper"),
                ClassExpression::all(r.clone(), c("AllTarget")),
            ),
            Axiom::new(AxiomKind::ClassAssertion(
                ClassExpression::ObjectUnionOf([c("Branch1").into(), c("Branch2").into()].into()),
                Individual::Named(ind("i_union")),
            )),
            Axiom::new(AxiomKind::ObjectPropertyAssertion(
                r.clone().into(),
                Individual::Named(ind("i_union")),
                Individual::Named(ind("i_target")),
            )),
            // Named and anonymous individuals
            Axiom::new(AxiomKind::ClassAssertion(
                c("GrandChild").into(),
                Individual::Named(ind("i_gc")),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("ChildB").into(),
                Individual::Anonymous(AnonymousIndividual::new("b0")),
            )),
            // Unsatisfiable clique (direct + equivalence-inferred)
            Axiom::sub_class_of(c("Unsat1"), Class::nothing()),
            Axiom::equivalent_classes([c("Unsat1").into(), c("Unsat2").into()]),
            Axiom::sub_class_of(c("UnsatSub"), c("Unsat2")),
            // Isolated leaf class
            Axiom::new(AxiomKind::Declaration(Entity::Class(c("Isolated")))),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let out = sat.classify(&kinds, None, &Limits::default()).unwrap();
        assert!(out.consistent && out.complete);
        assert_full_parity(&sat, &[c("Missing"), c("Isolated")], true);
    }

    #[test]
    fn differential_parity_inconsistent_ontology() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let axioms = [
            Axiom::sub_class_of(c("A"), c("B")),
            Axiom::sub_class_of(c("B"), Class::nothing()),
            Axiom::sub_class_of(c("C"), c("D")),
            Axiom::new(AxiomKind::ClassAssertion(
                c("A").into(),
                Individual::Named(ind("i1")),
            )),
            Axiom::new(AxiomKind::SameIndividual(
                [Individual::Named(ind("i1")), Individual::Named(ind("i2"))].into(),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("C").into(),
                Individual::Anonymous(AnonymousIndividual::new("anon1")),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let out = sat.classify(&kinds, None, &Limits::default()).unwrap();
        assert!(!out.consistent);
        assert_full_parity(&sat, &[c("Missing")], true);
    }

    #[test]
    fn differential_parity_alias_heavy_canon_map() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let axioms = [
            Axiom::sub_class_of(c("Sub"), c("Super")),
            Axiom::sub_class_of(c("Other"), c("Super")),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Sub").into(),
                Individual::Named(ind("rep1")),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Other").into(),
                Individual::Named(ind("rep2")),
            )),
            Axiom::new(AxiomKind::SameIndividual(
                [
                    Individual::Named(ind("rep1")),
                    Individual::Named(ind("same_a")),
                    Individual::Named(ind("same_b")),
                ]
                .into(),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&kinds, None, &Limits::default()).unwrap();

        // Install a CanonMap exercising:
        // - multiple uninterned aliases mapping to rep1 and rep2 (IndRef::Alias)
        // - a generated hub individual (must be excluded)
        // - an alias equal to an already-met individual under a different representative
        //   (exercises duplicate compaction in `inst_data`!)
        let reps = vec![ind("rep1"), ind("rep2")];
        let mut map = FxHashMap::default();
        map.insert(ind("alias_uninterned_1"), 0);
        map.insert(ind("alias_uninterned_2"), 0);
        map.insert(ind("alias_uninterned_3"), 1);
        map.insert(ind("rep2"), 0); // rep2 also aliases rep1 -> both Sub & Other & Super!
        map.insert(ind("hub_generated"), 0);
        let canon = super::super::index::CanonMap::new_from_parts(
            reps,
            map,
            Some(ind("hub_generated")),
            0,
            0,
        );
        sat.interner.canon = Some(std::sync::Arc::new(canon));
        sat.clear_query_cache();

        assert_full_parity(&sat, &[c("Missing")], true);
        // Verify non-hub aliases appear and hub is excluded.
        let sup_desc = sat.describe(&c("Super")).unwrap();
        assert!(sup_desc.instances.contains(&ind("alias_uninterned_1")));
        assert!(sup_desc.instances.contains(&ind("alias_uninterned_3")));
        assert!(sup_desc.instances.contains(&ind("rep2")));
        assert!(!sup_desc.instances.contains(&ind("hub_generated")));
    }

    #[test]
    fn differential_parity_local_classification_worlds() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let r = ObjectProperty::new("http://ex.org/r");
        // Ontology where class A reaches nominal `o` through a conditional context (triggers
        // local classification worlds in EL++), plus explicit synthetic worlds covering
        // duplicate subsumers in a world row, an unsatisfiable class world, and a bottom
        // nominal world (exercising `bottom_individuals` merge).
        let axioms = [
            Axiom::sub_class_of(
                c("A"),
                ClassExpression::some(
                    r.clone(),
                    ClassExpression::ObjectOneOf([Individual::Named(ind("o"))].into()),
                ),
            ),
            Axiom::sub_class_of(
                ClassExpression::ObjectOneOf([Individual::Named(ind("o"))].into()),
                c("OType"),
            ),
            Axiom::sub_class_of(c("WChild"), c("WParent")),
            Axiom::sub_class_of(c("WParent"), c("WRoot")),
            Axiom::sub_class_of(c("WUnsat"), c("WRoot")),
            Axiom::new(AxiomKind::ClassAssertion(
                c("WParent").into(),
                Individual::Named(ind("i_world")),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("WRoot").into(),
                Individual::Named(ind("i_bot")),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&kinds, None, &Limits::default()).unwrap();

        let ex_wchild = sat.interner.class_ex(&c("WChild")).unwrap();
        let ex_wparent = sat.interner.class_ex(&c("WParent")).unwrap();
        let ex_wroot = sat.interner.class_ex(&c("WRoot")).unwrap();
        let ex_wunsat = sat.interner.class_ex(&c("WUnsat")).unwrap();
        let ex_iw = sat
            .interner
            .get(&Node::Nominal(
                sat.interner.individuals.get(&ind("i_world")).unwrap(),
            ))
            .unwrap();
        let ex_ibot = sat
            .interner
            .get(&Node::Nominal(
                sat.interner.individuals.get(&ind("i_bot")).unwrap(),
            ))
            .unwrap();

        // Duplicate entries in world row + extra world-only subsumer.
        sat.worlds.insert(
            ex_wchild,
            (
                false,
                vec![ex_wchild, ex_wparent, ex_wparent, ex_wroot, TOP],
            ),
        );
        sat.worlds.insert(ex_wunsat, (true, vec![ex_wunsat, TOP]));
        sat.worlds.insert(
            ex_iw,
            (false, vec![ex_wchild, ex_wchild, ex_wparent, ex_wroot, TOP]),
        );
        sat.worlds.insert(ex_ibot, (true, vec![TOP]));
        sat.clear_query_cache();

        assert_full_parity(&sat, &[c("Missing")], true);
        // Bottom nominal world makes `i_bot` an instance of every satisfiable class.
        assert!(
            sat.describe(&c("WChild"))
                .unwrap()
                .instances
                .contains(&ind("i_bot"))
        );
        assert!(
            sat.describe(&c("WChild"))
                .unwrap()
                .instances
                .contains(&ind("i_world"))
        );
        assert!(!sat.describe(&c("WUnsat")).unwrap().satisfiable);
    }

    #[test]
    fn differential_parity_reduced_ontology_hidden_nodes() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let p = ObjectProperty::new("http://ex.org/p");
        let axioms = [
            // DisjointUnion + HasKey + ObjectOneOf trigger item-805 reductions (`sat.reduced`)
            Axiom::new(AxiomKind::DisjointUnion(
                c("Animal"),
                [c("Cat").into(), c("Dog").into()].into(),
            )),
            Axiom::sub_class_of(c("Kitten"), c("Cat")),
            Axiom::new(AxiomKind::HasKey(
                c("Cat").into(),
                [p.clone().into()].into(),
                [].into(),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Kitten").into(),
                Individual::Named(ind("milo")),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Cat").into(),
                Individual::Named(ind("luna")),
            )),
            Axiom::new(AxiomKind::ObjectPropertyAssertion(
                p.clone().into(),
                Individual::Named(ind("milo")),
                Individual::Named(ind("tag1")),
            )),
            Axiom::new(AxiomKind::ObjectPropertyAssertion(
                p.into(),
                Individual::Named(ind("luna")),
                Individual::Named(ind("tag1")),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Dog").into(),
                Individual::Anonymous(AnonymousIndividual::new("anon_dog")),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let out = sat.classify(&kinds, None, &Limits::default()).unwrap();
        assert!(out.consistent);
        // Ensure hidden reduction classes exist and `sat.reduced` is exercised.
        let hidden_classes: Vec<Class> = sat
            .interner
            .classes
            .iter()
            .filter(|k| k.as_str().starts_with(dl_reduce::PREFIX))
            .cloned()
            .collect();
        assert!(
            sat.reduced || !hidden_classes.is_empty(),
            "test fixture should exercise reduction path"
        );
        assert_full_parity(&sat, &hidden_classes, true);
        // Hidden reduction classes must not leak into any visible description.
        for cls in [c("Animal"), c("Cat"), c("Dog"), c("Kitten"), Class::thing()] {
            let d = sat.describe(&cls).unwrap();
            for list in [
                &d.equivalents,
                &d.superclasses,
                &d.direct_superclasses,
                &d.subclasses,
                &d.direct_subclasses,
            ] {
                assert!(
                    list.iter()
                        .all(|k| !k.as_str().starts_with(dl_reduce::PREFIX)),
                    "hidden reduction class leaked into {cls:?}: {list:?}"
                );
            }
            assert!(
                d.instances
                    .iter()
                    .all(|i| !i.as_str().starts_with(dl_reduce::PREFIX) && !index::is_anonymous(i)),
                "hidden or anonymous individual leaked into {cls:?}: {:?}",
                d.instances
            );
        }
    }

    #[test]
    fn reverse_index_invalidates_on_dirty_reclassify_and_error() {
        let axioms = vec![
            Axiom::sub_class_of(c("A"), c("B")),
            Axiom::sub_class_of(c("B"), c("C")),
        ];
        let mut clf = Classifier::of(&axioms);
        clf.classify(&Limits::default()).unwrap();

        // Build reverse index via 2 descriptions.
        let _ = clf.describe(&c("C")).unwrap();
        assert_eq!(reverse_state(&clf.sat), ReverseState::Unbuilt);
        let d_b = clf.describe(&c("B")).unwrap();
        assert_eq!(reverse_state(&clf.sat), ReverseState::Built);
        assert_eq!(d_b.subclasses, vec![c("A")]);

        // Unapplied edit hides describe() without leaving stale answers visible.
        let extra = Axiom::sub_class_of(c("D"), c("B"));
        clf.add(std::iter::once(&extra));
        assert!(clf.describe(&c("B")).is_none());

        // Incremental re-classification clears the old reverse index; 1st call stays unindexed,
        // 2nd builds the fresh index with D included.
        clf.classify(&Limits::default()).unwrap();
        assert_eq!(reverse_state(&clf.sat), ReverseState::Unbuilt);
        let d_b_new = clf.describe(&c("B")).unwrap();
        assert_eq!(d_b_new.subclasses, vec![c("A"), c("D")]);
        assert_eq!(reverse_state(&clf.sat), ReverseState::Unbuilt);
        let d_c_new = clf.describe(&c("C")).unwrap();
        assert_eq!(d_c_new.subclasses, vec![c("A"), c("B"), c("D")]);
        assert_eq!(reverse_state(&clf.sat), ReverseState::Built);
        assert_full_parity(&clf.sat, &[], true);

        // Failed re-classification (cancelled) invalidates state & clears cached bytes.
        let extra2 = Axiom::sub_class_of(c("E"), c("D"));
        clf.add(std::iter::once(&extra2));
        let cancel_limits = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..Limits::default()
        };
        assert!(clf.classify(&cancel_limits).is_err());
        assert!(clf.sat.dirty);
        assert_eq!(reverse_state(&clf.sat), ReverseState::Unbuilt);
        assert_eq!(clf.sat.cached_description_bytes(), 0);
        assert!(clf.describe(&c("B")).is_none());
        assert!(clf.sat.describe(&c("B")).is_none());

        // Recovery classification rebuilds cleanly.
        clf.classify(&Limits::default()).unwrap();
        assert_full_parity(&clf.sat, &[], true);
    }

    #[test]
    fn reverse_index_memory_budget_charging_and_fallback() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let mut axioms = Vec::new();
        for i in 0..40usize {
            axioms.push(Axiom::sub_class_of(
                c(&format!("C{i:02}")),
                c(&format!("C{:02}", i + 1)),
            ));
            axioms.push(Axiom::new(AxiomKind::ClassAssertion(
                c(&format!("C{i:02}")).into(),
                Individual::Named(ind(&format!("i{i:02}"))),
            )));
        }
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let sample_classes = [
            Class::thing(),
            Class::nothing(),
            c("C00"),
            c("C10"),
            c("C20"),
            c("C30"),
            c("C40"),
            c("Missing"),
        ];
        let assert_sample_parity = |sat: &Saturation| {
            for cls in &sample_classes {
                assert_eq!(
                    sat.describe_all(cls),
                    describe_all_naive_oracle(sat, cls),
                    "describe_all mismatch for {cls:?}"
                );
                assert_eq!(
                    sat.describe(cls),
                    describe_naive_oracle(sat, cls),
                    "describe mismatch for {cls:?}"
                );
            }
        };

        // Measure baseline saturation + closure + reverse index memory on an unbounded run.
        let mut baseline = Saturation::new();
        let base_sat = baseline
            .saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        let _ = baseline.describe(&c("C40")).unwrap();
        let closure_bytes = baseline.cached_description_bytes();
        let (_, rev_sample) = measure_allocations(|| {
            let _ = baseline.describe(&c("C20")).unwrap();
        });
        assert_eq!(reverse_state(&baseline), ReverseState::Built);
        let total_cached = baseline.cached_description_bytes();
        let rev_retained = total_cached - closure_bytes;
        assert!(
            rev_retained >= rev_sample.live,
            "ReverseIndex retained_bytes ({rev_retained}) undercounted measured live ({})",
            rev_sample.live
        );

        // Subcase A: Hard `max_memory` tight enough to admit saturation + closure, but too
        // tight for ReverseIndex (both mid-build peak and 1 byte below retained) -> must
        // refuse ReverseIndex cleanly and fall back to unindexed scan with exact parity.
        let sat_cap = base_sat.stats.peak_memory.saturating_add(4096);
        for extra in [16usize, rev_retained.saturating_sub(1)] {
            let mut tight = Saturation::new();
            let tight_limits = Limits {
                threads: 1,
                max_memory: Some(sat_cap),
                ..Limits::default()
            };
            tight.saturate(&kinds, None, &tight_limits).unwrap();
            let _ = tight.describe(&c("C40")).unwrap();
            assert_eq!(reverse_state(&tight), ReverseState::Unbuilt);
            let tight_closure = tight.cached_description_bytes();
            if let QueryBudget::Active {
                base_memory,
                max_memory,
                ..
            } = &mut tight.query_budget
            {
                *max_memory = Some(
                    base_memory
                        .saturating_add(tight_closure)
                        .saturating_add(extra),
                );
            } else {
                panic!("expected active query budget after successful saturate");
            }
            let _ = tight.describe(&c("C20")).unwrap();
            assert_eq!(
                reverse_state(&tight),
                ReverseState::Refused,
                "tight max_memory (+{extra} B) must refuse ReverseIndex construction"
            );
            assert_eq!(closure_state(&tight), ReverseState::Built);
            assert_eq!(tight.query_cache.reverse_bytes(), 0);
            assert_eq!(
                tight.query_budget.ledger().unwrap().closure_live(),
                tight_closure,
                "refusing ReverseIndex must preserve admitted closure_live"
            );
            assert_eq!(tight.query_budget.ledger().unwrap().rev_live(), 0);
            assert_sample_parity(&tight);
        }

        // Subcase B: End-to-end untouched `Limits::max_memory` from `saturate` refusing an
        // alias-heavy ReverseIndex whose CSR exceeds saturation's peak slack.
        {
            let mut sat = Saturation::new();
            let lim = Limits {
                threads: 1,
                max_memory: Some(sat_cap),
                ..Limits::default()
            };
            sat.saturate(&kinds, None, &lim).unwrap();
            // Add 1500 canonical aliases onto `i00` (which belongs to all 41 classes C00..C40),
            // requiring ~240 KB of reverse instance CSR without modifying `query_budget`.
            let reps = vec![ind("i00")];
            let mut map = FxHashMap::default();
            for k in 0..1500usize {
                map.insert(ind(&format!("canon_alias_{k:04}")), 0);
            }
            sat.interner.canon = Some(std::sync::Arc::new(
                super::super::index::CanonMap::new_from_parts(reps, map, None, 0, 0),
            ));
            let _ = sat.describe(&c("C40")).unwrap();
            assert_eq!(closure_state(&sat), ReverseState::Built);
            assert_eq!(reverse_state(&sat), ReverseState::Unbuilt);
            let _ = sat.describe(&c("C20")).unwrap();
            assert_eq!(
                reverse_state(&sat),
                ReverseState::Refused,
                "untouched Limits::max_memory must refuse oversized alias ReverseIndex"
            );
            assert_eq!(sat.query_cache.reverse_bytes(), 0);
            assert!(sat.query_budget.ledger().unwrap().closure_live() > 0);
            assert_eq!(sat.query_budget.ledger().unwrap().rev_live(), 0);
            assert_eq!(
                sat.describe(&c("C20")),
                describe_naive_oracle(&sat, &c("C20"))
            );
        }

        // Subcase C: A one-way `Limits::charge` callback WITHOUT an owned `ParentHandle`
        // (`PoolPolicy::ExternalUnowned`) refuses both closure retention and ReverseIndex
        // so it can never bypass, leak, or double-debit an external grant, while preserving
        // exact unindexed scan parity.
        {
            let charged = Arc::new(AtomicUsize::new(0));
            let c_cb = charged.clone();
            let limits = Limits {
                threads: 1,
                charge: Some(Arc::new(move |bytes| {
                    c_cb.fetch_add(bytes, Ordering::Relaxed);
                    true
                })),
                ..Limits::default()
            };
            let mut sat = Saturation::new();
            sat.saturate(&kinds, None, &limits).unwrap();
            let before_desc_charge = charged.load(Ordering::Relaxed);
            let _ = sat.describe(&c("C40")).unwrap();
            let _ = sat.describe(&c("C20")).unwrap();
            assert_eq!(
                closure_state(&sat),
                ReverseState::Refused,
                "external unowned Limits::charge must refuse cached closure retention"
            );
            assert_eq!(
                reverse_state(&sat),
                ReverseState::Refused,
                "external unowned Limits::charge must refuse ReverseIndex retention"
            );
            assert_eq!(
                charged.load(Ordering::Relaxed),
                before_desc_charge,
                "ExternalUnowned policy must not invoke or leak one-way charge callbacks"
            );
            assert_eq!(sat.cached_description_bytes(), 0);
            assert_eq!(sat.query_budget.ledger().unwrap().cache_live(), 0);
            assert_sample_parity(&sat);
        }

        // Subcase D: An owned `sparkles_budget::ParentHandle` attached via
        // `set_query_cache_parent` backs closure and ReverseIndex with real `MemoryLease`s:
        // refuses cleanly with zero leaked bytes when tight, shrinks scratch on commit, and
        // releases 100% of leased bytes on clear, detach, or drop.
        {
            let pool = CappedPool::new(usize::MAX);
            let mut sat = Saturation::new();
            sat.set_query_cache_parent(Some(pool.parent()));
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            assert_eq!(pool.live(), 0);

            // Allow closure, refuse ReverseIndex (cap 1 byte below retained ReverseIndex).
            pool.set_limit(closure_bytes.saturating_add(rev_retained.saturating_sub(1)));
            let _ = sat.describe(&c("C40")).unwrap();
            assert_eq!(closure_state(&sat), ReverseState::Built);
            assert_eq!(pool.live(), sat.query_cache.closure_bytes());
            let _ = sat.describe(&c("C20")).unwrap();
            assert_eq!(reverse_state(&sat), ReverseState::Refused);
            assert_eq!(sat.query_cache.reverse_bytes(), 0);
            assert_eq!(
                pool.live(),
                sat.query_cache.closure_bytes(),
                "refused ReverseIndex must release 100% of its construction lease bytes while keeping closure lease"
            );
            assert_sample_parity(&sat);

            // Clear cache: 100% of closure lease bytes return to pool.
            sat.clear_query_cache();
            assert_eq!(pool.live(), 0);

            // Raise pool limit and rebuild both closure and ReverseIndex.
            pool.set_limit(usize::MAX);
            let _ = sat.describe(&c("C40")).unwrap();
            let _ = sat.describe(&c("C20")).unwrap();
            assert_eq!(closure_state(&sat), ReverseState::Built);
            assert_eq!(reverse_state(&sat), ReverseState::Built);
            assert_eq!(
                pool.live(),
                sat.cached_description_bytes(),
                "committed leases must shrink to exact retained cache bytes"
            );
            assert!(pool.peak() >= pool.live());
            assert!(pool.release_calls() > 0);
            assert_sample_parity(&sat);

            // Detaching parent releases all leases and restores unpooled policy.
            sat.set_query_cache_parent(None);
            assert_eq!(pool.live(), 0);

            // Re-attaching parent and dropping `sat` releases 100% of leases via Drop.
            sat.set_query_cache_parent(Some(pool.parent()));
            let _ = sat.describe(&c("C40")).unwrap();
            let _ = sat.describe(&c("C20")).unwrap();
            assert_eq!(pool.live(), sat.cached_description_bytes());
            assert!(pool.live() > 0);
            drop(sat);
            assert_eq!(
                pool.live(),
                0,
                "dropping Saturation must release 100% of cached MemoryLease bytes"
            );
        }
    }

    #[test]
    fn concurrent_describe_calls_are_race_and_deadlock_free() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let mut axioms = Vec::new();
        for i in 0..24usize {
            axioms.push(Axiom::sub_class_of(
                c(&format!("N{i:02}")),
                c(&format!("N{:02}", i + 1)),
            ));
            if i % 3 == 0 {
                axioms.push(Axiom::equivalent_classes([
                    c(&format!("N{i:02}")).into(),
                    c(&format!("Eq{i:02}")).into(),
                ]));
            }
            axioms.push(Axiom::new(AxiomKind::ClassAssertion(
                c(&format!("N{i:02}")).into(),
                Individual::Named(ind(&format!("u{i:02}"))),
            )));
        }
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&kinds, None, &Limits::default()).unwrap();

        let targets: Vec<Class> = sat
            .interner
            .met_classes()
            .filter_map(|e| sat.class_of(e))
            .chain([Class::thing(), Class::nothing()])
            .collect();
        let expected: Vec<Option<Description>> = targets
            .iter()
            .map(|cls| describe_naive_oracle(&sat, cls))
            .collect();

        std::thread::scope(|s| {
            for t in 0..4usize {
                let sat = &sat;
                let targets = &targets;
                let expected = &expected;
                s.spawn(move || {
                    for round in 0..3 {
                        for idx in 0..targets.len() {
                            let i = (idx + t * 7 + round) % targets.len();
                            assert_eq!(sat.describe(&targets[i]), expected[i]);
                        }
                    }
                });
            }
        });
        assert_eq!(reverse_state(&sat), ReverseState::Built);
    }

    #[test]
    fn reverse_index_construction_peak_matches_admitted_peak_for_large_aliases_and_growing_worlds()
    {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));

        // 1. Large canonical alias table (2048 uninterned aliases): `sort_unstable_by`
        // must avoid stable-sort scratch heap allocation while `raw_pairs` and `alias_names`
        // are live, keeping actual allocator peak within the admitted peak.
        {
            let axioms = [
                Axiom::sub_class_of(c("Sub"), c("Super")),
                Axiom::new(AxiomKind::ClassAssertion(
                    c("Sub").into(),
                    Individual::Named(ind("rep")),
                )),
            ];
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            let mut sat = Saturation::new();
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            let reps = vec![ind("rep")];
            let mut map = FxHashMap::default();
            for k in 0..2048usize {
                map.insert(ind(&format!("alias_peak_{k:04}")), 0);
            }
            sat.interner.canon = Some(Arc::new(super::super::index::CanonMap::new_from_parts(
                reps, map, None, 0, 0,
            )));
            let _ = sat.query_closure();
            let closure_bytes = sat.query_cache.closure_bytes();

            let (rev_opt, sample) = measure_allocations(|| sat.build_reverse_index());
            let rev = rev_opt.expect("unbounded alias build must succeed");
            let admitted_peak = sat.query_cache.admitted_peak.load(Ordering::Acquire);
            assert!(
                admitted_peak >= sample.peak,
                "large-alias ReverseIndex admitted_peak ({admitted_peak}) undercounted measured construction peak ({})",
                sample.peak
            );
            assert!(
                rev.get().retained_bytes >= sample.live,
                "large-alias ReverseIndex retained_bytes ({}) undercounted measured live ({})",
                rev.get().retained_bytes,
                sample.live
            );
            drop(rev);

            // Under a tight cap half of the required peak, construction must refuse without
            // ever allocating above the cap.
            let tight_budget_extra = sample.peak / 2;
            sat.clear_query_cache();
            let _ = sat.query_closure();
            if let QueryBudget::Active {
                base_memory,
                max_memory,
                ..
            } = &mut sat.query_budget
            {
                *max_memory = Some(
                    base_memory
                        .saturating_add(closure_bytes)
                        .saturating_add(tight_budget_extra),
                );
            }
            let (refused_opt, refused_sample) = measure_allocations(|| sat.build_reverse_index());
            assert!(
                refused_opt.is_none(),
                "tight cap ({tight_budget_extra} B) must refuse large-alias build"
            );
            assert!(
                refused_sample.peak <= tight_budget_extra,
                "refused large-alias build peak ({}) exceeded tight cap ({tight_budget_extra})",
                refused_sample.peak
            );
            assert_eq!(refused_sample.live, 0);
        }

        // 2. Successively larger world rows (8 -> 64 -> 512 -> 1024): dropping the empty old
        // `world_scratch` before reserving the larger replacement must prevent moving-realloc
        // overlap from pushing measured peak above admitted peak.
        {
            let mut axioms = Vec::new();
            for i in 0..1030usize {
                axioms.push(Axiom::new(AxiomKind::Declaration(Entity::Class(c(
                    &format!("W{i:04}"),
                )))));
            }
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            let mut sat = Saturation::new();
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            let all_ex: Vec<Ex> = (0..1030usize)
                .map(|i| sat.interner.class_ex(&c(&format!("W{i:04}"))).unwrap())
                .collect();
            for (slot, row_len) in [(0usize, 8usize), (1, 64), (2, 512), (3, 1024)] {
                let mut row = Vec::with_capacity(row_len + 1);
                row.push(TOP);
                row.extend_from_slice(&all_ex[4..4 + row_len]);
                sat.worlds.insert(all_ex[slot], (false, row));
            }
            let _ = sat.query_closure();
            let (rev_opt, sample) = measure_allocations(|| sat.build_reverse_index());
            let rev = rev_opt.expect("growing-worlds build must succeed");
            let admitted_peak = sat.query_cache.admitted_peak.load(Ordering::Acquire);
            assert!(
                admitted_peak >= sample.peak,
                "growing-worlds ReverseIndex admitted_peak ({admitted_peak}) undercounted measured peak ({})",
                sample.peak
            );
            assert!(
                rev.get().retained_bytes >= sample.live,
                "growing-worlds ReverseIndex retained_bytes ({}) undercounted measured live ({})",
                rev.get().retained_bytes,
                sample.live
            );
        }

        // 3. Reduced run with top-equivalent visible + reduction-prefix classes: inspecting
        // IRIs by reference avoids unmetered `String` clones during `is_visible_top`.
        {
            let axioms = [
                Axiom::sub_class_of(Class::thing(), c("VisTop")),
                Axiom::sub_class_of(
                    Class::thing(),
                    Class::new(format!("{}HiddenTop", dl_reduce::PREFIX)),
                ),
            ];
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            let mut sat = Saturation::new();
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            sat.reduced = true;
            let _ = sat.query_closure();
            let (rev_opt, sample) = measure_allocations(|| sat.build_reverse_index());
            let rev = rev_opt.expect("reduced top build must succeed");
            let admitted_peak = sat.query_cache.admitted_peak.load(Ordering::Acquire);
            assert!(
                admitted_peak >= sample.peak,
                "reduced-top ReverseIndex admitted_peak ({admitted_peak}) undercounted measured peak ({})",
                sample.peak
            );
            drop(rev);
        }
    }

    #[test]
    fn shrunk_grant_with_live_callback_and_deferred_coverage_coordinate_budget() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let r = ObjectProperty::new("http://ex.org/r");

        // Part A: Real capped `MemoryDomain` pool backing both a shrunk phase `MemoryLease`
        // (`Limits::charge`) and an owned cache `ParentHandle` (`set_query_cache_parent`).
        // Shrinking the phase lease back to `out.stats.memory` never lets caches borrow
        // stale saturation peak credit, and releasing caches returns 100% of lease bytes.
        {
            let mut axioms = Vec::new();
            for i in 0..30usize {
                axioms.push(Axiom::sub_class_of(
                    c(&format!("S{i:02}")),
                    c(&format!("S{:02}", i + 1)),
                ));
                axioms.push(Axiom::new(AxiomKind::ClassAssertion(
                    c(&format!("S{i:02}")).into(),
                    Individual::Named(ind(&format!("s{i:02}"))),
                )));
            }
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

            let pool = CappedPool::new(usize::MAX);
            let (phase_lease, charge_cb) = pool.phase_grant();
            let limits = Limits {
                threads: 1,
                charge: Some(charge_cb),
                ..Limits::default()
            };
            let mut sat = Saturation::new();
            sat.set_query_cache_parent(Some(pool.parent()));
            let out = sat.saturate(&kinds, None, &limits).unwrap();
            let peak_after_sat = pool.live();
            assert!(peak_after_sat > out.stats.memory);

            // Shrink phase lease down to retained saturation bytes and tighten pool cap to
            // allow only 16 bytes more (well below `peak_after_sat` and too small for cache).
            {
                let mut l = phase_lease.lock();
                let excess = l.bytes().saturating_sub(out.stats.memory as u64);
                l.shrink(excess).unwrap();
            }
            assert_eq!(pool.live(), out.stats.memory);
            pool.set_limit(out.stats.memory + 16);
            let calls_before = pool.reserve_calls();

            let _ = sat.describe(&c("S30")).unwrap();
            let _ = sat.describe(&c("S15")).unwrap();
            assert!(
                pool.reserve_calls() > calls_before,
                "owned cache parent must consult the capped pool rather than reusing stale saturation peak credit"
            );
            assert_eq!(closure_state(&sat), ReverseState::Refused);
            assert_eq!(reverse_state(&sat), ReverseState::Refused);
            assert_eq!(sat.cached_description_bytes(), 0);
            assert_eq!(pool.live(), out.stats.memory);
            assert_eq!(
                sat.describe(&c("S15")),
                describe_naive_oracle(&sat, &c("S15"))
            );

            // Raise the capped pool limit enough for closure + ReverseIndex and rebuild.
            sat.clear_query_cache();
            pool.set_limit(out.stats.memory + 256 * 1024);
            let _ = sat.describe(&c("S30")).unwrap();
            let _ = sat.describe(&c("S15")).unwrap();
            assert_eq!(closure_state(&sat), ReverseState::Built);
            assert_eq!(reverse_state(&sat), ReverseState::Built);
            assert_eq!(
                pool.live(),
                out.stats.memory + sat.cached_description_bytes(),
                "built caches must hold exact leased bytes beside the shrunk phase lease"
            );

            drop(sat);
            assert_eq!(pool.live(), out.stats.memory);
            drop(limits);
            drop(phase_lease);
            assert_eq!(pool.live(), 0);
        }

        // Part B: Combined phase + cache accounting under a real capped pool AND hard
        // `max_memory`:
        // 1. Under a real capped pool where `paid_memory` already covers deferred `cover`
        //    and `leave_out_unmapped` phase peaks, live cached `MemoryLease`s must NOT be
        //    double-debited against the pool grant.
        // 2. Hard `max_memory` still enforces simultaneous `phase + cache_live <= max_memory`
        //    until `sat` drops and releases both `cache_live` and its `MemoryLease`.
        {
            let mut axioms = Vec::new();
            for i in 0..40usize {
                axioms.push(Axiom::sub_class_of(
                    c(&format!("D{i:02}")),
                    c(&format!("D{:02}", i + 1)),
                ));
                axioms.push(Axiom::new(AxiomKind::ClassAssertion(
                    c(&format!("D{i:02}")).into(),
                    Individual::Named(ind(&format!("d{i:02}"))),
                )));
            }
            // Non-EL axiom excluded under `el_only: true` so deferred `cover` performs real work.
            axioms.push(Axiom::sub_class_of(
                c("D00"),
                ClassExpression::all(r, c("D40")),
            ));
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

            // Measure baseline deferred coverage peak and ReverseIndex retained bytes.
            let mut probe_sat = Saturation::new();
            let mut probe_admitted = probe_sat
                .classify_admitted(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let base_mem = probe_admitted.classification().stats.memory;
            let excluded = probe_sat.excluded().to_vec();
            assert!(!excluded.is_empty());
            probe_admitted.cover(&kinds, &excluded, None).unwrap();
            let cov_peak = probe_admitted.classification().stats.coverage_memory;
            assert!(cov_peak > 0);
            let _ = probe_sat.describe(&c("D40")).unwrap();
            let _ = probe_sat.describe(&c("D20")).unwrap();
            assert_eq!(reverse_state(&probe_sat), ReverseState::Built);
            let cache_bytes = probe_sat.cached_description_bytes();
            assert!(cache_bytes > 0);

            // 1. Real capped pool: zero double-debit across `classify_admitted`, live
            //    `describe` caches, deferred `cover`, and `leave_out_unmapped`.
            {
                // Measure exact phase-only pool peak without any query cache.
                let phase_only_pool = CappedPool::new(usize::MAX);
                let (phase_only_lease, phase_only_cb) = phase_only_pool.phase_grant();
                let mut phase_only_sat = Saturation::new();
                let mut phase_only_adm = phase_only_sat
                    .classify_admitted(
                        &kinds,
                        None,
                        &Limits {
                            threads: 1,
                            el_only: true,
                            cover_later: true,
                            charge: Some(phase_only_cb),
                            ..Limits::default()
                        },
                    )
                    .unwrap();
                phase_only_adm.cover(&kinds, &excluded, None).unwrap();
                phase_only_adm
                    .leave_out_unmapped(crate::classify::Unmapped {
                        count: 1,
                        triples: Vec::new(),
                        truncated: false,
                    })
                    .unwrap();
                let phase_only_peak = phase_only_lease.lock().bytes() as usize;
                assert!(phase_only_peak >= base_mem.saturating_add(cov_peak));
                drop(phase_only_sat);
                drop(phase_only_adm);
                drop(phase_only_lease);
                assert_eq!(phase_only_pool.live(), 0);

                let pool = CappedPool::new(usize::MAX);
                let (phase_lease, charge_cb) = pool.phase_grant();
                let mut sat = Saturation::new();
                sat.set_query_cache_parent(Some(pool.parent()));
                let mut admitted = sat
                    .classify_admitted(
                        &kinds,
                        None,
                        &Limits {
                            threads: 1,
                            el_only: true,
                            cover_later: true,
                            charge: Some(charge_cb),
                            ..Limits::default()
                        },
                    )
                    .unwrap();
                let sat_paid = phase_lease.lock().bytes() as usize;
                let _ = sat.describe(&c("D40")).unwrap();
                let _ = sat.describe(&c("D20")).unwrap();
                assert_eq!(reverse_state(&sat), ReverseState::Built);
                let live_cache = sat.cached_description_bytes();
                assert_eq!(pool.live(), sat_paid + live_cache);

                // Cap the pool at `phase_only_peak + live_cache` (EXACTLY 1x `live_cache`,
                // zero headroom for double-debiting the cached `MemoryLease`s):
                // genuine phase growth above `sat_paid` is billed once, while `live_cache`
                // is NOT double-debited against the pool grant.
                let exact_cap = phase_only_peak.saturating_add(live_cache);
                pool.set_limit(exact_cap);
                admitted.cover(&kinds, &excluded, None).expect(
                    "deferred cover must not double-debit live cache leases against the pool",
                );
                admitted
                    .leave_out_unmapped(crate::classify::Unmapped {
                        count: 1,
                        triples: Vec::new(),
                        truncated: false,
                    })
                    .expect(
                        "leave_out_unmapped must not double-debit live cache leases against the pool",
                    );
                assert_eq!(
                    phase_lease.lock().bytes() as usize,
                    phase_only_peak,
                    "phase lease must match phase-only peak with zero cache double-debit"
                );
                assert_eq!(
                    pool.live(),
                    exact_cap,
                    "pool live must equal phase peak + 1x live cache"
                );

                // Dropping `sat` releases 100% of cache leases; dropping `admitted` +
                // `phase_lease` releases the phase lease back to 0.
                drop(sat);
                assert_eq!(pool.live(), phase_only_peak);
                drop(admitted);
                drop(phase_lease);
                assert_eq!(pool.live(), 0);
            }

            // 2. Hard `max_memory` coordination (also backed by a real pool):
            // Pick a cap that accommodates EITHER cache OR deferred coverage alone, but NOT
            // both live simultaneously (`base + cache + cov_peak`).
            {
                let combined = base_mem
                    .saturating_add(cache_bytes)
                    .saturating_add(cov_peak);
                let cap = combined.saturating_sub(cache_bytes.min(cov_peak) / 2 + 1);
                assert!(cap >= base_mem.saturating_add(cache_bytes));
                assert!(cap >= base_mem.saturating_add(cov_peak));

                let pool = CappedPool::new(usize::MAX);
                let (phase_lease, charge_cb) = pool.phase_grant();
                let mut sat = Saturation::new();
                sat.set_query_cache_parent(Some(pool.parent()));
                let mut admitted = sat
                    .classify_admitted(
                        &kinds,
                        None,
                        &Limits {
                            threads: 1,
                            el_only: true,
                            cover_later: true,
                            max_memory: Some(
                                cap.max(probe_admitted.classification().stats.peak_memory),
                            ),
                            charge: Some(charge_cb),
                            ..Limits::default()
                        },
                    )
                    .unwrap();
                admitted.limits.max_memory = Some(cap);
                if let QueryBudget::Active { max_memory, .. } = &mut sat.query_budget {
                    *max_memory = Some(cap);
                }
                let _ = sat.describe(&c("D40")).unwrap();
                let _ = sat.describe(&c("D20")).unwrap();
                assert_eq!(reverse_state(&sat), ReverseState::Built);
                let cache_live = sat.cached_description_bytes();

                // With the reverse index live, deferred `cover` must see `cache_live` and
                // refuse rather than exceeding `max_memory`.
                let cov_err = admitted.cover(&kinds, &excluded, None);
                assert!(
                    matches!(cov_err, Err(Error::Memory { .. })),
                    "deferred cover must account for live ReverseIndex bytes and refuse above cap ({cap}), got {cov_err:?}"
                );

                // Dropping `sat` frees both `cache_live` in the shared ledger and its
                // `MemoryLease` in the pool so deferred `cover` succeeds within `cap`.
                let pool_before_drop = pool.live();
                drop(sat);
                assert_eq!(pool.live(), pool_before_drop - cache_live);
                assert_eq!(pool.live(), phase_lease.lock().bytes() as usize);
                admitted
                    .cover(&kinds, &excluded, None)
                    .expect("deferred cover must succeed once live query cache is dropped");
                drop(admitted);
                drop(phase_lease);
                assert_eq!(pool.live(), 0);
            }
        }
    }

    #[test]
    fn outer_run_entry_clears_query_cache_and_retires_budget_before_preparation() {
        let axioms = [
            Axiom::sub_class_of(c("A"), c("B")),
            Axiom::sub_class_of(c("B"), c("C")),
            Axiom::new(AxiomKind::ClassAssertion(
                c("A").into(),
                Individual::Anonymous(AnonymousIndividual::new("a1")),
            )),
            Axiom::new(AxiomKind::ClassAssertion(
                c("A").into(),
                Individual::Anonymous(AnonymousIndividual::new("a2")),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.saturate(
            &kinds,
            None,
            &Limits {
                threads: 1,
                ..Limits::default()
            },
        )
        .unwrap();

        // Populate ReverseIndex.
        let _ = sat.describe(&c("C")).unwrap();
        let _ = sat.describe(&c("B")).unwrap();
        assert_eq!(reverse_state(&sat), ReverseState::Built);
        assert!(sat.cached_description_bytes() > 0);
        let ledger = sat.query_budget.ledger().expect("active ledger");
        assert!(ledger.cache_live() > 0);

        // Cancel during `interchangeable` (the very first poll in outer `run_with` preparation):
        // the old query cache must ALREADY be cleared and its ledger cache_live zeroed before
        // `interchangeable` runs its first poll!
        let saw_zero_cache_live = Arc::new(AtomicBool::new(false));
        let seen = saw_zero_cache_live.clone();
        let ledger_check = ledger.clone();
        let res = sat.saturate(
            &kinds,
            None,
            &Limits {
                threads: 1,
                cancelled: Some(Arc::new(move || {
                    seen.store(ledger_check.cache_live() == 0, Ordering::Release);
                    true
                })),
                ..Limits::default()
            },
        );
        assert!(matches!(res, Err(Error::Cancelled)));
        assert!(
            saw_zero_cache_live.load(Ordering::Acquire),
            "old query cache must be cleared before outer preparation polls"
        );
        assert_eq!(sat.cached_description_bytes(), 0);
        assert!(!sat.query_budget.is_enabled());
    }

    #[test]
    fn late_poll_error_disables_reverse_index_until_next_success() {
        let axioms = [
            Axiom::sub_class_of(c("A"), c("B")),
            Axiom::sub_class_of(c("B"), c("C")),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

        // Measure the exact number of `cancelled` polls in a single-threaded `saturate` run.
        let poll_count = Arc::new(AtomicUsize::new(0));
        let pc = poll_count.clone();
        let mut probe = Saturation::new();
        probe
            .saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    cancelled: Some(Arc::new(move || {
                        pc.fetch_add(1, Ordering::Relaxed);
                        false
                    })),
                    ..Limits::default()
                },
            )
            .unwrap();
        let total_polls = poll_count.load(Ordering::Relaxed);
        assert!(total_polls >= 2);

        // Cancel on the exact final poll (after `self.dirty = false` has already published
        // the complete saturated state).
        let seen_polls = Arc::new(AtomicUsize::new(0));
        let sp = seen_polls.clone();
        let mut sat = Saturation::new();
        let err = sat.saturate(
            &kinds,
            None,
            &Limits {
                threads: 1,
                cancelled: Some(Arc::new(move || {
                    sp.fetch_add(1, Ordering::Relaxed) + 1 == total_polls
                })),
                ..Limits::default()
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert!(
            !sat.dirty,
            "final-poll cancellation leaves the completed saturation clean"
        );
        assert!(
            !sat.query_budget.is_enabled(),
            "errored run must install QueryBudget::Disabled, not an unbounded budget"
        );

        // Descriptions remain available via the unindexed scan, and repeated calls must NOT
        // silently build an unbounded ReverseIndex.
        assert_eq!(sat.describe(&c("C")), describe_naive_oracle(&sat, &c("C")));
        assert_eq!(sat.describe(&c("B")), describe_naive_oracle(&sat, &c("B")));
        assert_eq!(reverse_state(&sat), ReverseState::Refused);
        assert_eq!(sat.query_cache.reverse_bytes(), 0);
        assert_full_parity(&sat, &[c("Missing")], false);

        // A subsequent successful run restores QueryBudget::Active and reverse-index eligibility.
        sat.saturate(
            &kinds,
            None,
            &Limits {
                threads: 1,
                ..Limits::default()
            },
        )
        .unwrap();
        assert!(sat.query_budget.is_enabled());
        assert_full_parity(&sat, &[c("Missing")], true);
    }

    #[test]
    fn reentrant_charge_callback_describe_does_not_deadlock() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let axioms = [
            Axiom::sub_class_of(c("Leaf"), c("Mid")),
            Axiom::sub_class_of(c("Mid"), c("Root")),
            Axiom::new(AxiomKind::ClassAssertion(
                c("Leaf").into(),
                Individual::Named(ind("x")),
            )),
        ];
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

        // 1. Same-thread reentrant `describe` AND cross-thread synchronous `describe` from
        // inside a `ParentHandle` reserve callback during BOTH `QueryClosure` and
        // `ReverseIndex` construction must never deadlock and must release all leases on drop.
        {
            let domain = sparkles_budget::MemoryDomain::new();
            let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let sat_slot: Arc<OnceLock<std::sync::Weak<Saturation>>> = Arc::new(OnceLock::new());
            let closure_checked = Arc::new(AtomicBool::new(false));
            let rev_checked = Arc::new(AtomicBool::new(false));
            let l_res = live.clone();
            let slot_cb = sat_slot.clone();
            let cc_cb = closure_checked.clone();
            let rc_cb = rev_checked.clone();
            let l_rel = live.clone();
            let parent = domain.parent(
                move |bytes| {
                    l_res.fetch_add(bytes, Ordering::AcqRel);
                    if let Some(sat) = slot_cb.get().and_then(std::sync::Weak::upgrade) {
                        if closure_state(&sat) == ReverseState::Building
                            && !cc_cb.swap(true, Ordering::AcqRel)
                        {
                            let d_root = sat.describe(&c("Root")).expect("reentrant closure");
                            assert_eq!(d_root.subclasses, vec![c("Leaf"), c("Mid")]);
                            let sat_bg = sat.clone();
                            let d_mid = std::thread::spawn(move || {
                                sat_bg.describe(&c("Mid")).expect("cross-thread closure")
                            })
                            .join()
                            .expect("cross-thread join");
                            assert_eq!(d_mid.subclasses, vec![c("Leaf")]);
                        } else if reverse_state(&sat) == ReverseState::Building
                            && !rc_cb.swap(true, Ordering::AcqRel)
                        {
                            let d_root = sat.describe(&c("Root")).expect("reentrant reverse");
                            assert_eq!(d_root.subclasses, vec![c("Leaf"), c("Mid")]);
                            assert_eq!(d_root.instances, vec![ind("x")]);
                            let sat_bg = sat.clone();
                            let d_mid = std::thread::spawn(move || {
                                sat_bg.describe(&c("Mid")).expect("cross-thread reverse")
                            })
                            .join()
                            .expect("cross-thread join");
                            assert_eq!(d_mid.subclasses, vec![c("Leaf")]);
                        }
                    }
                    Ok(())
                },
                move |bytes| {
                    let prev = l_rel.fetch_sub(bytes, Ordering::AcqRel);
                    assert!(
                        prev >= bytes,
                        "pool underflow releasing {bytes} from {prev}"
                    );
                },
            );
            let mut sat = Saturation::new();
            sat.set_query_cache_parent(Some(parent));
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            let sat = Arc::new(sat);
            let _ = sat_slot.set(Arc::downgrade(&sat));

            let _ = sat.describe(&c("Root")).unwrap();
            assert!(
                closure_checked.load(Ordering::Acquire),
                "reentrant closure reserve callback must have executed"
            );
            assert_eq!(closure_state(&sat), ReverseState::Built);
            assert_eq!(reverse_state(&sat), ReverseState::Unbuilt);
            let d_mid = sat.describe(&c("Mid")).unwrap();
            assert!(
                rev_checked.load(Ordering::Acquire),
                "reentrant reverse-index reserve callback must have executed"
            );
            assert_eq!(reverse_state(&sat), ReverseState::Built);
            assert_eq!(Some(d_mid), describe_naive_oracle(&sat, &c("Mid")));
            assert_full_parity(&sat, &[c("Missing")], true);
            assert_eq!(
                live.load(Ordering::Acquire) as usize,
                sat.cached_description_bytes()
            );
            drop(sat);
            assert_eq!(
                live.load(Ordering::Acquire),
                0,
                "dropping Saturation must release 100% of reentrant-tested leases"
            );
        }

        // 2. A panicking parent reserve callback during ReverseIndex construction must not
        // leave `rev_state` stuck in `CACHE_BUILDING`, must zero `ledger.rev_live` while
        // preserving `ledger.closure_live`, and must release all ReverseIndex lease bytes.
        {
            let domain = sparkles_budget::MemoryDomain::new();
            let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let armed = Arc::new(AtomicBool::new(false));
            let l_res = live.clone();
            let armed_cb = armed.clone();
            let l_rel = live.clone();
            let parent = domain.parent(
                move |bytes| {
                    if armed_cb.load(Ordering::Acquire) {
                        panic!("simulated reverse reserve panic");
                    }
                    l_res.fetch_add(bytes, Ordering::AcqRel);
                    Ok(())
                },
                move |bytes| {
                    let prev = l_rel.fetch_sub(bytes, Ordering::AcqRel);
                    assert!(
                        prev >= bytes,
                        "pool underflow releasing {bytes} from {prev}"
                    );
                },
            );
            let mut sat = Saturation::new();
            sat.set_query_cache_parent(Some(parent));
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            let ledger = sat.query_budget.ledger().expect("active ledger");
            let _ = sat.describe(&c("Root")).unwrap();
            let closure_bytes = sat.query_cache.closure_bytes();
            assert!(closure_bytes > 0);
            assert_eq!(live.load(Ordering::Acquire) as usize, closure_bytes);

            armed.store(true, Ordering::Release);
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = sat.describe(&c("Mid"));
            }));
            assert!(res.is_err());
            assert_eq!(closure_state(&sat), ReverseState::Built);
            assert_eq!(reverse_state(&sat), ReverseState::Refused);
            assert_eq!(ledger.closure_live(), closure_bytes);
            assert_eq!(ledger.rev_live(), 0);
            assert_eq!(sat.query_cache.reverse_bytes(), 0);
            assert_eq!(
                live.load(Ordering::Acquire) as usize,
                closure_bytes,
                "unwound ReverseIndex must release all its lease bytes while keeping closure lease"
            );
            assert_eq!(
                sat.describe(&c("Mid")),
                describe_naive_oracle(&sat, &c("Mid"))
            );
            drop(sat);
            assert_eq!(live.load(Ordering::Acquire), 0);
        }

        // 3. A panicking parent reserve callback during QueryClosure admission must not
        // leave `closure_state` stuck in `CACHE_BUILDING` or leak `ledger.closure_live`.
        {
            let domain = sparkles_budget::MemoryDomain::new();
            let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let l_rel = live.clone();
            let parent = domain.parent(
                move |_bytes| panic!("simulated closure reserve panic"),
                move |bytes| {
                    l_rel.fetch_sub(bytes, Ordering::AcqRel);
                },
            );
            let mut sat = Saturation::new();
            sat.set_query_cache_parent(Some(parent));
            sat.saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
            let ledger = sat.query_budget.ledger().expect("active ledger");
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = sat.describe(&c("Root"));
            }));
            assert!(res.is_err());
            assert_eq!(closure_state(&sat), ReverseState::Refused);
            assert_eq!(ledger.closure_live(), 0);
            assert_eq!(live.load(Ordering::Acquire), 0);
            assert_eq!(
                sat.describe(&c("Root")),
                describe_naive_oracle(&sat, &c("Root"))
            );
            assert!(sat.realization().is_some());
        }
    }

    #[test]
    fn deferred_coverage_retains_reservation_on_refusal_and_until_incoming_drops() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let r = ObjectProperty::new("http://ex.org/r");
        let mut axioms = Vec::new();
        for i in 0..24usize {
            axioms.push(Axiom::sub_class_of(
                c(&format!("F{i:02}")),
                c(&format!("F{:02}", i + 1)),
            ));
            axioms.push(Axiom::new(AxiomKind::ClassAssertion(
                c(&format!("F{i:02}")).into(),
                Individual::Named(ind(&format!("f{i:02}"))),
            )));
        }
        // Excluded non-EL disjunction (`X0 ⊑ U1 ⊔ U2` with `U1, U2 ⊑ Y`, where `X0` is
        // not below `Y` in the EL core) makes deferred `cover` return non-empty
        // `c.incomplete`, exercising `admit_and_merge_incomplete`.
        axioms.push(Axiom::new(AxiomKind::Declaration(Entity::Class(c("X0")))));
        axioms.push(Axiom::sub_class_of(c("U1"), c("Y")));
        axioms.push(Axiom::sub_class_of(c("U2"), c("Y")));
        axioms.push(Axiom::sub_class_of(
            c("X0"),
            ClassExpression::ObjectUnionOf([c("U1").into(), c("U2").into()].into()),
        ));
        axioms.push(Axiom::sub_class_of(
            c("F00"),
            ClassExpression::all(r, c("F24")),
        ));
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

        // 1. Mid-pass coverage charge refusal restores the prior successful reservation
        //    (not baseline 0) while pass scratch unwinds, and settles cleanly after unwind.
        {
            let mut sat = Saturation::new();
            let mut admitted = sat
                .classify_admitted(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let ledger = sat.query_budget.ledger().expect("active ledger");
            let excluded = sat.excluded().to_vec();
            assert!(!excluded.is_empty());

            // Pre-populate incomplete classes via a first successful `cover` pass so the
            // pre-pass baseline `admitted_extra` is non-zero (`prev_extra > 0`) while
            // keeping `consistency == Consistent` for the second pass.
            admitted.cover(&kinds, &excluded, None).unwrap();
            let pre_pass_extra = ledger.admitted_extra();
            assert!(pre_pass_extra > 0);

            // Reset `paid_memory` to current `stats.memory` and install a `charge` callback
            // that approves the first positive growth step inside `cover` and refuses the
            // second, verifying `admitted_extra` rises on step 1, rises further on step 2,
            // and settles back to `pre_pass_extra` only after unwind.
            admitted.admission.paid_memory = admitted.classification().stats.memory;
            let seen_extras = Arc::new(parking_lot::Mutex::new(Vec::<usize>::new()));
            let se_cb = seen_extras.clone();
            let ledger_cb = ledger.clone();
            admitted.limits.charge = Some(Arc::new(move |_bytes| {
                let mut log = se_cb.lock();
                log.push(ledger_cb.admitted_extra());
                log.len() <= 1
            }));
            let err = admitted.cover(&kinds, &excluded, None);
            assert!(matches!(err, Err(Error::Memory { .. })));
            let log = seen_extras.lock();
            assert!(
                log.len() >= 2,
                "expected at least 2 coverage growth charges, got {}",
                log.len()
            );
            assert!(
                log[0] > pre_pass_extra && log[1] > log[0],
                "coverage charges must monotonically advance admitted_extra: pre={pre_pass_extra}, log={log:?}"
            );
            drop(log);
            assert_eq!(
                ledger.admitted_extra(),
                pre_pass_extra,
                "after mid-pass refusal unwinds, admitted_extra must settle back to pre-pass baseline"
            );
        }

        // 2. Across `cover_with_admission` -> `admit_and_merge_incomplete`: pre-populate
        //    `incomplete` at exact capacity (`len == cap == 2000`) so merging 1 new class
        //    from `coverage_refs` incurs a ~48 KB `moved_buffer` (> `cov_peak` on a small
        //    ontology). Setting `paid_memory = held + cov_peak` makes `coverage_refs` fire
        //    ZERO charges, so `limits.charge` fires SPECIFICALLY at merge entry inside
        //    `admit_and_merge_incomplete` -> `admit_beside`, letting us observe
        //    `incoming_bytes + moved_buffer` reserved at merge entry and released after
        //    `incoming` drops on both success and merge-refusal paths.
        {
            let mut small_axioms = vec![
                Axiom::new(AxiomKind::Declaration(Entity::Class(c("X0")))),
                Axiom::sub_class_of(c("U1"), c("Y")),
                Axiom::sub_class_of(c("U2"), c("Y")),
                Axiom::sub_class_of(
                    c("X0"),
                    ClassExpression::ObjectUnionOf([c("U1").into(), c("U2").into()].into()),
                ),
            ];
            for i in 0..4usize {
                small_axioms.push(Axiom::sub_class_of(
                    c(&format!("M{i:02}")),
                    c(&format!("M{:02}", i + 1)),
                ));
            }
            let small_kinds: Vec<&AxiomKind> = small_axioms.iter().map(|a| &a.kind).collect();

            let seed_incomplete =
                |admitted: &mut crate::classify::AdmittedClassification| -> usize {
                    let mut pre: Vec<Class> =
                        (0..2000usize).map(|i| c(&format!("Pre{i:04}"))).collect();
                    pre.sort_unstable();
                    pre.shrink_to_fit();
                    assert_eq!(pre.len(), pre.capacity());
                    let pre_bytes = crate::classify::Classification::incomplete_vec_bytes(&pre);
                    admitted.classification.incomplete = pre;
                    admitted.admission.incomplete_memory = pre_bytes;
                    admitted.classification.stats.memory = admitted
                        .admission
                        .initial_base_memory
                        .saturating_add(pre_bytes);
                    admitted
                        .admission
                        .query_ledger
                        .set_admitted_extra(pre_bytes);
                    pre_bytes
                };

            // Probe exact `cov_peak` and `added_incomplete_mem` on this fixture.
            let mut probe = Saturation::new();
            let mut probe_adm = probe
                .classify_admitted(
                    &small_kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let small_excluded = probe.excluded().to_vec();
            assert!(!small_excluded.is_empty());
            let pre_bytes = seed_incomplete(&mut probe_adm);
            let held_before = probe_adm.classification().stats.memory;
            probe_adm
                .cover(&small_kinds, &small_excluded, None)
                .unwrap();
            assert_eq!(probe_adm.classification().incomplete.len(), 2001);
            let cov_peak = probe_adm.classification().stats.coverage_memory;
            let added_incomplete_mem = probe_adm.classification().stats.memory - held_before;
            let moved_est = 2000usize * size_of::<Class>() - c("X0").as_str().len();
            assert!(
                added_incomplete_mem + moved_est > cov_peak,
                "fixture requires merge peak delta ({}) > cov_peak ({cov_peak}) so charge fires solely at merge entry",
                added_incomplete_mem + moved_est
            );

            // 2a. Merge-entry observation on success: charge fires exactly once at
            //     `admit_and_merge_incomplete` with `admitted_extra > pre_bytes + added + moved_est`
            //     (including `incoming_bytes`), then drops to `pre_bytes + added_incomplete_mem`
            //     after `incoming` frees.
            let mut sat = Saturation::new();
            let mut admitted = sat
                .classify_admitted(
                    &small_kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let ledger = sat.query_budget.ledger().expect("active ledger");
            let pre_bytes_a = seed_incomplete(&mut admitted);
            assert_eq!(pre_bytes_a, pre_bytes);
            admitted.admission.paid_memory = admitted
                .classification()
                .stats
                .memory
                .saturating_add(cov_peak);
            let merge_extras = Arc::new(parking_lot::Mutex::new(Vec::<usize>::new()));
            let me_cb = merge_extras.clone();
            let ledger_cb = ledger.clone();
            admitted.limits.charge = Some(Arc::new(move |_bytes| {
                me_cb.lock().push(ledger_cb.admitted_extra());
                true
            }));
            admitted.cover(&small_kinds, &small_excluded, None).unwrap();
            let final_extra = pre_bytes.saturating_add(added_incomplete_mem);
            {
                let log = merge_extras.lock();
                assert_eq!(
                    log.len(),
                    1,
                    "charge must fire solely at merge entry (not during coverage), got {log:?}"
                );
                assert!(
                    log[0]
                        >= final_extra
                            .saturating_add(moved_est)
                            .saturating_add(size_of::<&Class>()),
                    "admitted_extra at merge entry ({}) must include incoming_bytes + moved_buffer above final_extra ({final_extra})",
                    log[0]
                );
            }
            assert_eq!(
                ledger.admitted_extra(),
                final_extra,
                "after incoming drops and record_beside completes, admitted_extra must match retained incomplete bytes"
            );

            // 2b. Merge-entry observation on refusal: returning false from that single
            //     merge charge verifies `incoming_bytes` was reserved at merge refusal and
            //     cleared back to `pre_bytes` once `incoming` drops and `rollback_extra` runs.
            let mut sat2 = Saturation::new();
            let mut adm2 = sat2
                .classify_admitted(
                    &small_kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let ledger2 = sat2.query_budget.ledger().expect("active ledger");
            seed_incomplete(&mut adm2);
            adm2.admission.paid_memory =
                adm2.classification().stats.memory.saturating_add(cov_peak);
            let refused_extras = Arc::new(parking_lot::Mutex::new(Vec::<usize>::new()));
            let re_cb = refused_extras.clone();
            let ledger2_cb = ledger2.clone();
            adm2.limits.charge = Some(Arc::new(move |_bytes| {
                re_cb.lock().push(ledger2_cb.admitted_extra());
                false
            }));
            assert!(matches!(
                adm2.cover(&small_kinds, &small_excluded, None),
                Err(Error::Memory { .. })
            ));
            {
                let log = refused_extras.lock();
                assert_eq!(
                    log.len(),
                    1,
                    "merge refusal must fire solely at admit_and_merge_incomplete, got {log:?}"
                );
                assert!(
                    log[0]
                        >= final_extra
                            .saturating_add(moved_est)
                            .saturating_add(size_of::<&Class>()),
                    "refused merge charge must observe incoming_bytes + moved_buffer in admitted_extra ({})",
                    log[0]
                );
            }
            assert_eq!(
                ledger2.admitted_extra(),
                pre_bytes,
                "after merge refusal drops incoming and rolls back, admitted_extra must return to pre-pass baseline"
            );

            // Direct unit check on `SharedQueryLedger::try_reserve_admitted`: returns
            // `(combined_peak, prev_admitted)` so a mid-pass refusal restores `prev_admitted`
            // instead of wiping live reservations back to 0.
            let ledger_probe = SharedQueryLedger::default();
            let (c1, p1) = ledger_probe
                .try_reserve_admitted(1000, 200, Some(2000))
                .unwrap();
            assert_eq!((c1, p1), (1000, 0));
            let (c2, p2) = ledger_probe
                .try_reserve_admitted(1500, 700, Some(2000))
                .unwrap();
            assert_eq!((c2, p2), (1500, 200));
            ledger_probe.set_admitted_extra(p2);
            assert_eq!(ledger_probe.admitted_extra(), 200);
        }
    }

    #[test]
    fn closure_admission_tracks_own_lifetime_and_falls_back_transiently() {
        let ind = |s: &str| NamedIndividual::new(format!("http://ex.org/{s}"));
        let r = ObjectProperty::new("http://ex.org/r");
        let mut axioms = Vec::new();
        for i in 0..20usize {
            axioms.push(Axiom::sub_class_of(
                c(&format!("L{i:02}")),
                c(&format!("L{:02}", i + 1)),
            ));
            axioms.push(Axiom::new(AxiomKind::ClassAssertion(
                c(&format!("L{i:02}")).into(),
                Individual::Named(ind(&format!("l{i:02}"))),
            )));
        }
        axioms.push(Axiom::sub_class_of(Class::thing(), c("TopAlias")));
        axioms.push(Axiom::sub_class_of(c("Unsat"), Class::nothing()));
        axioms.push(Axiom::sub_class_of(
            c("L00"),
            ClassExpression::all(r, c("L20")),
        ));
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

        // 1. First `describe` admits `QueryClosure` immediately in `ledger.closure_live`
        //    (even while `ReverseIndex` is still unbuilt).
        let mut sat = Saturation::new();
        sat.saturate(
            &kinds,
            None,
            &Limits {
                threads: 1,
                ..Limits::default()
            },
        )
        .unwrap();
        let ledger = sat.query_budget.ledger().expect("active ledger");
        assert_eq!(ledger.closure_live(), 0);
        assert_eq!(ledger.rev_live(), 0);
        let _ = sat.describe(&c("L20")).unwrap();
        let closure_bytes = sat.query_cache.closure_bytes();
        assert!(closure_bytes > 0);
        assert_eq!(closure_state(&sat), ReverseState::Built);
        assert_eq!(reverse_state(&sat), ReverseState::Unbuilt);
        assert_eq!(ledger.closure_live(), closure_bytes);
        assert_eq!(ledger.rev_live(), 0);
        assert_eq!(sat.cached_description_bytes(), closure_bytes);

        // 2. First `realization()` (with zero prior `describe`) also admits and leases
        //    `QueryClosure` at its own lifetime boundary and releases on clear/drop.
        let pool = CappedPool::new(usize::MAX);
        let mut sat_real = Saturation::new();
        sat_real.set_query_cache_parent(Some(pool.parent()));
        sat_real
            .saturate(
                &kinds,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        let real_ledger = sat_real.query_budget.ledger().expect("active ledger");
        assert_eq!(pool.live(), 0);
        let expected_real = sat_real.realization().expect("realization");
        assert!(expected_real.consistent);
        assert_eq!(closure_state(&sat_real), ReverseState::Built);
        assert_eq!(reverse_state(&sat_real), ReverseState::Unbuilt);
        assert_eq!(real_ledger.closure_live(), closure_bytes);
        assert_eq!(pool.live(), closure_bytes);
        sat_real.clear_query_cache();
        assert_eq!(real_ledger.closure_live(), 0);
        assert_eq!(pool.live(), 0);

        // 3. When `max_memory` (or a capped pool) is too tight even for `QueryClosure`,
        //    `describe` and `realization` succeed via transient closures without retaining
        //    any bytes or leaking leases, and `ReverseIndex` refuses cleanly.
        {
            let mut tight = Saturation::new();
            let out = tight
                .saturate(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        ..Limits::default()
                    },
                )
                .unwrap();
            if let QueryBudget::Active { max_memory, .. } = &mut tight.query_budget {
                *max_memory = Some(out.stats.memory.saturating_add(closure_bytes - 1));
            }
            let tight_ledger = tight.query_budget.ledger().expect("active ledger");
            assert_eq!(
                tight.describe(&c("L20")),
                describe_naive_oracle(&tight, &c("L20"))
            );
            assert_eq!(closure_state(&tight), ReverseState::Refused);
            assert_eq!(tight.cached_description_bytes(), 0);
            assert_eq!(tight_ledger.closure_live(), 0);
            assert_eq!(tight.realization(), Some(expected_real.clone()));
            // Second `describe` refuses `ReverseIndex` cleanly without computing the
            // refused closure twice (only the unindexed fallback computes it once, matching
            // a subsequent unindexed call).
            let _ = take_top_closure_row_visits();
            let second_desc = tight.describe(&c("L10"));
            let second_visits = take_top_closure_row_visits();
            assert_eq!(reverse_state(&tight), ReverseState::Refused);
            let third_desc = tight.describe(&c("L10"));
            let third_visits = take_top_closure_row_visits();
            assert_eq!(
                second_visits, third_visits,
                "second describe after closure refusal must not compute the transient closure twice"
            );
            assert_eq!(second_desc, describe_naive_oracle(&tight, &c("L10")));
            assert_eq!(third_desc, second_desc);
            assert_eq!(tight.cached_description_bytes(), 0);
            assert_eq!(tight_ledger.cache_live(), 0);
            assert_full_parity(&tight, &[c("Missing")], false);
        }

        // 4. Tight pool refusing `QueryClosure` also uses transient fallback with 0 leaked
        //    pool bytes.
        {
            let tight_pool = CappedPool::new(closure_bytes - 1);
            let mut tight = Saturation::new();
            tight.set_query_cache_parent(Some(tight_pool.parent()));
            tight
                .saturate(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        ..Limits::default()
                    },
                )
                .unwrap();
            assert_eq!(
                tight.describe(&c("L20")),
                describe_naive_oracle(&tight, &c("L20"))
            );
            assert_eq!(closure_state(&tight), ReverseState::Refused);
            assert_eq!(tight_pool.live(), 0);
            assert_eq!(tight.realization(), Some(expected_real));
            assert_eq!(
                tight.describe(&c("L10")),
                describe_naive_oracle(&tight, &c("L10"))
            );
            assert_eq!(reverse_state(&tight), ReverseState::Refused);
            assert_eq!(tight_pool.live(), 0);
        }

        // 5. Refusing `ReverseIndex` keeps `closure_live` visible to deferred `cover`
        //    against `max_memory`.
        {
            let mut cov_sat = Saturation::new();
            let mut admitted = cov_sat
                .classify_admitted(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let base = admitted.classification().stats.memory;
            let excluded = cov_sat.excluded().to_vec();
            let _ = cov_sat.describe(&c("L20")).unwrap();
            assert_eq!(closure_state(&cov_sat), ReverseState::Built);
            let c_bytes = cov_sat.query_cache.closure_bytes();
            // Refuse `ReverseIndex` while keeping `QueryClosure` cached.
            if let QueryBudget::Active { max_memory, .. } = &mut cov_sat.query_budget {
                *max_memory = Some(base.saturating_add(c_bytes));
            }
            let _ = cov_sat.describe(&c("L10")).unwrap();
            assert_eq!(reverse_state(&cov_sat), ReverseState::Refused);
            let cov_ledger = cov_sat.query_budget.ledger().expect("active ledger");
            assert_eq!(cov_ledger.closure_live(), c_bytes);
            assert_eq!(cov_ledger.rev_live(), 0);

            // Set `admitted`'s `max_memory` to `base + cov_peak` minus 1 byte of `c_bytes`
            // so `cover` MUST see `closure_live` and refuse until `cov_sat` drops.
            let mut probe = Saturation::new();
            let mut probe_adm = probe
                .classify_admitted(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            probe_adm.cover(&kinds, &excluded, None).unwrap();
            let cov_peak = probe_adm.classification().stats.coverage_memory;
            let tight_cap = base
                .saturating_add(cov_peak)
                .saturating_add(c_bytes.saturating_sub(1));
            admitted.limits.max_memory = Some(tight_cap);
            assert!(
                matches!(
                    admitted.cover(&kinds, &excluded, None),
                    Err(Error::Memory { .. })
                ),
                "deferred cover must see surviving closure_live even after ReverseIndex refusal"
            );
            drop(cov_sat);
            admitted
                .cover(&kinds, &excluded, None)
                .expect("deferred cover must succeed once surviving closure drops");
        }
    }

    #[test]
    fn classifier_with_held_clears_query_cache_and_releases_leases_before_staging() {
        let axioms = vec![
            Axiom::sub_class_of(c("A"), c("B")),
            Axiom::sub_class_of(c("B"), c("C")),
        ];
        let pool = CappedPool::new(usize::MAX);
        let mut clf = Classifier::of(&axioms);
        clf.set_query_cache_parent(Some(pool.parent()));
        clf.classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .unwrap();

        // Warm both closure and ReverseIndex so active leases are held in `pool`.
        let _ = clf.describe(&c("C")).unwrap();
        let _ = clf.describe(&c("B")).unwrap();
        assert_eq!(closure_state(&clf.sat), ReverseState::Built);
        assert_eq!(reverse_state(&clf.sat), ReverseState::Built);
        assert!(pool.live() > 0);
        let ledger = clf.sat.query_budget.ledger().expect("active ledger");
        assert_eq!(ledger.cache_live(), pool.live());

        // Add an axiom and observe `Classifier::with_held` directly BEFORE any inner
        // `run_with` / `classify_with` begins: `with_held` must ALREADY have cleared the
        // query cache, retired `query_budget`, zeroed `ledger.cache_live()`, and released
        // 100% of cached `MemoryLease` bytes before staging `added`/`removed`/`held`,
        // while preserving `sat.dirty == false` for incremental reuse.
        let extra = Axiom::sub_class_of(c("D"), c("B"));
        clf.add(std::iter::once(&extra));
        let mut observed_in_with_held = false;
        clf.with_held(
            &Limits {
                threads: 1,
                ..Limits::default()
            },
            |sat, held, changes, _held_bytes| {
                observed_in_with_held = true;
                assert!(!held.is_empty());
                assert_eq!(changes.added.len(), 1);
                assert_eq!(
                    pool.live(),
                    0,
                    "with_held must release cached MemoryLeases before inner run begins"
                );
                assert_eq!(ledger.cache_live(), 0);
                assert_eq!(sat.cached_description_bytes(), 0);
                assert!(!sat.query_budget.is_enabled());
                assert!(
                    !sat.dirty,
                    "with_held must preserve sat.dirty for incremental reuse"
                );
            },
        );
        assert!(observed_in_with_held);

        // Re-populate caches via `classify`, then verify `classify` with an immediate
        // `cancelled` hook also releases leases cleanly before preparation.
        clf.classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .unwrap();
        let _ = clf.describe(&c("C")).unwrap();
        let _ = clf.describe(&c("B")).unwrap();
        assert_eq!(reverse_state(&clf.sat), ReverseState::Built);
        assert!(pool.live() > 0);
        let ledger2 = clf.sat.query_budget.ledger().expect("active ledger");
        let extra2 = Axiom::sub_class_of(c("E"), c("B"));
        clf.add(std::iter::once(&extra2));
        let saw_clean = Arc::new(AtomicBool::new(false));
        let saw_cb = saw_clean.clone();
        let pool_live = pool.live.clone();
        let ledger_cb = ledger2.clone();
        let res = clf.classify(&Limits {
            threads: 1,
            cancelled: Some(Arc::new(move || {
                saw_cb.store(
                    pool_live.load(Ordering::Acquire) == 0 && ledger_cb.cache_live() == 0,
                    Ordering::Release,
                );
                true
            })),
            ..Limits::default()
        });
        assert!(matches!(res, Err(Error::Cancelled)));
        assert!(
            saw_clean.load(Ordering::Acquire),
            "Classifier::with_held must clear query cache and release leases before staging/preparation"
        );
        assert_eq!(pool.live(), 0);
        assert_eq!(clf.sat.cached_description_bytes(), 0);
        assert!(!clf.sat.query_budget.is_enabled());

        // Recovery `saturate` succeeds incrementally, re-enables cache leasing under the same
        // parent handle, and releases 100% of leases again on the next `saturate` call.
        clf.saturate(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .unwrap();
        let d_b = clf.describe(&c("B")).unwrap();
        assert_eq!(d_b.subclasses, vec![c("A"), c("D"), c("E")]);
        let _ = clf.describe(&c("C")).unwrap();
        assert_eq!(reverse_state(&clf.sat), ReverseState::Built);
        assert_eq!(pool.live(), clf.sat.cached_description_bytes());
        assert!(pool.live() > 0);

        // Next `saturate` via `with_held` retires leases cleanly before running.
        let saw_clean_sat = Arc::new(AtomicBool::new(false));
        let scs = saw_clean_sat.clone();
        let pool_live2 = pool.live.clone();
        let _ = clf.saturate(&Limits {
            threads: 1,
            cancelled: Some(Arc::new(move || {
                scs.store(pool_live2.load(Ordering::Acquire) == 0, Ordering::Release);
                true
            })),
            ..Limits::default()
        });
        assert!(saw_clean_sat.load(Ordering::Acquire));
        assert_eq!(pool.live(), 0);
    }

    #[test]
    fn closure_construction_meters_peak_before_allocating_and_shrinks_to_physical_bytes() {
        let a_ind = NamedIndividual::new("http://ex.org/a");
        let r = ObjectProperty::new("http://ex.org/r");
        // Rooted non-`top_row_closed` ontology with a multi-hop chain of top-equivalent
        // classes and bottom-equivalent classes so closure construction allocates `seen`,
        // `stack`, and `row_scratch` (making build peak strictly larger than final retained
        // `top` + `bottom` hash tables).
        let mut axioms = vec![
            Axiom::sub_class_of(
                Class::thing(),
                ClassExpression::ObjectOneOf([Individual::Named(a_ind.clone())].into()),
            ),
            Axiom::sub_class_of(Class::thing(), c("T00")),
            Axiom::new(AxiomKind::ObjectPropertyAssertion(
                r.clone().into(),
                Individual::Named(a_ind.clone()),
                Individual::Named(a_ind),
            )),
            Axiom::sub_class_of(c("T00"), ClassExpression::all(r.clone(), c("T01"))),
        ];
        for i in 1..25usize {
            axioms.push(Axiom::sub_class_of(
                c(&format!("T{i:02}")),
                c(&format!("T{:02}", i + 1)),
            ));
        }
        axioms.push(Axiom::sub_class_of(c("B00"), Class::nothing()));
        for i in 0..12usize {
            axioms.push(Axiom::equivalent_classes([
                c(&format!("B{i:02}")).into(),
                c(&format!("B{:02}", i + 1)).into(),
            ]));
        }
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

        // 1. Successful retained closure: admitted peak covers measured construction peak,
        //    physical retained bytes cover measured live bytes, and the pool lease shrinks
        //    from peak down to exact retained bytes once scratch drops.
        let pool = CappedPool::new(usize::MAX);
        let mut sat = Saturation::new();
        sat.set_query_cache_parent(Some(pool.parent()));
        sat.saturate(
            &kinds,
            None,
            &Limits {
                threads: 1,
                rooted: true,
                ..Limits::default()
            },
        )
        .unwrap();
        let (entry_opt, sample) = measure_allocations(|| sat.try_build_cached_closure());
        let entry = entry_opt.expect("unbounded metered closure build must succeed");
        let admitted_peak = sat
            .query_cache
            .closure_admitted_peak
            .load(Ordering::Acquire);
        let retained = entry.get().retained_bytes();
        assert!(
            admitted_peak >= sample.peak,
            "closure admitted_peak ({admitted_peak}) undercounted measured build peak ({})",
            sample.peak
        );
        assert!(
            retained >= sample.live,
            "closure physical retained_bytes ({retained}) undercounted measured live ({})",
            sample.live
        );
        assert!(
            admitted_peak > retained,
            "test fixture should have closure build peak ({admitted_peak}) > final retained ({retained})"
        );
        assert_eq!(
            pool.live(),
            retained,
            "committed closure lease must shrink to exact physical retained bytes"
        );
        assert!(pool.peak() >= sample.peak);
        assert!(pool.release_calls() > 0);
        drop(entry);
        assert_eq!(pool.live(), 0);

        // 2. Cold closure under tight caps (0 bytes and half of build peak) refuses BEFORE
        //    allocating above the cap and still answers `describe` via transient fallback.
        for tight_extra in [0usize, sample.peak / 2] {
            let mut tight = Saturation::new();
            let out = tight
                .saturate(
                    &kinds,
                    None,
                    &Limits {
                        threads: 1,
                        rooted: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            if let QueryBudget::Active { max_memory, .. } = &mut tight.query_budget {
                *max_memory = Some(out.stats.memory.saturating_add(tight_extra));
            }
            let (refused_opt, refused_sample) =
                measure_allocations(|| tight.try_build_cached_closure());
            assert!(
                refused_opt.is_none(),
                "tight cap (+{tight_extra} B) must refuse cold closure build"
            );
            assert!(
                refused_sample.peak <= tight_extra,
                "refused cold closure build peak ({}) exceeded tight cap ({tight_extra})",
                refused_sample.peak
            );
            assert_eq!(refused_sample.live, 0);
            assert_eq!(tight.query_budget.ledger().unwrap().closure_live(), 0);
            assert_eq!(
                tight.describe(&Class::thing()),
                describe_naive_oracle(&tight, &Class::thing())
            );
            assert_eq!(closure_state(&tight), ReverseState::Refused);
            assert_eq!(tight.cached_description_bytes(), 0);
        }

        // 3. Cold closure overlapping with deferred coverage's `admitted_extra` respects
        //    the shared ledger cap before allocating and falls back transiently.
        {
            let mut cov_axioms = vec![
                Axiom::new(AxiomKind::Declaration(Entity::Class(c("X0")))),
                Axiom::sub_class_of(c("U1"), c("Y")),
                Axiom::sub_class_of(c("U2"), c("Y")),
                Axiom::sub_class_of(
                    c("X0"),
                    ClassExpression::ObjectUnionOf([c("U1").into(), c("U2").into()].into()),
                ),
            ];
            for i in 0..16usize {
                cov_axioms.push(Axiom::sub_class_of(
                    Class::thing(),
                    c(&format!("TopC{i:02}")),
                ));
            }
            let cov_kinds: Vec<&AxiomKind> = cov_axioms.iter().map(|a| &a.kind).collect();
            let mut cov_sat = Saturation::new();
            let mut admitted = cov_sat
                .classify_admitted(
                    &cov_kinds,
                    None,
                    &Limits {
                        threads: 1,
                        el_only: true,
                        cover_later: true,
                        ..Limits::default()
                    },
                )
                .unwrap();
            let base = admitted.classification().stats.memory;
            let excluded = cov_sat.excluded().to_vec();
            let cov_ledger = cov_sat.query_budget.ledger().expect("active ledger");

            // Probe closure build peak on this ontology.
            let probe_entry = cov_sat.try_build_cached_closure().unwrap();
            let cov_closure_peak = cov_sat
                .query_cache
                .closure_admitted_peak
                .load(Ordering::Acquire);
            drop(probe_entry);
            cov_sat.clear_query_cache();

            // Run deferred `cover` so `admitted_extra` holds live incomplete bytes.
            admitted.cover(&cov_kinds, &excluded, None).unwrap();
            let live_extra = cov_ledger.admitted_extra();
            assert!(live_extra > 0);

            // Set `max_memory` so EITHER `live_extra` OR `cov_closure_peak` alone fits,
            // but their overlap (`base + live_extra + cov_closure_peak`) exceeds the cap.
            let overlap_cap = base
                .saturating_add(live_extra)
                .saturating_add(cov_closure_peak.saturating_sub(1));
            assert!(overlap_cap >= base.saturating_add(cov_closure_peak));
            if let QueryBudget::Active { max_memory, .. } = &mut cov_sat.query_budget {
                *max_memory = Some(overlap_cap);
            }
            assert_eq!(
                cov_sat.describe(&Class::thing()),
                describe_naive_oracle(&cov_sat, &Class::thing())
            );
            assert_eq!(
                closure_state(&cov_sat),
                ReverseState::Refused,
                "cold closure overlapping deferred coverage admitted_extra must refuse caching"
            );
            assert_eq!(cov_ledger.closure_live(), 0);
            assert_eq!(cov_sat.cached_description_bytes(), 0);
        }
    }
}
