//! Concurrent saturation of contexts by the consequence-based calculus of ELK (Kazakov,
//! Krötzsch and Simančík, JAR 2014, §3 and §5).
//!
//! A context stands for an instance of its root expression. Its conclusions are the
//! subsumers of the root, the backward links from contexts whose instances have an
//! instance of the root as a role successor, the forward links that property chains need
//! and the role loops of `ObjectHasSelf` and reflexive roles. Every rule reads only the
//! state of the context it runs in and sends conclusions to other contexts as messages.
//! A context is processed by one worker at a time: a worker takes an active context,
//! applies the rules to the conclusions waiting in its to-do list, and a conclusion sent
//! to an inactive context activates it. A worker keeps the contexts it activates on a
//! stack of its own and moves half of them to the shared queue when another worker is
//! idle, so that the workers do not meet at one lock and one condition variable for each
//! activation.
//!
//! Individuals add three rules. A context that derives `{a}` stands for `a`, so it takes
//! every subsumer of `a` (it registers with `a`'s context, which sends them). A context
//! that has an instance in every model, which `owl:Thing`, the individuals and every
//! context they reach do and which is called real here, also gives `a` every subsumer it
//! has. And a link by `r` from a context with `{a}` to one with `{a}` is a loop by `r`.
//! What a context that is not real knows of an individual holds only where its root has
//! an instance; [`super::world`] classifies the classes that reach such a context.

use super::data::DataVal;
use super::dl_root;
use super::dl_rules;
use super::horn::HornIx;
use super::horn_rules;
use super::index::{BOTTOM, CompScratch, Ex, Index, NO_ROLE, Node, Role, TOP};
use super::unwinds;
use parking_lot::{Condvar, Mutex, MutexGuard, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::VecDeque;
use std::collections::hash_map::Entry;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::time::{Duration, Instant};

/// Sender tag on [`Concl::Real`] when a context is a real root (`owl:Thing`, an
/// individual, or a conditional world root) rather than reached from another context.
pub const REAL_ROOT: Ex = Ex::MAX;
/// Sentinel in the EL real-parent forest for a context that is not real.
pub const REAL_NONE: Ex = Ex::MAX - 1;

/// Lock-free incremental EL dependency trackers passed into [`saturate_counted_tracked`].
#[derive(Clone, Copy)]
pub struct ElTrack<'a> {
    /// For each context `e`, the first parent context that sent [`Concl::Real`] to `e`
    /// (or [`REAL_ROOT`]).
    pub real_parent: Option<&'a [AtomicU32]>,
    /// Atomic bitset marking every context that was initialized or stored a conclusion.
    pub modified: Option<&'a [AtomicU64]>,
    /// Set to `true` whenever any context transitions `real: false -> true`.
    pub any_newly_real: Option<&'a AtomicBool>,
    /// Whether this round can trigger the EL optional-tracking memory-stop fallback and
    /// therefore needs accepted-only peak tracking (`Totals::admitted_peak`).
    pub track_admitted_peak: bool,
}

/// A conclusion waiting in a context's to-do list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Concl {
    /// the context's root is subsumed by the expression
    Sub(Ex),
    /// Named subsumption carrying one already reserved conclusion.
    TopChainSub(Ex),
    /// an instance of the source context has an instance of this context as an
    /// `r`-successor
    Back(Ex, Role),
    /// an instance of this context has an instance of the target as an `r`-successor,
    /// kept for property chains
    Fwd(Role, Ex),
    /// every instance of this context is its own `r`-successor
    Loop(Role),
    /// the source context's instance is this context's individual
    Nom(Ex),
    /// the context has an instance in every model, sent by the given context or
    /// [`REAL_ROOT`]
    Real(Ex),
    /// an instance of this context has the individual as an `r`-successor
    LinkTo(Role, Ex),
    /// Tier H: the context, a successor of this one, holds the at-most filler
    SuccIn(Ex, Ex),
    /// Tier H: the context, a predecessor of this one, holds the at-most filler
    PredIn(Ex, Ex),
    /// Tier H: an instance of this context has an instance of the target as an
    /// `r`-successor, which this context links to
    Succ(Role, Ex),
    /// Tier H with individuals (roadmap item 692): the predecessor is real
    RealBack(Ex),
    /// Tier H with individuals: an at-most restriction of a singular successor counts
    /// this context, so it has at most one instance
    Singular,
    /// Tier H with individuals: the context stands for the same element as this one,
    /// and takes what this one holds and derives
    Same(Ex),
    /// Tier D: the marker `A → A` of an atom that may hold of the context's instance
    Hyp(Ex),
    /// Tier D: the source context registers with this hypothetical successor by its
    /// existential restriction
    DEdge(Ex, Ex),
    /// Tier D: the successor sent a clause over its predecessor, by its id in the run's
    /// table
    PredC(Ex, u32),
    /// Tier D in a rooted run: the root sent a processed clause with an empty body over
    /// one of the constants the context registered for, by its id in the run's table
    RPred(u32),
    /// Tier D in a rooted run: the marker of a ground literal that a predecessor holds as
    /// a maximal literal, by its id in the run's literals (Succ)
    HypL(u32),
    /// Tier D in a rooted run: the source context registers with the root for the
    /// constant, which a ground literal in one of its bodies mentions
    REdge(Ex, u32),
    /// Tier D in a rooted run: a hypothetical successor derived a clause with an empty
    /// body over constants and their successor terms, a fact of the root, by its id in
    /// the run's table
    RFact(u32),
    /// Tier D in a rooted run with row 1231's marker repair: the source context holds the
    /// ground literal, by its id in the run's literals, as a maximal literal of a processed
    /// clause other than a marker, so the root sends its marker to the contexts registered
    /// for its constants (M-send)
    RMark(Ex, u32),
    /// Tier D in a rooted run with row 1231's marker repair: the root sent a processed
    /// clause whose body is ground to a context that holds every body literal as a maximal
    /// literal, by its id in the run's table (M-return)
    RRet(u32),
    /// Tier D in a rooted run with row 1231's marker repair: the root reaches the context
    /// by successors, or in the root, the root reaches the context named
    RReach(Ex),
}

// a conclusion takes three words, so that the to-do lists and outboxes keep their size
const _: () = assert!(std::mem::size_of::<Concl>() == 12);

/// A set kept as a list in the order of insertion, with a hash set beside it once it
/// has more than a few members, so that a small set takes one allocation.
#[derive(Clone)]
pub struct Small<T> {
    pub list: Vec<T>,
    set: Option<FxHashSet<T>>,
}

impl<T> Default for Small<T> {
    fn default() -> Small<T> {
        Small {
            list: Vec::new(),
            set: None,
        }
    }
}

/// The bytes of a hash table with room for `capacity` entries of `size` bytes: its
/// buckets, of which it fills at most seven in eight, and a control byte for each.
pub fn table_bytes(capacity: usize, size: usize) -> usize {
    capacity * (size + 1) * 8 / 7
}

/// Overflow-safe [`table_bytes`] returning `usize::MAX` on overflow.
pub(crate) fn table_bytes_saturating(capacity: usize, size: usize) -> usize {
    let bytes = (capacity as u128)
        .saturating_mul((size as u128).saturating_add(1))
        .saturating_mul(8)
        / 7;
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Usable entry capacity of a `hashbrown` / `FxHashSet` table with `buckets`
/// power-of-two slots (load factor 7/8 for `buckets >= 16`, `buckets - 1` for 4 and 8).
pub(crate) fn hash_usable_cap(buckets: usize) -> usize {
    if buckets == 0 {
        0
    } else {
        buckets - (buckets >> 3).max(1)
    }
}

/// Smallest power-of-two bucket count that `hashbrown` allocates to hold at least
/// `min_cap` entries (`0` when `min_cap == 0`, `None` on overflow).
pub(crate) fn hash_buckets_for(min_cap: usize) -> Option<usize> {
    if min_cap == 0 {
        return Some(0);
    }
    let mut buckets = 4usize;
    while hash_usable_cap(buckets) < min_cap {
        buckets = buckets.checked_mul(2)?;
    }
    Some(buckets)
}

/// The members a [`Small`] set searches in its list before it keeps a hash set.
const SMALL: usize = 16;

impl<T: Copy + Eq + std::hash::Hash> Small<T> {
    /// Adds a member, and says whether it is new.
    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    #[inline]
    pub fn insert(&mut self, x: T) -> bool {
        match &mut self.set {
            Some(set) => {
                if set.len() == set.capacity() && set.contains(&x) {
                    return false;
                }
                if !set.insert(x) {
                    return false;
                }
            }
            None => {
                if self.list.contains(&x) {
                    return false;
                }
                if self.list.len() >= SMALL {
                    let mut set: FxHashSet<T> =
                        FxHashSet::with_capacity_and_hasher(2 * SMALL, Default::default());
                    set.extend(self.list.iter().copied());
                    set.insert(x);
                    self.set = Some(set);
                }
            }
        }
        self.list.push(x);
        true
    }

    pub(super) fn exact_bytes(&self) -> usize {
        let size = std::mem::size_of::<T>();
        self.list.capacity() * size
            + self.set.as_ref().map_or(0, |s| {
                super::dl_clause::hash_table_bytes(s.capacity(), size)
            })
    }

    /// Pre-admit both allocations that an insertion into the dominance set
    /// can move. The old allocations are still charged until insertion ends.
    pub(super) fn insert_admitted<S: Sink>(&mut self, item: T, out: &mut S) -> bool {
        let size = std::mem::size_of::<T>();
        let growth = || {
            let list = if self.list.len() == self.list.capacity() {
                self.list
                    .capacity()
                    .checked_mul(2)?
                    .max(4)
                    .checked_mul(size)?
            } else {
                0
            };
            let set = match &self.set {
                None if self.list.len() == SMALL => {
                    super::dl_clause::checked_hash_table_bytes(2 * SMALL, size)?
                }
                Some(set) if set.len() == set.capacity() => {
                    super::dl_clause::next_hash_table_bytes(set.capacity(), size)?
                }
                _ => 0,
            };
            list.checked_add(set)
        };
        let Some(peak) = growth() else {
            out.speculative_overflow();
            return false;
        };
        if peak == 0 {
            self.insert(item);
            return true;
        }
        if !out.admit_data(peak) {
            return false;
        }
        let before = self.exact_bytes();
        self.insert(item);
        let kept = self.exact_bytes() - before;
        out.release_data(peak - kept);
        true
    }

    // always inlined, since the delivery of each conclusion asks it and an outlined call
    // cost 4% of the instructions of ore_ont_8737 (item 710's lane)
    #[inline(always)]
    pub fn contains(&self, x: &T) -> bool {
        match &self.set {
            Some(set) => set.contains(x),
            None => self.list.contains(x),
        }
    }

    /// Cooperative polling removal that drops elements from the backing hash set inline
    /// during the single list compaction pass. On `Err`, the caller's dirty flag discards
    /// the kept state.
    /// Retains members matching `keep`, polling `tick` across the scan and compaction.
    pub fn retain_poll<E>(
        &mut self,
        keep: impl Fn(&T) -> bool,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut first_drop = None;
        for (i, x) in self.list.iter().enumerate() {
            tick(1)?;
            if !keep(x) {
                first_drop = Some(i);
                break;
            }
        }
        let Some(start) = first_drop else {
            return Ok(());
        };
        if let Some(set) = &mut self.set {
            set.remove(&self.list[start]);
        }
        let mut write = start;
        for read in (start + 1)..self.list.len() {
            tick(1)?;
            let x = self.list[read];
            if keep(&x) {
                self.list[write] = x;
                write += 1;
            } else if let Some(set) = &mut self.set {
                set.remove(&x);
            }
        }
        self.list.truncate(write);
        Ok(())
    }

    /// Replaces each member by `f` of it, which must keep distinct members distinct,
    /// dropping any old hash set before allocating the replacement from `self.list` so peak
    /// memory never overlaps two tables, and polling `tick` across both passes.
    pub fn map_poll(
        &mut self,
        f: impl Fn(T) -> T,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        for x in &mut self.list {
            *x = f(*x);
            tick(1)?;
        }
        if let Some(set) = self.set.take() {
            drop(set);
            let mut mapped: FxHashSet<T> =
                FxHashSet::with_capacity_and_hasher(self.list.len(), Default::default());
            for &x in &self.list {
                mapped.insert(x);
                tick(1)?;
            }
            debug_assert_eq!(mapped.len(), self.list.len());
            self.set = Some(mapped);
        }
        Ok(())
    }

    pub fn bytes(&self) -> usize {
        self.list.capacity() * std::mem::size_of::<T>()
            + self
                .set
                .as_ref()
                .map_or(0, |s| table_bytes(s.capacity(), std::mem::size_of::<T>()))
    }
}

impl Small<Ex> {
    /// Adds an expression member, using the branchless 4-wide scan while small and
    /// avoiding a rehash on a duplicate when the hash set is at capacity.
    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    #[inline]
    pub fn insert_ex(&mut self, x: Ex) -> bool {
        match &mut self.set {
            Some(set) => {
                if set.len() == set.capacity() && set.contains(&x) {
                    return false;
                }
                if !set.insert(x) {
                    return false;
                }
            }
            None => {
                if has(&self.list, x) {
                    return false;
                }
                if self.list.len() >= SMALL {
                    let mut set: FxHashSet<Ex> =
                        FxHashSet::with_capacity_and_hasher(2 * SMALL, Default::default());
                    set.extend(self.list.iter().copied());
                    set.insert(x);
                    self.set = Some(set);
                }
            }
        }
        self.list.push(x);
        true
    }

    #[inline(always)]
    pub fn contains_ex(&self, x: Ex) -> bool {
        match &self.set {
            Some(set) => set.contains(&x),
            None => has(&self.list, x),
        }
    }
}

/// The members a context's subsumers keep in a list before they become a hash set.
const SUBS_LIST: usize = 12;

// A medium row fits in two cache lines. A bit can rule a label out,
// but a hit still compares the actual IDs. Wide rows retain the set.
const PAGE: usize = 32;
const PAGE_BYTES: usize = PAGE * size_of::<Ex>();

#[derive(Clone)]
pub struct Page {
    ids: Box<[Ex; PAGE]>,
    len: u32,
    mask: u32,
}

impl Page {
    fn contains(&self, x: Ex) -> bool {
        self.mask & (1 << (x & 31)) != 0 && has(&self.ids[..self.len as usize], x)
    }

    fn push(&mut self, x: Ex) {
        self.ids[self.len as usize] = x;
        self.len += 1;
        self.mask |= 1 << (x & 31);
    }
}

// The first run pays for a page directly. Later incremental calls
// include it in the dynamic table's opening balance.
struct TemplatePage {
    labels: Vec<Ex>,
    generation: usize,
}

impl TemplatePage {
    fn bytes(labels: &[Ex]) -> usize {
        size_of_val(labels).saturating_add(size_of::<Self>() + 2 * size_of::<usize>())
    }
}

// Only the prefix already submitted through Sub is visible. The delta
// never has a parent, so depth is bounded by construction.
#[derive(Clone)]
pub struct Layer {
    parent: std::sync::Arc<TemplatePage>,
    visible: usize,
    delta: Subs,
}

// Keep all three alternatives within a Vec's footprint so the outer
// enum still fits the hash set's layout in every context.
#[derive(Clone)]
pub enum Compact {
    List(Vec<Ex>),
    Page(Page),
    Layer(Box<Layer>),
}

#[derive(Clone)]
pub enum Subs {
    Compact(Compact),
    Set(FxHashSet<Ex>),
}

impl Default for Subs {
    fn default() -> Subs {
        Subs::Compact(Compact::List(Vec::new()))
    }
}

impl Subs {
    fn delta(&self) -> &Self {
        match self {
            Self::Compact(Compact::Layer(row)) => &row.delta,
            other => other,
        }
    }

    fn delta_mut(&mut self) -> &mut Self {
        match self {
            Self::Compact(Compact::Layer(row)) => &mut row.delta,
            other => other,
        }
    }

    fn grows(&self) -> bool {
        match self.delta() {
            Self::Compact(Compact::List(v)) => v.len() == v.capacity() || v.len() == SUBS_LIST,
            Self::Compact(Compact::Page(page)) => page.len as usize == PAGE,
            Self::Set(t) => t.len() == t.capacity(),
            Self::Compact(Compact::Layer(_)) => unreachable!(),
        }
    }

    pub(super) fn page_promotion(&self, d: Ex) -> Option<(usize, usize)> {
        if matches!(self.delta(), Self::Compact(Compact::Page(p)) if p.len as usize == PAGE)
            && !self.contains(&d)
        {
            return Some(self.projected_growth_bytes(1));
        }
        None
    }

    pub(super) fn promote_page(&mut self) {
        let delta = self.delta_mut();
        let Self::Compact(Compact::List(list)) = delta else {
            unreachable!()
        };
        let mut page = Page {
            ids: Box::new([0; PAGE]),
            len: 0,
            mask: 0,
        };
        for &x in list.iter() {
            page.push(x);
        }
        *delta = Self::Compact(Compact::Page(page));
    }

    /// Adds a member, and says whether it is new.
    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    #[inline]
    pub fn insert(&mut self, x: Ex) -> bool {
        match self {
            Subs::Compact(Compact::Layer(row)) => {
                if row.parent.labels.get(row.visible) == Some(&x) {
                    row.visible += 1;
                    return true;
                }
                row.parent.labels[..row.visible].binary_search(&x).is_err() && row.delta.insert(x)
            }
            Subs::Compact(Compact::Page(page)) => {
                if page.contains(x) {
                    return false;
                }
                if (page.len as usize) < PAGE {
                    page.push(x);
                } else {
                    let mut set = FxHashSet::with_capacity_and_hasher(PAGE + 1, Default::default());
                    set.extend(page.ids.iter().copied());
                    set.insert(x);
                    *self = Subs::Set(set);
                }
                true
            }
            Subs::Set(set) => {
                if set.len() == set.capacity() && set.contains(&x) {
                    return false;
                }
                set.insert(x)
            }
            Subs::Compact(Compact::List(list)) => {
                if has(list, x) {
                    return false;
                }
                if list.len() < SUBS_LIST {
                    if list.capacity() == 0 {
                        list.reserve_exact(8);
                    }
                    list.push(x);
                } else {
                    let mut set: FxHashSet<Ex> =
                        FxHashSet::with_capacity_and_hasher(2 * SUBS_LIST, Default::default());
                    set.extend(list.iter().copied());
                    set.insert(x);
                    *self = Subs::Set(set);
                }
                true
            }
        }
    }

    #[inline]
    pub fn contains(&self, x: &Ex) -> bool {
        match self {
            Self::Compact(Compact::Page(p)) => p.contains(*x),
            Self::Compact(Compact::Layer(row)) => {
                row.parent.labels[..row.visible].binary_search(x).is_ok() || row.delta.contains(x)
            }
            Subs::Set(set) => set.contains(x),
            Subs::Compact(Compact::List(list)) => has(list, *x),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Compact(Compact::Page(p)) => p.len as usize,
            Self::Compact(Compact::Layer(row)) => row.visible.saturating_add(row.delta.len()),
            Subs::Set(set) => set.len(),
            Subs::Compact(Compact::List(list)) => list.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether a member is one of `few`, or one that `marked` answers true for, which
    /// are the same expressions: a set probes for each of a few, and a list, or a set
    /// that is small beside them, is read once.
    pub fn meets(&self, few: &[Ex], marked: impl Fn(Ex) -> bool) -> bool {
        match self {
            Subs::Set(set) if few.len() * 4 <= set.len() => few.iter().any(|e| set.contains(e)),
            _ => self.iter().any(|&e| marked(e)),
        }
    }

    pub fn iter(&self) -> SubsIter<'_> {
        let parent = match self {
            Self::Compact(Compact::Layer(row)) => &row.parent.labels[..row.visible],
            _ => &[][..],
        };
        let delta = match self.delta() {
            Self::Set(set) => DeltaIter::Set(set.iter()),
            Self::Compact(Compact::List(list)) => DeltaIter::List(list.iter()),
            Self::Compact(Compact::Page(page)) => {
                DeltaIter::List(page.ids[..page.len as usize].iter())
            }
            Self::Compact(Compact::Layer(_)) => unreachable!(),
        };
        SubsIter {
            parent: parent.iter(),
            delta,
        }
    }

    /// The bytes the members take.
    pub fn bytes(&self) -> usize {
        match self {
            Self::Compact(Compact::Page(_)) => PAGE_BYTES,
            Self::Compact(Compact::Layer(row)) => {
                size_of::<Layer>().saturating_add(row.delta.bytes())
            }
            Subs::Set(set) => super::dl_clause::hash_table_bytes(set.capacity(), size_of::<Ex>()),
            Subs::Compact(Compact::List(list)) => list.capacity() * 4,
        }
    }

    /// Upper bound on `(net_growth_bytes, transient_overlap_bytes)` from inserting
    /// `new_items` elements not already present in `self`, following the exact
    /// list-growth, `List -> Set` promotion, and `hashbrown` 7/8-load-factor bucket
    /// rehash progression of [`Subs::insert`].
    pub fn projected_growth_bytes(&self, new_items: usize) -> (usize, usize) {
        if new_items == 0 {
            return (0, 0);
        }
        let before = self.bytes();
        let Some(final_len) = self.len().checked_add(new_items) else {
            return (usize::MAX, 0);
        };
        let mut cur_bytes = before;
        let mut peak = before;
        match self {
            Self::Compact(Compact::Layer(row)) => row.delta.projected_growth_bytes(new_items),
            Self::Compact(Compact::Page(_)) if final_len <= PAGE => (0, 0),
            Self::Compact(Compact::Page(_)) => {
                let Some(mut buckets) = hash_buckets_for(PAGE + 1) else {
                    return (usize::MAX, 0);
                };
                loop {
                    let cap = hash_usable_cap(buckets);
                    let next = super::dl_clause::hash_table_bytes(cap, size_of::<Ex>());
                    peak = peak.max(cur_bytes.saturating_add(next));
                    if final_len <= cap {
                        return (next.saturating_sub(before), peak.saturating_sub(next));
                    }
                    cur_bytes = next;
                    let Some(n) = buckets.checked_mul(2) else {
                        return (usize::MAX, 0);
                    };
                    buckets = n;
                }
            }
            Subs::Compact(Compact::List(list)) => {
                let mut cap = list.capacity();
                let list_target = final_len.min(SUBS_LIST);
                while cap < list_target {
                    let next_cap = if cap == 0 {
                        8
                    } else {
                        match cap.checked_mul(2) {
                            Some(n) => n,
                            None => return (usize::MAX, 0),
                        }
                    };
                    let Some(next_bytes) = next_cap.checked_mul(std::mem::size_of::<Ex>()) else {
                        return (usize::MAX, 0);
                    };
                    peak = peak.max(cur_bytes.saturating_add(next_bytes));
                    cur_bytes = next_bytes;
                    cap = next_cap;
                }
                if final_len > SUBS_LIST {
                    let Some(mut buckets) = hash_buckets_for(2 * SUBS_LIST) else {
                        return (usize::MAX, 0);
                    };
                    let mut set_cap = hash_usable_cap(buckets);
                    let next_bytes = super::dl_clause::hash_table_bytes(set_cap, size_of::<Ex>());
                    peak = peak.max(cur_bytes.saturating_add(next_bytes));
                    cur_bytes = next_bytes;
                    while final_len > set_cap {
                        let Some(next_buckets) = buckets.checked_mul(2) else {
                            return (usize::MAX, 0);
                        };
                        buckets = next_buckets;
                        set_cap = hash_usable_cap(buckets);
                        let next_bytes =
                            super::dl_clause::hash_table_bytes(set_cap, size_of::<Ex>());
                        peak = peak.max(cur_bytes.saturating_add(next_bytes));
                        cur_bytes = next_bytes;
                    }
                }
                (
                    cur_bytes.saturating_sub(before),
                    peak.saturating_sub(cur_bytes),
                )
            }
            Subs::Set(set) => {
                let cur_cap = set.capacity();
                if final_len <= cur_cap {
                    return (0, 0);
                }
                let Some(mut buckets) = hash_buckets_for(cur_cap) else {
                    return (usize::MAX, 0);
                };
                let mut set_cap = hash_usable_cap(buckets).max(cur_cap);
                while final_len > set_cap {
                    let Some(next_buckets) = (if buckets == 0 {
                        Some(4)
                    } else {
                        buckets.checked_mul(2)
                    }) else {
                        return (usize::MAX, 0);
                    };
                    buckets = next_buckets;
                    set_cap = hash_usable_cap(buckets);
                    let next_bytes = super::dl_clause::hash_table_bytes(set_cap, size_of::<Ex>());
                    peak = peak.max(cur_bytes.saturating_add(next_bytes));
                    cur_bytes = next_bytes;
                }
                (
                    cur_bytes.saturating_sub(before),
                    peak.saturating_sub(cur_bytes),
                )
            }
        }
    }
}

/// Requests 4 KiB (`2^12`) alignment on the caller's ELF input section on Linux x86-64
/// and AArch64, matching the 64-set indexing of x86-64 decoded-instruction and L1
/// instruction caches (roadmap item 722).
///
/// The directive raises `sh_addralign` on the input section carrying the anchor; it is
/// intended for `#[inline(never)]` anchors (`Run::worker_sat` and `Index::build_counted`)
/// inside `.text.sparkles_sat` and `.text.sparkles_idx`. All attributed hot functions share
/// one 4 KiB-aligned input section with their anchor only while the crate builds as one
/// codegen unit (`[profile.release.package.sparkles-owl] codegen-units = 1` in
/// `Cargo.toml`) with private non-COMDAT modules. Different profiles, LTO modes, or
/// compiler inlining and ordering choices can still change symbol placement.
///
/// Other Linux architectures keep the `.text.sparkles_*` section attributes without the
/// alignment directive, and non-Linux targets omit both.
#[inline(always)]
pub(crate) fn pin_page_layout() {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    // SAFETY: `.p2align 12, , 1` is an assembler alignment directive that reads and writes
    // no register, memory, stack, or flags and caps emitted padding at 1 byte (avoiding
    // `max_skip = 0`, which GAS/LLVM MC treat as unlimited). On x86-64, at most one `0x90`
    // NOP byte can be emitted; on AArch64, instruction offsets are 4-byte aligned, so the
    // required skip to a 4096-byte boundary is always 0 or >= 4 > 1 and the assembler
    // emits 0 padding bytes while still raising the section's `sh_addralign` to 4096.
    unsafe {
        std::arch::asm!(".p2align 12, , 1", options(nomem, nostack, preserves_flags));
    }
}

/// Whether a list holds `x`, comparing four members at a time without a branch, which
/// the compiler can do in 128-bit vector registers. Four matches [`SUBS_LIST`] of 12, so
/// lists of 4 to 12 members take vector comparisons instead of falling through to a
/// branchy scalar loop on 4 to 7 members (roadmap item 722).
#[inline]
fn has(list: &[Ex], x: Ex) -> bool {
    let (chunks, rest) = list.as_chunks::<4>();
    for c in chunks {
        if c.iter().fold(false, |a, &y| a | (y == x)) {
            return true;
        }
    }
    rest.contains(&x)
}

/// Whether `r` is a subrole of `s` given `sup = roles.sup[r]`. Avoids touching `sup`'s
/// heap buffer when `r` has no strict superroles (`sup.len() <= 1`), uses the branchless
/// 4-wide scan for small hierarchies, and falls back to binary search for larger ones.
#[inline(always)]
pub(super) fn role_sub_sup(r: Role, sup: &[Role], s: Role) -> bool {
    if r == s {
        return true;
    }
    debug_assert!(sup.len() != 1 || sup[0] == r);
    if sup.len() <= 1 {
        return false;
    }
    if sup.len() <= SUBS_LIST {
        has(sup, s)
    } else {
        sup.binary_search(&s).is_ok()
    }
}

/// The members of a [`Subs`], in no particular order.
pub struct SubsIter<'a> {
    parent: std::slice::Iter<'a, Ex>,
    delta: DeltaIter<'a>,
}

enum DeltaIter<'a> {
    List(std::slice::Iter<'a, Ex>),
    Set(std::collections::hash_set::Iter<'a, Ex>),
}

impl<'a> Iterator for SubsIter<'a> {
    type Item = &'a Ex;
    #[inline]
    fn next(&mut self) -> Option<&'a Ex> {
        if let Some(e) = self.parent.next() {
            return Some(e);
        }
        match &mut self.delta {
            DeltaIter::List(i) => i.next(),
            DeltaIter::Set(i) => i.next(),
        }
    }
}

impl<'a> IntoIterator for &'a Subs {
    type Item = &'a Ex;
    type IntoIter = SubsIter<'a>;
    fn into_iter(self) -> SubsIter<'a> {
        self.iter()
    }
}

/// The propagations of a context: the negative existential restrictions whose filler is
/// a subsumer, which a new backward link propagates to its source.
///
/// A context whose only propagations are those of one expression with a long list reads
/// the index's copy of that list instead of holding its own. Thousands of property
/// domains give `owl:Thing` such a list, and every context has `owl:Thing` as a subsumer,
/// so each of them would otherwise copy it. The first propagation of another expression
/// copies the shared list into the context, after which the list is the context's own.
#[derive(Clone)]
pub struct Props(PropList);

#[derive(Clone)]
enum PropList {
    Own(Vec<(Role, Ex)>),
    Shared(std::sync::Arc<super::index::SharedExist>),
}

// The shared list lies in the spare values of the own list's capacity, so that a context
// is no larger than it was with a plain vector.
const _: () = assert!(size_of::<Props>() == size_of::<Vec<(Role, Ex)>>());

impl Default for Props {
    fn default() -> Self {
        Props(PropList::Own(Vec::new()))
    }
}

impl Props {
    /// The entries the context's own allocation has room for, which is none while it
    /// reads a shared list.
    #[inline]
    pub fn capacity(&self) -> usize {
        match &self.0 {
            PropList::Own(own) => own.capacity(),
            PropList::Shared(_) => 0,
        }
    }

    /// The entries the context's own allocation takes before it grows.
    #[inline]
    fn spare(&self) -> usize {
        match &self.0 {
            PropList::Own(own) => own.capacity() - own.len(),
            PropList::Shared(_) => 0,
        }
    }

    /// Whether the context holds no propagation and no allocation for one, so that it
    /// can read a shared list.
    #[inline]
    pub fn unheld(&self) -> bool {
        matches!(&self.0, PropList::Own(own) if own.capacity() == 0)
    }

    /// Reads `list` in place of an own copy. The caller checks [`Props::unheld`].
    #[inline]
    pub(super) fn share(&mut self, list: &std::sync::Arc<super::index::SharedExist>) {
        debug_assert!(self.unheld());
        self.0 = PropList::Shared(std::sync::Arc::clone(list));
    }

    /// Whether the context reads a shared list.
    #[inline]
    pub(super) fn reads(&self, list: &std::sync::Arc<super::index::SharedExist>) -> bool {
        matches!(&self.0, PropList::Shared(old) if std::sync::Arc::ptr_eq(old,list))
    }

    pub fn is_shared(&self) -> bool {
        matches!(self.0, PropList::Shared(_))
    }

    #[inline]
    fn own_mut(&mut self, additional: usize) -> &mut Vec<(Role, Ex)> {
        if let PropList::Shared(list) = &self.0 {
            // A shared list has zero private capacity. Both the saturation
            // debit and the additive edit admit just the final buffer.
            let mut own = Vec::with_capacity(list.entries.len() + additional);
            own.extend_from_slice(&list.entries);
            self.0 = PropList::Own(own);
        }
        match &mut self.0 {
            PropList::Own(own) => own,
            PropList::Shared(_) => unreachable!("the shared list was copied"),
        }
    }

    #[inline]
    pub fn push(&mut self, p: (Role, Ex)) {
        self.own_mut(1).push(p);
    }

    #[inline]
    pub fn extend_from_slice(&mut self, ps: &[(Role, Ex)]) {
        self.own_mut(ps.len()).extend_from_slice(ps);
    }

    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.own_mut(additional).reserve(additional);
    }

    #[inline]
    pub fn reserve_exact(&mut self, additional: usize) {
        self.own_mut(additional).reserve_exact(additional);
    }
}

impl std::ops::Deref for Props {
    type Target = [(Role, Ex)];
    #[inline]
    fn deref(&self) -> &[(Role, Ex)] {
        match &self.0 {
            PropList::Own(own) => own,
            PropList::Shared(list) => &list.entries,
        }
    }
}

impl<'a> IntoIterator for &'a Props {
    type Item = &'a (Role, Ex);
    type IntoIter = std::slice::Iter<'a, (Role, Ex)>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The conclusions of one context.
#[derive(Default, Clone)]
pub struct State {
    pub init: bool,
    pub subs: Subs,
    pub bottom: bool,
    /// whether the context has an instance in every model
    pub real: bool,
    /// whether a stop or memory refusal cut an activation or flush short, so a partial
    /// answer still marks this context open
    pub interrupted: bool,
    /// choices derived by Tier D since the last bounds poll (kept inline to avoid boxing
    /// `DlSt` solely to count choices)
    pub dl_choices: u16,
    pub(super) r3: super::horn_rules::R3Progress,
    /// Pred replay candidates since the last poll, independent of work charges.
    pub(super) pred_replay_reads: u8,
    /// the negative existential restrictions whose filler is a subsumer, which a new
    /// backward link propagates to its source
    pub props: Props,
    /// the sources of backward links, by role
    pub back: Vec<(Role, Small<Ex>)>,
    /// the forward links, by role and target
    pub fwd: Small<(Role, Ex)>,
    /// the member of each disjointness set among the subsumers
    pub disj: FxHashMap<u32, Ex>,
    pub loops: Vec<Role>,
    /// what only contexts with individuals or functional data roles need
    pub extra: Option<Box<Extra>>,
}

/// The conclusions of a context that only individuals and functional data roles give.
#[derive(Default, Clone)]
pub struct Extra {
    /// the individuals among the subsumers, the root aside
    pub noms: Vec<Ex>,
    /// for an individual's context, the contexts whose instance it is
    pub members: Small<Ex>,
    /// the individuals that an instance has as `r`-successors, for the loops they close
    pub links: Vec<(Role, Ex)>,
    /// the data values that functional data roles make one
    pub groups: Vec<Group>,
    /// what the Horn rules keep
    pub horn: super::horn_rules::HornSt,
    /// what Tier D keeps, once the context has a clause that is not a unit
    pub dl: Option<Box<super::dl_rules::DlSt>>,
    /// the data atoms of the checker's components and their last evaluations
    pub dt: Vec<super::dt_sat::DtSt>,
}

/// Data successors of a context that functional data roles make one value: the
/// functional roles, the roles of the successors and the intersection of their ranges.
#[derive(Clone)]
pub struct Group {
    pub funs: Vec<Role>,
    pub roles: Vec<Role>,
    pub val: DataVal,
}

impl Extra {
    fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = std::mem::size_of::<Extra>()
            + self.noms.capacity() * 4
            + self.members.bytes()
            + self.links.capacity() * 8
            + self.groups.capacity() * std::mem::size_of::<Group>()
            + self.horn.bytes()
            + self.dl.as_ref().map_or(Ok(0), |d| d.bytes_poll(tick))?
            + self.dt.capacity() * std::mem::size_of::<super::dt_sat::DtSt>();
        for g in &self.groups {
            tick(1)?;
            total += (g.funs.capacity() + g.roles.capacity()) * 4 + g.val.owned_bytes();
        }
        for s in &self.dt {
            tick(1)?;
            total += s.held.capacity() * std::mem::size_of::<Ex>();
        }
        Ok(total)
    }
}

impl State {
    /// The bytes the state's tables and lists take, roughly.
    pub fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Cooperatively polled variant of [`State::bytes`], ticking `tick` across variable
    /// per-context lists.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.subs.bytes()
            + self.props.capacity() * 8
            + self.back.capacity() * std::mem::size_of::<(Role, Small<Ex>)>()
            + self.fwd.bytes()
            + table_bytes(self.disj.capacity(), 8)
            + self.loops.capacity() * 4;
        for (_, v) in &self.back {
            tick(1)?;
            total += v.bytes();
        }
        if let Some(x) = &self.extra {
            total += x.bytes_poll(tick)?;
        }
        Ok(total)
    }

    pub fn extra(&mut self) -> &mut Extra {
        self.extra.get_or_insert_with(Box::default)
    }

    /// The individuals among the context's subsumers, its root aside.
    pub fn noms(&self) -> &[Ex] {
        self.extra.as_ref().map_or(&[], |x| x.noms.as_slice())
    }

    /// Whether the state already holds a conclusion, so that a world over it or a
    /// congested delivery can drop the conclusion: the rules have applied to it, and
    /// every rule returns at once from a conclusion its state holds. A kind this does
    /// not answer is never held.
    pub fn holds(&self, c: &Concl) -> bool {
        match *c {
            Concl::Sub(d) => self.bottom || self.subs.contains(&d),
            // Leave prepaid messages for the recipient to retire or retain.
            Concl::TopChainSub(_) => false,
            Concl::Back(e, r) => self.back.iter().any(|(s, v)| *s == r && v.contains_ex(e)),
            Concl::Fwd(r, f) => self.fwd.contains(&(r, f)),
            Concl::Loop(r) => self.loops.contains(&r),
            Concl::Nom(k) => self
                .extra
                .as_ref()
                .is_some_and(|x| x.members.contains_ex(k)),
            Concl::Real(_) => self.real,
            Concl::LinkTo(r, n) => self
                .extra
                .as_ref()
                .is_some_and(|x| x.links.contains(&(r, n))),
            Concl::Hyp(a) => self
                .extra
                .as_ref()
                .and_then(|x| x.dl.as_ref())
                .is_some_and(|d| d.has_hyp(a)),
            Concl::RealBack(m) => self
                .extra
                .as_ref()
                .is_some_and(|x| x.horn.real_preds.contains(&m)),
            Concl::Singular => self.extra.as_ref().is_some_and(|x| x.horn.counted),
            Concl::Same(k) => self
                .extra
                .as_ref()
                .is_some_and(|x| x.horn.same.contains(&k)),
            Concl::SuccIn(..)
            | Concl::PredIn(..)
            | Concl::Succ(..)
            | Concl::DEdge(..)
            | Concl::PredC(..)
            | Concl::RPred(..)
            | Concl::HypL(..)
            | Concl::REdge(..)
            | Concl::RFact(..)
            | Concl::RMark(..)
            | Concl::RRet(..)
            | Concl::RReach(..) => false,
        }
    }

    /// Appends the messages of a run that the state does not hold, as [`State::holds`]
    /// answers. The run's backward links mostly share their role, whose sources it looks
    /// up once for each change of role, and its links take inlined probes of the
    /// context's tables (roadmap item 889).
    #[inline]
    fn add_new(&self, run: &[Concl], out: &mut Vec<Concl>) {
        let mut by: Option<(Role, Option<&Small<Ex>>)> = None;
        for &c in run {
            let held = match c {
                Concl::Back(e, r) => {
                    let srcs = match by {
                        Some((s, srcs)) if s == r => srcs,
                        _ => {
                            let srcs = self.back.iter().find(|(s, _)| *s == r).map(|(_, v)| v);
                            by = Some((r, srcs));
                            srcs
                        }
                    };
                    srcs.is_some_and(|v| v.contains_ex(e))
                }
                Concl::Fwd(r, f) => self.fwd.contains(&(r, f)),
                Concl::Sub(d) => self.bottom || self.subs.contains(&d),
                _ => self.holds(&c),
            };
            if !held {
                out.push(c);
            }
        }
    }

    /// Removes the backward links whose source `gone` answers true for.
    pub fn drop_links_where(&mut self, gone: impl Fn(Ex) -> bool) {
        let _ = self.drop_links_where_poll(gone, &mut |_| Ok::<(), ()>(()));
    }

    /// Cooperative polling variant of [`State::drop_links_where`]. On `Err`, the caller's
    /// dirty flag discards the kept state.
    pub fn drop_links_where_poll<E>(
        &mut self,
        gone: impl Fn(Ex) -> bool,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut write = 0usize;
        for read in 0..self.back.len() {
            tick(1)?;
            self.back[read].1.retain_poll(|&e| !gone(e), tick)?;
            if !self.back[read].1.list.is_empty() {
                if write != read {
                    self.back.swap(write, read);
                }
                write += 1;
            }
        }
        self.back.truncate(write);
        Ok(())
    }

    /// Removes what the state keeps of the contexts in `gone` as its predecessors,
    /// which a run that clears them does before they register again (roadmap item
    /// 753): their backward links, what the Horn rules were told of them, and DL
    /// predecessor registrations, polling `tick` across every list.
    pub fn drop_predecessors_poll(
        &mut self,
        gone: &FxHashSet<Ex>,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        self.drop_predecessors_where_poll(|e| gone.contains(&e), &mut |w| tick(w))
    }

    /// Removes what the state keeps of every predecessor context for which `gone`
    /// answers true, which a run that clears them does before they register again
    /// (roadmap item 753): their backward links and what the Horn and Tier D rules were
    /// told of them.
    #[allow(dead_code)]
    pub fn drop_predecessors_where(&mut self, gone: impl Fn(Ex) -> bool) {
        let _ = self.drop_predecessors_where_poll(gone, &mut |_| Ok::<(), ()>(()));
    }

    /// Cooperative polling variant of [`State::drop_predecessors_where`]. On `Err`, the
    /// caller's dirty flag discards the kept state.
    pub fn drop_predecessors_where_poll<E>(
        &mut self,
        gone: impl Fn(Ex) -> bool,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        self.drop_links_where_poll(&gone, tick)?;
        if let Some(x) = self.extra.as_mut() {
            x.members.retain_poll(|&m| !gone(m), tick)?;
            let h = &mut x.horn;
            h.pred_in.retain_poll(|&(m, _)| !gone(m), tick)?;
            if let Some(d) = h.dom.as_deref_mut() {
                d.told.retain_poll(|&(m, _)| !gone(m), tick)?;
            }
            for set in [&mut h.real_preds, &mut h.same, &mut h.told_singular] {
                set.retain_poll(|&m| !gone(m), tick)?;
            }
            if let Some(d) = x.dl.as_deref_mut() {
                d.drop_predecessors_poll(&gone, tick)?;
            }
        }
        Ok(())
    }

    /// Peak temporary scratch bytes needed by [`State::shift_contexts`] for this state when
    /// shifting dynamic context ids from `from` upward, polling `tick` across table scans.
    pub fn shift_scratch(
        &self,
        from: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<usize, super::Error> {
        match self.extra.as_ref().and_then(|x| x.dl.as_deref()) {
            Some(d) => d.shift_scratch(from, tick),
            None => Ok(0),
        }
    }

    /// Remaps each checker component id held by a kept context to its id in the new
    /// index, preserving its held atoms and last evaluation (roadmap item 753).
    #[allow(dead_code)]
    pub fn reindex_dt(&mut self, comp_map: &[Option<u32>]) {
        let _ = self.reindex_dt_poll(comp_map, &mut |_| Ok::<(), ()>(()));
    }

    /// Cooperative polling variant of [`State::reindex_dt`].
    pub fn reindex_dt_poll<E>(
        &mut self,
        comp_map: &[Option<u32>],
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Some(x) = self.extra.as_mut() {
            for s in &mut x.dt {
                tick(1)?;
                s.comp = comp_map[s.comp as usize]
                    .expect("kept context holds only unchanged checker components");
            }
        }
        Ok(())
    }

    /// Adds `delta` to every context id from `from` upward that the state names, the
    /// ids of the contexts that a saturation creates above the index's, when the index
    /// of the next run has `delta` more expressions (roadmap item 753). The subsumers,
    /// the fillers and the roles are expressions and roles of the index and stay.
    pub fn shift_contexts(
        &mut self,
        from: Ex,
        delta: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        fn any_poll<T>(
            list: &[T],
            pred: impl Fn(&T) -> bool,
            tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
        ) -> Result<bool, super::Error> {
            for x in list {
                tick(1)?;
                if pred(x) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        let up = |e: Ex| if e >= from { e + delta } else { e };
        for (_, srcs) in &mut self.back {
            if any_poll(&srcs.list, |&e| e >= from, tick)? {
                srcs.map_poll(up, tick)?;
            }
        }
        if any_poll(&self.fwd.list, |&(_, f)| f >= from, tick)? {
            self.fwd.map_poll(|(r, f)| (r, up(f)), tick)?;
        }
        if let Some(x) = self.extra.as_mut() {
            debug_assert!(
                x.noms.iter().all(|&n| n < from) && x.links.iter().all(|&(_, n)| n < from)
            );
            if let Some(d) = x.dl.as_deref_mut() {
                d.shift_contexts(from, delta, tick)?;
            }
            if any_poll(&x.members.list, |&e| e >= from, tick)? {
                x.members.map_poll(up, tick)?;
            }
            let h = &mut x.horn;
            debug_assert!(h.pending.is_empty() && h.merges.is_empty());
            h.forget_dominance();
            if h.real_parent != REAL_NONE && h.real_parent != REAL_ROOT && h.real_parent >= from {
                h.real_parent += delta;
            }
            if any_poll(&h.succ.list, |&(_, n)| n >= from, tick)? {
                h.succ.map_poll(|(r, n)| (r, up(n)), tick)?;
            }
            if any_poll(&h.succ_in.list, |&(n, _)| n >= from, tick)? {
                h.succ_in.map_poll(|(n, b)| (up(n), b), tick)?;
            }
            if any_poll(&h.pred_in.list, |&(m, _)| m >= from, tick)? {
                h.pred_in.map_poll(|(m, b)| (up(m), b), tick)?;
            }
            if let Some(d) = h.dom.as_deref_mut()
                && any_poll(&d.told.list, |&(m, n)| m >= from || n >= from, tick)?
            {
                d.told.map_poll(|(m, n)| (up(m), up(n)), tick)?;
            }
            for set in [&mut h.real_preds, &mut h.same, &mut h.told_singular] {
                if any_poll(&set.list, |&e| e >= from, tick)? {
                    set.map_poll(up, tick)?;
                }
            }
        }
        Ok(())
    }

    /// Recomputes the members of the disjointness sets among the subsumers, whose
    /// numbers the index of each run gives anew. An unsatisfiable context reads no
    /// membership again, so it keeps none: its subsumers hold `owl:Nothing` and the
    /// subsumer that gave it, whose memberships the saturation never recorded. The map
    /// grows only past [`State::disjoint_growth`], which the caller admits first.
    pub fn reindex_disjoint(&mut self, ix: &Index) {
        let mut noop = |_| Ok(());
        self.reindex_disjoint_poll(ix, &mut noop)
            .expect("noop poll never fails");
    }

    /// Like [`State::reindex_disjoint`], polling `tick` across subsumers and disjointness
    /// memberships so large maps remain cooperatively interruptible.
    pub fn reindex_disjoint_poll(
        &mut self,
        ix: &Index,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        self.disj.clear();
        if self.bottom {
            return Ok(());
        }
        let n = self.disjoint_members_poll(ix, tick)?;
        if n > self.disj.capacity() {
            // drop the old table before the new one is allocated
            self.disj = FxHashMap::default();
            self.disj.reserve(n);
        }
        for &d in &self.subs {
            tick(1)?;
            let members = ix.disjoint(d);
            #[cfg(test)]
            if members.len() > super::POLL_INVALIDATE {
                super::admission_test::hit(super::admission_test::Point::DisjointMembersStart);
            }
            for &s in members {
                tick(1)?;
                self.disj.entry(s).or_insert(d);
            }
            #[cfg(test)]
            if members.len() > super::POLL_INVALIDATE {
                super::admission_test::hit(super::admission_test::Point::DisjointMembersEnd);
            }
        }
        Ok(())
    }

    /// The memberships of the subsumers in the index's disjointness sets, a bound on the
    /// entries of the map that [`State::reindex_disjoint`] builds, polling `tick` per
    /// subsumer.
    fn disjoint_members_poll(
        &self,
        ix: &Index,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<usize, super::Error> {
        let mut total = 0usize;
        for &d in &self.subs {
            tick(1)?;
            total = total.saturating_add(ix.disjoint(d).len());
        }
        Ok(total)
    }

    /// The bytes of the table that [`State::reindex_disjoint`] allocates over `ix`, none
    /// when the map it has holds the memberships. A table reserved for `n` entries has
    /// at most `2n + 8` of capacity.
    pub fn disjoint_growth(&self, ix: &Index) -> usize {
        let mut noop = |_| Ok(());
        self.disjoint_growth_poll(ix, &mut noop)
            .expect("noop poll never fails")
    }

    /// Like [`State::disjoint_growth`], polling `tick` across the subsumer scan.
    pub fn disjoint_growth_poll(
        &self,
        ix: &Index,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<usize, super::Error> {
        if self.bottom {
            return Ok(0);
        }
        let n = self.disjoint_members_poll(ix, tick)?;
        if n <= self.disj.capacity() {
            Ok(0)
        } else {
            Ok(table_bytes(2 * n + 8, 8))
        }
    }

    /// The sources of backward links by one role.
    #[inline]
    fn back_by(&mut self, r: Role) -> &mut Small<Ex> {
        let at = match self.back.iter().position(|(s, _)| *s == r) {
            Some(at) => at,
            None => {
                self.back.push((r, Small::default()));
                self.back.len() - 1
            }
        };
        &mut self.back[at].1
    }
}

impl Ctx {
    /// Forgets the context's conclusions, so that the next saturation starts it again.
    pub fn clear(&self, dynamic: Option<&Dynamic>) {
        // Invalidation and orphan pruning run after workers, the template
        // cache and conditional worlds have retired. Only children can
        // still own this page. Retire its debit exactly once.
        let old = std::mem::take(&mut *self.st.lock());
        if let Subs::Compact(Compact::Layer(row)) = old.subs
            && let Some(page) = std::sync::Arc::into_inner(row.parent)
        {
            let d = dynamic.expect("template children belong to the dynamic table");
            let bytes = TemplatePage::bytes(&page.labels);
            let carried = page.generation != d.template_generation;
            drop(page);
            d.bytes.fetch_sub(bytes, Ordering::Relaxed);
            if carried {
                d.unadmitted_bytes.fetch_sub(bytes, Ordering::Relaxed);
            }
        }
        self.todo.lock().clear();
        self.started.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

/// A context: its state, its to-do list and whether a worker holds it.
#[derive(Default)]
pub struct Ctx {
    active: AtomicBool,
    /// whether the context's state is started, which [`State::init`] says under the
    /// state's lock, kept here so that the workers that take roots need not wait for
    /// that lock while the context is processed
    pub started: AtomicBool,
    pub todo: Mutex<Vec<Concl>>,
    pub st: Mutex<State>,
}

/// The contexts, by root expression.
pub type Contexts = Vec<OnceLock<Box<Ctx>>>;

/// Why a saturation stopped before its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Timeout,
    Memory {
        used: usize,
    },
    /// Tier D derived more conclusions than its bound, which is the run's own stop and
    /// not the caller's
    Work {
        work: usize,
        peak: usize,
    },
    /// Rooted constant merging discovered an unconditional unit constant equality in the
    /// root context and halted the prefix cleanly for a quotient restart
    #[cfg(test)]
    Merge {
        used: usize,
    },
    /// Rooted equality splitting selected a disjunctive constant equality in the root
    /// context and halted the prefix cleanly for a binary case split
    #[cfg(test)]
    Split {
        used: usize,
    },
}

/// Estimates the live overlap at a saturation check or after the workers have joined.
pub(super) fn live_memory(
    held: usize,
    waiting: usize,
    dynamic: Option<&Dynamic>,
    dl: Option<&super::dl_rules::DlRun>,
) -> Option<usize> {
    let queue = waiting.checked_mul(std::mem::size_of::<Concl>())?;
    held.checked_add(dynamic.map_or(0, Dynamic::unadmitted_bytes))?
        .checked_add(dl.map_or(0, |d| d.bytes()))?
        .checked_add(queue)
}

/// What bounds a saturation.
pub struct Bounds<'a> {
    pub threads: usize,
    pub deadline: Option<Instant>,
    pub max_memory: Option<usize>,
    /// polled while the saturation runs: true asks it to stop as cancelled
    pub cancelled: Option<&'a (dyn Fn() -> bool + Sync)>,
    /// told each growth of the estimated memory: false stops the run
    pub charge: Option<&'a (dyn Fn(usize) -> bool + Sync)>,
    /// the bytes held before the saturation starts
    pub base_memory: usize,
    /// the waiting messages already present when a pooled round starts
    pub base_queued: usize,
    /// the peak observed before this saturation
    pub peak_memory: usize,
    /// memory covered by successful pool charges before this saturation
    pub paid_memory: usize,
    /// the contexts of conjunctions that the Horn rules create, in a run with them
    pub dynamic: Option<&'a Dynamic>,
    /// what the contexts of Tier D share, in a run with it
    pub dl: Option<&'a super::dl_rules::DlRun>,
    /// whether a stop leaves every context's unapplied conclusions in its to-do list, for
    /// a partial answer
    pub partial: bool,
    /// whether a run of Tier D proceeds in steps ([`Run::steps`]), so that what it derives
    /// and where it passes its bound on derived conclusions do not depend on the threads
    /// (roadmap item 727)
    pub steps: bool,
}

const STOP_NONE: u8 = 0;
#[cfg(test)]
pub(super) const STOP_SPLIT: u8 = 1;
#[cfg(test)]
pub(super) const STOP_MERGE: u8 = 2;
pub(super) const STOP_CANCEL: u8 = 3;
const STOP_TIMEOUT: u8 = 4;
const STOP_MEMORY: u8 = 5;
const STOP_WORK: u8 = 6;

#[inline]
fn is_external_stop(s: u8) -> bool {
    matches!(s, STOP_CANCEL | STOP_TIMEOUT | STOP_MEMORY | STOP_WORK)
}

struct MemLedger {
    /// exact committed held bytes (never contains uncommitted or abandoned debits)
    committed: usize,
    /// exact waiting message count, serialized with `committed`
    queued: isize,
    /// exact monotonic high-water mark of committed `live_memory(...)`
    committed_peak: usize,
    /// true iff committed arithmetic or committed `live_memory` overflowed `usize`
    #[cfg(test)]
    committed_overflow: bool,
    /// caller-charged peak credit
    paid: usize,
}

/// The conclusions a worker applies between checks of the bounds.
const CHECK_EVERY: usize = 4096;
/// The messages a worker sends between checks of the bounds.
const SEND_EVERY: usize = 16_384;
/// The bytes counted for each stored conclusion.
pub const CONCLUSION_BYTES: usize = 16;
/// The roots a worker takes from the shared list at a time.
const ROOT_CHUNK: usize = 64;
/// The roots a worker activates before the contexts they woke.
const ROOTS_PER_ROUND: usize = 1024;
/// The bytes counted for each context a saturation starts.
pub const CONTEXT_BYTES: usize = 320;
/// The messages a worker's outbox holds before it delivers them.
const OUTBOX: usize = 4096;
/// The messages that the runs of an outbox may stand for before it delivers them, those
/// that several destinations share counted for each
const OUTBOX_TOTAL: usize = 16 * OUTBOX;
/// One recipient can receive a large duplicate batch long before the
/// aggregate of all workers reaches the global congestion threshold.
const HOT_DESTINATION: usize = OUTBOX / 4;
/// The clauses of Tier D a context processes between checks of the bounds.
const DL_CLAUSES: usize = 256;
/// The contexts a step of [`Run::steps`] activates.
pub(super) const STEP_CONTEXTS: usize = 4096;
/// The conclusions of Tier D after which an activation of a run in steps processes no
/// further clause.
const STEP_WORK: usize = 4096;
/// The contexts from which the workers activate a step together, whatever the last
/// step took.
const STEP_PARALLEL: usize = if cfg!(test) { 2 } else { 128 };
/// The time of a step's activations from which the workers activate the next step
/// together, when it has two contexts or more.
const STEP_HEAVY: Duration = Duration::from_micros(if cfg!(test) { 0 } else { 150 });
/// The messages from which the workers deliver a step's messages together.
const STEP_MESSAGES: usize = if cfg!(test) { 1 } else { 4096 };
/// The bytes of waiting messages below which a saturation never counts as congested.
const CONGESTED_BYTES: usize = 256 << 20;
/// The roots from which a saturation on several threads starts them all at once.
const EAGER_ROOTS: usize = if cfg!(test) { 64 } else { 4096 };
/// How long the first worker of a smaller saturation runs before the others start, so
/// that a run that ends sooner pays for no thread (roadmap item 709), until a start in
/// the process has measured what starting them costs ([`Starts`]).
const LAZY_START: Duration = Duration::from_micros(if cfg!(test) { 0 } else { 500 });
/// The least time the first worker runs alone once a start has been measured.
const LAZY_MIN: Duration = Duration::from_micros(if cfg!(test) { 0 } else { 20 });
/// The least time the first worker runs alone before it wakes kept threads, for each
/// helper it would wake. A wake takes the first worker 9 to 21 us, but a saturation that
/// ends soon after it takes about 5 us longer for each woken helper, 32 to 40 us with
/// seven and 12 to 15 us with three on a Boat worker, so the first worker waits about that
/// long before a wake (roadmap item 819).
const LAZY_WAKE_EACH: Duration = Duration::from_micros(if cfg!(test) { 0 } else { 6 });

/// The bounds of the first worker's waits, which [`lazy_waits`] takes as a parameter so
/// that the tests can give it those of a release build.
#[derive(Clone, Copy)]
struct LazyBounds {
    /// the wait before the process has measured a start
    first: Duration,
    /// the least wait once it has
    min: Duration,
    /// the least wait before a wake, for each helper it wakes
    wake_each: Duration,
}

const LAZY_BOUNDS: LazyBounds = LazyBounds {
    first: LAZY_START,
    min: LAZY_MIN,
    wake_each: LAZY_WAKE_EACH,
};

/// What the first worker of the process's last saturations took to start their helpers,
/// in nanoseconds, and 0 before any such start. A start that woke kept threads costs 9 to
/// 21 us and one that started new threads 60 to 165 us on a warm process, so a start of
/// each kind keeps its own record, and a start that did some of each records neither
/// (roadmap items 720 and 819).
pub(super) struct Starts {
    /// the last start that woke kept threads for all of its helpers
    wake: AtomicU64,
    /// the last start that started a new thread for each of its helpers
    spawn: AtomicU64,
}

impl Starts {
    pub(super) const fn new() -> Self {
        Starts {
            wake: AtomicU64::new(0),
            spawn: AtomicU64::new(0),
        }
    }

    /// Records a start that took `took` and found its threads as `found` says.
    fn record(&self, found: (bool, bool), took: Duration) {
        let ns = took.as_nanos().clamp(1, u128::from(u64::MAX)) as u64;
        match found {
            (true, false) => self.wake.store(ns, Ordering::Relaxed),
            (false, true) => self.spawn.store(ns, Ordering::Relaxed),
            _ => {}
        }
    }

    /// Whether a start has been recorded.
    #[cfg(test)]
    pub(super) fn recorded(&self) -> bool {
        self.wake_ns() > 0 || self.spawn_ns() > 0
    }

    /// The record of the last wake.
    #[cfg(test)]
    pub(super) fn wake_ns(&self) -> u64 {
        self.wake.load(Ordering::Relaxed)
    }

    /// The record of the last spawn.
    #[cfg(test)]
    pub(super) fn spawn_ns(&self) -> u64 {
        self.spawn.load(Ordering::Relaxed)
    }

    /// The waits of [`lazy_waits`] for the records and `helpers` helpers.
    fn waits(&self, helpers: usize) -> (Duration, Duration) {
        lazy_waits(
            self.wake.load(Ordering::Relaxed),
            self.spawn.load(Ordering::Relaxed),
            helpers,
            LAZY_BOUNDS,
        )
    }
}

/// Where the saturations of the process record their starts of the helpers.
static STARTS: Starts = Starts::new();

/// What the first worker of a saturation on several threads holds until it starts the
/// helpers.
#[derive(Clone, Copy)]
struct Others<'a> {
    /// starts the helpers and tells whether it did, where `false` starts them only when
    /// enough kept threads wait for them all
    start: &'a dyn Fn(bool) -> bool,
    /// how many helpers it starts
    helpers: usize,
}

/// How long the first worker of a saturation on several threads runs before it wakes
/// kept threads for its `helpers` helpers, and before it starts new threads for them,
/// from the last wake and the last spawn the process recorded. Each wait is as long as
/// that kind of start costs, so that a run that ends sooner pays for no start, and one
/// that runs longer waits no longer than the start costs it. A spawn costs what the last
/// one took. A wake costs what the last one took and at least `wake_each` for each helper,
/// which is what a wake adds to a saturation that ends soon after it, and it never waits
/// longer than a spawn. With no wake recorded a wake waits as long as a spawn.
fn lazy_waits(wake_ns: u64, spawn_ns: u64, helpers: usize, b: LazyBounds) -> (Duration, Duration) {
    let spawn = match spawn_ns {
        0 => b.first,
        ns => Duration::from_nanos(ns).max(b.min).min(b.first),
    };
    let floor = b
        .wake_each
        .saturating_mul(u32::try_from(helpers).unwrap_or(u32::MAX));
    let wake = match wake_ns {
        0 => spawn,
        ns => Duration::from_nanos(ns).max(floor).max(b.min).min(spawn),
    };
    (wake, spawn)
}

/// The most activations between two looks of the first worker at the clock before the
/// helpers start.
const LAZY_STRIDE: u32 = 16;

/// The first worker's wait for [`lazy_waits`]. A Horn or disjunctive activation can take
/// tens of microseconds, so a look at the clock every [`LAZY_STRIDE`] activations could
/// start the helpers hundreds of microseconds late (roadmap item 720), while a look after
/// every activation costs a small saturation of fast ones a clock read each (roadmap item
/// 819). The worker therefore looks again after about a quarter of the remaining wait at
/// the rate of the activations since its last look, and after at most [`LAZY_STRIDE`]
/// activations.
///
/// The rate since the last look, not the rate since the start, sets the next stride, so a
/// run of slow activations after many fast ones shortens the stride at the next look. The
/// stride in force when the activations slow down, and the one after it, still come from
/// a faster rate, so a wait whose activations slow down within its last two strides can
/// end up to [`LAZY_STRIDE`] of the slower activations late.
///
/// The clock first waits as long as a wake of kept threads, and the first worker then
/// starts the helpers if enough kept threads wait for them. Otherwise it extends the wait
/// to that of a spawn of new threads, after which the helpers start whatever the pool
/// holds.
struct LazyClock {
    began: Instant,
    /// the wait in force
    wait: Duration,
    /// the wait before a spawn, which [`LazyClock::extend`] puts in force
    spawn: Duration,
    /// the activations since `began`
    done: u32,
    /// the activation after which the worker looks at the clock
    next: u32,
    /// the activations and the time since `began` at the last look
    looked: (u32, Duration),
    /// the time since `began` at the last look, also at the look that came due
    seen: Duration,
}

impl LazyClock {
    /// A clock whose waits before a wake and before a spawn are `waits`.
    fn new((wake, spawn): (Duration, Duration)) -> Self {
        LazyClock {
            began: Instant::now(),
            wait: wake,
            spawn: spawn.max(wake),
            done: 0,
            next: 1,
            looked: (0, Duration::ZERO),
            seen: Duration::ZERO,
        }
    }

    /// Counts an activation and tells whether the wait is over.
    fn due(&mut self) -> bool {
        let began = self.began;
        self.tick(|| began.elapsed())
    }

    /// [`LazyClock::due`] with `spent` for the time since `began`, which the tests drive.
    #[inline]
    fn tick(&mut self, spent: impl FnOnce() -> Duration) -> bool {
        self.done = self.done.saturating_add(1);
        if self.done < self.next {
            return false;
        }
        let spent = spent();
        self.seen = spent;
        if spent >= self.wait {
            return true;
        }
        let (at, then) = self.looked;
        self.looked = (self.done, spent);
        let each = spent.saturating_sub(then).as_nanos() / u128::from((self.done - at).max(1));
        let left = (self.wait - spent).as_nanos();
        let stride = left
            .checked_div(each.saturating_mul(4))
            .map_or(LAZY_STRIDE, |n| n.clamp(1, u128::from(LAZY_STRIDE)) as u32);
        self.next = self.done.saturating_add(stride);
        false
    }

    /// Whether the last look came after the wait before a spawn, so that a look past both
    /// waits starts the helpers at once rather than one activation later.
    fn at_spawn(&self) -> bool {
        self.seen >= self.spawn
    }

    /// Puts the wait before a spawn in force, and looks at the clock again after the
    /// next activation.
    fn extend(&mut self) {
        self.wait = self.spawn;
        self.next = self.done.saturating_add(1);
    }
}

#[cfg(test)]
mod lazy_clock_tests {
    use super::*;

    /// Runs a clock of `wait` on activations that take `pace(i)` each, the first being
    /// `i = 0`, on a simulated clock, and returns the time when it came due, the
    /// activations it took and the looks at the clock.
    fn run(wait: Duration, pace: impl Fn(u32) -> Duration) -> (Duration, u32, u32) {
        let mut c = LazyClock::new((wait, wait));
        let mut now = Duration::ZERO;
        let mut looks = 0;
        for i in 0.. {
            now += pace(i);
            let due = c.tick(|| {
                looks += 1;
                now
            });
            assert!(c.next - c.done <= LAZY_STRIDE);
            if due {
                return (now, i + 1, looks);
            }
            assert!(i < 10_000_000, "the clock never came due");
        }
        unreachable!()
    }

    #[test]
    fn no_wait_is_due_after_the_first_activation() {
        let mut c = LazyClock::new((Duration::ZERO, Duration::ZERO));
        assert!(c.due());
        assert!(c.at_spawn());
        assert_eq!(
            run(Duration::ZERO, |_| Duration::from_micros(1)),
            (Duration::from_micros(1), 1, 1)
        );
    }

    /// Fast activations at a steady pace make the worker look at the clock about every
    /// [`LAZY_STRIDE`] activations, and it comes due at the activation that ends the wait.
    #[test]
    fn fast_activations_look_every_stride_and_end_with_the_wait() {
        let wait = Duration::from_millis(20);
        let each = Duration::from_micros(1);
        let (at, acts, looks) = run(wait, |_| each);
        assert!(at >= wait && at - wait < each, "due at {at:?}");
        assert_eq!(acts, 20_000);
        assert!(looks < acts / 8, "{looks} looks in {acts} activations");
    }

    /// Slow activations, such as those of the Horn and disjunctive rules, make the worker
    /// look after each one once little of the wait is left.
    #[test]
    fn slow_activations_look_after_each_one() {
        let wait = Duration::from_millis(5);
        let each = Duration::from_micros(800);
        let (at, acts, looks) = run(wait, |_| each);
        assert!(at >= wait && at - wait < each, "due at {at:?}");
        assert_eq!((acts, looks), (7, 7));
    }

    /// Slow activations after many fast ones shorten the stride from the next look, so
    /// the worker comes due within one slow activation of the wait. A stride from the
    /// rate since the start would stay at [`LAZY_STRIDE`] past the wait, since the fast
    /// activations keep that rate low.
    #[test]
    fn slow_activations_after_fast_ones_end_with_the_wait() {
        let wait = Duration::from_millis(10);
        let slow = Duration::from_micros(200);
        let (at, _, _) = run(wait, |i| {
            if i < 2000 {
                Duration::from_micros(1)
            } else {
                slow
            }
        });
        assert!(
            at >= wait && at - wait < slow,
            "due {:?} after the wait",
            at - wait
        );
    }

    /// A slowdown within the last strides of the wait can make the worker come due at
    /// most [`LAZY_STRIDE`] slow activations late, the bound that the doc comment of
    /// [`LazyClock`] states.
    #[test]
    fn a_late_slowdown_ends_at_most_a_stride_late() {
        let wait = Duration::from_millis(1);
        let slow = Duration::from_micros(200);
        for from in (900..1000).step_by(7) {
            let (at, _, _) = run(wait, |i| {
                if i < from {
                    Duration::from_micros(1)
                } else {
                    slow
                }
            });
            assert!(at >= wait, "from {from}");
            assert!(
                at - wait <= slow * LAZY_STRIDE,
                "from {from}: due {:?} after the wait",
                at - wait
            );
        }
    }

    const US: Duration = Duration::from_micros(1);

    /// The bounds of a release build, which the tests' own bounds of 0 would hide.
    const RELEASE: LazyBounds = LazyBounds {
        first: Duration::from_micros(500),
        min: Duration::from_micros(20),
        wake_each: Duration::from_micros(6),
    };

    #[test]
    fn lazy_waits_follow_the_records_of_each_kind_of_start() {
        // seven helpers, as on eight threads
        let w =
            |wake_us: u64, spawn_us: u64| lazy_waits(wake_us * 1000, spawn_us * 1000, 7, RELEASE);
        // nothing recorded: the first wait for both
        assert_eq!(w(0, 0), (500 * US, 500 * US));
        // a spawn recorded, and no wake: a wake waits as long as a spawn
        assert_eq!(w(0, 90), (90 * US, 90 * US));
        assert_eq!(w(0, 5), (20 * US, 20 * US));
        assert_eq!(w(0, 900), (500 * US, 500 * US));
        // a fast wake recorded: the wake waits 6 us for each helper, and a spawn as long
        // as the last spawn took, so that a pool that has ended its threads does not start
        // new ones after a wait as short as a wake's
        assert_eq!(w(17, 90), (42 * US, 90 * US));
        assert_eq!(w(60, 90), (60 * US, 90 * US));
        // a wake never waits longer than a spawn
        assert_eq!(w(120, 90), (90 * US, 90 * US));
        assert_eq!(w(17, 30), (30 * US, 30 * US));
        // a wake recorded before any spawn, as a test's own record can hold
        assert_eq!(w(17, 0), (42 * US, 500 * US));
        // three helpers, as on four threads: 18 us for the helpers, below the least wait
        let w3 =
            |wake_us: u64, spawn_us: u64| lazy_waits(wake_us * 1000, spawn_us * 1000, 3, RELEASE);
        assert_eq!(w3(8, 45), (20 * US, 45 * US));
        assert_eq!(w3(30, 45), (30 * US, 45 * US));
        // fifteen helpers, as on sixteen threads
        assert_eq!(
            lazy_waits(17_000, 200_000, 15, RELEASE),
            (90 * US, 200 * US)
        );
    }

    /// A clock that comes due at the wait before a wake extends to the wait before a
    /// spawn, as the first worker does when too few kept threads wait.
    #[test]
    fn a_clock_extends_from_the_wake_wait_to_the_spawn_wait() {
        let mut c = LazyClock::new(lazy_waits(17_000, 90_000, 7, RELEASE));
        assert!(!c.at_spawn());
        let mut now = Duration::ZERO;
        let mut due = Vec::new();
        for _ in 0..200 {
            now += US;
            if c.tick(|| now) {
                due.push((now, c.at_spawn()));
                if c.at_spawn() {
                    break;
                }
                c.extend();
            }
        }
        assert_eq!(due, vec![(42 * US, false), (90 * US, true)]);
        // a clock whose waits are equal comes due at the spawn wait
        let mut c = LazyClock::new(lazy_waits(0, 90_000, 7, RELEASE));
        assert!(c.tick(|| 90 * US));
        assert!(c.at_spawn());
        // one look past both waits, as after a slow first activation, is at the spawn
        // wait, so that the first worker starts new threads without waiting on
        let mut c = LazyClock::new(lazy_waits(17_000, 90_000, 7, RELEASE));
        assert!(c.tick(|| 120 * US));
        assert!(c.at_spawn());
        // and one look between them is not
        let mut c = LazyClock::new(lazy_waits(17_000, 90_000, 7, RELEASE));
        assert!(c.tick(|| 60 * US));
        assert!(!c.at_spawn());
    }

    /// Only a start whose helpers all woke kept threads, or all started new ones, sets a
    /// record, so that a mixed start's time misleads neither wait.
    #[test]
    fn lazy_records_keep_pure_starts_only() {
        let s = Starts::new();
        s.record((true, true), 30 * US);
        assert_eq!((s.wake_ns(), s.spawn_ns()), (0, 0));
        s.record((true, false), 17 * US);
        assert_eq!((s.wake_ns(), s.spawn_ns()), (17_000, 0));
        s.record((false, true), 90 * US);
        assert_eq!((s.wake_ns(), s.spawn_ns()), (17_000, 90_000));
        s.record((true, true), 40 * US);
        s.record((false, false), 40 * US);
        assert_eq!((s.wake_ns(), s.spawn_ns()), (17_000, 90_000));
        assert!(s.recorded());
    }
}

#[cfg(test)]
thread_local! {
    /// Makes the saturations this thread starts count as congested from the start, so
    /// that the tests reach the delivery of congested runs.
    pub(super) static ALWAYS_CONGESTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Where the saturations this thread starts record their starts of the helpers in
    /// place of [`STARTS`], so that a test sees its own.
    pub(super) static STARTED_IN: std::cell::Cell<Option<&'static Starts>> = const { std::cell::Cell::new(None) };
    /// What this thread is in a saturation that runs now: 0 outside one, [`FIRST_WORKER`]
    /// and [`HELPER`] in a run without steps, [`STEP_CALLER`] and [`STEP_HELPER`] in a run
    /// in steps, so that a test's callback knows where it is called.
    pub(super) static WORKER: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    /// Lets helpers pick up a context before the calling worker in differential test runs.
    static FORCE_HELPER_WORK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn with_force_helper_work<T>(run: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_HELPER_WORK.with(|f| f.set(self.0));
        }
    }
    let prev = FORCE_HELPER_WORK.with(|f| f.replace(true));
    let _reset = Reset(prev);
    run()
}
#[cfg(test)]
pub(super) const FIRST_WORKER: u8 = 1;
#[cfg(test)]
pub(super) const HELPER: u8 = 2;
#[cfg(test)]
pub(super) const STEP_CALLER: u8 = 3;
#[cfg(test)]
pub(super) const STEP_HELPER: u8 = 4;

// Zero is a free link. END terminates either list, including the empty list.
const END: u64 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activation {
    Immediate,
    Settle,
    Permit,
}

#[cfg(test)]
thread_local! {
    static TEST_S1A: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
    pub(super) static R3S: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub(super) fn r3s_enabled() -> bool {
    #[cfg(test)]
    return R3S.get();
    #[cfg(not(test))]
    {
        true
    }
}

/// A subsumption established before the first R3 stratum remains true as more
/// links arrive. Freeze these proofs once, while the last worker owns the only
/// busy credit. No activation reads another context's mutable state.
#[derive(Default)]
struct SuccessorProofs {
    at: Vec<usize>,
    labels: Vec<Ex>,
}

impl SuccessorProofs {
    fn row(&self, e: Ex) -> &[Ex] {
        let i = e as usize;
        if i < self.at.len().saturating_sub(1) {
            &self.labels[self.at[i]..self.at[i + 1]]
        } else {
            &[]
        }
    }
    fn bytes(&self) -> usize {
        self.at.capacity() * size_of::<usize>() + self.labels.capacity() * size_of::<Ex>()
    }
}

/// Frozen proof rows and R3 filler lists mostly contain distinct ids.
/// Partition by swapping each id with the first one at or above the
/// pivot, even on a miss. Two such ids can trade places freely. This
/// avoids a branch on every comparison. Recurse on the shorter half
/// and fall back to the three-way sort for duplicates or deep partitions.
pub(super) fn sort_expression_ids(
    row: &mut [Ex],
    tick: &mut impl FnMut(usize) -> Result<(), ()>,
) -> Result<(), ()> {
    let depth = 2 * (usize::BITS - row.len().leading_zeros());
    partition_ids(row, depth, tick)
}

fn partition_ids(
    mut row: &mut [Ex],
    mut depth: u32,
    tick: &mut impl FnMut(usize) -> Result<(), ()>,
) -> Result<(), ()> {
    while row.len() > 12 {
        let last = row.len() - 1;
        let mid = row.len() / 2;
        let (a, b, c) = (row[0], row[mid], row[last]);
        if depth == 0 || a == b || b == c || a == c {
            return super::dl_rules::sort_polled_keys(row, tick);
        }
        depth -= 1;
        let pivot = a.max(b).min(a.min(b).max(c));
        row.swap(
            if pivot == b {
                mid
            } else if pivot == a {
                0
            } else {
                last
            },
            last,
        );
        let mut boundary = 0;
        for i in 0..last {
            tick(1)?;
            let small = row[i] < pivot;
            row.swap(boundary, i);
            boundary += usize::from(small);
        }
        row.swap(boundary, last);
        let (left, right) = row.split_at_mut(boundary);
        let right = &mut right[1..];
        let (small, large) = if left.len() < right.len() {
            (left, right)
        } else {
            (right, left)
        };
        partition_ids(small, depth, tick)?;
        row = large;
    }
    for i in 1..row.len() {
        tick(1)?;
        let mut j = i;
        while j > 0 && row[j - 1] > row[j] {
            tick(1)?;
            row.swap(j - 1, j);
            j -= 1;
        }
    }
    Ok(())
}

impl Run<'_> {
    fn proof_poll(&self) -> bool {
        if self.stopped() {
            return false;
        }
        // During a step the shared count includes arbitrary prefixes of
        // peer activations. Only the driver compares it after delivery.
        if !self.steps && self.bounds.dl.is_some_and(|d| d.over_work()) {
            self.halt(STOP_WORK);
            return false;
        }
        if self.bounds.deadline.is_some_and(super::deadline_passed) {
            self.halt(STOP_TIMEOUT);
            return false;
        }
        if self.bounds.cancelled.is_some_and(|f| f()) {
            self.halt(STOP_CANCEL);
            return false;
        }
        true
    }

    #[cfg(test)]
    fn freeze_proofs(&self) -> Option<SuccessorProofs> {
        self.freeze_proofs_inner(false)
    }
}

mod freeze;

// The key is a static expression in this run's one frozen generation.
// Collisions decline rather than replacing a page still held by children.
type TemplateSlot = OnceLock<(Ex, std::sync::Arc<TemplatePage>)>;
type Templates = OnceLock<Vec<TemplateSlot>>;
const TEMPLATE_SLOTS: usize = 4096;
const TEMPLATE_BYTES: usize = TEMPLATE_SLOTS * size_of::<TemplateSlot>();

impl Run<'_> {
    // The canonical, range-adjusted core directly entails each remaining
    // conjunct. Do not reason backwards through a pruned conjunct or a
    // recursive existential. A static row containing its own root excludes
    // the optional expansions for unstarted automaton states.
    fn template<'r>(
        &'r self,
        core: &[Ex],
        st: &mut State,
        out: &mut Out<'_, '_>,
    ) -> Option<&'r [Ex]> {
        let cache = self.templates.as_ref()?;
        let proofs = self.proofs.get()?;
        let dynamic = self.dynamic?;
        if dynamic.template_generation == usize::MAX
            || !st.subs.is_empty()
            || st.bottom
            || !self.proof_poll()
        {
            return None;
        }
        let mut donor = None;
        let mut labels = &[][..];
        for (i, &e) in core.iter().enumerate() {
            if i % 32 == 31 && !self.proof_poll() {
                return None;
            }
            let row = proofs.row(e);
            if row.len() > labels.len().max(SUBS_LIST)
                && row.binary_search(&e).is_ok()
                && row.binary_search(&BOTTOM).is_err()
            {
                donor = Some(e);
                labels = row;
            }
        }
        let key = donor?;
        let index = key as usize % TEMPLATE_SLOTS;
        let layer = out.optional_debit(size_of::<Layer>())?;
        if cache.get().and_then(|slots| slots[index].get()).is_none() {
            let bytes = TemplatePage::bytes(labels);
            let page = out.optional_debit(bytes)?;
            let mut copy = Vec::with_capacity(labels.len());
            for chunk in labels.chunks(32) {
                if !self.proof_poll() {
                    return None;
                }
                copy.extend_from_slice(chunk);
            }
            if cache.get().is_none() {
                let grant = out.optional_debit(TEMPLATE_BYTES)?;
                let mut slots = Vec::with_capacity(TEMPLATE_SLOTS);
                for i in 0..TEMPLATE_SLOTS {
                    if i % 32 == 31 && !self.proof_poll() {
                        return None;
                    }
                    slots.push(OnceLock::new());
                }
                if cache.set(slots).is_ok() {
                    grant.keep();
                }
            }
            if cache.get()?[index]
                .set((
                    key,
                    std::sync::Arc::new(TemplatePage {
                        labels: copy,
                        generation: dynamic.template_generation,
                    }),
                ))
                .is_ok()
            {
                // Each published page has a reader in the append-only
                // dynamic table. Its bytes are a subset of the checked
                // run debit. Transfer them once, including both Arc counts.
                dynamic.bytes.fetch_add(bytes, Ordering::Relaxed);
                page.keep();
            }
        }
        let slot = &cache.get()?[index];
        let (id, parent) = slot.get()?;
        if *id != key {
            return None;
        }
        st.subs = Subs::Compact(Compact::Layer(Box::new(Layer {
            parent: parent.clone(),
            visible: 0,
            delta: Subs::default(),
        })));
        layer.keep();
        Some(&parent.labels)
    }
}

struct Run<'a> {
    assembly_work: Option<&'a AtomicUsize>,
    ix: &'a Index,
    ctx: &'a Contexts,
    /// the subsumers that every context has beyond the index's: the facts of universal
    /// roles found by earlier rounds
    universal: &'a [Ex],
    /// the roots, which the workers take in chunks from `next_root` on
    roots: &'a [Ex],
    next_root: AtomicUsize,
    queue: Mutex<Vec<Ex>>,
    ready: Condvar,
    /// the contexts in the shared queue and the workers that are not idle, which hold
    /// the other active contexts on their stacks or in their outboxes: the saturation
    /// ends when it is 0. A worker that wakes a context keeps it, so this changes only
    /// when contexts go to the shared queue and when a worker goes idle.
    pending: AtomicUsize,
    // Unclaimed released permits also have credits. Held flushes do not.
    r3s: bool,
    // A context can be active while it waits on a flush list. Keep the links
    // independent of its state lock and allocate segments only on the first hold.
    proofs: OnceLock<SuccessorProofs>,
    compact: bool,
    templates: Option<Templates>,
    r3_links: [OnceLock<Box<[AtomicU64]>>; 32],
    held_head: AtomicU64,
    released_head: AtomicU64,
    held_n: AtomicUsize,
    #[cfg(test)]
    strata: AtomicUsize,
    /// the workers waiting for the queue
    idle: AtomicUsize,
    stop: AtomicU8,
    /// the estimated bytes of the stored conclusions and the index
    memory: AtomicUsize,
    /// the messages waiting in to-do lists, which count as memory while they wait
    queued: AtomicIsize,
    /// the most memory counted so far (including attempted diagnostic peaks)
    peak: AtomicUsize,
    /// the highest memory estimate accepted by limits and pool charges
    admitted_peak: AtomicUsize,
    /// whether this round maintains `admitted_peak` (only capped/pooled EL rounds that can
    /// trigger optional-tracking fallback; false avoids extra atomics on plain saturation)
    track_admitted_peak: bool,
    /// whether committed memory and queued updates serialize through `admission`
    /// (true on bounded, pooled, or Tier D runs; false preserves lock-free EL/Horn fast path)
    serialized_admission: bool,
    /// per-worker pre-admitted memory slab on multi-threaded Horn/EL runs (0 disables caching)
    credit_slab: usize,
    /// The initial live estimate includes the deferred profile index.
    /// Polls need the ledger again if unadmitted dynamic bytes change.
    initial_dynamic: usize,
    /// single-serialized memory/queue/paid ledger for bounded, pooled, and Tier D runs
    admission: Mutex<MemLedger>,
    applied: AtomicUsize,
    /// whether a context derived an individual other than its root
    merged: AtomicBool,
    /// whether the workers send through outboxes, which they do when there are several,
    /// and which one worker starts doing once the run is congested, so that its messages
    /// reach the delivery filter (roadmap item 721)
    batch: AtomicBool,
    /// whether the rules run without those of individuals and functional data roles
    plain: bool,
    /// whether the rules are those of Tier H
    horn: bool,
    /// whether the rules are those of Tier D
    disj: bool,
    /// whether the run proceeds in steps, [`Bounds::steps`] in a run of Tier D
    steps: bool,
    dynamic: Option<&'a Dynamic>,
    bounds: &'a Bounds<'a>,
    track: Option<ElTrack<'a>>,
    /// where the run records its starts of the helpers, [`STARTS`] outside tests
    started: &'static Starts,
    #[cfg(test)]
    always_congested: bool,
    #[cfg(test)]
    helper_ran: AtomicBool,
    #[cfg(test)]
    helper_worked: AtomicBool,
}

/// What the workers of a run in steps share ([`Run::steps`]).
struct Steps {
    /// the contexts of the step
    frontier: RwLock<Vec<Ex>>,
    /// the next place of the frontier to activate
    next: AtomicUsize,
    /// what each worker's activations left
    outs: Vec<RwLock<StepOut>>,
    /// the contexts each worker's deliveries woke
    woke: Vec<Mutex<Vec<Ex>>>,
    /// the step's activations that sent messages, by place in the frontier: the place,
    /// the worker, and the range of the worker's messages
    order: RwLock<Vec<(u32, u32, usize, usize)>>,
    /// the phase the helpers take part in
    gate: Mutex<Gate>,
    /// tells the helpers that a phase opened
    opened: Condvar,
    /// tells the calling thread that the last helper left a phase
    left: Condvar,
}

/// Where the helpers of a run in steps are. The calling thread opens a phase for them
/// and waits until each has left it. A helper leaves a phase when it unwinds too, and
/// the calling thread releases the helpers when it unwinds, so that a panic in one
/// worker ends the run and is not waited for.
struct Gate {
    /// counts the phases opened, so that a helper takes each once
    round: u64,
    /// what the helpers do in the phase
    phase: u8,
    /// the helpers that have not left the phase
    busy: usize,
    /// whether a helper panicked
    failed: bool,
}

const STEP_ACTIVATE: u8 = 0;
const STEP_DELIVER: u8 = 1;
const STEP_DONE: u8 = 2;

/// Stops the run when its thread unwinds, so that the other workers of the saturation
/// end and the panic reaches the caller. A worker that panicked was otherwise waited for
/// without end.
struct HaltOnPanic<'r, 'a>(&'r Run<'a>, bool);

impl<'r, 'a> HaltOnPanic<'r, 'a> {
    fn new(run: &'r Run<'a>) -> Self {
        HaltOnPanic(run, std::thread::panicking())
    }
}

impl Drop for HaltOnPanic<'_, '_> {
    fn drop(&mut self) {
        if unwinds(self.1) {
            self.0.halt(STOP_CANCEL);
        }
    }
}

/// Publishes a charge or cancellation panic before another worker can enter admission.
/// The queue lock pairs with the idle workers' wait and must follow unlocking `admission`.
struct PaidAdmission<'r, 'a> {
    run: &'r Run<'a>,
    ledger: Option<MutexGuard<'r, MemLedger>>,
    already_panicking: bool,
}

impl Drop for PaidAdmission<'_, '_> {
    fn drop(&mut self) {
        if unwinds(self.already_panicking) {
            self.run.publish_stop(STOP_CANCEL);
            drop(self.ledger.take());
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::BeforePanicWake);
            self.run.notify_stopped();
        }
    }
}

/// Owns the speculative debit until the full reservation has been granted.
struct ReservationDebit<'r, 'a> {
    run: &'r Run<'a>,
    bytes: usize,
}

impl ReservationDebit<'_, '_> {
    fn keep(mut self) {
        self.bytes = 0;
    }
}

impl Drop for ReservationDebit<'_, '_> {
    fn drop(&mut self) {
        self.run.credit(self.bytes);
    }
}

/// Joins precede this guard's drop, even when a helper unwinds. No new context
/// may be allocated while discarding the two outstanding generations.
struct FlushRetirement<'r, 'a>(&'r Run<'a>, bool);

impl Drop for FlushRetirement<'_, '_> {
    fn drop(&mut self) {
        let run = self.0;
        if run.stopped() || unwinds(self.1) {
            // Preserve the terminal count for diagnostics, but unlink all IDs.
            for head in [&run.held_head, &run.released_head] {
                let mut link = head.swap(END, Ordering::SeqCst);
                while link != END {
                    let ctx = run.linked(link);
                    link = run.r3_link((link - 2) as Ex).swap(0, Ordering::SeqCst);
                    if run.bounds.partial {
                        ctx.st.lock().interrupted = true;
                    }
                }
            }
        } else {
            debug_assert_eq!(run.pending.load(Ordering::SeqCst), 0);
            debug_assert_eq!(run.held_n.load(Ordering::SeqCst), 0);
            debug_assert_eq!(run.held_head.load(Ordering::SeqCst), END);
            debug_assert_eq!(run.released_head.load(Ordering::SeqCst), END);
            #[cfg(test)]
            {
                for segment in run.r3_links.iter().filter_map(OnceLock::get) {
                    assert!(segment.iter().all(|link| link.load(Ordering::SeqCst) == 0));
                }
                let check = |c: &Ctx| {
                    assert!(!c.is_active());
                    let st = c.st.lock();
                    assert!(!st.init || st.extra.as_ref().is_none_or(|x| x.horn.is_idle()));
                };
                for c in run.ctx.iter().filter_map(OnceLock::get) {
                    check(c);
                }
                if let Some(d) = run.dynamic {
                    for i in 0..d.len() {
                        if let Some(c) = d.get_ctx(d.base + i as Ex) {
                            check(c);
                        }
                    }
                }
            }
        }
    }
}

/// The owner of a detached permit must retire its link even if polling panics.
struct Detached<'a> {
    link: &'a AtomicU64,
    armed: bool,
    ctx: &'a Ctx,
    owned: bool,
    partial: bool,
}

impl Drop for Detached<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.link.store(0, Ordering::SeqCst);
        if self.owned {
            self.ctx.active.store(false, Ordering::SeqCst);
        }
        if self.partial {
            self.ctx.st.lock().interrupted = true;
        }
    }
}

/// A named-domain round can discard work, but each prepaid tag still has one owner.
struct PendingTagRetirement<'r, 'a> {
    run: &'r Run<'a>,
    already_panicking: bool,
}

impl Drop for PendingTagRetirement<'_, '_> {
    fn drop(&mut self) {
        if self.run.stopped() || unwinds(self.already_panicking) {
            // The worker scope has joined. Never instantiate a context to sweep it.
            for cell in self.run.ctx {
                if let Some(ctx) = cell.get() {
                    let mut todo = ctx.todo.lock();
                    let before = todo.len();
                    todo.retain(|c| !matches!(c, Concl::TopChainSub(_)));
                    let removed = before - todo.len();
                    if removed > 0 {
                        self.run.credit(removed * CONCLUSION_BYTES);
                        if self.run.bounds.partial {
                            ctx.st.lock().interrupted = true;
                        }
                    }
                }
            }
        }
    }
}

/// What has left a context's to-do list but has not been applied yet.
struct Taken<'r, 'a> {
    batch: Vec<Concl>,
    at: usize,
    // In ordinary rounds taking the list accounts for the whole batch at once.
    active_run: Option<&'r Run<'a>>,
}

impl Drop for Taken<'_, '_> {
    fn drop(&mut self) {
        if let Some(run) = self.active_run {
            let suffix = &self.batch[self.at..];
            let tags = tag_count(suffix);
            run.credit(tags * CONCLUSION_BYTES);
            if tags != suffix.len() {
                run.sub_queued((suffix.len() - tags) as isize);
            }
        }
    }
}

/// In a template run a worker can accumulate the consequences of an
/// entire inherited row before it pops a local message. Its buffer is
/// reused across activations and retired even on cancellation or unwind.
/// R3 strata exclude the separate step scheduler and partial transfers.
struct WorkerAgenda<'r, 'a> {
    run: &'r Run<'a>,
    items: Vec<Concl>,
}

impl Drop for WorkerAgenda<'_, '_> {
    fn drop(&mut self) {
        if self.run.templates.is_some() {
            let bytes = self.items.capacity().saturating_mul(size_of::<Concl>());
            drop(std::mem::take(&mut self.items));
            self.run.credit(bytes);
        }
    }
}

/// A worker owns the logical destination uses its outbox has yet to deliver, plus any
/// retained bytes charged for its reusable composition scratch buffers.
struct OutboxRetirement<'r, 'a> {
    run: &'r Run<'a>,
    outbox: &'r mut Outbox,
    tally: &'r mut Tally,
    marks: &'r mut Marks,
}

impl Drop for OutboxRetirement<'_, '_> {
    fn drop(&mut self) {
        let credit = std::mem::take(&mut self.outbox.local_credit);
        if credit > 0 {
            self.run.credit(credit);
        }
        if !self.outbox.fillers.is_empty() {
            drop(std::mem::take(&mut self.outbox.fillers));
            self.run.credit(super::horn_rules::FILLER_BYTES);
        }
        let comp = std::mem::take(&mut self.marks.comp_charged);
        if comp > 0 {
            self.run.credit(comp);
        }
        if self.run.ix.top_chain.is_none() {
            return;
        }
        let mut tags = 0;
        let mut uses = 0;
        for d in &self.outbox.runs[self.outbox.delivered..] {
            let rows = &self.outbox.msgs[d.start as usize..d.end as usize];
            uses += rows.len();
            tags += tag_count(rows);
        }
        self.outbox.clear();
        self.run.credit(tags * CONCLUSION_BYTES);
        // A panic can bypass a regular flush. Publish only the unpublished ordinary
        // balance and subtract one ordinary row for each abandoned destination use.
        let queued = self.tally.queued - (uses - tags) as isize;
        if queued != 0 {
            self.run.adjust_queued(queued);
        }
    }
}

/// RAII scope guard for temporary memory reservations granted through [`Sink::reserve_data`]
/// or [`Sink::admit_data`]. Releases any remaining bytes on normal exit and on unwind so a
/// panicking caller callback never leaks a granted debit.
pub(super) struct Guard<'a, S: Sink> {
    out: &'a mut S,
    bytes: usize,
}

impl<'a, S: Sink> Guard<'a, S> {
    #[inline]
    pub(super) fn new(out: &'a mut S) -> Self {
        Self { out, bytes: 0 }
    }

    /// Access the underlying sink while this guard holds an independent scratch reservation.
    pub(super) fn sink(&mut self) -> &mut S {
        self.out
    }

    #[inline]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[inline]
    pub(super) fn reserve_add(&mut self, add: usize) -> bool {
        if add == 0 {
            return true;
        }
        let Some(next) = self.bytes.checked_add(add) else {
            self.out.speculative_overflow();
            return false;
        };
        if self.out.reserve_data(add) {
            self.bytes = next;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn admit_add(&mut self, add: usize) -> bool {
        if add == 0 {
            return !self.out.stopped();
        }
        let Some(next) = self.bytes.checked_add(add) else {
            self.out.speculative_overflow();
            return false;
        };
        if self.out.admit_data(add) {
            self.bytes = next;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn ensure_admitted(&mut self, need: usize) -> bool {
        if need <= self.bytes {
            return true;
        }
        self.admit_add(need - self.bytes)
    }

    #[inline]
    pub(super) fn ensure_reserved(&mut self, need: usize) -> bool {
        if need <= self.bytes {
            return true;
        }
        self.reserve_add(need - self.bytes)
    }

    #[inline]
    pub(super) fn release_to(&mut self, want: usize) {
        if self.bytes > want {
            let back = self.bytes - want;
            self.bytes -= back;
            self.out.release_data(back);
        }
    }
}

impl<S: Sink> Drop for Guard<'_, S> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            let bytes = std::mem::take(&mut self.bytes);
            self.out.release_data(bytes);
        }
    }
}

impl<S: Sink> Sink for Guard<'_, S> {
    fn reserve_data(&mut self, bytes: usize) -> bool {
        self.out.reserve_data(bytes)
    }
    fn admit_data(&mut self, bytes: usize) -> bool {
        self.out.admit_data(bytes)
    }
    fn keep_data(&mut self, bytes: usize) {
        self.out.keep_data(bytes);
    }
    fn keep_shared(&mut self, bytes: usize) {
        self.out.keep_shared(bytes);
    }
    fn retain_shared(&mut self, bytes: usize) {
        self.out.retain_shared(bytes);
    }
    fn release_data(&mut self, bytes: usize) {
        self.out.release_data(bytes);
    }
    fn admit_dl(&mut self, bytes: usize) -> bool {
        self.out.admit_dl(bytes)
    }
    fn commit_dl(&mut self, admitted: usize, kept: usize) {
        self.out.commit_dl(admitted, kept);
    }
    fn credit_dl(&mut self, bytes: usize) {
        self.out.credit_dl(bytes);
    }
    fn speculative_overflow(&mut self) {
        self.out.speculative_overflow();
    }
    fn retained_overflow(&mut self) {
        self.out.retained_overflow();
    }
    fn top_chain_sub(
        &mut self,
        to: Ex,
        domain: Ex,
        #[cfg(test)] probe: Option<&super::top_chain_diagnostic::Probe>,
    ) -> bool {
        self.out.top_chain_sub(
            to,
            domain,
            #[cfg(test)]
            probe,
        )
    }
    fn send(&mut self, to: Ex, c: Concl) {
        self.out.send(to, c);
    }
    fn me(&mut self, c: Concl) {
        self.out.me(c);
    }
    fn merged(&mut self) {
        self.out.merged();
    }
    fn borrowed_core(&self, e: Ex) -> Option<&[Ex]> {
        self.out.borrowed_core(e)
    }
    fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        self.out.core(ix, e, out);
    }
    fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
        self.out.conjunction(core)
    }
    fn dl(&self) -> &super::dl_rules::DlRun {
        self.out.dl()
    }
    fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.meter_reads()
    }
    fn subsumed_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.subsumed_reads()
    }
    fn card_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.card_reads()
    }
    fn guard_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.guard_reads()
    }
    fn busy(&self) -> bool {
        self.out.busy()
    }
    fn defer(&mut self) -> bool {
        self.out.defer()
    }
    fn go_on(&self) -> bool {
        self.out.go_on()
    }
    fn sent_go_on(&mut self) -> bool {
        self.out.sent_go_on()
    }
    fn worked(&mut self, n: usize) {
        self.out.worked(n);
    }
    fn pause(&self) -> bool {
        self.out.pause()
    }
    fn stopped(&self) -> bool {
        self.out.stopped()
    }
    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        self.out.halt_merge()
    }
    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        self.out.publish_split_stop()
    }
    #[cfg(test)]
    fn wake_split_stop(&mut self) {
        self.out.wake_split_stop();
    }
}

/// RAII scope guard for Tier D reservations granted through [`Sink::admit_dl`]. Commits
/// `0` retained bytes on drop unless [`DlGuard::commit`] or [`DlGuard::take`] transfers
/// ownership first.
pub(super) struct DlGuard<'a, S: Sink> {
    out: &'a mut S,
    bytes: usize,
}

impl<'a, S: Sink> DlGuard<'a, S> {
    #[inline]
    pub(super) fn new(out: &'a mut S) -> Self {
        Self { out, bytes: 0 }
    }

    #[inline]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[inline]
    pub(super) fn sink(&self) -> &S {
        self.out
    }

    #[inline]
    pub(super) fn admit_add(&mut self, add: usize) -> bool {
        if add == 0 {
            return !self.out.stopped();
        }
        let Some(next) = self.bytes.checked_add(add) else {
            self.out.speculative_overflow();
            return false;
        };
        if self.out.admit_dl(add) {
            self.bytes = next;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn commit(mut self, kept: usize) {
        let admitted = std::mem::take(&mut self.bytes);
        if admitted > 0 || kept > 0 {
            self.out.commit_dl(admitted, kept);
        }
    }

    #[inline]
    pub(super) fn take(&mut self) -> usize {
        std::mem::take(&mut self.bytes)
    }
}

impl<S: Sink> Drop for DlGuard<'_, S> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            let bytes = std::mem::take(&mut self.bytes);
            self.out.commit_dl(bytes, 0);
        }
    }
}

impl<S: Sink> Sink for DlGuard<'_, S> {
    fn reserve_data(&mut self, bytes: usize) -> bool {
        self.out.reserve_data(bytes)
    }
    fn admit_data(&mut self, bytes: usize) -> bool {
        self.out.admit_data(bytes)
    }
    fn keep_data(&mut self, bytes: usize) {
        self.out.keep_data(bytes);
    }
    fn keep_shared(&mut self, bytes: usize) {
        self.out.keep_shared(bytes);
    }
    fn retain_shared(&mut self, bytes: usize) {
        self.out.retain_shared(bytes);
    }
    fn release_data(&mut self, bytes: usize) {
        self.out.release_data(bytes);
    }
    fn admit_dl(&mut self, bytes: usize) -> bool {
        self.out.admit_dl(bytes)
    }
    fn commit_dl(&mut self, admitted: usize, kept: usize) {
        self.out.commit_dl(admitted, kept);
    }
    fn credit_dl(&mut self, bytes: usize) {
        self.out.credit_dl(bytes);
    }
    fn speculative_overflow(&mut self) {
        self.out.speculative_overflow();
    }
    fn retained_overflow(&mut self) {
        self.out.retained_overflow();
    }
    fn top_chain_sub(
        &mut self,
        to: Ex,
        domain: Ex,
        #[cfg(test)] probe: Option<&super::top_chain_diagnostic::Probe>,
    ) -> bool {
        self.out.top_chain_sub(
            to,
            domain,
            #[cfg(test)]
            probe,
        )
    }
    fn send(&mut self, to: Ex, c: Concl) {
        self.out.send(to, c);
    }
    fn me(&mut self, c: Concl) {
        self.out.me(c);
    }
    fn merged(&mut self) {
        self.out.merged();
    }
    fn borrowed_core(&self, e: Ex) -> Option<&[Ex]> {
        self.out.borrowed_core(e)
    }
    fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        self.out.core(ix, e, out);
    }
    fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
        self.out.conjunction(core)
    }
    fn dl(&self) -> &super::dl_rules::DlRun {
        self.out.dl()
    }
    fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.meter_reads()
    }
    fn subsumed_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.subsumed_reads()
    }
    fn card_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.card_reads()
    }
    fn guard_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.guard_reads()
    }
    fn busy(&self) -> bool {
        self.out.busy()
    }
    fn defer(&mut self) -> bool {
        self.out.defer()
    }
    fn go_on(&self) -> bool {
        self.out.go_on()
    }
    fn sent_go_on(&mut self) -> bool {
        self.out.sent_go_on()
    }
    fn worked(&mut self, n: usize) {
        self.out.worked(n);
    }
    fn pause(&self) -> bool {
        self.out.pause()
    }
    fn stopped(&self) -> bool {
        self.out.stopped()
    }
    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        self.out.halt_merge()
    }
    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        self.out.publish_split_stop()
    }
    #[cfg(test)]
    fn wake_split_stop(&mut self) {
        self.out.wake_split_stop();
    }
}

/// RAII scope guard for retained Tier D memory credit returned through [`Sink::credit_dl`]
/// once a detached buffer has been dropped, on both normal exit and callback panic unwind.
pub(super) struct CreditGuard<'a, S: Sink> {
    out: &'a mut S,
    bytes: usize,
}

impl<'a, S: Sink> CreditGuard<'a, S> {
    #[inline]
    pub(super) fn new(out: &'a mut S, bytes: usize) -> Self {
        Self { out, bytes }
    }

    #[inline]
    pub(super) fn arm(&mut self, bytes: usize) {
        self.bytes = bytes;
    }
}

impl<S: Sink> Drop for CreditGuard<'_, S> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            let bytes = std::mem::take(&mut self.bytes);
            self.out.credit_dl(bytes);
        }
    }
}

impl<S: Sink> Sink for CreditGuard<'_, S> {
    fn reserve_data(&mut self, bytes: usize) -> bool {
        self.out.reserve_data(bytes)
    }
    fn admit_data(&mut self, bytes: usize) -> bool {
        self.out.admit_data(bytes)
    }
    fn keep_data(&mut self, bytes: usize) {
        self.out.keep_data(bytes);
    }
    fn keep_shared(&mut self, bytes: usize) {
        self.out.keep_shared(bytes);
    }
    fn retain_shared(&mut self, bytes: usize) {
        self.out.retain_shared(bytes);
    }
    fn release_data(&mut self, bytes: usize) {
        self.out.release_data(bytes);
    }
    fn admit_dl(&mut self, bytes: usize) -> bool {
        self.out.admit_dl(bytes)
    }
    fn commit_dl(&mut self, admitted: usize, kept: usize) {
        self.out.commit_dl(admitted, kept);
    }
    fn credit_dl(&mut self, bytes: usize) {
        self.out.credit_dl(bytes);
    }
    fn speculative_overflow(&mut self) {
        self.out.speculative_overflow();
    }
    fn retained_overflow(&mut self) {
        self.out.retained_overflow();
    }
    fn top_chain_sub(
        &mut self,
        to: Ex,
        domain: Ex,
        #[cfg(test)] probe: Option<&super::top_chain_diagnostic::Probe>,
    ) -> bool {
        self.out.top_chain_sub(
            to,
            domain,
            #[cfg(test)]
            probe,
        )
    }
    fn send(&mut self, to: Ex, c: Concl) {
        self.out.send(to, c);
    }
    fn me(&mut self, c: Concl) {
        self.out.me(c);
    }
    fn merged(&mut self) {
        self.out.merged();
    }
    fn borrowed_core(&self, e: Ex) -> Option<&[Ex]> {
        self.out.borrowed_core(e)
    }
    fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        self.out.core(ix, e, out);
    }
    fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
        self.out.conjunction(core)
    }
    fn dl(&self) -> &super::dl_rules::DlRun {
        self.out.dl()
    }
    fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.meter_reads()
    }
    fn subsumed_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.subsumed_reads()
    }
    fn card_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.card_reads()
    }
    fn guard_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.out.guard_reads()
    }
    fn busy(&self) -> bool {
        self.out.busy()
    }
    fn defer(&mut self) -> bool {
        self.out.defer()
    }
    fn go_on(&self) -> bool {
        self.out.go_on()
    }
    fn sent_go_on(&mut self) -> bool {
        self.out.sent_go_on()
    }
    fn worked(&mut self, n: usize) {
        self.out.worked(n);
    }
    fn pause(&self) -> bool {
        self.out.pause()
    }
    fn stopped(&self) -> bool {
        self.out.stopped()
    }
    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        self.out.halt_merge()
    }
    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        self.out.publish_split_stop()
    }
    #[cfg(test)]
    fn wake_split_stop(&mut self) {
        self.out.wake_split_stop();
    }
}
/// A helper's part in a phase of a run in steps, which it leaves when it is dropped,
/// at the end of its work and when it unwinds.
struct InPhase<'r, 'a>(&'r Run<'a>, &'r Steps);

impl Drop for InPhase<'_, '_> {
    fn drop(&mut self) {
        // a helper is a thread of the run, which does not start while unwinding
        let panicked = std::thread::panicking();
        if panicked {
            self.0.halt(STOP_CANCEL);
        }
        let mut g = self.1.gate.lock();
        g.failed |= panicked;
        g.busy -= 1;
        if g.busy == 0 {
            self.1.left.notify_one();
        }
    }
}

/// The calling thread's hold on the helpers of a run in steps, which ends them when it
/// is dropped, at the end of the run and when the calling thread unwinds.
struct Helpers<'r, 'a>(&'r Run<'a>, &'r Steps, bool);

impl<'r, 'a> Helpers<'r, 'a> {
    fn new(run: &'r Run<'a>, steps: &'r Steps) -> Self {
        Helpers(run, steps, std::thread::panicking())
    }
}

impl Drop for Helpers<'_, '_> {
    fn drop(&mut self) {
        if unwinds(self.2) {
            self.0.halt(STOP_CANCEL);
        }
        let mut g = self.1.gate.lock();
        g.round += 1;
        g.phase = STEP_DONE;
        drop(g);
        self.1.opened.notify_all();
    }
}

/// What a worker's activations of one step left.
#[derive(Default)]
struct StepOut {
    /// the messages, in the order the activations sent them
    outbox: Outbox,
    /// for each activation, its place in the frontier and the end of its messages
    segs: Vec<(u32, usize)>,
    /// the contexts that gave way
    again: VecDeque<Ex>,
    tally: Tally,
    /// the buffer of a context's conclusions, kept across contexts
    local: Vec<Concl>,
    /// where the lists of the context of the activation stood at its last flush of its
    /// link products, with the buffers of the flush
    marks: Marks,
    /// final per-activation algebraic cardinality read remainders (`< WORK_READS`) collected
    /// during a `steps` activation phase for deterministic folding at the step boundary
    card_reads: usize,
    /// as `card_reads`, for the reads of the guarded dispatch
    guard_reads: usize,
}

/// What a worker counted since it last added to the totals.
#[derive(Default)]
struct Tally {
    applied: usize,
    /// Coverage visits and conclusions carry across activations until
    /// the worker flushes this tally, which also polls cancellation.
    shared_work: usize,
    /// stored conclusions
    stored: usize,
    /// the change in waiting messages
    queued: isize,
}

/// What a saturation did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Totals {
    pub conclusions: usize,
    pub memory: usize,
    /// the most memory counted, waiting messages included
    pub peak: usize,
    /// the highest memory estimate accepted by limits and pool charges (never includes a refused request)
    pub admitted_peak: usize,
    /// the part covered by successful pool charges
    pub paid: usize,
    /// whether a context derived an individual other than its root
    pub merged: bool,
}

/// Saturates `roots` and every context they reach. Contexts already saturated keep their
/// conclusions and take new ones: `seeds` are contexts with conclusions waiting in their
/// to-do lists. `universal` are subsumers of every context beyond the index's.
#[cfg(test)]
pub fn saturate(
    ix: &Index,
    ctx: &Contexts,
    roots: &[Ex],
    seeds: &[Ex],
    universal: &[Ex],
    bounds: &Bounds<'_>,
) -> Result<Totals, Stop> {
    match saturate_counted(ix, ctx, roots, seeds, universal, bounds) {
        (t, None) => Ok(t),
        (_, Some(s)) => Err(s),
    }
}

/// Saturates as [`saturate`] does, and gives the totals of the work done with the reason
/// the run stopped, for a partial answer.
#[cfg(test)]
pub fn saturate_counted(
    ix: &Index,
    ctx: &Contexts,
    roots: &[Ex],
    seeds: &[Ex],
    universal: &[Ex],
    bounds: &Bounds<'_>,
) -> (Totals, Option<Stop>) {
    saturate_counted_tracked(ix, ctx, roots, seeds, universal, bounds, None, None)
}

/// Saturates `roots` and every context they reach, returning the totals of the work done
/// with any stop reason and optional incremental EL dependency tracking hooks.
#[allow(clippy::too_many_arguments)]
pub fn saturate_counted_tracked(
    ix: &Index,
    ctx: &Contexts,
    roots: &[Ex],
    seeds: &[Ex],
    universal: &[Ex],
    bounds: &Bounds<'_>,
    assembly_work: Option<&AtomicUsize>,
    track: Option<ElTrack<'_>>,
) -> (Totals, Option<Stop>) {
    let initial_batch = bounds.threads > 1;
    #[cfg(test)]
    let initial_batch = initial_batch || horn_accounting_tests::MIXED_OUTBOX.get();
    let serialized_admission =
        bounds.max_memory.is_some() || bounds.charge.is_some() || bounds.dl.is_some();
    let credit_slab = if serialized_admission
        && bounds.threads > 1
        && bounds.dl.is_none()
        && bounds.charge.is_none()
        && bounds.max_memory.is_none_or(|m| m >= WORKER_CREDIT_MIN_CAP)
    {
        #[cfg(test)]
        let slab = if super::admission_test::has_hook() {
            0
        } else {
            WORKER_CREDIT_SLAB
        };
        #[cfg(not(test))]
        let slab = WORKER_CREDIT_SLAB;
        // A wider Horn run amortizes refills over more allocations. Bound the
        // sum of speculative slabs by both global headroom and a fraction
        // of the starting footprint so small runs do not inflate their peak.
        if ix.horn.is_some() && bounds.dynamic.is_some() {
            slab.saturating_mul(bounds.threads / 2)
                .min(WORKER_CREDIT_MAX)
                .min(WORKER_CREDIT_HEADROOM.min(bounds.base_memory / 32) / bounds.threads)
        } else {
            slab
        }
    } else {
        0
    };
    let init_live = live_memory(
        bounds.base_memory,
        bounds.base_queued,
        bounds.dynamic,
        bounds.dl,
    );
    let track_admitted_peak = track.is_some_and(|t| t.track_admitted_peak)
        && (bounds.max_memory.is_some() || bounds.charge.is_some());
    let track = track
        .filter(|t| t.real_parent.is_some() || t.modified.is_some() || t.any_newly_real.is_some());
    let mut run = Run {
        assembly_work,
        ix,
        ctx,
        universal,
        roots,
        next_root: AtomicUsize::new(0),
        queue: Mutex::new(Vec::new()),
        ready: Condvar::new(),
        // the first worker, which the others join when they start (`Run::workers`)
        pending: AtomicUsize::new(1),
        r3s: ix.horn.is_some()
            && bounds.dynamic.is_some()
            && ix.dl.is_none()
            && !bounds.steps
            && r3s_enabled(),
        proofs: Default::default(),
        compact: false,
        templates: None,
        r3_links: Default::default(),
        held_head: AtomicU64::new(END),
        released_head: AtomicU64::new(END),
        held_n: AtomicUsize::new(0),
        #[cfg(test)]
        strata: AtomicUsize::new(0),
        idle: AtomicUsize::new(0),
        stop: AtomicU8::new(STOP_NONE),
        memory: AtomicUsize::new(bounds.base_memory),
        queued: AtomicIsize::new(bounds.base_queued as isize),
        peak: AtomicUsize::new(bounds.base_memory.max(bounds.peak_memory)),
        admitted_peak: AtomicUsize::new(bounds.peak_memory),
        track_admitted_peak,
        serialized_admission,
        credit_slab,
        initial_dynamic: if credit_slab != 0
            && init_live.is_some_and(|u| bounds.max_memory.is_none_or(|m| u <= m))
        {
            bounds.dynamic.map_or(0, Dynamic::unadmitted_bytes)
        } else {
            0
        },
        admission: Mutex::new(MemLedger {
            committed: bounds.base_memory,
            queued: bounds.base_queued as isize,
            committed_peak: init_live.unwrap_or(usize::MAX).max(bounds.base_memory),
            #[cfg(test)]
            committed_overflow: init_live.is_none(),
            paid: bounds.paid_memory,
        }),
        applied: AtomicUsize::new(0),
        merged: AtomicBool::new(false),
        batch: AtomicBool::new(initial_batch),
        plain: plain(ix),
        horn: ix.horn.is_some() && bounds.dynamic.is_some(),
        disj: ix.dl.is_some() && bounds.dl.is_some(),
        steps: bounds.steps && ix.dl.is_some() && bounds.dl.is_some(),
        dynamic: bounds.dynamic,
        bounds,
        track,
        #[cfg(not(test))]
        started: &STARTS,
        #[cfg(test)]
        started: STARTED_IN.get().unwrap_or(&STARTS),
        #[cfg(test)]
        always_congested: ALWAYS_CONGESTED.get(),
        #[cfg(test)]
        helper_ran: AtomicBool::new(false),
        #[cfg(test)]
        helper_worked: AtomicBool::new(false),
    };
    run.compact = run.horn
        && !run.disj
        && !bounds.partial
        && ix.top_chain.is_none()
        && assembly_work.is_none()
        && bounds
            .max_memory
            .is_none_or(|m| m <= super::HORN_MEMORY_CEILING)
        && std::env::var_os("SPARKLES_OWL_NO_COMPACT_ROWS").is_none();
    let frozen = bounds.dynamic.and_then(|d| d.frozen.as_ref());
    let inherited = frozen.and_then(|slot| slot.lock().take());
    let preset = inherited.is_some();
    #[cfg(test)]
    let seeding = TEST_S1A.get();
    #[cfg(not(test))]
    let seeding = std::env::var_os("SPARKLES_OWL_S1A").is_some_and(|value| value == "1");
    if run.compact
        && !preset
        && run.plain
        && run.r3s
        && bounds.charge.is_none()
        && ix.horn.as_ref().is_some_and(|h| h.defer.is_none())
        && seeding
    {
        run.templates = Some(Templates::default());
    }
    if let Some(proofs) = inherited {
        assert!(run.proofs.set(proofs).is_ok());
    }
    let flush_lists = run
        .r3s
        .then(|| FlushRetirement(&run, std::thread::panicking()));
    let pending_tags = ix.top_chain.as_ref().map(|_| {
        assert!(
            !bounds.steps
                && bounds.dynamic.is_none()
                && bounds.dl.is_none()
                && ix.horn.is_none()
                && ix.dl.is_none()
        );
        PendingTagRetirement {
            run: &run,
            already_panicking: std::thread::panicking(),
        }
    });
    // An empty pooled round still holds its inherited tables and queued messages.
    if bounds.charge.is_none() || run.check_initial_memory() {
        {
            let mut q = run.queue.lock();
            for &e in seeds {
                if run.mark(run.get(e)) {
                    q.push(e);
                }
            }
            run.pending.fetch_add(q.len(), Ordering::SeqCst);
        }
        let threads = bounds.threads.max(1);
        // a run defers the states of the automata when its index has their tables and
        // its table of conjunctions the profiles
        let defer = run.horn
            && ix.horn.as_ref().is_some_and(|h| h.defer.is_some())
            && bounds.dynamic.is_some_and(|d| d.profiles().is_some());
        if defer && run.plain {
            run.workers::<HornDefer>(threads);
        } else if defer {
            run.workers::<HornFullDefer>(threads);
        } else if run.horn && run.plain {
            run.workers::<Horn>(threads);
        } else if run.horn {
            run.workers::<HornFull>(threads);
        } else if run.steps {
            run.steps::<Disj>(threads);
        } else if run.disj {
            #[cfg(test)]
            if super::admission_test::individual_rules() {
                run.workers::<DisjWithIndividuals>(threads);
            } else {
                run.workers::<Disj>(threads);
            }
            #[cfg(not(test))]
            run.workers::<Disj>(threads);
        } else if run.plain {
            run.workers::<Plain>(threads);
        } else {
            run.workers::<Full>(threads);
        }
    }
    drop(flush_lists);
    drop(pending_tags);
    if let Some(cache) = run.templates.take().and_then(OnceLock::into_inner) {
        drop(cache);
        run.credit(TEMPLATE_BYTES);
    }
    if run.r3s {
        let mut bytes = 0;
        if let Some(p) = run.proofs.take() {
            if let Some(slot) = frozen {
                // A fresh freeze already debited Run::memory. Transfer
                // its ownership without charging a second time. Rebased
                // tables include the payload in their initial bytes.
                if !preset {
                    bounds
                        .dynamic
                        .unwrap()
                        .bytes
                        .fetch_add(p.bytes(), Ordering::Relaxed);
                }
                *slot.lock() = Some(p);
            } else {
                bytes = p.bytes();
            }
        }
        for segment in &mut run.r3_links {
            if let Some(links) = segment.take() {
                bytes += std::mem::size_of_val(&*links);
            }
        }
        run.credit(bytes);
    }
    #[cfg(test)]
    if ix.top_chain.is_some() && run.stopped() && super::admission_test::has_hook() {
        use super::admission_test::{Point, hit};
        let tagged = ctx
            .iter()
            .filter_map(|slot| slot.get())
            .map(|ctx| tag_count(&ctx.todo.lock()))
            .sum();
        hit(Point::TopChainGlobalJoin {
            tagged,
            queued: run.queued.load(Ordering::Relaxed),
        });
    }
    let ledger = run.admission.into_inner();
    #[cfg(test)]
    let mut ledger = ledger;
    let memory = if run.serialized_admission {
        ledger.committed
    } else {
        run.memory.load(Ordering::Relaxed)
    };
    let peak = run
        .peak
        .load(Ordering::Relaxed)
        .max(memory)
        .max(ledger.committed_peak);
    let raw_stop = run.stop.load(Ordering::SeqCst);
    #[cfg(test)]
    let (mut raw_stop, mut peak) = (raw_stop, peak);
    #[cfg(test)]
    if matches!(raw_stop, STOP_SPLIT | STOP_MERGE) {
        if ledger.committed_overflow {
            raw_stop = STOP_MEMORY;
            peak = usize::MAX;
        } else {
            let queued = if run.serialized_admission {
                ledger.queued
            } else {
                run.queued.load(Ordering::Relaxed)
            };
            match live_memory(memory, queued.max(0) as usize, run.dynamic, run.bounds.dl) {
                None => {
                    raw_stop = STOP_MEMORY;
                    peak = usize::MAX;
                }
                Some(final_used) => {
                    let peak_committed = ledger.committed_peak.max(final_used);
                    peak = peak.max(peak_committed);
                    if !super::cover_memory(
                        peak_committed,
                        bounds.max_memory,
                        bounds.charge,
                        &mut ledger.paid,
                    ) {
                        raw_stop = STOP_MEMORY;
                    } else {
                        if run.track_admitted_peak {
                            run.admitted_peak
                                .fetch_max(peak_committed, Ordering::Relaxed);
                        }
                        if bounds.dl.is_some_and(|d| d.over_work()) {
                            raw_stop = STOP_WORK;
                        } else if bounds.deadline.is_some_and(super::deadline_passed) {
                            raw_stop = STOP_TIMEOUT;
                        } else if bounds.cancelled.is_some_and(|f| f()) {
                            raw_stop = STOP_CANCEL;
                        }
                    }
                }
            }
        }
    }
    // a run of the Horn rules with individuals sends owl:Thing and the individuals no
    // `Real` from the rule of an existential restriction, since each is real from its
    // initialization in this run (roadmap item 1025)
    #[cfg(debug_assertions)]
    if raw_stop == STOP_NONE && run.horn && ix.has_individuals() {
        for &e in std::iter::once(&TOP).chain(&ix.nominals) {
            if let Some(c) = ctx.get(e as usize).and_then(|c| c.get()) {
                let st = c.st.lock();
                debug_assert!(
                    !st.init || st.real || st.bottom,
                    "an initialized individual or owl:Thing that is not real"
                );
            }
        }
    }
    let admitted_peak = if run.track_admitted_peak {
        run.admitted_peak.load(Ordering::Relaxed).max(ledger.paid)
    } else if raw_stop != STOP_MEMORY {
        peak.max(ledger.paid)
    } else {
        bounds.peak_memory.max(ledger.paid)
    };
    let totals = Totals {
        conclusions: run.applied.load(Ordering::Relaxed),
        memory,
        peak,
        admitted_peak,
        paid: ledger.paid,
        merged: run.merged.load(Ordering::Relaxed),
    };
    #[cfg(test)]
    super::admission_test::emit_merge_phase(super::admission_test::MergePhase::SatStop {
        stop: raw_stop,
        helper_ran: run.helper_ran.load(Ordering::Relaxed),
        helper_worked: run.helper_worked.load(Ordering::Relaxed),
    });
    let stop = match raw_stop {
        STOP_CANCEL => Some(Stop::Cancelled),
        STOP_TIMEOUT => Some(Stop::Timeout),
        // the most counted, waiting messages included, which is what passed the limit
        STOP_MEMORY => Some(Stop::Memory { used: peak }),
        STOP_WORK => Some(Stop::Work {
            work: bounds.dl.map_or(0, |d| d.work()),
            peak,
        }),
        #[cfg(test)]
        STOP_MERGE => Some(Stop::Merge { used: peak }),
        #[cfg(test)]
        STOP_SPLIT => Some(Stop::Split { used: peak }),
        _ => None,
    };
    (totals, stop)
}

/// Per-activation metering counters shared across Tier D rules in one activation.
#[derive(Default)]
struct ActivationMeter {
    /// reads counted since the activation last polled the run bounds ([`Sink::meter_reads`])
    reads: std::cell::Cell<usize>,
    /// carried remainder `< SUBSUME_WORK_READS` of billed subsumption-skip reads
    /// ([`Sink::subsumed_reads`], item 1435)
    sub_reads: std::cell::Cell<usize>,
    /// carried remainder `< WORK_READS` of billed algebraic cardinality reads
    /// ([`Sink::card_reads`], item 603)
    card_reads: std::cell::Cell<usize>,
    /// carried remainder `< WORK_READS` of the billed reads of the guarded dispatch
    /// ([`Sink::guard_reads`])
    guard_reads: std::cell::Cell<usize>,
}

/// Where a context's rules send their conclusions: to itself, applied in the same pass,
/// or to the worker's outbox, which delivers them to other contexts' to-do lists.
pub(super) struct Out<'r, 'a> {
    run: &'r Run<'a>,
    me: Ex,
    local: &'r mut Vec<Concl>,
    /// the contexts this worker activated
    woke: &'r mut VecDeque<Ex>,
    /// the messages for other contexts that wait to be delivered
    outbox: &'r mut Outbox,
    /// where the context's lists stood at the last flush of its link products
    marks: &'r mut Marks,
    /// whether a rule stored a link or propagation since the last flush
    pending: bool,
    /// the messages sent to other contexts since the last check
    sent: usize,
    /// the conclusions of Tier D this activation derived
    work: usize,
    /// the bytes the rules kept beside their conclusions that are not charged yet
    /// ([`Sink::keep_data`])
    kept: usize,
    /// set when `publish_split_stop` won under `root_st -> split_slot`, so `Run::process`
    /// wakes idle workers strictly after releasing `root_st`
    #[cfg(test)]
    wake_split: bool,
    /// whether this thread was already panicking when `Out` was created, so a classifier
    /// invoked inside a `Drop` during an unrelated outer panic is not treated as unwinding
    already_panicking: bool,
    /// the reads Tier D's meters counted since the activation last checked the bounds
    /// through one of them ([`Sink::meter_reads`]) and carried subsumption-skip reads
    /// ([`Sink::subsumed_reads`])
    meter: ActivationMeter,
}

/// The bytes an activation keeps uncharged ([`Sink::keep_data`]) before it charges them.
const KEEP_BATCH: usize = 16 << 10;
/// Pre-admitted memory slab pulled per worker on multi-threaded Horn/EL runs.
const WORKER_CREDIT_SLAB: usize = 64 << 10;
/// Maximum cached pre-admitted bytes kept locally by one worker before returning excess.
const WORKER_CREDIT_MAX: usize = 256 << 10;
/// Minimum `max_memory` cap for enabling worker-local pre-admitted slabs.
const WORKER_CREDIT_MIN_CAP: usize = 32 << 20;
/// Headroom below `max_memory` required before pulling a speculative slab instead of exact bytes.
const WORKER_CREDIT_HEADROOM: usize = 8 << 20;

impl Drop for Out<'_, '_> {
    /// An activation charges what it kept and has not charged yet as it ends.
    /// During unwind, publishes `STOP_CANCEL` first so `charge_kept` records the debit
    /// and peak without invoking caller callbacks.
    fn drop(&mut self) {
        if self.run.ix.top_chain.is_some() {
            // The normal activation epilogue takes `sent`. On unwind the queued rows
            // already visible to their owners still need their signed publication.
            if self.sent != 0 {
                self.run
                    .queued
                    .fetch_add(self.sent as isize, Ordering::Relaxed);
            }
            if std::thread::panicking() {
                // Retained rule data already belongs to the context. Publishing it
                // during unwind must avoid refreshing bounds or calling the pool.
                if self.kept != 0 {
                    let _ = self
                        .run
                        .memory
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                            Some(n.saturating_add(self.kept))
                        });
                }
                return;
            }
        }
        if unwinds(self.already_panicking) {
            self.run.halt(STOP_CANCEL);
        }
        if self.kept > 0 {
            let kept = std::mem::take(&mut self.kept);
            self.charge_kept(kept);
        }
    }
}

/// Where a context's lists of forward links, propagations and backward links stood when
/// its activation last sent the products of its links ([`Run::flush_links`]), so that
/// the next flush pairs what is new since then with everything, and what is old only with
/// what is new. A worker keeps one across its activations, with the buffers the flush
/// reuses (roadmap item 818).
#[derive(Default)]
struct Marks {
    fwd: usize,
    props: usize,
    holders: usize,
    /// one per entry of [`State::back`], in its order
    back: Vec<usize>,
    /// the messages that every source of one group of backward links takes, built
    /// [`RUN_CHUNK`] at a time and sent to each source as one run
    run: Vec<Concl>,
    /// the targets of consecutive forward links by one role, which take the same
    /// backward links
    dests: Vec<Ex>,
    /// reusable scratch for factored role-composition lookups and forward messages
    comp: CompScratch,
    /// live bytes currently charged against the run's memory budget for `comp`
    comp_charged: usize,
}

/// Composition lookup work units between bounds/cancellation polls.
const COMP_POLL: usize = 256;

fn comp_fwd_into_out(
    roles: &super::index::Roles,
    r1: Role,
    r2: Role,
    comp: &mut CompScratch,
    comp_charged: &mut usize,
    comp_work: &mut usize,
    out: &mut Out<'_, '_>,
) -> bool {
    let out_cell = std::cell::RefCell::new(out);
    roles
        .comp_fwd_into_fallible(
            r1,
            r2,
            comp,
            |bytes, grow| {
                let mut o = out_cell.borrow_mut();
                if grow {
                    if bytes == usize::MAX {
                        o.speculative_overflow();
                        return Err(());
                    }
                    if !o.admit_data(bytes) {
                        return Err(());
                    }
                    *comp_charged = comp_charged.saturating_add(bytes);
                } else {
                    let rel = bytes.min(*comp_charged);
                    *comp_charged -= rel;
                    o.release_data(rel);
                }
                Ok(())
            },
            |units| {
                let before = *comp_work;
                *comp_work = comp_work.saturating_add(units);
                if before / COMP_POLL != *comp_work / COMP_POLL && !out_cell.borrow().go_on() {
                    return Err(());
                }
                Ok(())
            },
        )
        .is_ok()
}

fn comp_with_out<'a>(
    roles: &'a super::index::Roles,
    r1: Role,
    r2: Role,
    comp: &'a mut CompScratch,
    comp_charged: &mut usize,
    comp_work: &mut usize,
    out: &mut Out<'_, '_>,
) -> Option<&'a [Role]> {
    let out_cell = std::cell::RefCell::new(out);
    roles
        .comp_with_fallible(
            r1,
            r2,
            comp,
            |bytes, grow| {
                let mut o = out_cell.borrow_mut();
                if grow {
                    if bytes == usize::MAX {
                        o.speculative_overflow();
                        return Err(());
                    }
                    if !o.admit_data(bytes) {
                        return Err(());
                    }
                    *comp_charged = comp_charged.saturating_add(bytes);
                } else {
                    let rel = bytes.min(*comp_charged);
                    *comp_charged -= rel;
                    o.release_data(rel);
                }
                Ok(())
            },
            |units| {
                let before = *comp_work;
                *comp_work = comp_work.saturating_add(units);
                if before / COMP_POLL != *comp_work / COMP_POLL && !out_cell.borrow().go_on() {
                    return Err(());
                }
                Ok(())
            },
        )
        .ok()
}

fn comp_with_guard<'a, S: Sink>(
    roles: &'a super::index::Roles,
    r1: Role,
    r2: Role,
    comp: &'a mut CompScratch,
    comp_work: &mut usize,
    guard: &mut Guard<'_, S>,
) -> Option<&'a [Role]> {
    let guard_cell = std::cell::RefCell::new(guard);
    roles
        .comp_with_fallible(
            r1,
            r2,
            comp,
            |bytes, grow| {
                let mut g = guard_cell.borrow_mut();
                if grow {
                    if bytes == usize::MAX {
                        g.speculative_overflow();
                        return Err(());
                    }
                    g.admit_add(bytes).then_some(()).ok_or(())
                } else {
                    let want = g.bytes().saturating_sub(bytes);
                    g.release_to(want);
                    Ok(())
                }
            },
            |units| {
                let before = *comp_work;
                *comp_work = comp_work.saturating_add(units);
                if before / COMP_POLL != *comp_work / COMP_POLL && !guard_cell.borrow().go_on() {
                    return Err(());
                }
                Ok(())
            },
        )
        .ok()
}

/// The products of one group of a context's links that a flush builds at a time, so that
/// its buffer stays this size whatever the context's lists hold.
const RUN_CHUNK: usize = OUTBOX;

impl Marks {
    /// Sets the marks to the lists' ends, at the start of an activation.
    fn set(&mut self, st: &State) {
        self.fwd = st.fwd.list.len();
        self.props = st.props.len();
        self.holders = st.extra.as_ref().map_or(0, |x| x.horn.holders.len());
        self.back.clear();
        self.back
            .extend(st.back.iter().map(|(_, srcs)| srcs.list.len()));
    }
}

/// A run of an outbox: consecutive messages to one destination.
#[derive(Clone, Copy, Default)]
struct Dest {
    to: Ex,
    /// the first message and the one after the last, in [`Outbox::msgs`]
    start: u32,
    end: u32,
}

/// A worker's messages for other contexts, which it delivers by destination, with the
/// buffers that group them. Consecutive messages to one destination form a run, and a
/// delivery sorts the runs rather than the messages, since the products of a context's
/// links leave it in one run per source or target (roadmap item 818). The products that
/// several destinations take are written once, and each destination's run points at them
/// (roadmap item 889).
#[derive(Default)]
struct Outbox {
    msgs: Vec<Concl>,
    /// the runs, in the order sent, which may share their messages
    runs: Vec<Dest>,
    /// the messages the runs stand for, those they share counted for each
    total: usize,
    /// the runs already transferred to destinations in a named-domain round
    delivered: usize,
    tmp: Vec<Dest>,
    counts: Vec<u32>,
    /// the messages of a run in steps with their destinations, in the order sent, which
    /// the step delivers at its end. Their places are `usize`, since a worker holds the
    /// messages of a whole step here.
    steps: Vec<(Ex, Concl)>,
    /// pre-admitted bytes held locally by this worker (already debited from `Run::admission`)
    local_credit: usize,
    /// whether this outbox is owned by `worker_body` under `OutboxRetirement` and may cache slabs
    use_credit_slab: bool,
    /// Only worker outboxes have a retirement guard to return this reservation.
    cache_fillers: bool,
    fillers: Vec<super::horn_rules::FillerEntry>,
}

/// The bits of a destination that one pass of the outbox's radix sort reads.
const RADIX_BITS: u32 = 11;
/// The runs below which an outbox sorts by comparison instead.
const RADIX_MIN: usize = 512;

fn tag_count(msgs: &[Concl]) -> usize {
    msgs.iter()
        .filter(|c| matches!(c, Concl::TopChainSub(_)))
        .count()
}

impl Outbox {
    fn is_empty(&self) -> bool {
        self.msgs.is_empty()
    }

    #[inline]
    fn push(&mut self, to: Ex, c: Concl) {
        let at = self.msgs.len() as u32;
        self.to(to, at, at + 1);
        self.msgs.push(c);
    }

    /// Writes messages that several destinations take, and gives their places for
    /// [`Outbox::to`].
    fn shared(&mut self, msgs: &[Concl]) -> (u32, u32) {
        let start = self.msgs.len() as u32;
        self.msgs.extend_from_slice(msgs);
        (start, self.msgs.len() as u32)
    }

    /// Sends a destination the messages at the places `start..end`, which continue its
    /// last run when they follow it.
    #[inline]
    fn to(&mut self, to: Ex, start: u32, end: u32) {
        self.total += (end - start) as usize;
        match self.runs.last_mut() {
            Some(d) if d.to == to && d.end == start => d.end = end,
            _ => self.runs.push(Dest { to, start, end }),
        }
    }

    /// Whether the outbox holds enough to deliver: [`OUTBOX`] messages written, as many
    /// runs, or runs that stand for [`OUTBOX_TOTAL`] messages.
    #[inline]
    fn full(&self) -> bool {
        self.msgs.len() >= OUTBOX || self.runs.len() >= OUTBOX || self.total >= OUTBOX_TOTAL
    }

    fn clear(&mut self) {
        self.msgs.clear();
        self.runs.clear();
        self.total = 0;
        self.delivered = 0;
    }

    /// Orders the runs by destination, keeping the order of each destination's.
    fn group(&mut self) {
        let n = self.runs.len();
        if n < RADIX_MIN {
            self.runs.sort_by_key(|d| d.to);
            return;
        }
        let max = self.runs.iter().map(|d| d.to).max().unwrap_or(0);
        let buckets = 1usize << RADIX_BITS;
        let mask = (buckets - 1) as u32;
        let mut shift = 0u32;
        self.tmp.clear();
        self.tmp.resize(n, Dest::default());
        while shift == 0 || (shift < 32 && max >> shift != 0) {
            self.counts.clear();
            self.counts.resize(buckets, 0);
            for d in &self.runs {
                self.counts[((d.to >> shift) & mask) as usize] += 1;
            }
            let mut at = 0u32;
            for c in self.counts.iter_mut() {
                let k = *c;
                *c = at;
                at += k;
            }
            for &d in &self.runs {
                let b = ((d.to >> shift) & mask) as usize;
                self.tmp[self.counts[b] as usize] = d;
                self.counts[b] += 1;
            }
            std::mem::swap(&mut self.runs, &mut self.tmp);
            shift += RADIX_BITS;
        }
    }
}

/// Where the rules of a context send their conclusions.
pub trait Sink {
    /// Global runs pre-admit row growth in the activation. A world
    /// promotes its private page through its own reservation ledger.
    #[inline]
    fn insert_sub(&mut self, subs: &mut Subs, d: Ex) -> bool {
        subs.insert(d)
    }

    /// Pre-admits temporary data against the run's memory budget and checks the run's
    /// bounds. Returns `true` when the reservation is granted and active, in which case
    /// the caller releases `bytes` with [`Sink::release_data`] when done. Returns `false`
    /// when a bound, pool, stop or arithmetic overflow refuses the reservation; in every
    /// refusal case no net debit remains active on the run's memory count, so the caller
    /// must not call [`Sink::release_data`] for it.
    fn reserve_data(&mut self, _bytes: usize) -> bool {
        true
    }
    /// Reserves data under the same grant and release contract as [`Sink::reserve_data`].
    /// The main saturation checks memory, an existing stop and the activation's
    /// step-local work bound here. The rules poll other bounds at their checkpoints.
    fn admit_data(&mut self, bytes: usize) -> bool {
        self.reserve_data(bytes)
    }
    /// Charges bytes that the rules keep beside their conclusions, whose charge may wait
    /// for a batch, since the caller does not stop on its answer. A release nets against
    /// what waits first.
    fn keep_data(&mut self, bytes: usize) {
        let _ = self.reserve_data(bytes);
    }
    /// Charges bytes that the rules keep in tables the whole run shares, such as the
    /// datatype checker's cache, which outlive the states the rules run on.
    fn keep_shared(&mut self, bytes: usize) {
        self.keep_data(bytes);
    }
    /// Transfers a granted reservation into shared retained storage without an
    /// uncharged gap between release and charge.
    fn retain_shared(&mut self, bytes: usize) {
        self.keep_shared(bytes);
        self.release_data(bytes);
    }
    /// Releases bytes previously granted by [`Sink::reserve_data`] or [`Sink::admit_data`]
    /// or charged by [`Sink::keep_data`]. Refused reservations need no release.
    fn release_data(&mut self, _bytes: usize) {}
    /// Pre-admits `bytes` of peak allocation (including reallocation overlap) before Tier D
    /// grows a retained structure. Returns `false` and leaves no debit active on refusal.
    fn admit_dl(&mut self, _bytes: usize) -> bool {
        !self.stopped()
    }
    /// Commits `kept` retained bytes (`<= admitted`) from a granted [`Sink::admit_dl`]
    /// reservation and releases the unused overlap atomically.
    fn commit_dl(&mut self, _admitted: usize, kept: usize) {
        if kept > 0 {
            self.dl().grow(kept);
        }
    }
    /// Credits `bytes` of retained Tier D storage freed back to the run (for example a
    /// registration buffer released after replay).
    fn credit_dl(&mut self, bytes: usize) {
        if bytes > 0 {
            self.dl().shrink(bytes);
        }
    }
    /// Records an unrepresentable speculative memory reservation (no retained bytes were
    /// committed). Publishes `STOP_MEMORY` only if the run is still `STOP_NONE`, never
    /// upgrading a concurrent `STOP_SPLIT` or `STOP_MERGE`, and raises peak to `usize::MAX`
    /// only when it wins.
    fn speculative_overflow(&mut self) {}
    /// Records an unrepresentable retained memory debit or growth. Marks
    /// `committed_overflow`, raises peak to `usize::MAX`, and publishes `STOP_MEMORY`
    /// (upgrading `STOP_SPLIT`/`STOP_MERGE`).
    fn retained_overflow(&mut self) {}

    /// Sends a named subsumption after admitting its waiting message.
    fn top_chain_sub(
        &mut self,
        _to: Ex,
        _domain: Ex,
        #[cfg(test)] _probe: Option<&super::top_chain_diagnostic::Probe>,
    ) -> bool {
        unreachable!("named-domain rules require an admitted saturation sink")
    }

    /// sends a conclusion to a context, which may be the one the rules run in
    fn send(&mut self, to: Ex, c: Concl);
    /// a conclusion for the context the rules run in
    fn me(&mut self, c: Concl);
    /// several subsumptions for the context the rules run in, reserving once when the sink
    /// buffers them in a vector
    #[inline]
    fn me_subs(&mut self, subs: &[Ex]) {
        for &t in subs {
            self.me(Concl::Sub(t));
        }
    }
    /// the context the rules run in derived an individual other than its root
    fn merged(&mut self) {}
    /// the context `me` transitioned `real: false -> true` due to `from` (or [`REAL_ROOT`])
    fn became_real(&mut self, _me: Ex, _from: Ex) {}
    /// Whether the context `n` is real from its initialization in the run of the sink,
    /// so that a rule of the Horn rules with individuals need not tell it it is real. The
    /// saturation of the Horn rules over an index with individuals makes `owl:Thing` and
    /// each individual real as it initializes them, and its sink answers for them from
    /// level 4 of [`super::horn_rules::spare`] (roadmap item 1025). A world, an EL run
    /// over an index with the Horn normalization and the tests send as before.
    fn real_from_start(&self, _ix: &Index, _n: Ex) -> bool {
        false
    }
    fn filler_entry(&mut self, _slot: usize) -> Option<&mut super::horn_rules::FillerEntry> {
        None
    }
    /// Positive proofs from the first settled stratum, if this run froze one.
    fn proven(&self, _e: Ex) -> Option<&[Ex]> {
        None
    }
    fn proof_poll(&self) -> bool {
        self.go_on()
    }
    /// The immutable dynamic payload, when the sink can lend it. Other sinks
    /// resolve the same key into caller-owned scratch via `core`.
    fn borrowed_core(&self, _e: Ex) -> Option<&[Ex]> {
        None
    }
    /// the conjunction a context stands for, as the sorted expressions that are not
    /// intersections, which the Horn rules read
    fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        let _ = (ix, e, out);
        unreachable!("the Horn rules run only in a saturation")
    }
    /// the context of a conjunction of two or more expressions, sorted, which the Horn
    /// rules create, returning `None` if memory admission or a stop refuses it
    fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
        let _ = core;
        unreachable!("the Horn rules run only in a saturation")
    }
    /// the profile that the context `e` last published, in a run that defers the states
    /// of the automata, and none in any other
    fn profile(&self, e: Ex) -> &[u64] {
        let _ = e;
        &[]
    }
    /// publishes the sorted tokens as the profile of the context the rules run in, and
    /// says whether the profile changed, or `None` when the run's memory refuses it
    fn publish_profile(&mut self, me: Ex, tokens: &[u64]) -> Option<bool> {
        let _ = (me, tokens);
        Some(false)
    }
    /// The reads that Tier D's meters counted since the run's bounds were last checked in
    /// this activation, which every [`super::dl_rules::Meter`] of the activation shares,
    /// or `None` for a sink that keeps no such count (roadmap item 1280).
    fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
        None
    }
    /// Carried remainder of billed subsumption-skip reads for this activation (item 1435),
    /// shared across rules so repeated short skipped checks still accrue work.
    fn subsumed_reads(&self) -> Option<&std::cell::Cell<usize>> {
        None
    }
    /// Carried remainder of billed algebraic cardinality reads for this activation (item 603),
    /// kept per-activation so parallel `dl_steps` threads never race on work billing.
    fn card_reads(&self) -> Option<&std::cell::Cell<usize>> {
        None
    }
    /// Carried remainder of the reads that the guarded dispatch's lookups and merges
    /// charge to the work bound ([`super::dl_rules::finish_guard_meter`]), kept for each
    /// activation so that parallel activations never race on the charge and a lookup
    /// touches no count that the run's threads share.
    fn guard_reads(&self) -> Option<&std::cell::Cell<usize>> {
        None
    }
    /// what the contexts of Tier D share
    fn dl(&self) -> &super::dl_rules::DlRun {
        unreachable!("Tier D runs only in a saturation")
    }
    /// whether the context has conclusions of its own waiting
    fn busy(&self) -> bool {
        false
    }
    /// whether the sink sends the products of the context's backward links with its
    /// forward links and propagations itself, once the activation's to-do list is empty
    /// ([`Run::flush_links`]), so that the rules of `Back`, `Fwd` and the existential
    /// subsumers leave them out. A rule calls it when it has stored such a link or
    /// propagation, so that the sink knows a flush has work.
    fn defer(&mut self) -> bool {
        false
    }
    /// whether the run goes on, after a check of its bounds, for rules whose one
    /// inference can make many conclusions
    fn go_on(&self) -> bool {
        true
    }
    /// whether the run goes on, after a check of its bounds that counts the messages the
    /// sink has sent as waiting, for a rule whose one inference sends many messages
    /// before the activation applies a conclusion
    fn sent_go_on(&mut self) -> bool {
        self.go_on()
    }
    /// Counts `n` conclusions of Tier D for the run's bound on derived conclusions.
    fn worked(&mut self, n: usize) {
        self.dl().count(n);
    }
    /// whether the activation has derived its share of a step of a run in steps, so that
    /// it processes no further clause
    fn pause(&self) -> bool {
        false
    }
    /// whether the run has stopped, without a check of its bounds
    fn stopped(&self) -> bool {
        false
    }
    /// Publishes an unambiguous internal merge stop if allowed by the stop transition
    /// matrix, waking idle workers. Returns `true` only for the winning publisher.
    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        false
    }
    /// Lock-free CAS attempting to publish `STOP_SPLIT` (called under `root_st -> split_slot`
    /// without acquiring `queue`). Returns `true` iff this call won `STOP_SPLIT`.
    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        false
    }
    /// Schedules waking idle workers for a winning `STOP_SPLIT` strictly after releasing
    /// `split_slot` and `root_st`.
    #[cfg(test)]
    fn wake_split_stop(&mut self) {}
    /// Dispatches `horn_rules::sync` into `.text.sparkles_sat` for [`Out`] and ordinary
    /// `.text` for other sinks so cold sink edits do not shift `.text.sparkles_sat`.
    #[inline(always)]
    fn horn_sync(&mut self, ix: &Index, st: &mut State)
    where
        Self: Sized,
    {
        super::horn_rules::sync_cold(ix, st, self);
    }
    /// Dispatches `horn_rules::succ` into `.text.sparkles_sat` for [`Out`] and ordinary
    /// `.text` for other sinks.
    #[inline(always)]
    fn horn_succ(&mut self, ix: &Index, me: Ex, st: &mut State, r: Role, n: Ex, sent: bool) -> bool
    where
        Self: Sized,
    {
        super::horn_rules::succ_cold(ix, me, st, r, n, sent, self)
    }
    /// Dispatches `horn_rules::flush` into `.text.sparkles_sat` for [`Out`] and ordinary
    /// `.text` for other sinks.
    #[inline(always)]
    fn horn_flush(&mut self, ix: &Index, me: Ex, st: &mut State) -> bool
    where
        Self: Sized,
    {
        super::horn_rules::flush_cold(ix, me, st, self)
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_DEBIT: std::cell::RefCell<Option<std::sync::Arc<std::sync::Barrier>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before_debit() {
    let barrier = BEFORE_DEBIT.with(|slot| slot.borrow().clone());
    if let Some(b) = barrier {
        b.wait();
    }
}

impl<'r, 'a> Out<'r, 'a> {
    /// Charges retained bytes from [`Sink::keep_data`] into the run's memory count without
    /// rolling them back on a bound refusal, since the caller keeps the data.
    fn charge_kept(&mut self, bytes: usize) {
        if bytes > isize::MAX as usize {
            self.retained_overflow();
            return;
        }
        if self.outbox.use_credit_slab {
            if bytes <= self.outbox.local_credit {
                self.outbox.local_credit -= bytes;
                return;
            }
            if self.outbox.local_credit > 0 {
                let take = std::mem::take(&mut self.outbox.local_credit);
                let _ = self.run.check_debit(0, bytes - take, 0);
                return;
            }
        }
        let _ = self.run.check_debit(0, bytes, 0);
    }

    #[inline]
    fn refund_local(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        // A local refund stays committed and is unavailable to peers.
        // Apply the same headroom rule as a new slab reservation.
        if self.outbox.use_credit_slab
            && self.run.bounds.max_memory.is_none_or(|limit| {
                let held = self.run.memory.load(Ordering::Relaxed);
                let queued = self.run.queued.load(Ordering::Relaxed);
                self.run
                    .estimate_memory(held, queued)
                    .and_then(|used| used.checked_add(WORKER_CREDIT_HEADROOM))
                    .is_some_and(|used| used <= limit)
            })
            && let Some(next) = self.outbox.local_credit.checked_add(bytes)
        {
            let max = if self.run.horn && self.run.dynamic.is_some() {
                self.run.credit_slab
            } else {
                WORKER_CREDIT_MAX
            };
            if next <= max {
                self.outbox.local_credit = next;
                return;
            }
            let keep = self.run.credit_slab.min(max);
            self.outbox.local_credit = keep;
            self.run.credit(next - keep);
            return;
        }
        self.run.credit(bytes);
    }

    #[inline]
    fn poll_non_memory_bounds(&self) -> bool {
        if !self.run.batch.load(Ordering::Relaxed) {
            self.run.batch_if_congested();
        }
        let b = self.run.bounds;
        if !self.run.steps && b.dl.is_some_and(|d| d.over_work()) {
            self.run.halt(STOP_WORK);
            return false;
        }
        if b.deadline.is_some_and(super::deadline_passed) {
            self.run.halt(STOP_TIMEOUT);
            return false;
        }
        if b.cancelled.is_some_and(|f| f()) {
            self.run.halt(STOP_CANCEL);
            return false;
        }
        !(self.run.stopped() || (self.run.steps && self.dl().past(self.work)))
    }

    #[inline]
    fn reserve_agenda(&mut self, additional: usize) -> bool {
        if self.run.templates.is_none() {
            return true;
        }
        if self.run.stopped() {
            return false;
        }
        let old = self.local.capacity();
        let need = self.local.len().saturating_add(additional);
        if need <= old {
            return true;
        }
        // A reallocation can hold both buffers. Return the old capacity
        // only once the new one has replaced it.
        let cap = need.max(old.saturating_mul(2)).max(4);
        let Some(mut debit) = self.reserve_debit(cap.saturating_mul(size_of::<Concl>()), false)
        else {
            return false;
        };
        self.local.reserve_exact(cap - self.local.len());
        debit.bytes = old.saturating_mul(size_of::<Concl>());
        true
    }

    #[inline]
    fn optional_debit(&mut self, bytes: usize) -> Option<ReservationDebit<'r, 'a>> {
        if !self.reserve_inner::<true>(bytes, true) {
            return None;
        }
        Some(ReservationDebit {
            run: self.run,
            bytes,
        })
    }

    fn reserve_debit(
        &mut self,
        bytes: usize,
        memory_only: bool,
    ) -> Option<ReservationDebit<'r, 'a>> {
        if !self.reserve(bytes, memory_only) {
            return None;
        }
        Some(ReservationDebit {
            run: self.run,
            bytes,
        })
    }

    #[inline]
    fn reserve(&mut self, bytes: usize, memory_only: bool) -> bool {
        self.reserve_inner::<false>(bytes, memory_only)
    }

    /// Optional worker storage competes with queued messages and dynamic
    /// contexts. Decide and debit under the same lock as a slab refill.
    #[inline]
    fn reserve_inner<const OPTIONAL: bool>(&mut self, bytes: usize, memory_only: bool) -> bool {
        if OPTIONAL {
            debug_assert!(memory_only && self.run.bounds.charge.is_none());
        }
        if bytes > isize::MAX as usize {
            self.speculative_overflow();
            return false;
        }
        if !self.run.serialized_admission {
            let waiting = (!memory_only).then(|| self.run.queued.load(Ordering::Relaxed));
            let debit = if OPTIONAL {
                self.run.try_debit(bytes)
            } else {
                self.run.debit_or_stop(bytes)
            };
            let Some(held) = debit else {
                return false;
            };
            let mut debit = ReservationDebit {
                run: self.run,
                bytes,
            };
            let ok = if let Some(waiting) = waiting {
                self.run.check_held(held, waiting)
            } else {
                self.run
                    .check_memory(held, self.run.queued.load(Ordering::Relaxed))
            };
            if !ok || self.run.steps && self.dl().past(self.work) {
                return false;
            }
            debit.bytes = 0;
            return true;
        }
        if !OPTIONAL && self.outbox.use_credit_slab && bytes <= self.outbox.local_credit {
            if memory_only {
                if self.run.stopped() {
                    return false;
                }
            } else if !self.poll_non_memory_bounds() {
                return false;
            }
            self.outbox.local_credit -= bytes;
            return true;
        }
        #[cfg(test)]
        {
            before_debit();
            super::admission_test::hit(super::admission_test::Point::BeforeDebit);
        }
        let already_panicking = std::thread::panicking();
        let mut guard = PaidAdmission {
            run: self.run,
            ledger: Some(super::lock_admission(&self.run.admission)),
            already_panicking,
        };
        if self.run.stopped() {
            return false;
        }
        let cached = if self.outbox.use_credit_slab {
            self.outbox.local_credit
        } else {
            0
        };
        let need = bytes.saturating_sub(cached);
        let slab_want = if self.outbox.use_credit_slab {
            need.max(self.run.credit_slab)
        } else {
            need
        };
        let (debit_bytes, next_committed, used) = {
            let ledger = guard.ledger.as_mut().unwrap();
            loop {
                let want = if slab_want > need {
                    let fits_headroom = ledger
                        .committed
                        .checked_add(slab_want)
                        .and_then(|nc| self.run.estimate_memory(nc, ledger.queued))
                        .is_some_and(|u| {
                            self.run
                                .bounds
                                .max_memory
                                .is_none_or(|m| u.saturating_add(WORKER_CREDIT_HEADROOM) <= m)
                        });
                    if fits_headroom { slab_want } else { need }
                } else {
                    need
                };
                let Some(next_committed) = ledger.committed.checked_add(want) else {
                    if OPTIONAL {
                        return false;
                    }
                    let won = self.run.publish_stop_if_running(STOP_MEMORY);
                    if won {
                        self.run.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                    }
                    drop(guard);
                    if won {
                        self.run.wake_stopped(STOP_MEMORY);
                    }
                    return false;
                };
                let Some(used) = self.run.estimate_memory(next_committed, ledger.queued) else {
                    if OPTIONAL {
                        return false;
                    }
                    let won = self.run.publish_stop_if_running(STOP_MEMORY);
                    if won {
                        self.run.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                    }
                    drop(guard);
                    if won {
                        self.run.wake_stopped(STOP_MEMORY);
                    }
                    return false;
                };
                #[cfg(test)]
                super::admission_test::hit(super::admission_test::Point::Observed);
                if OPTIONAL
                    && self.run.bounds.max_memory.is_some_and(|m| {
                        used.checked_add(WORKER_CREDIT_HEADROOM)
                            .is_none_or(|u| u > m)
                    })
                {
                    return false;
                }
                if self.run.bounds.max_memory.is_some_and(|m| used > m) {
                    let won = self.run.publish_stop_if_running(STOP_MEMORY);
                    if won {
                        self.run.peak.fetch_max(used, Ordering::Relaxed);
                    }
                    drop(guard);
                    if won {
                        self.run.wake_stopped(STOP_MEMORY);
                    }
                    return false;
                }
                if let Some(charge) = self.run.bounds.charge {
                    let more = used.saturating_sub(ledger.paid);
                    if more > 0 {
                        debug_assert_eq!(want, need);
                        self.run.peak.fetch_max(used, Ordering::Relaxed);
                        if !charge(more) {
                            let won = self.run.publish_stop(STOP_MEMORY);
                            drop(guard);
                            if won {
                                self.run.wake_stopped(STOP_MEMORY);
                            }
                            return false;
                        }
                        ledger.paid = used;
                    }
                }
                if self.run.estimate_memory(next_committed, ledger.queued) == Some(used) {
                    break (want, next_committed, used);
                }
            }
        };
        if !memory_only {
            if !self.run.batch.load(Ordering::Relaxed) {
                self.run.batch_if_congested();
            }
            let b = self.run.bounds;
            if !self.run.steps && b.dl.is_some_and(|d| d.over_work()) {
                let won = self.run.publish_stop(STOP_WORK);
                drop(guard);
                if won {
                    self.run.wake_stopped(STOP_WORK);
                }
                return false;
            }
            if b.deadline.is_some_and(super::deadline_passed) {
                let won = self.run.publish_stop(STOP_TIMEOUT);
                drop(guard);
                if won {
                    self.run.wake_stopped(STOP_TIMEOUT);
                }
                return false;
            }
            if b.cancelled.is_some_and(|f| f()) {
                let won = self.run.publish_stop(STOP_CANCEL);
                drop(guard);
                if won {
                    self.run.wake_stopped(STOP_CANCEL);
                }
                return false;
            }
        }
        if self.run.stopped() || (self.run.steps && self.dl().past(self.work)) {
            return false;
        }
        let ledger = guard.ledger.as_mut().unwrap();
        ledger.committed = next_committed;
        self.run.memory.store(next_committed, Ordering::Relaxed);
        ledger.committed_peak = ledger.committed_peak.max(used);
        if self.run.track_admitted_peak {
            self.run.admitted_peak.fetch_max(used, Ordering::Relaxed);
        }
        self.run.peak.fetch_max(used, Ordering::Relaxed);
        if self.outbox.use_credit_slab {
            self.outbox.local_credit = cached + debit_bytes - bytes;
        }
        true
    }
}

impl Sink for Out<'_, '_> {
    fn reserve_data(&mut self, bytes: usize) -> bool {
        self.reserve(bytes, false)
    }
    fn admit_data(&mut self, bytes: usize) -> bool {
        self.reserve(bytes, true)
    }
    fn speculative_overflow(&mut self) {
        if self.run.publish_stop_if_running(STOP_MEMORY) {
            self.run.peak.fetch_max(usize::MAX, Ordering::Relaxed);
            self.run.wake_stopped(STOP_MEMORY);
        }
    }
    fn retained_overflow(&mut self) {
        let won = if self.run.serialized_admission {
            #[cfg(not(test))]
            let _ledger = self.run.admission.lock();
            #[cfg(test)]
            let mut ledger = self.run.admission.lock();
            #[cfg(test)]
            {
                ledger.committed_overflow = true;
            }
            self.run.peak.fetch_max(usize::MAX, Ordering::Relaxed);
            self.run.publish_stop(STOP_MEMORY)
        } else {
            self.run.peak.fetch_max(usize::MAX, Ordering::Relaxed);
            self.run.publish_stop(STOP_MEMORY)
        };
        if won {
            self.run.wake_stopped(STOP_MEMORY);
        }
    }
    /// The bytes wait in the activation until they pass [`KEEP_BATCH`] or it ends, so that
    /// the rules that keep a little at a time do not each update the run's shared counts,
    /// which four threads contend for.
    fn keep_data(&mut self, bytes: usize) {
        if let Some(next) = self.kept.checked_add(bytes) {
            self.kept = next;
            if self.kept >= KEEP_BATCH {
                let kept = std::mem::take(&mut self.kept);
                self.charge_kept(kept);
            }
        } else {
            self.retained_overflow();
        }
    }
    // The reservation already charged `self.run.memory`, so keeping those bytes shared
    // needs neither a release nor a second charge.
    fn retain_shared(&mut self, _bytes: usize) {}
    fn release_data(&mut self, bytes: usize) {
        // what waits uncharged comes off first, and only the rest leaves the count
        let waiting = bytes.min(self.kept);
        self.kept -= waiting;
        let bytes = bytes - waiting;
        self.refund_local(bytes);
    }
    fn admit_dl(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return !self.stopped();
        }
        self.admit_data(bytes)
    }
    fn commit_dl(&mut self, admitted: usize, kept: usize) {
        debug_assert!(
            kept <= admitted,
            "Tier D growth {kept} exceeded admitted bound {admitted}"
        );
        // Keep `kept` in `self.run.memory` and credit only the unused overlap so live
        // memory moves monotonically in one atomic update with no two-ledger double count.
        let release = admitted.saturating_sub(kept);
        if release > 0 {
            self.refund_local(release);
        }
    }
    fn credit_dl(&mut self, bytes: usize) {
        self.refund_local(bytes);
    }

    fn top_chain_sub(
        &mut self,
        to: Ex,
        domain: Ex,
        #[cfg(test)] probe: Option<&super::top_chain_diagnostic::Probe>,
    ) -> bool {
        #[cfg(test)]
        use super::admission_test::{Point, hit};

        #[cfg(test)]
        hit(Point::TopChainGlobalMessage);
        let Some(mut debit) = self.reserve_debit(CONCLUSION_BYTES, false) else {
            return false;
        };
        // The signed queue balance counts ordinary sends only. Transfer to the queue
        // that receives the tag before any wake-up or batch delivery.
        let c = Concl::TopChainSub(domain);
        let batched = to != self.me && self.run.batch.load(Ordering::Relaxed);
        if !batched {
            let ctx = self.run.get(to);
            ctx.todo.lock().push(c);
            debit.bytes = 0;
            if to != self.me && self.run.mark(ctx) {
                self.woke.push_back(to);
            }
        } else {
            self.outbox.push(to, c);
            debit.bytes = 0;
            if self.outbox.full() {
                self.run.deliver(self.outbox, self.woke);
            }
        }
        #[cfg(test)]
        {
            if let Some(probe) = probe {
                probe.global_messages.fetch_add(1, Ordering::Relaxed);
            }
            hit(Point::TopChainGlobalQueued { batched });
        }
        true
    }

    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    #[inline]
    fn send(&mut self, to: Ex, c: Concl) {
        if to == self.me {
            self.me(c);
        } else if self.run.steps {
            // a step delivers its messages at its end, in an order that the threads do
            // not decide
            self.outbox.steps.push((to, c));
            self.sent += 1;
        } else if !self.run.batch.load(Ordering::Relaxed) {
            // one worker meets no other at a to-do list, and sorting costs more than it
            // saves
            let ctx = self.run.get(to);
            ctx.todo.lock().push(c);
            self.sent += 1;
            if self.run.mark(ctx) {
                self.woke.push_back(to);
            }
        } else {
            self.outbox.push(to, c);
            self.sent += 1;
            if self.outbox.full() {
                self.run.deliver(self.outbox, self.woke);
            }
        }
    }

    #[inline]
    fn me(&mut self, c: Concl) {
        if self.reserve_agenda(1) {
            self.local.push(c);
        }
    }

    #[inline]
    fn me_subs(&mut self, subs: &[Ex]) {
        if self.run.templates.is_some() {
            for chunk in subs.chunks(32) {
                if !self.proof_poll() || !self.reserve_agenda(chunk.len()) {
                    return;
                }
                self.local.extend(chunk.iter().copied().map(Concl::Sub));
            }
            return;
        }
        self.local.reserve(subs.len());
        for &t in subs {
            self.local.push(Concl::Sub(t));
        }
    }

    fn merged(&mut self) {
        if !self.run.merged.load(Ordering::Relaxed) {
            self.run.merged.store(true, Ordering::Relaxed);
        }
    }

    fn real_from_start(&self, ix: &Index, n: Ex) -> bool {
        self.run.horn
            && ix.has_individuals()
            && (n == TOP || matches!(ix.head(n).node, Node::Nominal(_)))
    }

    fn became_real(&mut self, me: Ex, from: Ex) {
        if let Some(track) = &self.run.track {
            if let Some(rp) = track.real_parent
                && let Some(slot) = rp.get(me as usize)
            {
                slot.store(from, Ordering::Relaxed);
            }
            if let Some(flag) = track.any_newly_real {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    fn filler_entry(&mut self, slot: usize) -> Option<&mut super::horn_rules::FillerEntry> {
        use super::horn_rules::{FILLER_BYTES, FILLER_SLOTS, FillerEntry};
        if !self.outbox.cache_fillers {
            return None;
        }
        if self.outbox.fillers.is_empty() {
            if !self.reserve_inner::<true>(FILLER_BYTES, true) {
                self.outbox.cache_fillers = false;
                return None;
            }
            self.outbox.fillers = vec![FillerEntry::default(); FILLER_SLOTS];
        }
        self.outbox.fillers.get_mut(slot)
    }
    fn proven(&self, e: Ex) -> Option<&[Ex]> {
        self.run.proofs.get().map(|p| p.row(e))
    }
    fn proof_poll(&self) -> bool {
        self.run.proof_poll()
    }

    fn borrowed_core(&self, e: Ex) -> Option<&[Ex]> {
        (e as usize >= self.run.ctx.len()).then(|| self.run.get_dynamic_core(e))
    }

    fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        out.clear();
        if (e as usize) < self.run.ctx.len() {
            flatten(ix, e, out);
        } else {
            out.extend_from_slice(self.run.get_dynamic_core(e));
        }
    }

    fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
        let d = self.run.dynamic.expect("a run with the Horn rules");
        d.intern_with_budget(core, self)
    }

    fn profile(&self, e: Ex) -> &[u64] {
        self.run
            .dynamic
            .and_then(Dynamic::profiles)
            .map_or(&[], |p| p.get(e))
    }

    fn publish_profile(&mut self, me: Ex, tokens: &[u64]) -> Option<bool> {
        let d = self.run.dynamic.expect("a run with the Horn rules");
        d.publish_profile(me, tokens, self)
    }

    fn dl(&self) -> &super::dl_rules::DlRun {
        self.run.bounds.dl.expect("a run with Tier D")
    }
    fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
        Some(&self.meter.reads)
    }
    fn subsumed_reads(&self) -> Option<&std::cell::Cell<usize>> {
        Some(&self.meter.sub_reads)
    }
    fn card_reads(&self) -> Option<&std::cell::Cell<usize>> {
        self.run.steps.then_some(&self.meter.card_reads)
    }
    fn guard_reads(&self) -> Option<&std::cell::Cell<usize>> {
        Some(&self.meter.guard_reads)
    }

    #[inline]
    fn busy(&self) -> bool {
        !self.local.is_empty()
    }

    #[inline]
    fn defer(&mut self) -> bool {
        self.pending = true;
        true
    }

    fn go_on(&self) -> bool {
        // An activation of a run in steps that alone derived more than the run's bound
        // ends its inference, and the run is past its bound whatever the others derive.
        // The activation decides it from its own count, so no schedule changes it.
        if self.run.steps && self.dl().past(self.work) {
            return false;
        }
        #[cfg(test)]
        if super::admission_test::has_hook() {
            return self.run.check(0, 0, 0);
        }
        // Fast lock-free poll when no memory or queued delta is being charged: initial
        // memory and every allocation/queue increment have already been admitted through
        // `self.run.admission`, so polling deadline/cancellation/work does not need the
        // global admission mutex.
        if self.run.serialized_admission
            && self.run.bounds.dl.is_none()
            && self.run.bounds.charge.is_none()
            && self
                .run
                .bounds
                .dynamic
                .is_none_or(|d| d.unadmitted_bytes() == self.run.initial_dynamic)
        {
            if self.run.stopped() {
                return false;
            }
            let _halt = HaltOnPanic::new(self.run);
            return self.poll_non_memory_bounds();
        }
        self.run.check(0, 0, 0)
    }

    fn sent_go_on(&mut self) -> bool {
        if self.run.steps && self.dl().past(self.work) {
            return false;
        }
        // the messages count as waiting from here on, as they do when the activation
        // counts them after a conclusion
        let queued = std::mem::take(&mut self.sent) as isize;
        self.run.check(0, 0, queued)
    }

    #[inline]
    fn worked(&mut self, n: usize) {
        if self.dl().count(n) {
            self.work = self.work.saturating_add(n);
        } else {
            self.run.halt(STOP_WORK);
        }
    }

    #[inline]
    fn pause(&self) -> bool {
        self.run.steps && (self.work >= STEP_WORK || self.dl().past(self.work))
    }

    #[inline]
    fn stopped(&self) -> bool {
        self.run.stopped()
    }

    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        self.run.halt_merge()
    }

    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        self.run.publish_split_stop()
    }

    #[cfg(test)]
    fn wake_split_stop(&mut self) {
        self.wake_split = true;
    }

    #[inline(always)]
    fn horn_sync(&mut self, ix: &Index, st: &mut State) {
        super::horn_rules::sync_sat(ix, st, self);
    }

    #[inline(always)]
    fn horn_succ(
        &mut self,
        ix: &Index,
        me: Ex,
        st: &mut State,
        r: Role,
        n: Ex,
        sent: bool,
    ) -> bool {
        super::horn_rules::succ_sat(ix, me, st, r, n, sent, self)
    }

    #[inline(always)]
    fn horn_flush(&mut self, ix: &Index, me: Ex, st: &mut State) -> bool {
        super::horn_rules::flush_sat(ix, me, st, self)
    }
}

impl Out<'_, '_> {
    /// Sends the same messages to each destination in turn, as [`Sink::send`] does one
    /// at a time. An outbox writes them once and gives each destination a run that
    /// points at them, a run without one takes each to-do list's lock once, and a run in
    /// steps keeps a message for each destination in its own list (roadmap item 889).
    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    fn send_all(&mut self, dests: &[Ex], msgs: &[Concl]) {
        if msgs.is_empty() {
            return;
        }
        if self.run.steps {
            for &to in dests {
                for &c in msgs {
                    self.send(to, c);
                }
            }
            return;
        }
        let batch = self.run.batch.load(Ordering::Relaxed);
        if batch {
            let mut at = None;
            for &to in dests {
                if to == self.me {
                    if !self.reserve_agenda(msgs.len()) {
                        return;
                    }
                    self.local.extend_from_slice(msgs);
                    continue;
                }
                self.sent += msgs.len();
                let (start, end) = match at {
                    Some(at) => at,
                    None => *at.insert(self.outbox.shared(msgs)),
                };
                self.outbox.to(to, start, end);
            }
            if self.outbox.full() {
                self.run.deliver(self.outbox, self.woke);
            }
        } else {
            for &to in dests {
                if to == self.me {
                    if !self.reserve_agenda(msgs.len()) {
                        return;
                    }
                    self.local.extend_from_slice(msgs);
                    continue;
                }
                self.sent += msgs.len();
                let ctx = self.run.get(to);
                ctx.todo.lock().extend_from_slice(msgs);
                if self.run.mark(ctx) {
                    self.woke.push_back(to);
                }
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static PROBE_PUBLISH_HOOK: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn invoke_probe_publish_hook() {
    PROBE_PUBLISH_HOOK.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f();
        }
    });
}

#[cfg(test)]
fn with_probe_publish_hook<R>(hook: impl Fn() + 'static, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PROBE_PUBLISH_HOOK.with(|h| *h.borrow_mut() = None);
        }
    }
    PROBE_PUBLISH_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    let _reset = Reset;
    f()
}

impl<'a> Run<'a> {
    fn get_dynamic_core(&self, e: Ex) -> &'a [Ex] {
        self.dynamic.expect("a run with the Horn rules").core(e)
    }
}

/// The expressions an expression is the intersection of, sorted, without `owl:Thing`.
pub fn flatten(ix: &Index, e: Ex, out: &mut Vec<Ex>) {
    let start = out.len();
    let mut stack = vec![e];
    while let Some(x) = stack.pop() {
        match ix.head(x).node {
            Node::Conj(a, b) => {
                stack.push(a);
                stack.push(b);
            }
            Node::Top => {}
            _ => out.push(x),
        }
    }
    out[start..].sort_unstable();
    let mut v = out.split_off(start);
    v.dedup();
    out.extend(v);
}

/// The contexts of conjunctions that the Horn rules create during a saturation, with ids
/// above the index's: a sharded table from each conjunction, as its sorted expressions,
/// to its id, and an append-only table of the conjunctions and their contexts whose
/// entries never move, so that a worker reads a context without a lock on the table.
pub struct Dynamic {
    // Only a disposable lower program can continue monotonically. Keep
    // its first-stratum proof rows with the same conjunction dictionary.
    frozen: Option<Mutex<Option<SuccessorProofs>>>,
    template_generation: usize,
    base: Ex,
    shards: Box<[Shard]>,
    /// Global writer lock acquired strictly after `shards[s]` to bind segment growth to the
    /// exact next ID; never held across memory admission callbacks.
    alloc_lock: Mutex<()>,
    next: std::sync::atomic::AtomicU32,
    segs: Box<[OnceLock<Box<[Slot]>>]>,
    bytes: AtomicUsize,
    unadmitted_bytes: AtomicUsize,
    /// the profiles that the contexts of a run that defers the states of the automata
    /// publish, which only such a run has ([`Dynamic::with_profiles`])
    profiles: Option<Box<Profiles>>,
}

type ProfileSeg = Box<[OnceLock<Box<[u64]>>]>;

/// The profiles of a run that defers the states of the automata (F24, "Deferred states
/// of the Horn rules"): for each context, the id of the sorted tokens it last published,
/// and an append-only table of the token lists, whose entries never move, so that a
/// worker reads the profile of another context without a lock. A context's own worker
/// is the only writer of its id.
pub struct Profiles {
    /// the first id of the contexts of conjunctions
    base: Ex,
    /// the ids of the profiles of the index's contexts, 0 for the empty profile
    index: Box<[AtomicU32]>,
    /// those of the contexts of conjunctions, in segments as [`Dynamic`] keeps its slots
    conj: Box<[OnceLock<Box<[AtomicU32]>>]>,
    /// the token lists, by one less than their id
    sets: Box<[OnceLock<ProfileSeg>]>,
    ids: Mutex<FxHashMap<Box<[u64]>, u32>>,
}

/// The bytes of a profile's entry in [`Profiles`] beside its two copies of the tokens:
/// the boxes, the id and the entry's share of the hash table.
const PROFILE_BYTES: usize = 64;

/// The segment of an offset in a table whose first segment has [`SEG0`] entries and whose
/// further ones double, and the place in it.
#[inline]
fn seg_of(off: usize) -> (usize, usize) {
    let k = (off / SEG0 + 1).ilog2() as usize;
    (k, off - SEG0 * ((1 << k) - 1))
}

impl Profiles {
    fn new(base: Ex) -> Profiles {
        Profiles {
            base,
            index: (0..base).map(|_| AtomicU32::new(0)).collect(),
            conj: (0..32).map(|_| OnceLock::new()).collect(),
            sets: (0..32).map(|_| OnceLock::new()).collect(),
            ids: Mutex::new(FxHashMap::default()),
        }
    }

    /// The bytes of the table before any context publishes.
    fn initial_bytes(&self) -> usize {
        self.index.len() * 4
            + self.conj.len() * std::mem::size_of::<OnceLock<Box<[AtomicU32]>>>()
            + self.sets.len() * std::mem::size_of::<OnceLock<Box<[OnceLock<Box<[u64]>>]>>>()
    }

    fn slot(&self, e: Ex) -> Option<&AtomicU32> {
        if e < self.base {
            return self.index.get(e as usize);
        }
        let (k, at) = seg_of((e - self.base) as usize);
        self.conj.get(k)?.get().map(|s| &s[at])
    }

    fn set(&self, id: u32) -> &[u64] {
        if id == 0 {
            return &[];
        }
        let (k, at) = seg_of(id as usize - 1);
        self.sets
            .get(k)
            .and_then(|s| s.get())
            .and_then(|s| s[at].get())
            .map_or(&[], |b| b)
    }

    /// The tokens the context last published, sorted.
    pub fn get(&self, e: Ex) -> &[u64] {
        self.set(self.slot(e).map_or(0, |a| a.load(Ordering::Acquire)))
    }

    /// Publishes the sorted tokens as the profile of `e`, which its own worker calls.
    /// The answer is whether the profile changed, or `None` when the run's memory
    /// refuses the entry, which is admitted before it is allocated and outside the
    /// table's lock. The bytes kept go to `kept`.
    fn publish<B: DynamicBudget>(
        &self,
        e: Ex,
        tokens: &[u64],
        budget: &mut B,
        kept: &AtomicUsize,
    ) -> Option<bool> {
        debug_assert!(tokens.is_sorted());
        if self.get(e) == tokens {
            return Some(false);
        }
        enum Step {
            Have(u32),
            New(u32, usize),
            Need(usize),
            Overflow,
        }
        let set_slot = std::mem::size_of::<OnceLock<Box<[u64]>>>();
        // the bytes admitted and not yet kept go back to the budget on every way out,
        // a panic included
        let mut guard = DynamicCredit { held: 0, budget };
        let id = if tokens.is_empty() {
            0
        } else {
            loop {
                let step = {
                    let mut ids = self.ids.lock();
                    if let Some(&id) = ids.get(tokens) {
                        Step::Have(id)
                    } else {
                        let id = ids.len() + 1;
                        let (k, at) = seg_of(id - 1);
                        let total = tokens
                            .len()
                            .checked_mul(16)
                            .and_then(|n| n.checked_add(PROFILE_BYTES))
                            .filter(|_| k < self.sets.len() && id < u32::MAX as usize)
                            .and_then(|n| {
                                if self.sets[k].get().is_some() {
                                    Some(n)
                                } else {
                                    SEG0.checked_shl(k as u32)?
                                        .checked_mul(set_slot)?
                                        .checked_add(n)
                                }
                            });
                        match total {
                            None => Step::Overflow,
                            Some(total) if total <= guard.held => {
                                let seg = self.sets[k].get_or_init(|| {
                                    (0..SEG0 << k).map(|_| OnceLock::new()).collect()
                                });
                                let _ = seg[at].set(tokens.into());
                                ids.insert(tokens.into(), id as u32);
                                Step::New(id as u32, total)
                            }
                            Some(total) => Step::Need(total - guard.held),
                        }
                    }
                };
                match step {
                    Step::Have(id) => break id,
                    Step::New(id, used) => {
                        kept.fetch_add(used, Ordering::Relaxed);
                        guard.held -= used;
                        break id;
                    }
                    Step::Need(more) => {
                        if !guard.budget.admit(more) {
                            return None;
                        }
                        guard.held += more;
                    }
                    Step::Overflow => {
                        guard.budget.on_overflow();
                        return None;
                    }
                }
            }
        };
        // the place of the context's id, whose segment a conjunction's first profile makes
        let slot = match self.slot(e) {
            Some(slot) => slot,
            None => {
                let (k, at) = seg_of((e - self.base) as usize);
                let bytes = (k < self.conj.len())
                    .then(|| SEG0.checked_shl(k as u32)?.checked_mul(4))
                    .flatten();
                let Some(bytes) = bytes else {
                    guard.budget.on_overflow();
                    return None;
                };
                if guard.held < bytes {
                    if !guard.budget.admit(bytes - guard.held) {
                        return None;
                    }
                    guard.held = bytes;
                }
                let mut made = false;
                let seg = self.conj[k].get_or_init(|| {
                    made = true;
                    (0..SEG0 << k).map(|_| AtomicU32::new(0)).collect()
                });
                if made {
                    kept.fetch_add(bytes, Ordering::Relaxed);
                    guard.held -= bytes;
                }
                &seg[at]
            }
        };
        slot.store(id, Ordering::Release);
        Some(true)
    }
}

/// One shard of [`Dynamic`]'s table from conjunctions to ids.
type Shard = Mutex<hashbrown::HashTable<(u64, Ex)>>;

#[derive(Default)]
struct Slot {
    core: OnceLock<Box<[Ex]>>,
    ctx: OnceLock<Box<Ctx>>,
}

/// The slots of the first segment of [`Dynamic`]; each further one doubles.
const SEG0: usize = 1024;
/// The shards of [`Dynamic`]'s table.
const SHARDS: usize = 64;

/// Budget adapter for [`Dynamic::intern_with_budget`], shared by worker `Out`,
/// `WorldSink`, and the between-rounds group-test driver.
pub(super) trait DynamicBudget {
    fn admit(&mut self, bytes: usize) -> bool;
    fn credit(&mut self, bytes: usize);
    fn on_overflow(&mut self);
}

impl DynamicBudget for Out<'_, '_> {
    fn admit(&mut self, bytes: usize) -> bool {
        self.admit_dl(bytes)
    }
    fn credit(&mut self, bytes: usize) {
        self.credit_dl(bytes);
    }
    fn on_overflow(&mut self) {
        self.speculative_overflow();
    }
}

/// Unwind-safe credit holder for [`Dynamic::intern_with_budget`], refunding any unused
/// reservation strictly outside both shard and allocation locks.
struct DynamicCredit<'b, B: DynamicBudget> {
    held: usize,
    budget: &'b mut B,
}

impl<B: DynamicBudget> Drop for DynamicCredit<'_, B> {
    fn drop(&mut self) {
        if self.held > 0 {
            let back = std::mem::take(&mut self.held);
            self.budget.credit(back);
        }
    }
}

impl Dynamic {
    pub(super) fn retain_proofs(&mut self) {
        self.frozen = Some(Mutex::new(None));
    }

    pub(super) fn discard_proofs(&mut self) {
        if let Some(Some(p)) = self.frozen.take().map(Mutex::into_inner) {
            *self.bytes.get_mut() -= p.bytes();
        }
    }

    pub(super) fn empty_bytes() -> usize {
        SHARDS * size_of::<Shard>() + 32 * size_of::<OnceLock<Box<[Slot]>>>()
    }

    pub fn new(base: Ex) -> Dynamic {
        Dynamic {
            frozen: None,
            template_generation: 0,
            base,
            shards: (0..SHARDS)
                .map(|_| Mutex::new(hashbrown::HashTable::new()))
                .collect(),
            alloc_lock: Mutex::new(()),
            next: std::sync::atomic::AtomicU32::new(0),
            segs: (0..32).map(|_| OnceLock::new()).collect(),
            bytes: AtomicUsize::new(0),
            unadmitted_bytes: AtomicUsize::new(0),
            profiles: None,
        }
    }

    /// The table of a run that defers the states of the automata, with the profiles its
    /// contexts publish. The profiles' first table counts as bytes that the run has still
    /// to admit, as a segment of the conjunctions does.
    pub fn with_profiles(base: Ex) -> Dynamic {
        let mut d = Dynamic::new(base);
        let profiles = Profiles::new(base);
        let bytes = profiles.initial_bytes();
        d.profiles = Some(Box::new(profiles));
        *d.bytes.get_mut() = bytes;
        *d.unadmitted_bytes.get_mut() = bytes;
        d
    }

    /// The profiles of a run that defers the states of the automata.
    #[inline]
    pub fn profiles(&self) -> Option<&Profiles> {
        self.profiles.as_deref()
    }

    /// Publishes a context's profile ([`Profiles::publish`]).
    pub(super) fn publish_profile<B: DynamicBudget>(
        &self,
        e: Ex,
        tokens: &[u64],
        budget: &mut B,
    ) -> Option<bool> {
        self.profiles
            .as_ref()
            .expect("a run that defers the states of the automata")
            .publish(e, tokens, budget, &self.bytes)
    }

    fn next_seg_bytes(&self, off: usize) -> Option<usize> {
        let k = (off / SEG0 + 1).ilog2() as usize;
        if k >= self.segs.len() {
            return None;
        }
        if self.segs[k].get().is_some() {
            Some(0)
        } else {
            (SEG0 << k).checked_mul(std::mem::size_of::<Slot>())
        }
    }

    fn slot_with_delta(&self, e: Ex) -> (&Slot, usize) {
        let off = (e - self.base) as usize;
        let k = (off / SEG0 + 1).ilog2() as usize;
        let at = off - SEG0 * ((1 << k) - 1);
        let mut grown = 0usize;
        let seg = self.segs[k].get_or_init(|| {
            grown = (SEG0 << k) * std::mem::size_of::<Slot>();
            (0..SEG0 << k).map(|_| Slot::default()).collect()
        });
        (&seg[at], grown)
    }

    fn slot(&self, e: Ex) -> &Slot {
        let (slot, grown) = self.slot_with_delta(e);
        if grown > 0 {
            self.bytes.fetch_add(grown, Ordering::Relaxed);
            self.unadmitted_bytes.fetch_add(grown, Ordering::Relaxed);
        }
        slot
    }

    /// The id of a conjunction of two or more sorted expressions, pre-admitting segment,
    /// entry, and shard-table growth strictly outside locks. Admitted bytes live in the
    /// caller's ledger (not `unadmitted_bytes`), so they are counted once.
    pub(super) fn intern_with_budget<B: DynamicBudget>(
        &self,
        core: &[Ex],
        budget: &mut B,
    ) -> Option<Ex> {
        use std::hash::BuildHasher;
        debug_assert!(core.len() >= 2 && core.is_sorted());
        let h = rustc_hash::FxBuildHasher.hash_one(core);
        let shard_idx = (h >> 32) as usize % SHARDS;
        // Fast read path: hit requires zero bytes and never acquires `alloc_lock`.
        if let Some(&(_, e)) = self.shards[shard_idx]
            .lock()
            .find(h, |&(hash, id)| hash == h && self.core(id) == core)
        {
            return Some(e);
        }
        let Some(entry_bytes) = core
            .len()
            .checked_mul(std::mem::size_of::<Ex>())
            .and_then(|n| n.checked_add(64 + std::mem::size_of::<Ctx>()))
        else {
            budget.on_overflow();
            return None;
        };
        let map_entry = std::mem::size_of::<(u64, Ex)>();
        let mut guard = DynamicCredit { held: 0, budget };
        loop {
            enum Step {
                Hit(Ex),
                Done(Ex),
                Need(usize),
                Overflow,
            }
            let step = {
                let mut m = self.shards[shard_idx].lock();
                if let Some(&(_, e)) = m.find(h, |&(hash, id)| hash == h && self.core(id) == core) {
                    Step::Hit(e)
                } else {
                    let _alloc = self.alloc_lock.lock();
                    let next_off = self.next.load(Ordering::Relaxed);
                    let id_ok = self.base.checked_add(next_off);
                    let seg_bytes = self.next_seg_bytes(next_off as usize);
                    let map_grow = if m.len() == m.capacity() {
                        super::dl_clause::next_hash_table_bytes(m.capacity(), map_entry)
                    } else {
                        Some(0)
                    };
                    match (
                        id_ok,
                        seg_bytes
                            .and_then(|s| entry_bytes.checked_add(s))
                            .and_then(|t| t.checked_add(map_grow?)),
                    ) {
                        (Some(e), Some(total)) if total <= guard.held => {
                            let actual_off = self.next.fetch_add(1, Ordering::Relaxed);
                            debug_assert_eq!(actual_off, next_off);
                            let (slot, seg_grown) = self.slot_with_delta(e);
                            let b: Box<[Ex]> = core.into();
                            assert!(slot.core.set(b).is_ok());
                            let before_map =
                                super::dl_clause::hash_table_bytes(m.capacity(), map_entry);
                            m.insert_unique(h, (h, e), |entry| entry.0);
                            let map_grown =
                                super::dl_clause::hash_table_bytes(m.capacity(), map_entry)
                                    .saturating_sub(before_map);
                            let actual_used = entry_bytes + seg_grown + map_grown;
                            debug_assert!(actual_used <= guard.held);
                            self.bytes.fetch_add(actual_used, Ordering::Relaxed);
                            guard.held -= actual_used;
                            Step::Done(e)
                        }
                        (Some(_), Some(total)) => Step::Need(total - guard.held),
                        _ => Step::Overflow,
                    }
                }
            };
            match step {
                Step::Hit(e) | Step::Done(e) => return Some(e),
                Step::Overflow => {
                    if guard.held > 0 {
                        let back = std::mem::take(&mut guard.held);
                        guard.budget.credit(back);
                    }
                    guard.budget.on_overflow();
                    return None;
                }
                Step::Need(needed) => {
                    if !guard.budget.admit(needed) {
                        return None;
                    }
                    guard.held += needed;
                }
            }
        }
    }

    /// Allocates a fresh dynamic context ID with `core` without inserting it into the
    /// deduplication shards, pre-admitting segment and payload bytes through `budget`
    /// before allocating.
    pub(super) fn alloc_unique_with_budget<B: DynamicBudget>(
        &self,
        core: &[Ex],
        budget: &mut B,
    ) -> Option<Ex> {
        debug_assert!(core.is_sorted());
        let Some(entry_bytes) = std::mem::size_of_val(core)
            .checked_add(64)
            .and_then(|n| n.checked_add(std::mem::size_of::<Ctx>()))
        else {
            budget.on_overflow();
            return None;
        };
        let mut guard = DynamicCredit { held: 0, budget };
        loop {
            enum Step {
                Done(Ex),
                Need(usize),
                Overflow,
            }
            let step = {
                let _alloc = self.alloc_lock.lock();
                let next_off = self.next.load(Ordering::Relaxed);
                let id_ok = self.base.checked_add(next_off);
                let seg_bytes = self.next_seg_bytes(next_off as usize);
                match (id_ok, seg_bytes.and_then(|s| entry_bytes.checked_add(s))) {
                    (Some(e), Some(total)) if total <= guard.held => {
                        let actual_off = self.next.fetch_add(1, Ordering::Relaxed);
                        debug_assert_eq!(actual_off, next_off);
                        let (slot, seg_grown) = self.slot_with_delta(e);
                        let b: Box<[Ex]> = core.into();
                        assert!(slot.core.set(b).is_ok());
                        let actual_used = entry_bytes + seg_grown;
                        debug_assert!(actual_used <= guard.held);
                        self.bytes.fetch_add(actual_used, Ordering::Relaxed);
                        guard.held -= actual_used;
                        Step::Done(e)
                    }
                    (Some(_), Some(total)) => Step::Need(total - guard.held),
                    _ => Step::Overflow,
                }
            };
            match step {
                Step::Done(e) => return Some(e),
                Step::Overflow => {
                    if guard.held > 0 {
                        let back = std::mem::take(&mut guard.held);
                        guard.budget.credit(back);
                    }
                    guard.budget.on_overflow();
                    return None;
                }
                Step::Need(needed) => {
                    if !guard.budget.admit(needed) {
                        return None;
                    }
                    guard.held += needed;
                }
            }
        }
    }

    /// The id of a conjunction of two or more sorted expressions (unadmitted legacy/test
    /// entry point; adds bytes to both `bytes` and `unadmitted_bytes`).
    #[cfg(test)]
    pub fn intern(&self, core: &[Ex]) -> Ex {
        use std::hash::BuildHasher;
        debug_assert!(core.len() >= 2 && core.is_sorted());
        let h = rustc_hash::FxBuildHasher.hash_one(core);
        let mut m = self.shards[(h >> 32) as usize % SHARDS].lock();
        if let Some(&(_, e)) = m.find(h, |&(hash, id)| hash == h && self.core(id) == core) {
            return e;
        }
        let _alloc = self.alloc_lock.lock();
        let e = self.base + self.next.fetch_add(1, Ordering::Relaxed);
        let (slot, seg_grown) = self.slot_with_delta(e);
        let b: Box<[Ex]> = core.into();
        assert!(slot.core.set(b).is_ok());
        let map_entry = std::mem::size_of::<(u64, Ex)>();
        let before_map = super::dl_clause::hash_table_bytes(m.capacity(), map_entry);
        m.insert_unique(h, (h, e), |entry| entry.0);
        let map_grown =
            super::dl_clause::hash_table_bytes(m.capacity(), map_entry).saturating_sub(before_map);
        let added =
            std::mem::size_of_val(core) + 64 + std::mem::size_of::<Ctx>() + seg_grown + map_grown;
        self.bytes.fetch_add(added, Ordering::Relaxed);
        self.unadmitted_bytes.fetch_add(added, Ordering::Relaxed);
        e
    }

    /// The id of a conjunction the table holds, without creating one.
    pub fn find(&self, core: &[Ex]) -> Option<Ex> {
        use std::hash::BuildHasher;
        let h = rustc_hash::FxBuildHasher.hash_one(core);
        self.shards[(h >> 32) as usize % SHARDS]
            .lock()
            .find(h, |&(hash, id)| hash == h && self.core(id) == core)
            .map(|&(_, id)| id)
    }

    /// The first id of the table's contexts.
    pub fn base(&self) -> Ex {
        self.base
    }

    /// Moves the table's contexts to the ids from `base` upward, when the index of the
    /// next run has more expressions (roadmap item 753). The caller shifts the ids that
    /// the kept states name ([`State::shift_contexts`]).
    pub fn rebase(
        &mut self,
        base: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        debug_assert!(base >= self.base);
        let delta = base - self.base;
        if delta == 0 {
            return Ok(());
        }
        self.base = base;
        for shard in self.shards.iter_mut() {
            tick(1)?;
            for (_, e) in shard.get_mut().iter_mut() {
                *e = e.checked_add(delta).ok_or(super::Error::Memory {
                    limit: Ex::MAX as usize,
                    used: usize::MAX,
                })?;
                tick(1)?;
            }
        }
        Ok(())
    }

    /// Whether the id is one of the table's contexts.
    pub fn holds(&self, e: Ex) -> bool {
        e >= self.base && ((e - self.base) as usize) < self.len()
    }

    pub fn core(&self, e: Ex) -> &[Ex] {
        self.slot(e).core.get().map_or(&[], |c| c)
    }

    pub fn ctx(&self, e: Ex) -> &Ctx {
        self.slot(e).ctx.get_or_init(Box::default)
    }

    /// The context of a conjunction, when the saturation has made one.
    pub fn get_ctx(&self, e: Ex) -> Option<&Ctx> {
        self.slot(e).ctx.get().map(|c| &**c)
    }

    /// The contexts created.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.next.load(Ordering::Relaxed) as usize
    }

    /// The bytes of the tables and the conjunctions.
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Bytes in `self` not yet accounted inside `Run::memory` / `Totals::memory`.
    pub(super) fn unadmitted_bytes(&self) -> usize {
        self.unadmitted_bytes.load(Ordering::Relaxed)
    }

    /// Re-bases `unadmitted_bytes` to total `bytes` when a fresh incremental call starts
    /// with a `base` that excludes pre-existing dynamic table payloads.
    pub(super) fn sync_unadmitted_on_begin_run(&mut self) {
        *self.unadmitted_bytes.get_mut() = *self.bytes.get_mut();
        self.template_generation = self.template_generation.saturating_add(1);
    }

    /// Calls `f` on each initialized context, without creating any.
    pub fn each(&self, mut f: impl FnMut(&Ctx)) {
        for c in (0..self.len() as Ex).filter_map(|i| self.slot(self.base + i).ctx.get()) {
            f(c);
        }
    }

    /// Tables/cores and the states of initialized contexts, without creating any.
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Cooperatively polled variant of [`Dynamic::retained_bytes`].
    pub fn retained_bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut total = self.bytes();
        for i in 0..self.len() as Ex {
            tick(1)?;
            if let Some(c) = self.slot(self.base + i).ctx.get() {
                total += c.st.lock().bytes_poll(tick)?;
            }
        }
        Ok(total)
    }
}

impl<'a> Run<'a> {
    #[inline]
    fn get(&self, e: Ex) -> &'a Ctx {
        match self.ctx.get(e as usize) {
            Some(c) => c.get_or_init(Box::default),
            None => self.get_dynamic(e),
        }
    }

    /// The context of a conjunction that the Horn rules created.
    #[cold]
    #[inline(never)]
    fn get_dynamic(&self, e: Ex) -> &'a Ctx {
        self.dynamic
            .expect("a context above the index's in a run with the Horn rules")
            .ctx(e)
    }

    /// Marks a context active, and says whether this call did, so that the caller
    /// schedules it. The plain load first keeps a busy context's flag from bouncing
    /// between cores. It cannot miss a context that is going idle: a sender pushes to the
    /// to-do list before it looks at the flag, and the processing worker clears the flag
    /// before it looks at the list, both under the list's lock.
    #[inline]
    fn mark(&self, c: &Ctx) -> bool {
        !(c.active.load(Ordering::SeqCst) || c.active.swap(true, Ordering::SeqCst))
    }

    fn linked(&self, link: u64) -> &'a Ctx {
        let e = (link - 2) as Ex;
        if let Some(slot) = self.ctx.get(e as usize) {
            slot.get().expect("initialized static flush context")
        } else {
            self.dynamic
                .and_then(|d| d.get_ctx(e))
                .expect("initialized dynamic flush context")
        }
    }

    /// An empty segment records a refused reservation. The run has stopped,
    /// and no worker may publish a context from that segment.
    fn prepare_link(&self, e: Ex, admit: impl FnOnce(usize) -> bool) -> Option<&AtomicU64> {
        let (k, at) = seg_of(e as usize);
        let links = self.r3_links[k].get_or_init(|| {
            let len = SEG0 << k;
            if !admit(len.saturating_mul(std::mem::size_of::<AtomicU64>())) {
                return Box::default();
            }
            (0..len).map(|_| AtomicU64::new(0)).collect()
        });
        links.get(at)
    }

    fn r3_link(&self, e: Ex) -> &AtomicU64 {
        let (k, at) = seg_of(e as usize);
        &self.r3_links[k].get().expect("published flush segment")[at]
    }

    /// Publish the count before giving up either active ownership or the busy credit.
    /// A collision transfers an existing, nonzero link directly to the next batch.
    fn hold(&self, e: Ex, link: &AtomicU64) {
        self.link_hold(e, link);
        self.held_n.fetch_add(1, Ordering::SeqCst);
    }

    fn link_hold(&self, e: Ex, link: &AtomicU64) {
        let mut head = self.held_head.load(Ordering::SeqCst);
        loop {
            link.store(head, Ordering::SeqCst);
            match self.held_head.compare_exchange(
                head,
                u64::from(e) + 2,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => head = actual,
            }
        }
    }

    /// A busy credit or the queue mutex prevents a new generation during this pop.
    /// Within one generation the released list only shrinks.
    fn pop_permit(&self) -> Option<Ex> {
        loop {
            let head = self.released_head.load(Ordering::SeqCst);
            if head == END {
                return None;
            }
            let next = self.r3_link((head - 2) as Ex).load(Ordering::SeqCst);
            if self
                .released_head
                .compare_exchange(head, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Some((head - 2) as Ex);
            }
        }
    }

    fn transfer_permit(&self) -> Option<Ex> {
        let e = self.pop_permit()?;
        let old = self.pending.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(old >= 2);
        Some(e)
    }

    /// Transfer the current credit to the next task, or retire and wait. Only the
    /// last busy worker can freeze a generation. It replaces 1 with k in one store.
    fn next_settled(&self) -> Option<(Ex, Activation)> {
        if self.stopped() {
            return None;
        }
        if let Some(e) = self.transfer_permit() {
            return Some((e, Activation::Permit));
        }
        let mut q = loop {
            if self.stopped() {
                return None;
            }
            let p = self.pending.load(Ordering::SeqCst);
            debug_assert!(p >= 1);
            if p > 1 {
                if self
                    .pending
                    .compare_exchange(p, p - 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    break self.queue.lock();
                }
                continue;
            }
            if !self.check(0, 0, 0) {
                return None;
            }
            if self.proofs.get().is_none()
                && self.held_n.load(Ordering::SeqCst) != 0
                && self.assembly_work.is_none()
                && !self.bounds.partial
                && let Some(h) = self.ix.horn.as_ref()
                // Freezing every context for a sparse set of universals
                // can cost more than the few conjunctions it eliminates.
                // Keep the mandatory recursive-successor proofs independent.
                && (h.share_successors
                    || (h.has_fresh_subsumptions()
                        && h.defer.is_none()
                        && h.blocks.all.len().saturating_mul(256) >= self.ctx.len()))
            {
                let proofs = self.freeze_proofs_inner(!h.share_successors)?;
                assert!(self.proofs.set(proofs).is_ok());
            }
            let q = self.queue.lock();
            if self.stopped() {
                self.ready.notify_all();
                return None;
            }
            debug_assert!(q.is_empty());
            debug_assert_eq!(self.pending.load(Ordering::SeqCst), 1);
            debug_assert_eq!(self.released_head.load(Ordering::SeqCst), END);
            let k = self.held_n.swap(0, Ordering::SeqCst);
            let batch = self.held_head.swap(END, Ordering::SeqCst);
            debug_assert_eq!(k == 0, batch == END);
            self.pending.store(k, Ordering::SeqCst);
            self.released_head.store(batch, Ordering::SeqCst);
            #[cfg(test)]
            if k != 0 {
                self.strata.fetch_add(1, Ordering::Relaxed);
            }
            self.ready.notify_all();
            break q;
        };
        loop {
            if self.stopped() {
                return None;
            }
            if let Some(e) = self.pop_permit() {
                return Some((e, Activation::Permit));
            }
            if let Some(e) = q.pop() {
                return Some((e, Activation::Settle));
            }
            if self.pending.load(Ordering::SeqCst) == 0 {
                return None;
            }
            self.idle.fetch_add(1, Ordering::SeqCst);
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::Idle);
            self.ready.wait(&mut q);
            self.idle.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn claim_permit(&self, e: Ex) -> bool {
        let ctx = self.linked(u64::from(e) + 2);
        let mut guard = Detached {
            link: self.r3_link(e),
            ctx,
            armed: true,
            owned: false,
            partial: self.bounds.partial,
        };
        // A permit moves existing work. With a live worker lease and no
        // unaccounted dynamic growth, there is no memory change to serialize.
        let ok = if self.credit_slab != 0
            && self
                .dynamic
                .is_none_or(|d| d.unadmitted_bytes() == self.initial_dynamic)
        {
            self.proof_poll()
        } else {
            self.check(0, 0, 0)
        };
        if !ok {
            return false;
        }
        guard.owned = self.mark(ctx);
        if !guard.owned {
            self.hold(e, guard.link);
            guard.armed = false;
            return false;
        }
        if self.stopped() {
            return false;
        }
        guard.link.store(0, Ordering::SeqCst);
        guard.armed = false;
        true
    }

    /// Delivers a worker's outbox: the messages grouped by destination, each
    /// destination's to-do list taken once, and the contexts they activate added to the
    /// worker's queue.
    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    fn deliver(&self, outbox: &mut Outbox, mine: &mut VecDeque<Ex>) {
        if outbox.is_empty() {
            return;
        }
        outbox.group();
        let filter = self.congested();
        let (msgs, runs) = (&outbox.msgs, &outbox.runs);
        let mut at = 0;
        let mut total_dropped = 0usize;
        while at < runs.len() {
            let to = runs[at].to;
            let mut end = at;
            let mut add = 0usize;
            while end < runs.len() && runs[end].to == to {
                add += (runs[end].end - runs[end].start) as usize;
                end += 1;
            }
            // Never call the external cancellation hook under a context
            // lock. On stop, finish transferring ownership of all pending
            // rows for partial answers and prepaid-message retirement.
            if add >= HOT_DESTINATION && !self.stopped() {
                if self.bounds.deadline.is_some_and(super::deadline_passed) {
                    self.halt(STOP_TIMEOUT);
                } else if self.bounds.cancelled.is_some_and(|f| f()) {
                    self.halt(STOP_CANCEL);
                }
            }
            let ctx = self.get(to);
            let dropped = if filter || (add >= HOT_DESTINATION && !self.stopped()) {
                self.deliver_new_counted(ctx, &runs[at..end], msgs)
            } else {
                None
            };
            #[cfg(test)]
            let filtered = dropped.is_some();
            if let Some(d) = dropped {
                // An external ledger observes every queue decrement.
                if self.ix.top_chain.is_some() || self.bounds.charge.is_some() {
                    if d > 0 {
                        self.sub_queued(d as isize);
                    }
                } else {
                    total_dropped += d;
                }
            } else {
                let mut t = ctx.todo.lock();
                if end - at > 1 {
                    t.reserve(add);
                }
                for d in &runs[at..end] {
                    t.extend_from_slice(&msgs[d.start as usize..d.end as usize]);
                }
            }
            if self.ix.top_chain.is_some() {
                // The recipient owns every copied tag. Congested filtering preserves
                // tags and has already retired any ordinary rows it rejected.
                outbox.delivered = end;
                #[cfg(test)]
                if filtered && super::admission_test::has_hook() {
                    let tagged = runs[at..end]
                        .iter()
                        .map(|d| tag_count(&msgs[d.start as usize..d.end as usize]))
                        .sum();
                    super::admission_test::hit(
                        super::admission_test::Point::TopChainGlobalFiltered { tagged },
                    );
                }
            }
            if self.mark(ctx) {
                mine.push_back(to);
            }
            at = end;
        }
        if total_dropped > 0 {
            self.sub_queued(total_dropped as isize);
        }
        outbox.clear();
    }

    /// Delivers to a context the messages it does not already hold, and returns `Some(dropped)`
    /// when it could look, or `None` while another worker holds the context (roadmap item
    /// 695). A held conclusion is one the rules have applied, and applying it again does
    /// nothing, so dropping it here is the same as applying it later, for every kind that
    /// [`State::holds`] answers, forward links and loops included (roadmap item 818).
    #[cold]
    #[inline(never)]
    fn deliver_new_counted(&self, ctx: &Ctx, runs: &[Dest], msgs: &[Concl]) -> Option<usize> {
        let st = ctx.st.try_lock()?;
        if !st.init {
            return None;
        }
        let dropped = {
            let mut t = ctx.todo.lock();
            let before = t.len();
            let mut total = 0;
            for d in runs {
                let run = &msgs[d.start as usize..d.end as usize];
                total += run.len();
                st.add_new(run, &mut t);
            }
            total - (t.len() - before)
        };
        drop(st);
        Some(dropped)
    }

    #[cfg(test)]
    fn deliver_new(&self, ctx: &Ctx, runs: &[Dest], msgs: &[Concl]) -> bool {
        let Some(dropped) = self.deliver_new_counted(ctx, runs, msgs) else {
            return false;
        };
        if dropped > 0 {
            self.sub_queued(dropped as isize);
        }
        true
    }

    /// Sends the products of a context's backward links with its forward links and its
    /// propagations: the subsumer each propagation gives each source, and the links the
    /// chains compose from each pair of a backward and a forward link, which the rules of
    /// `Back`, `Fwd` and the existential subsumers would otherwise send one conclusion at
    /// a time, interleaved by destination. What is new since the last flush, as
    /// `out.marks` records, pairs with everything, and what is old pairs with what is
    /// new, so that each pair is sent once. The messages leave in one run per source or
    /// target, so that the outbox groups them without sorting each message (roadmap item
    /// 818). Says whether the run goes on, after the checks of the bounds a long flush
    /// makes, and leaves the marks at the lists' ends.
    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    fn flush_links(&self, st: &State, out: &mut Out<'_, '_>, tally: &mut Tally) -> bool {
        if !out.pending {
            return true;
        }
        out.pending = false;
        let roles = &self.ix.roles;
        let mut marks = std::mem::take(out.marks);
        marks.back.resize(st.back.len(), 0);
        let fwd_mark = marks.fwd.min(st.fwd.list.len());
        let props_mark = marks.props.min(st.props.len());
        let holders_all: &[Ex] = st.extra.as_ref().map_or(&[], |x| x.horn.holders.as_slice());
        let holders_mark = marks.holders.min(holders_all.len());
        let hi_blocks = self
            .ix
            .horn
            .as_deref()
            .map(|h| &h.blocks)
            .filter(|b| !b.is_empty());
        let has_holders = hi_blocks.is_some() && !holders_all.is_empty();
        let (new_fwd, old_fwd) = (&st.fwd.list[fwd_mark..], &st.fwd.list[..fwd_mark]);
        // a check of the bounds after every SEND_EVERY messages, as the rules make them;
        // if cut short, `Run::process` marks `st.interrupted = true` for partial answers
        let mut ok = true;
        let mut comp_work = 0usize;
        if !st.back.is_empty() && (!st.props.is_empty() || has_holders || !st.fwd.list.is_empty()) {
            'sources: for (i, (r1, srcs)) in st.back.iter().enumerate() {
                let mark = marks.back[i].min(srcs.list.len());
                let (new_srcs, old_srcs) = (&srcs.list[mark..], &srcs.list[..mark]);
                let r1 = *r1;
                let r1_sup = roles.sup.get(r1 as usize).map_or(&[][..], Vec::as_slice);
                let r1_left = roles.left.get(r1 as usize).copied().unwrap_or(false);
                // the new sources take every propagation, every holder block and every
                // forward link, the old ones those that are new
                for (sources, props, holders, fwds) in [
                    (new_srcs, &st.props[..], holders_all, &st.fwd.list[..]),
                    (
                        old_srcs,
                        &st.props[props_mark..],
                        &holders_all[holders_mark..],
                        new_fwd,
                    ),
                ] {
                    if sources.is_empty() {
                        continue;
                    }
                    marks.run.clear();
                    if !st.bottom {
                        if !props.is_empty() {
                            for &(s, x) in props {
                                if role_sub_sup(r1, r1_sup, s) {
                                    marks.run.push(Concl::Sub(x));
                                    if marks.run.len() == RUN_CHUNK {
                                        if !self.flush_run(sources, &marks.run, out, tally) {
                                            ok = false;
                                            break 'sources;
                                        }
                                        marks.run.clear();
                                    }
                                }
                            }
                        }
                        if let Some(blocks) = hi_blocks
                            && !holders.is_empty()
                        {
                            for &hd in holders {
                                let r4 = blocks.r4_of(hd);
                                if r4.is_empty() {
                                    continue;
                                }
                                if r4.len() > 16 && r4.len() > (r1_sup.len() + 1) * 4 {
                                    for s in std::iter::once(r1)
                                        .chain(r1_sup.iter().copied().filter(|&s| s != r1))
                                    {
                                        comp_work += 1;
                                        if comp_work.is_multiple_of(COMP_POLL) && !out.go_on() {
                                            ok = false;
                                            break 'sources;
                                        }
                                        let start = r4.partition_point(|&(role, _)| role < s);
                                        for &(role, x) in &r4[start..] {
                                            if role != s {
                                                break;
                                            }
                                            marks.run.push(Concl::Sub(x));
                                            if marks.run.len() == RUN_CHUNK {
                                                if !self.flush_run(sources, &marks.run, out, tally)
                                                {
                                                    ok = false;
                                                    break 'sources;
                                                }
                                                marks.run.clear();
                                            }
                                        }
                                    }
                                } else {
                                    for &(s, x) in r4 {
                                        comp_work += 1;
                                        if comp_work.is_multiple_of(COMP_POLL) && !out.go_on() {
                                            ok = false;
                                            break 'sources;
                                        }
                                        if role_sub_sup(r1, r1_sup, s) {
                                            marks.run.push(Concl::Sub(x));
                                            if marks.run.len() == RUN_CHUNK {
                                                if !self.flush_run(sources, &marks.run, out, tally)
                                                {
                                                    ok = false;
                                                    break 'sources;
                                                }
                                                marks.run.clear();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // a left-linear composition keeps no forward link (roadmap item 956)
                    if r1_left && !fwds.is_empty() {
                        let mut last_r2: Option<Role> = None;
                        for &(r2, f) in fwds {
                            if last_r2 != Some(r2) {
                                if !comp_fwd_into_out(
                                    roles,
                                    r1,
                                    r2,
                                    &mut marks.comp,
                                    &mut marks.comp_charged,
                                    &mut comp_work,
                                    out,
                                ) {
                                    ok = false;
                                    break 'sources;
                                }
                                last_r2 = Some(r2);
                            }
                            let mut rem = marks.comp.fwd.as_slice();
                            while !rem.is_empty() {
                                let space = RUN_CHUNK - marks.run.len();
                                let take = rem.len().min(space);
                                let (head, tail) = rem.split_at(take);
                                marks.run.reserve_exact(take);
                                for &t in head {
                                    marks.run.push(if t == NO_ROLE {
                                        Concl::Sub(BOTTOM)
                                    } else {
                                        Concl::Fwd(t, f)
                                    });
                                }
                                rem = tail;
                                if marks.run.len() == RUN_CHUNK {
                                    if !self.flush_run(sources, &marks.run, out, tally) {
                                        ok = false;
                                        break 'sources;
                                    }
                                    marks.run.clear();
                                }
                            }
                        }
                    }
                    if !marks.run.is_empty() && !self.flush_run(sources, &marks.run, out, tally) {
                        ok = false;
                        break 'sources;
                    }
                }
            }
        }
        // the backward link each composed link gives its target: new targets take every
        // source, old targets the new sources. Consecutive forward links by one role take
        // the same links, which go to their targets together, so that each target
        // receives its messages in the order of the forward links.
        if ok && !st.back.is_empty() && !st.fwd.list.is_empty() {
            'targets: for (fwds, all) in [(new_fwd, true), (old_fwd, false)] {
                let mut next = 0;
                while next < fwds.len() {
                    let r2 = fwds[next].0;
                    let n = fwds[next..].iter().take_while(|&&(r, _)| r == r2).count();
                    marks.dests.clear();
                    marks
                        .dests
                        .extend(fwds[next..next + n].iter().map(|&(_, f)| f));
                    next += n;
                    let back_marks = &marks.back;
                    marks.run.clear();
                    for (i, (r1, srcs)) in st.back.iter().enumerate() {
                        let mark = back_marks[i].min(srcs.list.len());
                        let sources = if all {
                            &srcs.list[..]
                        } else {
                            &srcs.list[mark..]
                        };
                        if sources.is_empty() {
                            continue;
                        }
                        let Some(ts) = comp_with_out(
                            roles,
                            *r1,
                            r2,
                            &mut marks.comp,
                            &mut marks.comp_charged,
                            &mut comp_work,
                            out,
                        ) else {
                            ok = false;
                            break 'targets;
                        };
                        for &t in ts {
                            let mut rem = sources;
                            while !rem.is_empty() {
                                let space = RUN_CHUNK - marks.run.len();
                                let take = rem.len().min(space);
                                let (head, tail) = rem.split_at(take);
                                marks.run.reserve_exact(take);
                                marks.run.extend(head.iter().map(|&e| Concl::Back(e, t)));
                                rem = tail;
                                if marks.run.len() == RUN_CHUNK {
                                    if !self.flush_run(&marks.dests, &marks.run, out, tally) {
                                        ok = false;
                                        break 'targets;
                                    }
                                    marks.run.clear();
                                }
                            }
                        }
                    }
                    if !marks.run.is_empty()
                        && !self.flush_run(&marks.dests, &marks.run, out, tally)
                    {
                        ok = false;
                        break 'targets;
                    }
                }
            }
        }
        marks.set(st);
        *out.marks = marks;
        ok
    }

    /// Sends one chunk of messages to `dests` in slices bounded by [`SEND_EVERY`],
    /// checking bounds between slices.
    #[inline]
    fn flush_run(
        &self,
        dests: &[Ex],
        msgs: &[Concl],
        out: &mut Out<'_, '_>,
        tally: &mut Tally,
    ) -> bool {
        let slice = (SEND_EVERY / msgs.len()).max(1);
        for some in dests.chunks(slice) {
            out.send_all(some, msgs);
            if out.sent >= SEND_EVERY && !self.flush_sends(out, tally) {
                return false;
            }
        }
        true
    }

    /// Adds the messages a context sent since its last check to the totals and checks the
    /// bounds.
    #[inline]
    fn flush_sends(&self, out: &mut Out<'_, '_>, tally: &mut Tally) -> bool {
        tally.queued += out.sent as isize;
        out.sent = 0;
        self.flush(tally)
    }

    /// Whether the messages waiting in to-do lists and outboxes take more than the stored
    /// conclusions and [`CONGESTED_BYTES`], as of the workers' last checks.
    fn congested(&self) -> bool {
        #[cfg(test)]
        if self.always_congested {
            return true;
        }
        let waiting = self.queued.load(Ordering::Relaxed).max(0) as usize;
        waiting * std::mem::size_of::<Concl>()
            > self.memory.load(Ordering::Relaxed).max(CONGESTED_BYTES)
    }

    /// Makes a run on one worker send through its outbox once it is congested, so that
    /// its deliveries drop the messages their contexts hold, as those of several workers
    /// do (roadmap item 721).
    #[cold]
    #[inline(never)]
    fn batch_if_congested(&self) {
        if self.congested() {
            self.batch.store(true, Ordering::Relaxed);
        }
    }

    /// Moves half of a worker's queue to the shared queue when a worker waits for it.
    fn share(&self, mine: &mut VecDeque<Ex>) {
        let idle = self.idle.load(Ordering::SeqCst);
        if idle == 0 || mine.is_empty() {
            return;
        }
        let give = mine.len().div_ceil(2);
        // counted before another worker can take them
        self.pending.fetch_add(give, Ordering::SeqCst);
        let mut q = self.queue.lock();
        q.extend(mine.drain(..give));
        if give >= idle {
            self.ready.notify_all();
        } else {
            for _ in 0..give {
                self.ready.notify_one();
            }
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) != STOP_NONE
    }

    fn halt(&self, why: u8) {
        if self.publish_stop(why) {
            self.wake_stopped(why);
        }
    }

    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        if self.publish_stop(STOP_MERGE) {
            self.wake_stopped(STOP_MERGE);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        self.publish_stop(STOP_SPLIT)
    }

    #[cfg(test)]
    fn wake_split_stop(&self) {
        self.wake_stopped(STOP_SPLIT);
    }

    #[cfg(not(test))]
    fn publish_stop(&self, why: u8) -> bool {
        self.publish_stop_if_running(why)
    }

    /// CAS stop transition matrix:
    /// `STOP_NONE -> any`, `STOP_SPLIT -> STOP_MERGE | external`, `STOP_MERGE -> external`.
    /// First external stop is terminal.
    #[cfg(test)]
    fn publish_stop(&self, why: u8) -> bool {
        let mut cur = self.stop.load(Ordering::Acquire);
        loop {
            let allow = match cur {
                STOP_NONE => why != STOP_NONE,
                STOP_SPLIT => why == STOP_MERGE || is_external_stop(why),
                STOP_MERGE => is_external_stop(why),
                _ => false,
            };
            if !allow {
                return false;
            }
            match self
                .stop
                .compare_exchange_weak(cur, why, Ordering::SeqCst, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(next) => cur = next,
            }
        }
    }

    /// Atomic `STOP_NONE -> why` transition only; used for speculative non-callback refusals
    /// so they never upgrade a concurrent `STOP_SPLIT` or `STOP_MERGE`.
    fn publish_stop_if_running(&self, why: u8) -> bool {
        self.stop
            .compare_exchange(STOP_NONE, why, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Post-activation split probe checkpoint (caller holds zero locks).
    /// Acquires `root_st -> split_slot`, validates liveness or performs a metered/polled
    /// rescan, commits immutable `slot.winner` + `publish_stop(STOP_SPLIT)` atomically under
    /// `root_st -> split_slot`, and wakes waiters strictly outside all locks.
    #[cfg(test)]
    fn try_probe_split(&self) {
        let Some(dl) = self.bounds.dl else {
            return;
        };
        let Some(root_ex) = self.ix.dl.as_deref().and_then(|d| d.root) else {
            return;
        };
        if self.stopped() || !dl.split_probe_reached() {
            return;
        }
        let root_ctx = self.get(root_ex);
        let root_st = root_ctx.st.lock();
        if self.stopped() || root_st.bottom {
            return;
        }
        let mode = dl.split_mode();
        if mode == super::dl_rules::SplitMode::TopOnProbe {
            if !dl.top_probe_reached() {
                return;
            }
            let slot = dl.split_slot.lock();
            if slot.winner.is_some() {
                return;
            }
            let won = self.publish_split_stop();
            drop(slot);
            drop(root_st);
            if won {
                self.wake_split_stop();
            }
            return;
        }
        let Some(x) = root_st.extra.as_ref().and_then(|e| e.dl.as_deref()) else {
            if mode.allows_top() && dl.top_probe_reached() {
                let slot = dl.split_slot.lock();
                if slot.winner.is_none() {
                    let won = self.publish_split_stop();
                    drop(slot);
                    drop(root_st);
                    if won {
                        self.wake_split_stop();
                    }
                }
            }
            return;
        };
        let eq_due = |prio: u8| {
            (mode.eq_at_probe() && dl.work() >= dl.split_probe())
                || (mode.eager_pure() && prio >= 2)
        };
        let epoch = dl.split_epoch();
        {
            let mut slot = dl.split_slot.lock();
            if slot.winner.is_some() {
                return;
            }
            if let Some(c) = slot.best
                && c.epoch == epoch
                && x.store
                    .clauses
                    .get(c.clause_id as usize)
                    .is_some_and(|_| !x.store.is_dead(c.clause_id as usize))
            {
                if eq_due(c.prio) {
                    #[cfg(test)]
                    invoke_probe_publish_hook();
                    slot.winner = Some(c);
                    let won = self.publish_split_stop();
                    if !won {
                        slot.winner = None;
                    }
                    drop(slot);
                    drop(root_st);
                    if won {
                        self.wake_split_stop();
                    }
                    return;
                }
                if mode.allows_top() && dl.top_probe_reached() {
                    let won = self.publish_split_stop();
                    drop(slot);
                    drop(root_st);
                    if won {
                        self.wake_split_stop();
                    }
                    return;
                }
                return;
            }
        }
        // Stale or empty candidate: rescan root store while holding `root_st`.
        let mut poll = || !self.stopped() && self.check(0, 0, 0);
        let rescanned = super::dl_root::rescan_split_cand(self.ix, x, dl, &mut poll);
        let mut slot = dl.split_slot.lock();
        dl.refresh_split_best_locked(&mut slot, rescanned);
        if slot.winner.is_none() && !self.stopped() {
            if let Some(chosen) = rescanned
                && eq_due(chosen.prio)
            {
                slot.winner = Some(chosen);
                let won = self.publish_split_stop();
                if !won {
                    slot.winner = None;
                }
                drop(slot);
                drop(root_st);
                if won {
                    self.wake_split_stop();
                }
            } else if mode.allows_top() && dl.top_probe_reached() {
                let won = self.publish_split_stop();
                drop(slot);
                drop(root_st);
                if won {
                    self.wake_split_stop();
                }
            }
        }
    }

    fn wake_stopped(&self, why: u8) {
        if !std::thread::panicking() && super::dl_rules::tracing() {
            eprintln!(
                "TR HALT why={why} peak={} memory={}",
                self.peak.load(Ordering::Relaxed),
                self.memory.load(Ordering::Relaxed)
            );
        }
        self.notify_stopped();
    }

    fn notify_stopped(&self) {
        let _q = self.queue.lock();
        self.ready.notify_all();
    }

    /// Takes the next root this worker activates, from its chunk of the roots or a new
    /// one. Roots already saturated or active are passed over.
    fn next_root(&self, chunk: &mut Vec<Ex>) -> Option<Ex> {
        loop {
            if let Some(r) = chunk.pop() {
                return Some(r);
            }
            let at = self.next_root.fetch_add(ROOT_CHUNK, Ordering::Relaxed);
            if at >= self.roots.len() {
                return None;
            }
            let end = (at + ROOT_CHUNK).min(self.roots.len());
            for &r in self.roots[at..end].iter().rev() {
                let c = self.get(r);
                if !c.started.load(Ordering::Acquire) && self.mark(c) {
                    chunk.push(r);
                }
            }
        }
    }

    /// Runs the saturation on `threads` workers with the rules that `R` holds. Each rule
    /// set has a worker of its own that inlines its activation, so that the worker of the
    /// EL rules does not hold the activations of the Horn and disjunctive rules
    /// (roadmap items 711 and 715).
    ///
    /// The calling thread is the first worker. A run of many roots starts the others at
    /// once, and a smaller one when the first has run for [`lazy_waits`], so that a
    /// small ontology, whose saturation takes less time than starting threads, runs on
    /// one (roadmap items 709 and 720). The helpers run on threads that the process keeps
    /// between saturations, so that a later saturation wakes them rather than starting
    /// new ones. The first worker waits as long as a wake took before it wakes kept
    /// threads, and as long as a spawn took before it starts new ones (roadmap item 819).
    fn workers<R: Rules>(&self, threads: usize) {
        #[cfg(test)]
        WORKER.with(|w| w.set(FIRST_WORKER));
        if threads == 1 {
            self.worker::<R>(None);
            #[cfg(test)]
            WORKER.with(|w| w.set(0));
            return;
        }
        #[cfg(test)]
        let late = super::dl_rules::late_unit_mode_test();
        #[cfg(test)]
        let edged = super::dl_rules::late_edged_mode_test();
        #[cfg(test)]
        let arm = super::dl_rules::test_arm();
        super::helpers::scope(|s| {
            // a helper's closure
            let helper = move || {
                move || {
                    #[cfg(test)]
                    {
                        self.helper_ran.store(true, Ordering::Relaxed);
                        WORKER.with(|w| w.set(HELPER));
                        super::dl_rules::set_late_unit_mode_test(late);
                        super::dl_rules::set_late_edged_mode_test(edged);
                    }
                    #[cfg(test)]
                    let _arm = super::dl_rules::TestArmGuard::install(arm);
                    self.worker::<R>(None);
                    // a kept thread runs the helpers of later saturations
                    #[cfg(test)]
                    {
                        WORKER.with(|w| w.set(0));
                        super::dl_rules::set_late_unit_mode_test(None);
                        super::dl_rules::set_late_edged_mode_test(None);
                    }
                }
            };
            // counted while the first worker is busy, so that the count cannot reach 0
            // before they start
            let claim = || {
                self.pending.fetch_add(threads - 1, Ordering::SeqCst);
            };
            // starts the helpers and tells whether it did: `false` starts them only on
            // kept threads that wait, all of them at once or none
            let start = |anyway: bool| {
                let called = Instant::now();
                let found = if anyway {
                    claim();
                    let mut found = (false, false);
                    for _ in 1..threads {
                        match s.spawn(helper()) {
                            super::helpers::Start::Woke => found.0 = true,
                            super::helpers::Start::Spawned => found.1 = true,
                        }
                    }
                    found
                } else if s.spawn_woken(threads - 1, claim, helper) {
                    (true, false)
                } else {
                    return false;
                };
                // the saturations that start after this one wait as long, also while
                // this one runs
                self.started.record(found, called.elapsed());
                true
            };
            self.worker::<R>(Some(Others {
                start: &start,
                helpers: threads - 1,
            }));
        });
        #[cfg(test)]
        WORKER.with(|w| w.set(0));
    }

    /// A worker activates up to [`ROOTS_PER_ROUND`] roots, then the contexts those
    /// activations woke, in the order they woke, and the contexts these wake in turn,
    /// before it takes more roots. A context that many others send to, such as a class
    /// that fills many existential restrictions, then takes the conclusions of a round
    /// in one activation rather than one at a time.
    fn worker<R: Rules>(&self, others: Option<Others<'_>>) {
        R::run_worker(self, others);
    }

    // SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
    #[inline(never)]
    fn worker_sat<R: Rules>(&self, others: Option<Others<'_>>) {
        pin_page_layout();
        self.worker_body::<R>(others);
    }

    #[inline(never)]
    fn worker_disj<R: Rules>(&self, others: Option<Others<'_>>) {
        self.worker_body::<R>(others);
    }

    #[inline(always)]
    fn worker_body<R: Rules>(&self, mut others: Option<Others<'_>>) {
        // dropped last, after what the worker holds
        let _halt = HaltOnPanic::new(self);
        #[cfg(test)]
        if R::DISJ
            && FORCE_HELPER_WORK.with(|f| f.get())
            && (super::dl_rules::test_arm().is_some()
                || self
                    .bounds
                    .dl
                    .is_some_and(|d| d.split_mode() != super::dl_rules::SplitMode::Disabled))
            && let Some(o) = others.take()
        {
            (o.start)(true);
            if !self.roots.is_empty() {
                let wait_until = Instant::now() + Duration::from_secs(2);
                while !self.helper_worked.load(Ordering::Acquire)
                    && !self.stopped()
                    && self.pending.load(Ordering::Acquire) > 1
                    && Instant::now() < wait_until
                {
                    std::thread::yield_now();
                }
                if self.helper_worked.load(Ordering::Acquire) {
                    super::admission_test::emit_merge_phase(
                        super::admission_test::MergePhase::SplitHelperHandoff,
                    );
                }
            }
        }
        #[cfg(test)]
        if self.r3s
            && FORCE_HELPER_WORK.get()
            && let Some(o) = others.take()
        {
            (o.start)(true);
        }
        if self.roots.len() >= EAGER_ROOTS
            && let Some(o) = others.take()
        {
            (o.start)(true);
        }
        let mut clock = others.map(|o| LazyClock::new(self.started.waits(o.helpers)));
        let mut mine: VecDeque<Ex> = VecDeque::new();
        let mut chunk: Vec<Ex> = Vec::new();
        let mut round = 0usize;
        let mut tally = Tally::default();
        // the buffer of a context's conclusions, kept across contexts
        let mut local = WorkerAgenda {
            run: self,
            items: Vec::new(),
        };
        let mut outbox = Outbox {
            use_credit_slab: self.credit_slab > 0,
            cache_fillers: self.horn
                && self.ctx.len() >= 10_000
                && self.bounds.charge.is_none()
                && self.bounds.dl.is_none()
                && self.bounds.cancelled.is_none()
                && self.bounds.deadline.is_none(),
            ..Outbox::default()
        };
        let mut marks = Marks::default();
        let retirement = OutboxRetirement {
            run: self,
            outbox: &mut outbox,
            tally: &mut tally,
            marks: &mut marks,
        };
        let (tally, outbox, marks) = (
            &mut *retirement.tally,
            &mut *retirement.outbox,
            &mut *retirement.marks,
        );
        loop {
            if round >= ROOTS_PER_ROUND && mine.is_empty() {
                round = 0;
            }
            let root = if round < ROOTS_PER_ROUND {
                self.next_root(&mut chunk)
            } else {
                None
            };
            let mut activation = if R::HORN && self.r3s {
                Activation::Settle
            } else {
                Activation::Immediate
            };
            let next = if let Some(r) = root {
                round += 1;
                r
            } else if let Some(e) = mine.pop_front() {
                e
            } else if !outbox.is_empty() {
                // the messages the worker holds go out before it looks for more work
                self.deliver(outbox, &mut mine);
                continue;
            } else if activation == Activation::Settle
                && outbox.use_credit_slab
                && tally.stored <= outbox.local_credit / CONCLUSION_BYTES
                && tally.queued == 0
                && !self.stopped()
                && let Some(e) = self.transfer_permit()
            {
                // Transfer directly to another permit only when all growth
                // fits the worker's lease. A signed queue change or a refill
                // must reach the ledger before detaching the next permit.
                round = 0;
                outbox.local_credit -= tally.stored * CONCLUSION_BYTES;
                tally.stored = 0;
                activation = Activation::Permit;
                e
            } else {
                // no roots are left: what the worker counted goes to the totals before
                // it waits for the others
                round = 0;
                if outbox.local_credit > 0 {
                    let back = std::mem::take(&mut outbox.local_credit);
                    self.credit(back);
                }
                if tally.applied > 0 || tally.stored > 0 || tally.queued != 0 {
                    self.flush(tally);
                }
                #[cfg(test)]
                if R::DISJ
                    && !self.stopped()
                    && self.bounds.dl.is_some_and(|d| d.split_probe_reached())
                {
                    self.try_probe_split();
                }
                if self.stopped() {
                    if self.bounds.partial {
                        self.deliver(outbox, &mut mine);
                    }
                    return;
                }
                if activation == Activation::Settle {
                    let Some((e, task)) = self.next_settled() else {
                        return;
                    };
                    activation = task;
                    e
                } else {
                    // the worker goes idle; the last to do so with the queue empty ends the
                    // saturation
                    if self.pending.fetch_sub(1, Ordering::SeqCst) == 1 {
                        let _q = self.queue.lock();
                        self.ready.notify_all();
                        return;
                    }
                    let mut q = self.queue.lock();
                    loop {
                        if self.stopped() {
                            return;
                        }
                        // a context taken from the queue makes the worker busy again, which
                        // leaves the count as it was
                        if let Some(e) = q.pop() {
                            break e;
                        }
                        if self.pending.load(Ordering::SeqCst) == 0 {
                            return;
                        }
                        self.idle.fetch_add(1, Ordering::SeqCst);
                        #[cfg(test)]
                        super::admission_test::hit(super::admission_test::Point::Idle);
                        self.ready.wait(&mut q);
                        self.idle.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            };
            if activation == Activation::Permit {
                if !self.claim_permit(next) {
                    continue;
                }
            } else if self.stopped() {
                #[cfg(test)]
                if self.ix.top_chain.is_some() && !self.bounds.partial && !outbox.is_empty() {
                    let tagged = tag_count(&outbox.msgs);
                    super::admission_test::hit(
                        super::admission_test::Point::TopChainGlobalOutbox {
                            tagged,
                            ordinary: outbox.total - tagged,
                            ordinary_payloads: outbox.msgs.len() - tagged,
                        },
                    );
                }
                self.flush(tally);
                // the messages the worker holds reach their contexts' to-do lists, which
                // then show the work left for a partial answer
                if self.bounds.partial {
                    self.deliver(outbox, &mut mine);
                }
                return;
            }
            #[cfg(test)]
            if WORKER.with(|w| w.get() == HELPER) {
                self.helper_worked.store(true, Ordering::Release);
            }
            self.activate::<R>(
                next,
                &mut mine,
                tally,
                &mut local.items,
                outbox,
                marks,
                activation,
            );
            #[cfg(test)]
            if R::DISJ && !self.stopped() && self.bounds.dl.is_some_and(|d| d.split_probe_reached())
            {
                self.try_probe_split();
            }
            #[cfg(test)]
            if self.bounds.partial
                && !self.stopped()
                && let Some(probe) =
                    super::admission_test::probe(self.merged.load(Ordering::Relaxed))
            {
                self.probe_pending(next, probe.messages, &mut mine);
            }
            if let Some(o) = others
                && let Some(c) = clock.as_mut()
                && c.due()
            {
                // past the wait before a wake, the helpers start if enough kept threads
                // wait for them, and past the wait before a spawn they start anyway
                if (o.start)(c.at_spawn()) {
                    others = None;
                } else {
                    c.extend();
                }
            }
            if !outbox.is_empty() && self.idle.load(Ordering::Relaxed) > 0 {
                self.deliver(outbox, &mut mine);
            }
            self.share(&mut mine);
        }
    }

    #[cfg(test)]
    fn probe_pending(&self, from: Ex, messages: usize, mine: &mut VecDeque<Ex>) {
        use super::admission_test::{Attempt, observe};
        let to = self
            .roots
            .iter()
            .copied()
            .find(|&to| {
                matches!(self.ix.head(to).node, Node::Class(_))
                    && !self.get(to).started.load(Ordering::Acquire)
            })
            .expect("an unprocessed named root");
        let mut out = Out {
            run: self,
            me: from,
            local: &mut Vec::new(),
            woke: mine,
            outbox: &mut Outbox::default(),
            marks: &mut Marks::default(),
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            #[cfg(test)]
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        for _ in 0..messages {
            out.send(to, Concl::Sub(to));
        }
        self.deliver(out.outbox, out.woke);
        let queued = out.sent as isize;
        drop(out);

        let paid = self.admission.lock().paid;
        let probe = paid + 1;
        observe(Attempt::Probe { paid });
        let (debited, ok) = self.check_debit(0, probe, queued);
        if debited && !ok {
            self.credit(probe);
        }
    }

    /// Runs a saturation of Tier D in steps, so that what it derives does not depend on
    /// the threads (roadmap item 727). The frontier is a queue of active contexts, which
    /// the seeds start and the roots join while it is short. A step takes its first
    /// [`STEP_CONTEXTS`] entries. The workers activate them, and an activation only reads
    /// its context's state and to-do list and appends its messages to its worker's list,
    /// so that no to-do list changes meanwhile. Then the workers deliver the messages:
    /// each takes the destinations of its share and reads every activation's messages in
    /// the order of the frontier, so that a to-do list receives its messages in the
    /// order of their senders in the frontier and, for one sender, the order it sent
    /// them. The contexts the deliveries woke and those that gave way join the queue
    /// sorted. The bound on derived conclusions is compared between steps, where the
    /// count is a sum over the step's activations. A stop by the memory budget, the
    /// deadline or a cancellation still comes when its check sees it.
    fn steps<R: Rules>(&self, threads: usize) {
        let sh = Steps {
            frontier: RwLock::new(Vec::new()),
            next: AtomicUsize::new(0),
            outs: (0..threads).map(|_| RwLock::default()).collect(),
            woke: (0..threads).map(|_| Mutex::default()).collect(),
            order: RwLock::new(Vec::new()),
            gate: Mutex::new(Gate {
                round: 0,
                phase: STEP_ACTIVATE,
                busy: 0,
                failed: false,
            }),
            opened: Condvar::new(),
            left: Condvar::new(),
        };
        let mut queue: VecDeque<Ex> = {
            let mut seeds = std::mem::take(&mut *self.queue.lock());
            seeds.sort_unstable();
            seeds.into()
        };
        let mut root = 0;
        #[cfg(test)]
        let late = super::dl_rules::late_unit_mode_test();
        #[cfg(test)]
        let edged = super::dl_rules::late_edged_mode_test();
        #[cfg(test)]
        let arm = super::dl_rules::test_arm();
        std::thread::scope(|s| {
            // dropped last, so that the helpers end however this thread leaves
            let _helpers = Helpers::new(self, &sh);
            let mut helpers = false;
            // whether the last step's activations took long
            let mut heavy = false;
            // The contexts that gave way and have no message. They go on once no other
            // context is active, since what the others conclude can close them, as
            // `Run::process` says of a context that gives way.
            let mut later: Vec<Ex> = Vec::new();
            loop {
                while queue.len() < STEP_CONTEXTS && root < self.roots.len() {
                    let c = self.get(self.roots[root]);
                    if !c.started.load(Ordering::Acquire) && self.mark(c) {
                        queue.push_back(self.roots[root]);
                    }
                    root += 1;
                }
                if queue.is_empty() {
                    later.sort_unstable();
                    queue.extend(later.drain(..));
                }
                if queue.is_empty() {
                    break;
                }
                let n = queue.len().min(STEP_CONTEXTS);
                {
                    let mut f = sh.frontier.write();
                    f.clear();
                    f.extend(queue.drain(..n));
                }
                sh.next.store(0, Ordering::SeqCst);
                // Which workers take a phase does not change what it does, so the clock
                // may decide it: the helpers join for a long frontier, for one whose
                // contexts were slow in the last step, and for many messages.
                let together = threads > 1 && n >= 2 && (n >= STEP_PARALLEL || heavy);
                if together && !helpers {
                    helpers = true;
                    for w in 1..threads {
                        let sh = &sh;
                        s.spawn(move || {
                            #[cfg(test)]
                            {
                                super::dl_rules::set_late_unit_mode_test(late);
                                super::dl_rules::set_late_edged_mode_test(edged);
                            }
                            #[cfg(test)]
                            let _arm = super::dl_rules::TestArmGuard::install(arm);
                            let mut seen = 0;
                            loop {
                                let phase = {
                                    let mut g = sh.gate.lock();
                                    while g.round == seen {
                                        sh.opened.wait(&mut g);
                                    }
                                    seen = g.round;
                                    g.phase
                                };
                                if phase == STEP_DONE {
                                    break;
                                }
                                let _in = InPhase(self, sh);
                                if phase == STEP_ACTIVATE {
                                    self.step_activate::<R>(sh, w);
                                } else {
                                    self.step_deliver(sh, w, threads);
                                }
                            }
                        });
                    }
                }
                // a phase on every worker, or on this one alone, and whether every
                // helper came through it
                let phase = |p: u8, together: bool| {
                    if together {
                        let mut g = sh.gate.lock();
                        g.round += 1;
                        g.phase = p;
                        g.busy = threads - 1;
                        drop(g);
                        sh.opened.notify_all();
                    }
                    if p == STEP_ACTIVATE {
                        self.step_activate::<R>(&sh, 0);
                    } else {
                        self.step_deliver(&sh, 0, if together { threads } else { 1 });
                    }
                    if !together {
                        return true;
                    }
                    let mut g = sh.gate.lock();
                    while g.busy > 0 {
                        sh.left.wait(&mut g);
                    }
                    !g.failed
                };
                let began = Instant::now();
                // a helper that panicked has stopped the run, and the scope passes its
                // panic on once the others have ended
                if !phase(STEP_ACTIVATE, together) {
                    break;
                }
                heavy = began.elapsed() >= STEP_HEAVY;
                let mut messages = 0;
                {
                    let mut order = sh.order.write();
                    order.clear();
                    for (w, o) in sh.outs.iter().enumerate() {
                        let mut from = 0;
                        for &(at, to) in &o.read().segs {
                            if to > from {
                                order.push((at, w as u32, from, to));
                            }
                            from = to;
                        }
                        messages += from;
                    }
                    order.sort_unstable();
                }
                if !phase(STEP_DELIVER, helpers && messages >= STEP_MESSAGES) {
                    break;
                }
                let mut woke: Vec<Ex> = Vec::new();
                let mut step_card_reads = 0usize;
                let mut step_guard_reads = 0usize;
                for (o, w) in sh.outs.iter().zip(&sh.woke) {
                    let mut o = o.write();
                    later.extend(o.again.drain(..));
                    o.outbox.steps.clear();
                    o.segs.clear();
                    step_card_reads =
                        step_card_reads.saturating_add(std::mem::take(&mut o.card_reads));
                    step_guard_reads =
                        step_guard_reads.saturating_add(std::mem::take(&mut o.guard_reads));
                    woke.append(&mut w.lock());
                }
                // the reads that the step's lookups left short of a conclusion join the
                // run's, whose sum is the same on every schedule
                if let Some(d) = self.bounds.dl {
                    d.fold_guard_reads(step_guard_reads);
                }
                if step_card_reads > 0
                    && let Some(d) = self.bounds.dl
                {
                    let carry = d.card_reads.load(Ordering::Relaxed);
                    let total = carry.saturating_add(step_card_reads);
                    d.card_reads
                        .store(total % super::dl_rules::WORK_READS, Ordering::Relaxed);
                    let billed = total / super::dl_rules::WORK_READS;
                    if billed > 0 && !d.count(billed) {
                        self.halt(STOP_WORK);
                    }
                }
                // a context that gave way and has messages goes on with the others
                later.retain(|&e| {
                    let waits = self.get(e).todo.lock().is_empty();
                    if !waits {
                        woke.push(e);
                    }
                    waits
                });
                woke.sort_unstable();
                woke.dedup();
                queue.extend(woke);
                if !self.stopped() && self.bounds.dl.is_some_and(|d| d.over_work()) {
                    self.halt(STOP_WORK);
                }
                if self.stopped() {
                    break;
                }
            }
        });
        #[cfg(test)]
        WORKER.with(|w| w.set(0));
    }

    /// A worker's part of a step's first phase: it activates the contexts of the
    /// frontier that it takes, and records for each its place in the frontier and the
    /// end of its messages in the worker's list.
    fn step_activate<R: Rules>(&self, sh: &Steps, w: usize) {
        #[cfg(test)]
        WORKER.with(|at| at.set(if w == 0 { STEP_CALLER } else { STEP_HELPER }));
        let frontier = sh.frontier.read();
        let mut o = sh.outs[w].write();
        let o = &mut *o;
        loop {
            if self.stopped() {
                break;
            }
            let at = sh.next.fetch_add(1, Ordering::Relaxed);
            if at >= frontier.len() {
                break;
            }
            let rem = self.process::<R>(
                frontier[at],
                &mut o.again,
                &mut o.tally,
                &mut o.local,
                &mut o.outbox,
                &mut o.marks,
            );
            o.card_reads = o.card_reads.saturating_add(rem.0);
            o.guard_reads = o.guard_reads.saturating_add(rem.1);
            o.segs.push((at as u32, o.outbox.steps.len()));
        }
        self.flush(&mut o.tally);
    }

    /// A worker's part of a step's second phase, as one of `of` workers: it delivers the
    /// messages whose destination is in its share, reading the activations in the order
    /// of the frontier, and records the contexts it woke.
    fn step_deliver(&self, sh: &Steps, w: usize, of: usize) {
        let outs: Vec<_> = sh.outs.iter().map(|o| o.read()).collect();
        let mut woke = sh.woke[w].lock();
        for &(_, from, a, b) in sh.order.read().iter() {
            for &(to, c) in &outs[from as usize].outbox.steps[a..b] {
                // a destination is in the share of one worker
                if ((to as usize).wrapping_mul(0x9E37_79B9) >> 16) % of != w {
                    continue;
                }
                let ctx = self.get(to);
                ctx.todo.lock().push(c);
                if self.mark(ctx) {
                    woke.push(to);
                }
            }
        }
    }

    /// Atomically adds `bytes` to `self.memory`, returning the new total or `None` when
    /// the addition would overflow `usize`.
    fn try_debit(&self, bytes: usize) -> Option<usize> {
        #[cfg(test)]
        {
            before_debit();
            super::admission_test::hit(super::admission_test::Point::BeforeDebit);
        }
        if bytes == 0 {
            return Some(self.memory.load(Ordering::Relaxed));
        }
        self.memory
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |m| {
                m.checked_add(bytes)
            })
            .ok()
            .map(|prev| prev + bytes)
    }

    /// Subtracts `bytes` previously debited from committed memory, sampling committed peak
    /// before decrementing when admission is serialized.
    fn credit(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if self.serialized_admission {
            let mut ledger = super::lock_admission(&self.admission);
            match self.estimate_memory(ledger.committed, ledger.queued) {
                Some(used) => {
                    ledger.committed_peak = ledger.committed_peak.max(used);
                    self.peak.fetch_max(used, Ordering::Relaxed);
                }
                None => {
                    #[cfg(test)]
                    {
                        ledger.committed_overflow = true;
                    }
                    self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                }
            }
            ledger.committed = ledger.committed.saturating_sub(bytes);
            self.memory.store(ledger.committed, Ordering::Relaxed);
            return;
        }
        let _ = self
            .memory
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |m| {
                Some(m.saturating_sub(bytes))
            });
    }

    /// Decrements waiting message count after duplicate-delivery filtering, sampling
    /// committed peak before shrinking when admission is serialized.
    fn sub_queued(&self, dropped: isize) {
        if dropped <= 0 {
            return;
        }
        if self.serialized_admission {
            let mut ledger = super::lock_admission(&self.admission);
            match self.estimate_memory(ledger.committed, ledger.queued) {
                Some(used) => {
                    ledger.committed_peak = ledger.committed_peak.max(used);
                    self.peak.fetch_max(used, Ordering::Relaxed);
                }
                None => {
                    #[cfg(test)]
                    {
                        ledger.committed_overflow = true;
                    }
                    self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                }
            }
            ledger.queued = ledger.queued.saturating_sub(dropped);
            self.queued.store(ledger.queued, Ordering::Relaxed);
            return;
        }
        self.queued.fetch_sub(dropped, Ordering::Relaxed);
    }

    /// Adjusts waiting message count by a signed delta during teardown, keeping the
    /// serialized ledger and atomic mirror in sync.
    fn adjust_queued(&self, delta: isize) {
        if delta < 0 {
            self.sub_queued(-delta);
        } else if delta > 0 {
            if self.serialized_admission {
                let mut ledger = super::lock_admission(&self.admission);
                ledger.queued = ledger.queued.saturating_add(delta);
                self.queued.store(ledger.queued, Ordering::Relaxed);
                return;
            }
            self.queued.fetch_add(delta, Ordering::Relaxed);
        }
    }

    /// Initial pooled check before starting workers so an empty round still covers its
    /// inherited tables and queued messages under the serialized ledger.
    fn check_initial_memory(&self) -> bool {
        let already_panicking = std::thread::panicking();
        let mut guard = PaidAdmission {
            run: self,
            ledger: Some(super::lock_admission(&self.admission)),
            already_panicking,
        };
        let ledger = guard.ledger.as_mut().unwrap();
        let Some(used) = self.estimate_memory(ledger.committed, ledger.queued) else {
            #[cfg(test)]
            {
                ledger.committed_overflow = true;
            }
            self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
            let won = self.publish_stop(STOP_MEMORY);
            drop(guard);
            if won {
                self.wake_stopped(STOP_MEMORY);
            }
            return false;
        };
        ledger.committed_peak = ledger.committed_peak.max(used);
        self.peak.fetch_max(used, Ordering::Relaxed);
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::Observed);
        if self.stopped() {
            return false;
        }
        if !super::cover_memory(
            used,
            self.bounds.max_memory,
            self.bounds.charge,
            &mut ledger.paid,
        ) {
            let won = self.publish_stop(STOP_MEMORY);
            drop(guard);
            if won {
                self.wake_stopped(STOP_MEMORY);
            }
            return false;
        }
        if self.track_admitted_peak {
            self.admitted_peak.fetch_max(used, Ordering::Relaxed);
        }
        !self.stopped()
    }

    /// Checks the bounds and stops the run when one is reached, returning `(debited, ok)`.
    /// `debited` is `true` when `bytes` was added to committed memory (or `bytes == 0`) and
    /// `false` when arithmetic overflow prevented the debit.
    fn check_debit(&self, applied: usize, bytes: usize, queued: isize) -> (bool, bool) {
        if applied != 0 {
            self.applied.fetch_add(applied, Ordering::Relaxed);
        }
        if !self.serialized_admission {
            let waiting = if queued == 0 {
                self.queued.load(Ordering::Relaxed)
            } else {
                self.queued
                    .fetch_add(queued, Ordering::Relaxed)
                    .saturating_add(queued)
            };
            let Some(held) = self.debit_or_stop(bytes) else {
                return (false, false);
            };
            return (true, self.check_held(held, waiting));
        }
        #[cfg(test)]
        if bytes > 0 {
            before_debit();
            super::admission_test::hit(super::admission_test::Point::BeforeDebit);
        }
        {
            let already_panicking = std::thread::panicking();
            let mut guard = PaidAdmission {
                run: self,
                ledger: Some(super::lock_admission(&self.admission)),
                already_panicking,
            };
            let ledger = guard.ledger.as_mut().unwrap();
            if queued != 0 {
                ledger.queued = ledger.queued.saturating_add(queued);
                self.queued.store(ledger.queued, Ordering::Relaxed);
            }
            let Some(next_committed) = ledger.committed.checked_add(bytes) else {
                #[cfg(test)]
                {
                    ledger.committed_overflow = true;
                }
                self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                let won = self.publish_stop(STOP_MEMORY);
                drop(guard);
                if won {
                    self.wake_stopped(STOP_MEMORY);
                }
                return (false, false);
            };
            ledger.committed = next_committed;
            self.memory.store(next_committed, Ordering::Relaxed);
            let Some(used) = self.estimate_memory(next_committed, ledger.queued) else {
                #[cfg(test)]
                {
                    ledger.committed_overflow = true;
                }
                self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                let won = self.publish_stop(STOP_MEMORY);
                drop(guard);
                if won {
                    self.wake_stopped(STOP_MEMORY);
                }
                return (true, false);
            };
            ledger.committed_peak = ledger.committed_peak.max(used);
            self.peak.fetch_max(used, Ordering::Relaxed);
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::Observed);
            // Terminal external stop: debit and peak are recorded; skip callbacks and polls
            // so unwinding never re-invokes a panicking callback.
            if is_external_stop(self.stop.load(Ordering::Acquire)) {
                return (true, false);
            }
            if !super::cover_memory(
                used,
                self.bounds.max_memory,
                self.bounds.charge,
                &mut ledger.paid,
            ) {
                let won = self.publish_stop(STOP_MEMORY);
                drop(guard);
                if won {
                    self.wake_stopped(STOP_MEMORY);
                }
                return (true, false);
            }
            if self.track_admitted_peak {
                self.admitted_peak.fetch_max(used, Ordering::Relaxed);
            }
        }
        let _halt = HaltOnPanic::new(self);
        if !self.batch.load(Ordering::Relaxed) {
            self.batch_if_congested();
        }
        let b = self.bounds;
        if !self.steps && b.dl.is_some_and(|d| d.over_work()) {
            self.halt(STOP_WORK);
            return (true, false);
        }
        if b.deadline.is_some_and(super::deadline_passed) {
            self.halt(STOP_TIMEOUT);
            return (true, false);
        }
        if b.cancelled.is_some_and(|f| f()) {
            self.halt(STOP_CANCEL);
            return (true, false);
        }
        (true, !self.stopped())
    }

    fn debit_or_stop(&self, bytes: usize) -> Option<usize> {
        let held = self.try_debit(bytes);
        if held.is_none() {
            self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
            self.halt(STOP_MEMORY);
        }
        held
    }

    fn check_held(&self, held: usize, waiting: isize) -> bool {
        let Some(used) = self.record_memory(held, waiting) else {
            return false;
        };
        if self.stopped() {
            return false;
        }
        if !self.batch.load(Ordering::Relaxed) {
            self.batch_if_congested();
        }
        if !self.within_memory(used) {
            return false;
        }
        let _halt = HaltOnPanic::new(self);
        let b = self.bounds;
        // the work bound is its own reason, so that the first stop published decides
        // whether the run falls back or answers in part; a run in steps compares it
        // between steps only
        if !self.steps && b.dl.is_some_and(|d| d.over_work()) {
            self.halt(STOP_WORK);
            return false;
        }
        if b.deadline.is_some_and(super::deadline_passed) {
            self.halt(STOP_TIMEOUT);
            return false;
        }
        if b.cancelled.is_some_and(|f| f()) {
            self.halt(STOP_CANCEL);
            return false;
        }
        true
    }

    fn estimate_memory(&self, held: usize, waiting: isize) -> Option<usize> {
        live_memory(held, waiting.max(0) as usize, self.dynamic, self.bounds.dl)
    }

    fn record_memory(&self, held: usize, waiting: isize) -> Option<usize> {
        let Some(used) = self.estimate_memory(held, waiting) else {
            self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
            self.halt(STOP_MEMORY);
            return None;
        };
        self.peak.fetch_max(used, Ordering::Relaxed);
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::Observed);
        Some(used)
    }

    fn within_memory(&self, attempted: usize) -> bool {
        let max = self.bounds.max_memory;
        let Some(charge) = self.bounds.charge else {
            if max.is_some_and(|m| attempted > m) {
                self.halt(STOP_MEMORY);
                return false;
            }
            if self.track_admitted_peak {
                self.admitted_peak.fetch_max(attempted, Ordering::Relaxed);
            }
            return true;
        };
        self.admit_pooled(attempted, max, charge)
    }

    #[inline(never)]
    fn admit_pooled(
        &self,
        attempted: usize,
        max: Option<usize>,
        charge: &(dyn Fn(usize) -> bool + Sync),
    ) -> bool {
        // Every pooled decision orders its fresh reads after earlier admissions across
        // both ledgers. A later publisher still has to pass its own ordered check.
        let already_panicking = std::thread::panicking();
        let mut admission = PaidAdmission {
            run: self,
            ledger: Some(super::lock_admission(&self.admission)),
            already_panicking,
        };
        let ledger = admission.ledger.as_mut().unwrap();
        let used = self
            .estimate_memory(
                if self.serialized_admission {
                    ledger.committed
                } else {
                    self.memory.load(Ordering::Relaxed)
                },
                if self.serialized_admission {
                    ledger.queued
                } else {
                    self.queued.load(Ordering::Relaxed)
                },
            )
            .map(|live| live.max(attempted));
        self.peak
            .fetch_max(used.unwrap_or(usize::MAX), Ordering::Relaxed);
        if self.stopped() {
            return false;
        }
        if let Some(u) = used
            && super::cover_memory(u, max, Some(charge), &mut ledger.paid)
        {
            if self.track_admitted_peak {
                self.admitted_peak.fetch_max(u, Ordering::Relaxed);
            }
            return !self.stopped();
        }
        let won = self.publish_stop(STOP_MEMORY);
        drop(admission);
        // The admission lock must never nest the queue lock.
        if won {
            self.wake_stopped(STOP_MEMORY);
        }
        false
    }

    #[cfg(test)]
    fn set_queued(&self, q: isize) {
        self.queued.store(q, Ordering::Relaxed);
        let mut ledger = self.admission.lock();
        ledger.queued = q;
        if let Some(u) = self.estimate_memory(ledger.committed, ledger.queued) {
            ledger.committed_peak = ledger.committed_peak.max(u);
        }
    }

    #[cfg(test)]
    fn paid_memory(&self) -> usize {
        self.admission.lock().paid
    }

    /// Checks the bounds, and stops the run when one is reached. `bytes` is the growth
    /// of the stored conclusions and `queued` the change in waiting messages since the
    /// worker's last check.
    fn check(&self, applied: usize, bytes: usize, queued: isize) -> bool {
        self.check_debit(applied, bytes, queued).1
    }

    /// Checks a posted datatype reservation without polling the other run bounds.
    fn check_memory(&self, held: usize, waiting: isize) -> bool {
        self.record_memory(held, waiting)
            .is_some_and(|used| !self.stopped() && self.within_memory(used))
    }

    /// Adds a worker's counts to the totals and checks the bounds.
    fn flush(&self, t: &mut Tally) -> bool {
        // check_debit adds the queue delta before its first possible hook or poll.
        // The worker's retirement must never publish that delta a second time.
        let queued = if self.ix.top_chain.is_some() {
            std::mem::take(&mut t.queued)
        } else {
            t.queued
        };
        let Some(bytes) = t.stored.checked_mul(CONCLUSION_BYTES) else {
            if t.applied != 0 {
                self.applied.fetch_add(t.applied, Ordering::Relaxed);
            }
            let won = if self.serialized_admission {
                let mut ledger = self.admission.lock();
                if queued != 0 {
                    ledger.queued = ledger.queued.saturating_add(queued);
                    self.queued.store(ledger.queued, Ordering::Relaxed);
                }
                #[cfg(test)]
                {
                    ledger.committed_overflow = true;
                }
                self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                self.publish_stop(STOP_MEMORY)
            } else {
                if queued != 0 {
                    self.queued.fetch_add(queued, Ordering::Relaxed);
                }
                self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                self.publish_stop(STOP_MEMORY)
            };
            if won {
                self.wake_stopped(STOP_MEMORY);
            }
            *t = Tally::default();
            return false;
        };
        let ok = self.check(t.applied, bytes, queued);
        *t = Tally::default();
        ok
    }

    /// Activates a context: applies the rules to what waits in its to-do list until none
    /// is left, with the rules that `R` holds. Its one call is in the worker of its rule
    /// set, which it inlines into.
    #[inline(always)]
    fn process<R: Rules>(
        &self,
        me: Ex,
        mine: &mut VecDeque<Ex>,
        tally: &mut Tally,
        local: &mut Vec<Concl>,
        outbox: &mut Outbox,
        marks: &mut Marks,
    ) -> (usize, usize) {
        self.activate::<R>(me, mine, tally, local, outbox, marks, Activation::Immediate)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn activate<R: Rules>(
        &self,
        me: Ex,
        mine: &mut VecDeque<Ex>,
        tally: &mut Tally,
        local: &mut Vec<Concl>,
        outbox: &mut Outbox,
        marks: &mut Marks,
        mut activation: Activation,
    ) -> (usize, usize) {
        let ctx = self.get(me);
        let mut st = ctx.st.lock();
        local.clear();
        marks.set(&st);
        let mut out = Out {
            run: self,
            me,
            local,
            woke: mine,
            outbox,
            marks,
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            #[cfg(test)]
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        let mut inherited = [].iter();
        let mut skip = false;
        let mut ctx_changed = false;
        if R::DEFER {
            horn_rules::profile_begin();
        }
        if !st.init {
            ctx_changed = true;
            tally.stored += CONTEXT_BYTES / CONCLUSION_BYTES;
            if R::DISJ && me as usize >= self.ctx.len() {
                let core = self.dynamic.expect("a run with Tier D").core(me);
                st.init = true;
                dl_rules::init_test(&mut st, core, &mut out);
            } else if R::HORN && me as usize >= self.ctx.len() {
                let core = self.dynamic.expect("a run with the Horn rules").core(me);
                if let Some(parent) = self.template(core, &mut st, &mut out) {
                    inherited = parent.iter();
                    // The replay cursor already schedules these labels once.
                    // Every loop and subscription still belongs to the child.
                    st.init = true;
                    let seeds = std::iter::once(Concl::Sub(TOP))
                        .chain(core.iter().copied().map(Concl::Sub))
                        .chain(self.ix.roles.reflexive.iter().copied().map(Concl::Loop))
                        .chain(self.universal.iter().copied().map(Concl::Sub));
                    for (i, c) in seeds.enumerate() {
                        if i % 32 == 31 && !self.proof_poll() {
                            st.interrupted = true;
                            skip = true;
                            break;
                        }
                        if !matches!(c,Concl::Sub(e) if parent.binary_search(&e).is_ok()) {
                            out.me(c);
                        }
                    }
                } else if self.stopped() {
                    st.interrupted = true;
                    skip = true;
                } else {
                    init_conjunction(self.ix, core, &mut st, self.universal, &mut out);
                }
            } else if R::DISJ && self.ix.dl.as_deref().is_some_and(|d| d.is_root(me)) {
                if !self.flush_sends(&mut out, tally) {
                    st.interrupted = true;
                    skip = true;
                } else {
                    dl_root::init(self.ix, &mut st, &mut out);
                }
            } else {
                init(self.ix, me, &mut st, self.universal, &mut out);
                // owl:Thing and the individuals have an instance in every model, which
                // a run with the Horn rules reads from the start, so that R3 and R5 at
                // a real context send an individual what its successor holds instead
                // of creating a context for the conjunction (roadmap item 869)
                if R::FULL
                    && R::HORN
                    && self.ix.has_individuals()
                    && (me == TOP || matches!(self.ix.head(me).node, Node::Nominal(_)))
                {
                    out.me(Concl::Real(REAL_ROOT));
                }
            }
            if !skip {
                ctx.started.store(true, Ordering::Release);
            }
        }
        // the clauses Tier D processed in this activation, with the minimums whose
        // witnesses it released, and whether it gave way
        let mut clauses = 0usize;
        let mut gave_way = false;
        // the batch taken from the to-do list, applied in the order it arrived from its
        // own buffer, and the place of its next conclusion. The conclusions the rules
        // give the context itself come first, as they did when the batch went onto
        // `local` reversed (roadmap item 889).
        let top_chain = self.ix.top_chain.is_some();
        // An activation of a run with named-domain rules, or of a rooted run of Tier D, ends
        // at the first conclusion after a stop of the run, where another activation ends at
        // its next check of the bounds, so that a rooted run neither derives nor allocates
        // past a refused bound (roadmap item 1260).
        let shared = R::HORN
            && !R::DISJ
            && !top_chain
            && self.ix.horn.as_ref().is_some_and(|hi| hi.share_successors);
        let end_at_stop = shared
            || self.compact
            || top_chain
            || (R::DISJ && self.ix.dl.as_deref().is_some_and(|d| d.root.is_some()));
        let mut taken = Taken {
            batch: Vec::new(),
            at: 0,
            active_run: top_chain.then_some(self),
        };
        if !skip {
            'outer: loop {
                loop {
                    let c = match inherited
                        .next()
                        .copied()
                        .map(Concl::Sub)
                        .or_else(|| out.local.pop())
                    {
                        Some(c) => c,
                        None if taken.at < taken.batch.len() => {
                            let c = taken.batch[taken.at];
                            taken.at += 1;
                            if taken.active_run.is_some() && !matches!(c, Concl::TopChainSub(_)) {
                                tally.queued -= 1;
                            }
                            c
                        }
                        None => break,
                    };
                    if let Some(left) = self.assembly_work
                        && left
                            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                            .is_err()
                    {
                        self.halt(STOP_WORK);
                        break 'outer;
                    }
                    let (stored, prepaid) = if top_chain && matches!(c, Concl::TopChainSub(_)) {
                        self.apply_top_chain::<R>(me, &mut st, c, &mut out)
                    } else if (shared || self.compact)
                        && let Concl::Sub(d) = c
                    {
                        self.apply_shared_sub::<R>(me, &mut st, d, &mut out, &mut tally.shared_work)
                    } else {
                        (
                            apply_rules::<_, R>(self.ix, me, &mut st, c, &mut out),
                            false,
                        )
                    };
                    if stored {
                        ctx_changed = true;
                        if !prepaid {
                            tally.stored += 1;
                        }
                    }
                    tally.applied += 1;
                    // Tiny rows follow the existing activation polling schedule.
                    // Count replay and page work even across short activations.
                    if (shared
                        || (self.compact && !matches!(st.subs, Subs::Compact(Compact::List(_)))))
                        && !self.shared_step(&mut tally.shared_work)
                    {
                        break 'outer;
                    }
                    if end_at_stop && self.stopped() {
                        break 'outer;
                    }
                    if tally.applied >= CHECK_EVERY || out.sent >= SEND_EVERY {
                        if !self.flush_sends(&mut out, tally) {
                            break 'outer;
                        }
                        // a long activation gives idle workers what it woke as it goes, the
                        // products of its links so far included, and one of a run in steps
                        // delivers nothing before its step ends and sends those products
                        // where no schedule decides it
                        if !self.steps && self.idle.load(Ordering::Relaxed) > 0 {
                            if !self.flush_links(&st, &mut out, tally) {
                                break 'outer;
                            }
                            self.deliver(out.outbox, out.woke);
                            self.share(out.woke);
                        }
                    }
                }
                // An activation of a run in steps that derived its share of conclusions gives
                // way too, so that the bound is compared before one context derives far more.
                // It sends the products of its links first, as the context below does that
                // processed its share of clauses.
                if self.steps && out.pause() && !st.bottom {
                    if !self.flush_links(&st, &mut out, tally) {
                        break 'outer;
                    }
                    if !out.local.is_empty() {
                        continue;
                    }
                    gave_way = true;
                    break;
                }
                // A context of Tier D that processed its share of clauses, which counts the
                // minimums it released as [`dl_rules::flush`] does, gives way to the
                // contexts this worker woke and goes behind them, with its other clauses left
                // in its store. What they conclude can close it before it derives the rest, as
                // a successor without a model does for a context that is equating its
                // successors, and one worker otherwise finishes that derivation first.
                // The messages in the outbox show first whom they wake. The products of the
                // links and propagations this activation stored go out before that, since the
                // marks of the context's next activation start at the lists' ends and that
                // activation would leave them out. Those for the context itself come back as
                // its own conclusions, which it applies before it gives way. In a run in
                // steps the context gives way whoever waits, so that its activation does not
                // depend on the others'.
                if R::DISJ && clauses >= DL_CLAUSES {
                    if !self.flush_links(&st, &mut out, tally) {
                        break 'outer;
                    }
                    if !out.local.is_empty() {
                        continue;
                    }
                    #[cfg(test)]
                    if self.bounds.dl.is_some_and(|d| d.split_probe_reached()) {
                        gave_way = true;
                        break;
                    }
                    if self.steps {
                        gave_way = true;
                        break;
                    }
                    if out.woke.is_empty() {
                        self.deliver(out.outbox, out.woke);
                    }
                    if !out.woke.is_empty() {
                        gave_way = true;
                        break;
                    }
                    clauses = 0;
                }
                // the to-do list leaves the context with its buffer, so that a context keeps
                // no room for the messages it took
                let batch = {
                    let mut t = ctx.todo.lock();
                    if t.is_empty() {
                        None
                    } else {
                        Some(std::mem::take(&mut *t))
                    }
                };
                let Some(batch) = batch else {
                    // the products of the links and propagations this activation found go out
                    // once its own conclusions are applied, and those for the context itself
                    // come back as conclusions of its own
                    if !self.flush_links(&st, &mut out, tally) {
                        break 'outer;
                    }
                    if !out.local.is_empty() {
                        continue;
                    }
                    // The empty inbox under its mutex is the cut for a permit.
                    // A flush that sends locally spends its permit before re-entering.
                    if R::HORN {
                        let sent = if activation == Activation::Settle {
                            if R::DEFER {
                                horn_rules::record_profile_pending(self.ix, &mut st, &mut out);
                            }
                            false
                        } else {
                            if activation == Activation::Permit {
                                activation = Activation::Settle;
                            }
                            if R::DEFER {
                                horn_rules::flush_defer(self.ix, me, &mut st, &mut out)
                            } else {
                                horn_rules::flush(self.ix, me, &mut st, &mut out)
                            }
                        };
                        if self.stopped() {
                            break 'outer;
                        }
                        if sent || (R::DEFER && horn_rules::publish(self.ix, me, &st, &mut out)) {
                            continue;
                        }
                    }
                    // Tier D's clauses wait for the units, which the EL rules take first
                    if R::DISJ {
                        // an activation of a run in steps has one share of clauses in all
                        let share = if self.steps {
                            DL_CLAUSES - clauses
                        } else {
                            DL_CLAUSES
                        };
                        let n = if self.ix.dl.as_deref().is_some_and(|d| d.is_root(me)) {
                            dl_root::flush(self.ix, &mut st, &mut out, share)
                        } else {
                            dl_rules::flush(self.ix, me, &mut st, &mut out, share)
                        };
                        if n > 0 {
                            clauses += n;
                            tally.applied += n;
                            if !self.flush_sends(&mut out, tally) {
                                break 'outer;
                            }
                            continue;
                        }
                    }
                    break;
                };
                if activation == Activation::Permit {
                    activation = Activation::Settle;
                }
                if taken.active_run.is_none() {
                    tally.queued -= batch.len() as isize;
                }
                taken.batch = batch;
                taken.at = 0;
            }
        }
        // A run that answers in part when it stops gives back the conclusions it did not
        // apply, so that the context shows as not closed, and sends the products of the
        // links it did apply, so that its state and its messages agree (roadmap item 603).
        #[cfg(test)]
        if top_chain && self.stopped() && !self.bounds.partial && taken.at < taken.batch.len() {
            let suffix = &taken.batch[taken.at..];
            let tagged = tag_count(suffix);
            super::admission_test::hit(super::admission_test::Point::TopChainGlobalTaken {
                tagged,
                ordinary: suffix.len() - tagged,
            });
        }
        if self.bounds.partial {
            let flushed = self.flush_links(&st, &mut out, tally);
            if self.stopped() || !flushed {
                st.interrupted = true;
            }
        }
        tally.queued += std::mem::take(&mut out.sent) as isize;
        if self.bounds.partial && (taken.at < taken.batch.len() || !out.local.is_empty()) {
            // the rest of the batch in the order the reversed batch left it on `local`,
            // below what the rules gave the context
            let mut t = ctx.todo.lock();
            t.extend(taken.batch[taken.at..].iter().rev());
            t.append(out.local);
            // Any remaining top-chain tags and queued items now belong to `ctx.todo`.
            taken.active_run = None;
        }
        if ctx_changed
            && let Some(track) = &self.track
            && let Some(bits) = track.modified
            && let Some(word) = bits.get((me as usize) >> 6)
        {
            word.fetch_or(1u64 << (me & 63), Ordering::Relaxed);
        }
        // the reads that the activation's lookups left short of a conclusion: a run in
        // steps folds them into the run's as the step ends, and any other run here
        let guard_reads = out.meter.guard_reads.replace(0);
        let reads = if self.steps {
            (out.meter.card_reads.replace(0), guard_reads)
        } else {
            if let Some(d) = self.bounds.dl {
                d.fold_guard_reads(guard_reads);
            }
            (0, 0)
        };
        // the activation charges what it kept as it ends
        #[cfg(test)]
        let wake_split = out.wake_split;
        if R::HORN
            && activation != Activation::Immediate
            && st.extra.as_ref().is_some_and(|x| !x.horn.is_idle())
        {
            if let Some(link) = self.prepare_link(me, |bytes| out.admit_data(bytes)) {
                if link.load(Ordering::SeqCst) == 0 {
                    self.hold(me, link);
                }
            } else if self.bounds.partial {
                st.interrupted = true;
            }
        }
        drop(out);
        drop(st);
        #[cfg(test)]
        if wake_split {
            self.wake_split_stop();
        }
        ctx.active.store(false, Ordering::SeqCst);
        if !self.stopped() && (gave_way || !ctx.todo.lock().is_empty()) && self.mark(ctx) {
            mine.push_back(me);
        }
        reads
    }

    /// Count conclusions and coverage scans together. A batch of short scans
    /// can otherwise run until the much coarser activation accounting check.
    #[inline]
    fn shared_step(&self, work: &mut usize) -> bool {
        *work = work.wrapping_add(1);
        !work.is_multiple_of(horn_rules::POLL) || self.proof_poll()
    }

    /// In a shared run the same labels can be present in hundreds of
    /// thousands of contexts. Reserve their actual tables and propagation
    /// lists, including rehash overlap, before publishing the new label.
    /// Rules with other retained effects still get the ordinary charge.
    fn apply_shared_sub<R: Rules>(
        &self,
        me: Ex,
        st: &mut State,
        d: Ex,
        out: &mut Out<'_, '_>,
        work: &mut usize,
    ) -> (bool, bool) {
        if st.bottom {
            return (false, false);
        }
        let replay = matches!(&st.subs, Subs::Compact(Compact::Layer(row)) if row.parent.labels.get(row.visible) == Some(&d));
        let grows = !replay && st.subs.grows();
        let head = self.ix.head(d);
        let inverse = matches!(head.node, Node::Forall(r,_) if self.ix.roles.inv(r).is_some()
            && !self.ix.horn.as_ref().is_some_and(|hi|hi.is(d,HornIx::UNFOLDED|HornIx::GLOBAL)));
        // a list the context will read from the index takes none of its own entries
        let len = self.ix.exist_of(head).len();
        let shares = len >= super::index::SHARED_EXIST
            && !inverse
            && st.props.unheld()
            && self.ix.shared_exist(d).is_some();
        let extra = if shares {
            0
        } else {
            len + usize::from(inverse)
        };
        let extend = extra != 0 && st.props.spare() < extra;
        if (grows || extend) && st.subs.contains(&d) {
            return (false, false);
        }
        if extend {
            let old = st.props.capacity();
            let cap = old
                .saturating_mul(2)
                .max(4)
                .max(st.props.len().saturating_add(extra));
            let Some(mut debit) =
                out.reserve_debit(cap.saturating_mul(size_of::<(Role, Ex)>()), false)
            else {
                return (false, false);
            };
            st.props.reserve_exact(cap - st.props.len());
            debit.bytes = 0;
            out.refund_local(old * size_of::<(Role, Ex)>());
        }
        let page = self.compact
            && grows
            && matches!(st.subs.delta(), Subs::Compact(Compact::List(v)) if v.len() == SUBS_LIST);
        let mut debit = if page {
            let Some(mut debit) = out.reserve_debit(PAGE_BYTES, false) else {
                return (false, false);
            };
            let old = st.subs.delta().bytes();
            st.subs.promote_page();
            debit.bytes = old;
            None
        } else if grows {
            let (growth, overlap) = st.subs.projected_growth_bytes(1);
            // A tiny list still has the ordinary activation checks. Avoid an
            // extra stop callback per root just to reserve its first buffer.
            let tiny = self.compact
                && self.bounds.charge.is_none()
                && !self.ix.horn.as_ref().is_some_and(|hi| hi.share_successors)
                && matches!(st.subs, Subs::Compact(Compact::List(_)));
            let Some(debit) = out.reserve_debit(growth.saturating_add(overlap), tiny) else {
                return (false, false);
            };
            Some((debit, overlap))
        } else {
            None
        };
        // Retain the label and all its triggers. Only the existential
        // action can be redundant. The covering link is already live,
        // on precisely the same role, and proves the whole range-adjusted
        // filler. Its ordinary backward link and pending R3 extension
        // deliver both present and future consequences.
        let covered = if !replay
            && self.ix.horn.as_ref().is_some_and(|hi| hi.share_successors)
            && let Node::Exist(r, _) = head.node
            && head.pos
            && let Some(x) = &st.extra
            && head.succ != me
        {
            let links = &x.horn.succ;
            let own = st.subs.contains(&head.succ);
            let mut found = own && links.set.as_ref().is_some_and(|set| set.contains(&(r, me)));
            let proofs = self.proofs.get();
            if !found && (proofs.is_some() || (own && links.set.is_none())) {
                for &(s, a) in links.list.iter().take(SMALL) {
                    if !self.shared_step(work) {
                        return (false, false);
                    }
                    if r == s
                        && ((own && a == me)
                            || proofs.is_some_and(|p| p.row(a).binary_search(&head.succ).is_ok()))
                    {
                        found = true;
                        break;
                    }
                }
            }
            found
        } else {
            false
        };
        let stored = apply_rules_owned::<_, R>(self.ix, me, st, Concl::Sub(d), out, None, covered);
        if stored && let Some((debit, overlap)) = &mut debit {
            debit.bytes = 0;
            out.refund_local(*overlap);
        }
        let label_only = (matches!(
            head.node,
            Node::Class(_) | Node::Conj(..) | Node::Fresh(_) | Node::Top | Node::Bottom
        ) || matches!(head.node,Node::Exist(..) if !head.pos || covered)
            || matches!(head.node,Node::Forall(..) if self.ix.horn.as_ref().is_some_and(|hi|hi.is(d,HornIx::UNFOLDED|HornIx::GLOBAL))))
            && self.ix.disjoint_of(head).is_empty()
            && !self
                .ix
                .horn
                .as_ref()
                .is_some_and(|hi| hi.is(d, HornIx::FILLER));
        (stored, label_only)
    }

    #[cold]
    #[inline(never)]
    fn apply_top_chain<R: Rules>(
        &self,
        me: Ex,
        st: &mut State,
        c: Concl,
        out: &mut Out<'_, '_>,
    ) -> (bool, bool) {
        let Concl::TopChainSub(d) = c else {
            unreachable!("the receiver unwraps prepaid named subsumptions");
        };
        let debit = Some(ReservationDebit {
            run: self,
            bytes: CONCLUSION_BYTES,
        });
        let stored = apply_rules_owned::<_, R>(self.ix, me, st, Concl::Sub(d), out, debit, false);
        (stored, true)
    }
}

/// Starts a context: its root, `owl:Thing`, the loops of the reflexive roles and the
/// facts every context has. Which contexts are real is found after a first saturation,
/// and only when a context derived an individual, so that an ontology without such a
/// context sends no message for it.
pub fn init<S: Sink>(ix: &Index, me: Ex, st: &mut State, universal: &[Ex], out: &mut S) {
    st.init = true;
    out.me(Concl::Sub(me));
    out.me(Concl::Sub(TOP));
    for &r in &ix.roles.reflexive {
        out.me(Concl::Loop(r));
    }
    for &x in universal {
        out.me(Concl::Sub(x));
    }
}

/// The individuals a context stands for: its root, when it is one, and the individuals
/// among its subsumers.
fn individuals(ix: &Index, me: Ex, st: &State, mut f: impl FnMut(Ex)) {
    if matches!(ix.head(me).node, Node::Nominal(_)) {
        f(me);
    }
    for &n in st.noms() {
        f(n);
    }
}

/// Applies the rules to one conclusion, in a world: every rule of the EL calculus, with
/// the Horn rules when the index has them. The answer says whether it was new.
pub fn apply<S: Sink>(ix: &Index, me: Ex, st: &mut State, c: Concl, out: &mut S) -> bool {
    if ix.horn.is_some() {
        apply_rules::<S, HornFull>(ix, me, st, c, out)
    } else {
        apply_rules::<S, Full>(ix, me, st, c, out)
    }
}

/// Initializes the context of a conjunction that the Horn rules created: it holds
/// `owl:Thing`, each expression of its core, the reflexive loops and the facts of
/// universal roles.
pub fn init_conjunction<S: Sink>(
    ix: &Index,
    core: &[Ex],
    st: &mut State,
    universal: &[Ex],
    out: &mut S,
) {
    st.init = true;
    out.me(Concl::Sub(TOP));
    for &m in core {
        out.me(Concl::Sub(m));
    }
    for &r in &ix.roles.reflexive {
        out.me(Concl::Loop(r));
    }
    for &x in universal {
        out.me(Concl::Sub(x));
    }
}

/// Whether the rules of individuals and functional data roles can apply to the index:
/// when it has no individuals, universal roles or functional data roles, no context
/// derives an individual, becomes real, takes a link to an individual or keeps data
/// values, and the saturation runs the rules without their checks.
pub fn plain(ix: &Index) -> bool {
    !ix.has_individuals() && !ix.nominal_selfs && !ix.roles.any_functional
}

/// The rules a saturation runs, as constants that the compiler folds, so that each set
/// is its own instantiation of [`apply_rules`] and a rule left out costs no check.
trait Rules: Sized {
    /// the rules of individuals and functional data roles, which [`plain`] leaves out
    const FULL: bool;
    /// the rules of Tier H (roadmap item 603)
    const HORN: bool = false;
    /// the rules of Tier D (roadmap item 603)
    const DISJ: bool = false;
    /// whether the Horn rules defer the states of the automata (F24, "Deferred states of
    /// the Horn rules"), which only the run that starts again after the Horn rules
    /// passed their memory budget does
    const DEFER: bool = false;
    /// Dispatches the worker into the EL/Horn hot section or the ordinary text section.
    fn run_worker(run: &Run<'_>, others: Option<Others<'_>>) {
        run.worker_sat::<Self>(others);
    }
}

/// The rules of Tier D over an index that [`plain`] accepts: the EL rules without those
/// of individuals, with the rules of disjunctive clauses beside them.
struct Disj;

impl Rules for Disj {
    const FULL: bool = false;
    const DISJ: bool = true;
    fn run_worker(run: &Run<'_>, others: Option<Others<'_>>) {
        run.worker_disj::<Self>(others);
    }
}

/// Rooted Tier D does not use the ordinary nominal bookkeeping. This fixture
/// also enables those rules to exercise real marking and conditional worlds
/// in the same attempt as the rooted marker scan.
#[cfg(test)]
struct DisjWithIndividuals;

#[cfg(test)]
impl Rules for DisjWithIndividuals {
    const FULL: bool = true;
    const DISJ: bool = true;
    fn run_worker(run: &Run<'_>, others: Option<Others<'_>>) {
        run.worker_disj::<Self>(others);
    }
}

/// The rules of Tier H over an index that [`plain`] accepts: the EL rules without those
/// of individuals, with the Horn rules beside them.
struct Horn;

impl Rules for Horn {
    const FULL: bool = false;
    const HORN: bool = true;
}

/// The rules of Tier H over an index with individuals, universal roles or functional
/// data roles (roadmap item 692): every rule of the EL calculus with the Horn rules
/// beside them.
struct HornFull;

impl Rules for HornFull {
    const FULL: bool = true;
    const HORN: bool = true;
}

/// [`Horn`] with the states of the automata deferred. Its worker stays out of the hot
/// section, so that the workers of the other rules keep their place.
struct HornDefer;

impl Rules for HornDefer {
    const FULL: bool = false;
    const HORN: bool = true;
    const DEFER: bool = true;
    fn run_worker(run: &Run<'_>, others: Option<Others<'_>>) {
        run.worker_disj::<Self>(others);
    }
}

/// [`HornFull`] with the states of the automata deferred.
struct HornFullDefer;

impl Rules for HornFullDefer {
    const FULL: bool = true;
    const HORN: bool = true;
    const DEFER: bool = true;
    fn run_worker(run: &Run<'_>, others: Option<Others<'_>>) {
        run.worker_disj::<Self>(others);
    }
}

/// The rules of an index without individuals, universal roles or functional data roles.
struct Plain;

/// Every rule of the EL calculus.
struct Full;

impl Rules for Plain {
    const FULL: bool = false;
}

impl Rules for Full {
    const FULL: bool = true;
}

/// [`apply`], with the rules that `R` holds.
#[inline(always)]
fn apply_rules<S: Sink, R: Rules>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    c: Concl,
    out: &mut S,
) -> bool {
    apply_rules_owned::<S, R>(ix, me, st, c, out, None, false)
}

#[inline(always)]
fn apply_rules_owned<S: Sink, R: Rules>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    c: Concl,
    out: &mut S,
    mut debit: Option<ReservationDebit<'_, '_>>,
    covered: bool,
) -> bool {
    let roles = &ix.roles;
    match c {
        Concl::TopChainSub(_) => unreachable!("the receiver unwraps prepaid named subsumptions"),
        Concl::Sub(d) => {
            if st.bottom || !out.insert_sub(&mut st.subs, d) {
                return false;
            }
            if let Some(debit) = &mut debit {
                debit.bytes = 0;
            }
            if d == TOP
                && let Some(rules) = &ix.top_chain
            {
                rules.apply(ix, None, me, out);
                if out.stopped() {
                    return true;
                }
            }
            let h = ix.head(d);
            match h.node {
                Node::Bottom => {
                    st.bottom = true;
                    for (_, srcs) in &st.back {
                        for &e in &srcs.list {
                            out.send(e, Concl::Sub(BOTTOM));
                        }
                    }
                    if R::DISJ {
                        dl_rules::bottom(me, st, out);
                    }
                    if R::FULL && st.extra.is_some() {
                        give(st, BOTTOM, out);
                    }
                    return true;
                }
                Node::Conj(a, b) => {
                    out.me(Concl::Sub(a));
                    out.me(Concl::Sub(b));
                }
                Node::Exist(r, _) if !R::HORN || (h.pos && !covered) => {
                    let succ = h.succ;
                    out.send(succ, Concl::Back(me, r));
                    if roles.keeps_forward(r) {
                        out.me(Concl::Fwd(r, succ));
                    }
                    if R::FULL && st.real {
                        if !(R::HORN && out.real_from_start(ix, succ)) {
                            out.send(succ, Concl::Real(me));
                        }
                        if R::HORN && horn_rules::real_back_along(ix, r) {
                            out.send(succ, Concl::RealBack(me));
                        }
                    }
                    if R::HORN {
                        let new = horn_rules::succ(ix, me, st, r, succ, true, out);
                        if R::FULL && new {
                            horn_rules::succ_full(ix, me, st, r, succ, out);
                        }
                        if R::DEFER && new {
                            horn_rules::profile_succ(ix, r, succ);
                        }
                    }
                }
                Node::Forall(s, a)
                    if R::HORN
                        && !ix
                            .horn
                            .as_ref()
                            .is_some_and(|h| h.is(d, HornIx::UNFOLDED | HornIx::GLOBAL)) =>
                {
                    horn_rules::forall(ix, me, st, s, a, out)
                }
                Node::AtMost1(s, b) if R::HORN => horn_rules::at_most(ix, me, st, s, b, out),
                Node::SelfLoop(r) => out.me(Concl::Loop(r)),
                Node::Nominal(_) if R::FULL && R::HORN => {
                    if d != me {
                        nominal(ix, me, st, d, out);
                    }
                    horn_rules::derived_nominal(ix, me, st, d, out);
                }
                Node::Nominal(_) if R::FULL && d != me => nominal(ix, me, st, d, out),
                Node::DataSome(r, _) if R::FULL && !roles.functional(r).is_empty() => {
                    functional(ix, st, r, h.succ, out)
                }
                // not gated on the rules: the checker's atoms reach every tier but Tier D
                Node::DtAtom(id) => super::dt_sat::fire(ix, st, d, id, out),
                Node::DtFire(t) => super::dt_sat::refire(ix, st, t, out),
                _ => {}
            }
            let wait = if R::DISJ && matches!(h.node, Node::Fresh(_)) {
                dl_rules::defer(ix, st, d, out)
            } else {
                None
            };
            let told = ix.told_of(h);
            if !told.is_empty() {
                if let Some(wait) = wait {
                    for &t in told {
                        if t != wait {
                            out.me(Concl::Sub(t));
                        }
                    }
                } else {
                    out.me_subs(told);
                }
            }
            if R::HORN
                && let Some(hi) = ix.horn.as_deref()
                && hi.blocks.has(d)
            {
                horn_rules::holder_block(ix, hi, st, d, out);
            }
            let conj = ix.conj_of(h);
            if !conj.is_empty() {
                for (i, &(p, k)) in conj.iter().enumerate() {
                    if i % 32 == 31 && !out.proof_poll() {
                        st.interrupted = true;
                        return true;
                    }
                    if st.subs.contains(&p) {
                        out.me(Concl::Sub(k));
                    }
                }
            }
            let exist = ix.exist_of(h);
            if !exist.is_empty() {
                let shared = if exist.len() >= super::index::SHARED_EXIST && st.props.unheld() {
                    ix.shared_exist(d)
                } else {
                    None
                };
                if let Some(list) = shared {
                    st.props.share(list);
                }
                if out.defer() {
                    if shared.is_none() {
                        st.props.extend_from_slice(exist);
                    }
                } else {
                    for &(s, x) in exist {
                        if shared.is_none() {
                            st.props.push((s, x));
                        }
                        for (r, srcs) in &st.back {
                            if roles.sub(*r, s) {
                                for &e in &srcs.list {
                                    out.send(e, Concl::Sub(x));
                                }
                            }
                        }
                    }
                }
            }
            for &set in ix.disjoint_of(h) {
                match st.disj.entry(set) {
                    Entry::Vacant(v) => {
                        v.insert(d);
                    }
                    Entry::Occupied(o) => {
                        if *o.get() != d {
                            out.me(Concl::Sub(BOTTOM));
                        }
                    }
                }
            }
            if R::FULL && st.extra.is_some() {
                give(st, d, out);
                if R::HORN {
                    horn_rules::spread_sub(st, d, out);
                }
            }
            if R::HORN && ix.horn.as_ref().is_some_and(|h| h.is(d, HornIx::FILLER)) && d != TOP {
                horn_rules::fill(ix, me, st, d, out);
            }
            if R::DISJ {
                dl_rules::sub(ix, me, st, d, out);
            }
            if R::DEFER {
                horn_rules::profile_sub(ix, d);
            }
            true
        }
        Concl::Back(e, r) => {
            if !st.back_by(r).insert_ex(e) {
                return false;
            }
            if st.bottom {
                out.send(e, Concl::Sub(BOTTOM));
                return true;
            }
            if let Some(rules) = &ix.top_chain {
                rules.apply(ix, Some(r), e, out);
                if out.stopped() {
                    return true;
                }
            }
            if !out.defer() {
                if !st.props.is_empty() {
                    let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
                    for &(s, x) in &st.props {
                        if role_sub_sup(r, r_sup, s) {
                            out.send(e, Concl::Sub(x));
                        }
                    }
                }
                if R::HORN
                    && let Some(hi) = ix.horn.as_deref()
                    && !hi.blocks.is_empty()
                    && let Some(x) = &st.extra
                    && !x.horn.holders.is_empty()
                {
                    let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
                    let mut work = 0usize;
                    'back_holders: for &hd in &x.horn.holders {
                        for &(s, filler) in hi.blocks.r4_of(hd) {
                            work += 1;
                            if work.is_multiple_of(horn_rules::POLL) && !out.go_on() {
                                break 'back_holders;
                            }
                            if role_sub_sup(r, r_sup, s) {
                                out.send(e, Concl::Sub(filler));
                            }
                        }
                    }
                }
                if roles.left.get(r as usize).copied().unwrap_or(false) {
                    let mut comp_scratch = CompScratch::default();
                    let mut guard = Guard::new(out);
                    let mut comp_work = 0usize;
                    let mut halted = false;
                    for &(r2, f) in &st.fwd.list {
                        let Some(ts) = comp_with_guard(
                            roles,
                            r,
                            r2,
                            &mut comp_scratch,
                            &mut comp_work,
                            &mut guard,
                        ) else {
                            halted = true;
                            break;
                        };
                        for &t in ts {
                            compose(roles, e, t, f, roles.keeps_composed(r, r2, t), guard.sink());
                        }
                    }
                    drop(comp_scratch);
                    drop(guard);
                    if halted || out.stopped() {
                        return true;
                    }
                }
            }
            if R::FULL && ix.nominal_selfs {
                link_to(ix, me, st, e, r, out);
            }
            if R::HORN {
                debug_assert!(
                    ix.horn
                        .as_ref()
                        .is_none_or(|h| !h.dead_over_inverse(roles, r)),
                    "a backward link under the inverse of a role whose universals the \
                     automata dropped"
                );
                horn_rules::back(ix, me, st, e, r, out);
                if R::FULL {
                    horn_rules::back_full(ix, me, st, e, r, out);
                }
                if R::DEFER {
                    horn_rules::profile_back(ix, me, e, r, out);
                }
            }
            if R::DISJ {
                dl_rules::back(ix, me, st, e, r, out);
            }
            true
        }
        Concl::Fwd(r2, f) => {
            if !st.fwd.insert((r2, f)) {
                return false;
            }
            if !out.defer() {
                let mut comp_scratch = CompScratch::default();
                let mut guard = Guard::new(out);
                let mut comp_work = 0usize;
                for (r1, srcs) in &st.back {
                    let Some(ts) = comp_with_guard(
                        roles,
                        *r1,
                        r2,
                        &mut comp_scratch,
                        &mut comp_work,
                        &mut guard,
                    ) else {
                        break;
                    };
                    for &t in ts {
                        let fwd = roles.keeps_composed(*r1, r2, t);
                        for &e in &srcs.list {
                            compose(roles, e, t, f, fwd, guard.sink());
                        }
                    }
                }
            }
            true
        }
        Concl::Loop(r) => {
            if st.loops.contains(&r) {
                return false;
            }
            st.loops.push(r);
            if roles.is_empty_role(r) {
                out.me(Concl::Sub(BOTTOM));
            }
            // a loop is a link from the context to itself, which meets the role's range
            if let Some(c) = roles.range.get(r as usize).copied().flatten() {
                out.me(Concl::Sub(c));
            }
            out.me(Concl::Back(me, r));
            if roles.keeps_forward(r) {
                out.me(Concl::Fwd(r, me));
            }
            if !ix.selfs.is_empty() {
                let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
                for &(s, x) in &ix.selfs {
                    if role_sub_sup(r, r_sup, s) {
                        out.me(Concl::Sub(x));
                    }
                }
            }
            let r_left = roles.left.get(r as usize).copied().unwrap_or(false);
            let r_right = roles.right.get(r as usize).copied().unwrap_or(false);
            if r_left || r_right {
                let mut comp_scratch = CompScratch::default();
                let mut guard = Guard::new(out);
                let mut comp_work = 0usize;
                let mut halted = false;
                for &l in &st.loops {
                    if r_right {
                        let Some(ts) = comp_with_guard(
                            roles,
                            l,
                            r,
                            &mut comp_scratch,
                            &mut comp_work,
                            &mut guard,
                        ) else {
                            halted = true;
                            break;
                        };
                        for &t in ts {
                            guard.sink().me(Concl::Loop(t));
                        }
                    }
                    if r_left {
                        let Some(ts) = comp_with_guard(
                            roles,
                            r,
                            l,
                            &mut comp_scratch,
                            &mut comp_work,
                            &mut guard,
                        ) else {
                            halted = true;
                            break;
                        };
                        for &t in ts {
                            guard.sink().me(Concl::Loop(t));
                        }
                    }
                }
                drop(comp_scratch);
                drop(guard);
                if halted || out.stopped() {
                    return true;
                }
            }
            if R::HORN {
                horn_rules::self_loop(ix, me, st, r, out);
                if R::FULL {
                    horn_rules::loop_full(ix, me, st, r, out);
                }
                if R::DEFER {
                    horn_rules::profile_loop(ix, r);
                }
            }
            true
        }
        Concl::Nom(k) if R::FULL => apply_nom(ix, me, st, k, out),
        Concl::Real(from) if R::FULL => apply_real(ix, me, st, from, out),
        Concl::LinkTo(r, n) if R::FULL => apply_link_to(me, st, r, n, out),
        Concl::Nom(_) | Concl::Real(_) | Concl::LinkTo(..) => {
            unreachable!("a conclusion of individuals in a saturation without them")
        }
        // a successor never tells that it holds `owl:Thing`, which every context holds, so
        // in a run that defers the states of the automata the message says that the
        // successor published a profile
        Concl::SuccIn(n, b) if R::DEFER && b == TOP => horn_rules::profile_changed(n),
        Concl::SuccIn(n, b) if R::HORN => horn_rules::succ_in(ix, me, st, n, b, out),
        Concl::PredIn(m, b) if R::DEFER && b == TOP => horn_rules::pred_profile_changed(m),
        Concl::PredIn(m, b) if R::HORN => {
            let new = horn_rules::pred_in(ix, me, st, m, b, out);
            if R::FULL && new {
                horn_rules::spread(st, Concl::PredIn(m, b), true, false, out);
                horn_rules::counted_full(ix, me, st, Some(m), out);
            }
            new
        }
        Concl::Succ(r, n) if R::HORN => {
            let new = horn_rules::succ(ix, me, st, r, n, false, out);
            if R::FULL && new {
                horn_rules::succ_full(ix, me, st, r, n, out);
            }
            if R::DEFER && new {
                horn_rules::profile_succ(ix, r, n);
            }
            new
        }
        Concl::RealBack(m) if R::HORN && R::FULL => horn_rules::real_back(ix, me, st, m, out),
        Concl::Singular if R::HORN && R::FULL => {
            let new = !st.extra.as_ref().is_some_and(|x| x.horn.counted);
            horn_rules::singular(ix, me, st, true, out);
            new
        }
        Concl::Same(k) if R::HORN && R::FULL => horn_rules::same(ix, me, st, k, out),
        Concl::SuccIn(..)
        | Concl::PredIn(..)
        | Concl::Succ(..)
        | Concl::RealBack(_)
        | Concl::Singular
        | Concl::Same(_) => {
            unreachable!("a conclusion of the Horn rules in a saturation without them")
        }
        Concl::Hyp(a) if R::DISJ => dl_rules::hyp(st, a, out),
        Concl::DEdge(u, e) if R::DISJ => dl_rules::dedge(ix, me, st, u, e, out),
        Concl::PredC(v, c) if R::DISJ => dl_rules::pred_c(ix, me, st, v, c, out),
        Concl::RPred(c) if R::DISJ => dl_root::rpred_c(ix, st, c, out),
        Concl::HypL(l) if R::DISJ => dl_root::hyp_l(st, l, out),
        Concl::REdge(v, u) if R::DISJ => dl_root::redge_at(ix, st, v, u, out),
        Concl::RFact(c) if R::DISJ => dl_root::rfact(ix, st, c, out),
        Concl::RMark(h, l) if R::DISJ => dl_root::rmark(ix, st, h, l, out),
        Concl::RRet(c) if R::DISJ => dl_root::rret(ix, st, c, out),
        Concl::RReach(e) if R::DISJ => dl_root::rreach(ix, me, st, e, out),
        Concl::Hyp(_)
        | Concl::DEdge(..)
        | Concl::PredC(..)
        | Concl::RPred(..)
        | Concl::HypL(..)
        | Concl::REdge(..)
        | Concl::RFact(..)
        | Concl::RMark(..)
        | Concl::RRet(..)
        | Concl::RReach(..) => {
            unreachable!("a conclusion of Tier D in a saturation without it")
        }
    }
}

/// A context registers as one that stands for its individual.
#[cold]
#[inline(never)]
fn apply_nom<S: Sink>(ix: &Index, me: Ex, st: &mut State, k: Ex, out: &mut S) -> bool {
    if k == me || !st.extra().members.insert_ex(k) {
        return false;
    }
    if st.bottom {
        out.send(k, Concl::Sub(BOTTOM));
    } else {
        for &s in &st.subs {
            out.send(k, Concl::Sub(s));
        }
        // a run with the Horn rules gives the member the loops and Horn successors
        // too (roadmap item 692)
        if ix.horn.is_some() {
            horn_rules::send_own(st, k, out);
        }
    }
    true
}

/// A context becomes real: its successors do too, and it gives its individuals what it
/// knows.
#[cold]
#[inline(never)]
fn apply_real<S: Sink>(ix: &Index, me: Ex, st: &mut State, from: Ex, out: &mut S) -> bool {
    if st.real {
        return false;
    }
    st.real = true;
    if ix.horn.is_some() {
        st.extra().horn.real_parent = from;
    }
    out.became_real(me, from);
    if st.bottom {
        if let Some(x) = &st.extra {
            for &n in &x.noms {
                out.send(n, Concl::Sub(BOTTOM));
            }
        }
        return true;
    }
    for &s in &st.subs {
        let h = ix.head(s);
        if matches!(h.node, Node::Exist(..)) && (ix.horn.is_none() || h.pos) {
            out.send(h.succ, Concl::Real(me));
        }
    }
    if let Some(x) = &st.extra {
        // the successors the Horn rules made (roadmap item 692)
        for &(_, n) in &x.horn.succ.list {
            out.send(n, Concl::Real(me));
        }
        for &n in &x.noms {
            for &s in &st.subs {
                out.send(n, Concl::Sub(s));
            }
        }
    }
    if ix.horn.is_some() {
        horn_rules::became_real(ix, me, st, out);
    }
    true
}

/// An instance of the context has an individual as a successor, which closes a loop when
/// the context stands for the individual.
#[cold]
#[inline(never)]
fn apply_link_to<S: Sink>(me: Ex, st: &mut State, r: Role, n: Ex, out: &mut S) -> bool {
    let x = st.extra();
    if x.links.contains(&(r, n)) {
        return false;
    }
    x.links.push((r, n));
    if n == me || st.subs.contains(&n) {
        out.me(Concl::Loop(r));
    }
    true
}

/// A new subsumer of a context with individuals: it goes to the contexts that stand for
/// the context's individual, and from a real context to its individuals.
#[cold]
#[inline(never)]
fn give<S: Sink>(st: &State, d: Ex, out: &mut S) {
    let Some(x) = &st.extra else {
        return;
    };
    for &m in &x.members.list {
        out.send(m, Concl::Sub(d));
    }
    if st.real {
        for &n in &x.noms {
            out.send(n, Concl::Sub(d));
        }
    }
}

/// A backward link from `e` by `r` reaches the individuals the context stands for.
#[cold]
#[inline(never)]
fn link_to<S: Sink>(ix: &Index, me: Ex, st: &State, e: Ex, r: Role, out: &mut S) {
    individuals(ix, me, st, |n| out.send(e, Concl::LinkTo(r, n)));
}

/// The link of a chain: an instance of `e` has an instance of `f` as a `t`-successor,
/// which `e` keeps as a forward link when `fwd` says so ([`super::index::Roles::comp_fwd`]).
#[inline]
fn compose<S: Sink>(roles: &super::index::Roles, e: Ex, t: Role, f: Ex, fwd: bool, out: &mut S) {
    out.send(f, Concl::Back(e, t));
    if fwd {
        out.send(e, Concl::Fwd(t, f));
    }
    if roles.is_empty_role(t) {
        out.send(e, Concl::Sub(BOTTOM));
    }
}

/// A context derives the individual `n`: it registers with `n` to take its subsumers,
/// gives `n` its own when it is real, and closes the loops of links to `n`.
#[cold]
#[inline(never)]
fn nominal<S: Sink>(ix: &Index, me: Ex, st: &mut State, n: Ex, out: &mut S) {
    out.send(n, Concl::Nom(me));
    out.merged();
    let real = st.real;
    let x = st.extra.get_or_insert_with(Box::default);
    x.noms.push(n);
    if real {
        for &s in &st.subs {
            out.send(n, Concl::Sub(s));
        }
    }
    if ix.nominal_selfs {
        let x = st
            .extra
            .as_ref()
            .map(|x| x.links.clone())
            .unwrap_or_default();
        for (r, m) in x {
            if m == n {
                out.me(Concl::Loop(r));
            }
        }
        for (r, srcs) in &st.back {
            for &e in &srcs.list {
                out.send(e, Concl::LinkTo(*r, n));
            }
        }
    }
}

/// A context derives a data restriction by a role with functional superroles: its data
/// successors by the roles under each of them are one value, in the intersection of
/// their ranges.
#[cold]
#[inline(never)]
fn functional<S: Sink>(ix: &Index, st: &mut State, r: Role, w: Ex, out: &mut S) {
    let before = st.bytes();
    let fs = ix.roles.functional(r);
    // Covers the output group/vector and old/new capacity overlap of every merge.
    // Numeric limbs are shared; this reservation owns only containers and handles.
    let reserve = before
        .checked_add(std::mem::size_of::<Extra>())
        .and_then(|n| n.checked_add(std::mem::size_of::<Group>() * 4))
        .and_then(|n| fs.len().checked_mul(8).and_then(|m| n.checked_add(m)))
        .and_then(|n| {
            ix.vals[w as usize]
                .opaque
                .len()
                .checked_mul(8)
                .and_then(|m| n.checked_add(m))
        })
        .and_then(|n| n.checked_mul(8));
    let Some(reserve) = reserve else {
        out.speculative_overflow();
        return;
    };
    if !out.reserve_data(reserve) {
        return;
    }
    let x = st.extra.get_or_insert_with(Box::default);
    let mut merged = Group {
        funs: fs.to_vec(),
        roles: vec![r],
        val: ix.vals[w as usize].clone(),
    };
    let mut i = 0;
    while i < x.groups.len() {
        if x.groups[i].funs.iter().any(|f| merged.funs.contains(f)) {
            let g = x.groups.swap_remove(i);
            merged.funs.extend(g.funs);
            merged.roles.extend(g.roles);
            merged.val = merged.val.meet(&g.val);
            // the merged group may now meet groups it did not before
            i = 0;
        } else {
            i += 1;
        }
    }
    merged.funs.sort_unstable();
    merged.funs.dedup();
    merged.roles.sort_unstable();
    merged.roles.dedup();
    if merged.val.is_empty() {
        out.me(Concl::Sub(BOTTOM));
    } else {
        for &d in &merged.roles {
            ix.data_matches(d, &merged.val, |x| out.me(Concl::Sub(x)));
        }
    }
    x.groups.push(merged);
    x.groups.sort_by(|a, b| a.funs.cmp(&b.funs));
    let after = st.bytes();
    debug_assert!(after.saturating_sub(before) <= reserve);
    out.release_data(reserve.saturating_add(before).saturating_sub(after));
}

/// Helper for `tierd_memory_tests`: runs concurrent `Out::commit_dl` and `admit_lit`
/// publications against a tight cap (with pooled `charge`) while a second thread
/// continuously checks memory.
#[cfg(test)]
pub(super) fn test_concurrent_commit_dl_no_double_count() -> (bool, usize, usize) {
    use super::dl_clause::{RTerm, XLit, admit_lit};
    use super::dl_rules::DlRun;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering as AOrd};

    let mut it = super::index::Interner::new();
    let ix = Index::build(&super::index::Axioms::default(), &mut it, None, &|| false).unwrap();
    let ctx: Contexts = Vec::new();
    let dl = DlRun::new(false, Default::default());
    let base = 4096usize;
    let step_admit = 16 * 1024;
    let step_kept = 8 * 1024;
    let rounds = 64usize;
    // Measure exact Lits bytes for 64 interned literals on a throwaway Lits so the cap fits
    // the real live overlap with zero double-count margin for `step_kept` or `lits` growth.
    let probe = super::dl_clause::Lits::default();
    for r in 0..rounds {
        probe.lit(XLit::Atom(10 + r as u32, RTerm::C(r as u32)), |_| None);
    }
    // Real peak occurs on the final round: `base + (rounds - 1) * step_kept + probe.bytes() + step_admit`
    // (or during the last table rehash inside `admit_lit`, which is bounded by `+ 4096`).
    let cap = base + (rounds - 1) * step_kept + probe.bytes() + step_admit + 4096;
    let paid_total = Arc::new(AtomicUsize::new(base));
    let pt = paid_total.clone();
    let charge = move |bytes: usize| {
        let prev = pt.fetch_add(bytes, AOrd::Relaxed);
        if prev.saturating_add(bytes) > cap {
            pt.fetch_sub(bytes, AOrd::Relaxed);
            false
        } else {
            true
        }
    };
    let bounds = Bounds {
        threads: 2,
        deadline: None,
        max_memory: Some(cap),
        cancelled: None,
        charge: Some(&charge),
        base_memory: base,
        base_queued: 0,
        peak_memory: base,
        paid_memory: base,
        dynamic: None,
        dl: Some(&dl),
        partial: false,
        steps: false,
    };
    let run = Run {
        assembly_work: None,
        ix: &ix,
        ctx: &ctx,
        universal: &[],
        roots: &[],
        next_root: AtomicUsize::new(0),
        queue: Mutex::new(Vec::new()),
        ready: Condvar::new(),
        pending: AtomicUsize::new(0),
        r3s: false,
        proofs: Default::default(),
        compact: false,
        templates: None,
        r3_links: Default::default(),
        held_head: AtomicU64::new(END),
        released_head: AtomicU64::new(END),
        held_n: AtomicUsize::new(0),
        #[cfg(test)]
        strata: AtomicUsize::new(0),
        idle: AtomicUsize::new(0),
        stop: AtomicU8::new(STOP_NONE),
        memory: AtomicUsize::new(base),
        queued: AtomicIsize::new(0),
        peak: AtomicUsize::new(base),
        admitted_peak: AtomicUsize::new(base),
        track_admitted_peak: false,
        serialized_admission: true,
        credit_slab: 0,
        initial_dynamic: 0,
        admission: Mutex::new(MemLedger {
            committed: base,
            queued: 0,
            committed_peak: base,
            committed_overflow: false,
            paid: base,
        }),
        applied: AtomicUsize::new(0),
        merged: AtomicBool::new(false),
        batch: AtomicBool::new(false),
        plain: false,
        horn: false,
        disj: true,
        steps: false,
        dynamic: None,
        bounds: &bounds,
        track: None,
        started: &STARTS,
        always_congested: false,
        helper_ran: AtomicBool::new(false),
        helper_worked: AtomicBool::new(false),
    };
    let done = Arc::new(AtomicBool::new(false));
    let done_obs = done.clone();
    let mut ok_pub = true;
    std::thread::scope(|s| {
        let obs = s.spawn(|| {
            while !done_obs.load(AOrd::Relaxed) {
                let _ = run.check(0, 0, 0);
            }
        });
        let mut local = Vec::new();
        let mut woke = VecDeque::new();
        let mut outbox = Outbox::default();
        let mut marks = Marks::default();
        let mut out = Out {
            run: &run,
            me: 0,
            local: &mut local,
            woke: &mut woke,
            outbox: &mut outbox,
            marks: &mut marks,
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        for r in 0..rounds {
            if !out.admit_dl(step_admit) {
                ok_pub = false;
                break;
            }
            out.commit_dl(step_admit, step_kept);
            if admit_lit(
                XLit::Atom(10 + r as u32, RTerm::C(r as u32)),
                |_| None,
                &mut out,
            )
            .is_none()
            {
                ok_pub = false;
                break;
            }
        }
        done.store(true, AOrd::Relaxed);
        obs.join().unwrap();
    });
    (
        ok_pub && !run.stopped(),
        run.peak.load(Ordering::Relaxed),
        cap,
    )
}

#[cfg(test)]
mod retained_storage_tests {
    use super::*;

    #[test]
    fn dynamic_payload_is_unique_and_collision_checked_across_rebase() {
        use std::hash::BuildHasher;
        let mut d = Dynamic::new(16);
        let a = [2, 3];
        let b = [3, 4];
        let id = d.intern(&a);
        let h = rustc_hash::FxBuildHasher.hash_one(b.as_slice());
        // Force an equal hash for a distinct payload in the destination shard.
        d.shards[(h >> 32) as usize % SHARDS]
            .lock()
            .insert_unique(h, (h, id), |entry| entry.0);
        assert_eq!(d.find(&b), None);
        let barrier = std::sync::Barrier::new(4);
        struct Budget(usize);
        impl DynamicBudget for Budget {
            fn admit(&mut self, bytes: usize) -> bool {
                self.0 += bytes;
                true
            }
            fn credit(&mut self, bytes: usize) {
                self.0 -= bytes;
            }
            fn on_overflow(&mut self) {
                panic!("unexpected overflow");
            }
        }
        let before = d.bytes();
        let paid = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        let mut budget = Budget(0);
                        barrier.wait();
                        assert_eq!(d.intern_with_budget(&b, &mut budget), Some(17));
                        budget.0
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(d.len(), 2);
        assert_eq!(paid, d.bytes() - before);
        let mut hit = Budget(0);
        assert_eq!(d.intern_with_budget(&b, &mut hit), Some(17));
        assert_eq!(hit.0, 0);
        let ptr = d.core(17).as_ptr();
        d.rebase(22, &mut |_| Ok(())).unwrap();
        assert_eq!(d.find(&a), Some(22));
        assert_eq!(d.find(&b), Some(23));
        assert_eq!(d.core(23).as_ptr(), ptr);
        assert_eq!(d.core(23), b);
    }

    #[test]
    fn retained_dynamic_bytes_include_states_without_initializing_contexts() {
        let dynamic = Dynamic::new(8);
        assert_eq!(dynamic.retained_bytes(), 0);
        let initialized = dynamic.intern(&[2, 3]);
        let untouched = dynamic.intern(&[3, 4]);
        let table_bytes = dynamic.bytes();
        assert_eq!(dynamic.retained_bytes(), table_bytes);
        assert!(dynamic.slot(initialized).ctx.get().is_none());
        assert!(dynamic.slot(untouched).ctx.get().is_none());
        let context = dynamic.ctx(initialized);
        let state_bytes = {
            let mut state = context.st.lock();
            state.init = true;
            state.subs.insert(2);
            state.bytes()
        };
        assert!(state_bytes > 0);
        assert_eq!(dynamic.retained_bytes(), table_bytes + state_bytes);
        assert!(dynamic.slot(untouched).ctx.get().is_none());
    }
}

#[cfg(test)]
mod horn_accounting_tests {
    use super::*;
    use crate::classify::horn::HornAx;
    use crate::classify::index::{Axioms, Interner, RoleName};
    use crate::model::{Class, ObjectProperty};

    use crate::classify::{
        admission_test::{Point, with_hook},
        top_chain_cases::accounting::{Grant, id, prefix, trailing_index},
    };
    use std::sync::Arc;

    const BASE: usize = 8192;
    const QUEUE_BYTES: usize = size_of::<Concl>();
    const MESSAGE: usize = CONCLUSION_BYTES;

    thread_local! {
        // The mixed ordinary producer sends before the first bounds check.
        pub(super) static MIXED_OUTBOX: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn with_congestion<T>(congested: bool, mixed: bool, f: impl FnOnce() -> T) -> T {
        struct Restore {
            congested: bool,
            mixed: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                ALWAYS_CONGESTED.set(self.congested);
                MIXED_OUTBOX.set(self.mixed);
            }
        }
        let _restore = Restore {
            congested: ALWAYS_CONGESTED.replace(congested),
            mixed: MIXED_OUTBOX.replace(mixed),
        };
        f()
    }

    fn paid_bounds<'a>(queued: usize, charge: &'a (dyn Fn(usize) -> bool + Sync)) -> Bounds<'a> {
        let paid = BASE + queued * QUEUE_BYTES;
        assert!(charge(paid));
        Bounds {
            threads: 1,
            charge: Some(charge),
            base_memory: BASE,
            base_queued: queued,
            peak_memory: paid,
            paid_memory: paid,
            ..bounds(false)
        }
    }

    fn initialized(ctx: &Contexts, at: Ex) -> &Ctx {
        let c = ctx[at as usize].get_or_init(Box::default);
        c.st.lock().init = true;
        c
    }

    #[test]
    fn named_domain_stop_discards_prepaid_taken_suffix() {
        let (sat, probe) = trailing_index(false);
        let ix = sat.index.as_ref().unwrap();
        let (tail, source, domain) = (id(&sat, "Tail"), id(&sat, "Source"), id(&sat, "D"));
        let back = Concl::Back(source, prefix(&sat));
        let ctx = (0..sat.ctx.len()).map(|_| OnceLock::new()).collect();
        let receiver = initialized(&ctx, tail);
        receiver.todo.lock().push(back);
        let grant = Grant::default();
        let baseline = BASE + 2 * QUEUE_BYTES;
        let charge = |bytes| grant.request(bytes, baseline + MESSAGE);
        let bounds = paid_bounds(2, &charge);
        let mut run = run(ix, &ctx, &bounds);
        run.queued.store(2, Ordering::Relaxed);
        {
            let ledger = run.admission.get_mut();
            ledger.queued = 2;
            ledger.committed_peak = baseline;
        }
        run.always_congested = true;
        let mut mine = VecDeque::new();
        let mut outbox = Outbox::default();
        let mut marks = Marks::default();
        let mut local = Vec::new();
        {
            let mut out = Out {
                run: &run,
                me: tail,
                local: &mut local,
                woke: &mut mine,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: false,
                meter: Default::default(),
            };
            assert!(out.top_chain_sub(tail, domain, Some(&probe)));
            assert_eq!(out.sent, 0);
        }
        receiver.todo.lock().push(Concl::Sub(TOP));
        assert_eq!(
            *receiver.todo.lock(),
            [back, Concl::TopChainSub(domain), Concl::Sub(TOP)]
        );
        assert!(run.batch.load(Ordering::Relaxed));

        let events = Arc::new(Mutex::new(Vec::new()));
        let mut tally = Tally::default();
        with_hook(
            {
                let events = events.clone();
                move |point| {
                    if matches!(
                        point,
                        Point::TopChainGlobalTaken { .. } | Point::TopChainGlobalMessage
                    ) {
                        events.lock().push(point);
                    }
                }
            },
            || {
                run.process::<Plain>(
                    tail,
                    &mut mine,
                    &mut tally,
                    &mut local,
                    &mut outbox,
                    &mut marks,
                )
            },
        );
        assert_eq!(
            *events.lock(),
            [
                Point::TopChainGlobalMessage,
                Point::TopChainGlobalTaken {
                    tagged: 1,
                    ordinary: 1
                }
            ]
        );
        assert_eq!(tally.applied, 1);
        assert_eq!(tally.stored, 1);
        assert!(!run.flush(&mut tally));
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
        assert!(receiver.todo.lock().is_empty());
        assert!(outbox.is_empty());
        {
            let st = receiver.st.lock();
            assert!(st.holds(&back));
            assert!(!st.holds(&Concl::Sub(domain)));
            assert!(!st.holds(&Concl::Sub(TOP)));
        }
        assert_eq!(probe.global_messages.load(Ordering::Relaxed), 1);
        assert_eq!(
            grant.calls(),
            [(baseline, true), (MESSAGE, true), (MESSAGE, false)]
        );
        let paid = run.admission.lock().paid;
        let peak = run.peak.load(Ordering::Relaxed);
        assert_eq!(paid, grant.accepted());
        assert_eq!(paid, baseline + MESSAGE);
        assert_eq!(peak, baseline + 2 * MESSAGE);
        let live = run.memory.load(Ordering::Relaxed);
        let queued = run.queued.load(Ordering::Relaxed);
        eprintln!(
            "global taken: live={live} queued={queued} paid={paid} peak={peak} calls={:?}",
            grant.calls()
        );
        assert_eq!(
            (live, queued),
            (BASE + MESSAGE, 0),
            "discarded taken suffix still counted"
        );
    }

    #[test]
    fn named_domain_ordinary_queue_retires_at_activation_checkpoint() {
        let (sat, _) = trailing_index(false);
        let ix = sat.index.as_ref().unwrap();
        let tail = id(&sat, "Tail");
        let ctx = (0..sat.ctx.len()).map(|_| OnceLock::new()).collect();
        let receiver = initialized(&ctx, tail);
        receiver.st.lock().subs.insert(TOP);
        receiver.todo.lock().push(Concl::Sub(TOP));
        let grant = Grant::default();
        let charge = |bytes| grant.request(bytes, usize::MAX);
        let bounds = paid_bounds(1, &charge);
        let run = run(ix, &ctx, &bounds);
        let mut tally = Tally {
            applied: CHECK_EVERY - 1,
            ..Tally::default()
        };
        run.process::<Plain>(
            tail,
            &mut VecDeque::new(),
            &mut tally,
            &mut Vec::new(),
            &mut Outbox::default(),
            &mut Marks::default(),
        );
        assert!(!run.stopped());
        assert_eq!(tally.applied, 0);
        assert_eq!(run.applied.load(Ordering::Relaxed), CHECK_EVERY);
        assert_eq!(run.queued.load(Ordering::Relaxed), 0);
        assert_eq!(run.memory.load(Ordering::Relaxed), BASE);
        assert_eq!(grant.calls(), [(BASE + QUEUE_BYTES, true)]);
    }

    fn check_global_stopped_worker(congested: bool, fence_root: bool, mixed: bool) {
        let (sat, probe) = trailing_index(true);
        let ix = sat.index.as_ref().unwrap();
        assert!(ix.dl.is_none());
        let (tail, source, fence) = (id(&sat, "Tail"), id(&sat, "Source"), id(&sat, "Fence"));
        let back = Concl::Back(source, prefix(&sat));
        let ctx = (0..sat.ctx.len()).map(|_| OnceLock::new()).collect();
        let tail_ctx = initialized(&ctx, tail);
        let source_ctx = initialized(&ctx, source);
        let fence_ctx = initialized(&ctx, fence);
        tail_ctx.todo.lock().push(back);

        let producer = id(&sat, "Producer");
        let parked = id(&sat, "Parked");
        let parked_ctx = initialized(&ctx, parked);
        let roots = if mixed {
            assert!(congested && fence_root);
            // One ordinary propagation is shared by two destinations through
            // process -> flush_links -> send_all, before the Tail activation.
            let q = sat
                .interner
                .object_role_id(&ObjectProperty::new("urn:top-domain:q"))
                .unwrap();
            let c = initialized(&ctx, producer);
            c.st.lock().back_by(q).insert(source);
            c.st.lock().back_by(q).insert(fence);
            c.todo.lock().push(Concl::Sub(id(&sat, "P")));
            parked_ctx.todo.lock().push(Concl::Sub(TOP));
            vec![producer, tail, fence]
        } else if fence_root {
            vec![tail, fence]
        } else {
            vec![tail]
        };
        let initial_queued = if mixed { 3 } else { 1 };
        let kept_ordinary = usize::from(mixed);
        let grant = Grant::default();
        let baseline = BASE + initial_queued * QUEUE_BYTES;
        let charge = |bytes| grant.request(bytes, baseline + MESSAGE);
        let bounds = paid_bounds(initial_queued, &charge);
        assert!(!bounds.partial && !bounds.steps);

        let events = Arc::new(Mutex::new(Vec::new()));
        let (totals, stop) = with_hook(
            {
                let events = events.clone();
                move |point| {
                    if matches!(
                        point,
                        Point::TopChainGlobalMessage
                            | Point::TopChainGlobalQueued { .. }
                            | Point::TopChainGlobalOutbox { .. }
                            | Point::TopChainGlobalFiltered { .. }
                            | Point::TopChainGlobalJoin { .. }
                    ) {
                        events.lock().push(point);
                    }
                }
            },
            || {
                with_congestion(congested, mixed, || {
                    saturate_counted(ix, &ctx, &roots, &[], &[], &bounds)
                })
            },
        );

        let events = events.lock();
        assert!(events.starts_with(&[
            Point::TopChainGlobalMessage,
            Point::TopChainGlobalQueued { batched: congested },
            Point::TopChainGlobalMessage,
        ]));
        let discarded = events.contains(&Point::TopChainGlobalOutbox {
            tagged: 1,
            ordinary: 2 * kept_ordinary,
            ordinary_payloads: kept_ordinary,
        });
        let delivered = events.contains(&Point::TopChainGlobalFiltered { tagged: 1 });
        if congested && fence_root {
            assert!(discarded, "expected discarded outbox, observed {events:?}");
            assert!(!delivered);
        } else if congested {
            // Stopped work can either be discarded in the worker or reach the
            // receiving queue before its final retirement.
            assert!(discarded || delivered);
        } else {
            assert!(!discarded && !delivered);
        }
        let Some(&Point::TopChainGlobalJoin { tagged, queued }) = events.last() else {
            panic!("stopped worker never reached the join: {events:?}");
        };
        assert!(tail_ctx.st.lock().holds(&back));
        assert!(tail_ctx.todo.lock().is_empty());
        assert!(fence_ctx.todo.lock().is_empty());
        assert!(!source_ctx.st.lock().holds(&Concl::Sub(id(&sat, "D"))));
        assert!(!source_ctx.st.lock().holds(&Concl::Sub(id(&sat, "E"))));
        assert_eq!(probe.global_messages.load(Ordering::Relaxed), 1);
        assert_eq!(totals.conclusions, 1 + kept_ordinary);
        assert_eq!(source_ctx.todo.lock().len(), tagged);
        assert_eq!(parked_ctx.todo.lock().len(), kept_ordinary);
        if mixed {
            assert_eq!(*parked_ctx.todo.lock(), [Concl::Sub(TOP)]);
            assert!(
                initialized(&ctx, producer)
                    .st
                    .lock()
                    .holds(&Concl::Sub(id(&sat, "P")))
            );
        }
        assert_eq!(
            grant.calls(),
            [(baseline, true), (MESSAGE, true), (MESSAGE, false)]
        );
        assert_eq!(totals.paid, grant.accepted());
        assert_eq!(totals.paid, baseline + MESSAGE);
        assert!(totals.peak >= baseline + 2 * MESSAGE);
        if !mixed {
            assert_eq!(totals.peak, baseline + 2 * MESSAGE);
        }
        assert_eq!(stop, Some(Stop::Memory { used: totals.peak }));
        eprintln!(
            "global stop congested={congested} fence={fence_root} mixed={mixed}: live={} queued={queued} paid={} peak={} events={events:?} calls={:?}",
            totals.memory,
            totals.paid,
            totals.peak,
            grant.calls(),
        );
        assert_eq!(
            (totals.memory, tagged, queued),
            (
                BASE + (1 + kept_ordinary) * MESSAGE,
                0,
                kept_ordinary as isize
            ),
            "discarded worker or destination tag still counted"
        );
    }

    #[test]
    fn named_domain_stop_discards_prepaid_outbox() {
        check_global_stopped_worker(true, true, false);
    }

    #[test]
    fn named_domain_stop_discards_prepaid_outbox_without_fence() {
        check_global_stopped_worker(true, false, false);
    }

    #[test]
    fn named_domain_stop_discards_prepaid_todo() {
        check_global_stopped_worker(false, true, false);
    }

    #[test]
    fn named_domain_stop_discards_shared_ordinary_outbox_uses() {
        check_global_stopped_worker(true, true, true);
    }

    #[test]
    fn named_domain_congested_duplicate_retires_once() {
        for duplicate in [true, false] {
            let (sat, probe) = trailing_index(false);
            let ix = sat.index.as_ref().unwrap();
            let (tail, source, domain) = (id(&sat, "Tail"), id(&sat, "Source"), id(&sat, "D"));
            let ctx = (0..sat.ctx.len()).map(|_| OnceLock::new()).collect();
            let receiver = initialized(&ctx, source);
            receiver.st.lock().subs.insert(TOP);
            if duplicate {
                receiver.st.lock().subs.insert(domain);
            }
            let grant = Grant::default();
            let charge = |bytes| grant.request(bytes, usize::MAX);
            let bounds = paid_bounds(0, &charge);
            let mut run = run(ix, &ctx, &bounds);
            run.queued.store(0, Ordering::Relaxed);
            {
                let ledger = run.admission.get_mut();
                ledger.queued = 0;
                ledger.committed_peak = BASE;
            }
            run.always_congested = true;
            let mut tally = Tally::default();
            let mut mine = VecDeque::new();
            let mut outbox = Outbox::default();
            let mut marks = Marks::default();
            let mut local = Vec::new();
            {
                let mut out = Out {
                    run: &run,
                    me: tail,
                    local: &mut local,
                    woke: &mut mine,
                    outbox: &mut outbox,
                    marks: &mut marks,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: false,
                    meter: Default::default(),
                };
                assert!(out.top_chain_sub(source, domain, Some(&probe)));
                assert_eq!(out.sent, 0);
                out.send(source, Concl::Sub(TOP));
                assert!(run.flush_sends(&mut out, &mut tally));
            }
            assert_eq!(run.queued.load(Ordering::Relaxed), 1);
            assert_eq!(outbox.msgs, [Concl::TopChainSub(domain), Concl::Sub(TOP)]);
            let filtered = Arc::new(AtomicUsize::new(0));
            with_hook(
                {
                    let filtered = filtered.clone();
                    move |point| {
                        if point == (Point::TopChainGlobalFiltered { tagged: 1 }) {
                            filtered.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                },
                || run.deliver(&mut outbox, &mut mine),
            );
            assert_eq!(filtered.load(Ordering::Relaxed), 1);
            assert!(outbox.is_empty());
            assert_eq!(*receiver.todo.lock(), [Concl::TopChainSub(domain)]);
            assert_eq!(run.queued.load(Ordering::Relaxed), 0);
            assert_eq!(run.memory.load(Ordering::Relaxed), BASE + MESSAGE);
            assert_eq!(mine.pop_front(), Some(source));
            assert!(mine.is_empty());
            run.process::<Plain>(
                source,
                &mut mine,
                &mut tally,
                &mut local,
                &mut outbox,
                &mut marks,
            );
            assert!(run.flush(&mut tally));
            assert!(receiver.st.lock().holds(&Concl::Sub(domain)));
            assert!(receiver.todo.lock().is_empty());
            assert_eq!(run.applied.load(Ordering::Relaxed), 1);
            assert_eq!(run.queued.load(Ordering::Relaxed), 0);
            assert_eq!(
                run.memory.load(Ordering::Relaxed),
                BASE + usize::from(!duplicate) * MESSAGE
            );
            let paid = BASE + MESSAGE + QUEUE_BYTES;
            assert_eq!(run.admission.lock().paid, paid);
            assert_eq!(run.peak.load(Ordering::Relaxed), paid);
            assert_eq!(
                grant.calls(),
                [(BASE, true), (MESSAGE, true), (QUEUE_BYTES, true)]
            );
            assert_eq!(grant.accepted(), paid);
        }
    }

    struct Fixture {
        ix: Index,
        size: usize,
        root: Ex,
        targets: Vec<Ex>,
        r: Role,
        s: Role,
        t: Role,
        exist: Ex,
    }

    fn fixture() -> Fixture {
        fixture_with_labels(false)
    }

    fn fixture_with_labels(wide: bool) -> Fixture {
        let mut it = Interner::new();
        let mut class = |name: &str| it.class(&Class::new(format!("urn:horn-accounting:{name}")));
        let root = class("root");
        let targets: Vec<Ex> = (0..SMALL + 3)
            .map(|n| class(&format!("target{n}")))
            .collect();
        let mut role = |name: &str| {
            it.role(RoleName::Object(ObjectProperty::new(format!(
                "urn:horn-accounting:{name}"
            ))))
        };
        let r = role("r");
        let s = role("s");
        let t = role("t");
        let exist = it.node(Node::Exist(r, targets[0]));
        let mut subs = vec![(root, exist)];
        if wide {
            subs.extend(targets[..SUBS_LIST].iter().map(|&e| (root, e)));
        }
        let ax = Axioms {
            subs,
            // r is a right operand, so both the EL and Horn paths must retain Fwd.
            chains: vec![(vec![s, r], t)],
            horn: Some(Box::new(HornAx::default())),
            ..Axioms::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        assert!(ix.roles.keeps_forward(r));
        assert!(!ix.roles.keeps_forward(s));
        assert_eq!(ix.head(exist).succ, targets[0]);
        Fixture {
            ix,
            size: it.len(),
            root,
            targets,
            r,
            s,
            t,
            exist,
        }
    }

    #[derive(Default)]
    struct Recording {
        sent: Vec<(Ex, Concl)>,
        local: Vec<Concl>,
    }

    impl Sink for Recording {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, c: Concl) {
            self.local.push(c);
        }
    }

    fn check_successor_set(hashed: bool) {
        let f = fixture();
        let mut st = State::default();
        let targets = if hashed {
            &f.targets[..]
        } else {
            &f.targets[..2]
        };
        for (i, &n) in targets.iter().enumerate() {
            let mut out = Recording::default();
            assert!(apply_rules::<_, Horn>(
                &f.ix,
                f.root,
                &mut st,
                Concl::Succ(f.r, n),
                &mut out
            ));
            assert_eq!(out.sent, vec![(n, Concl::Back(f.root, f.r))]);
            assert_eq!(out.local, vec![Concl::Fwd(f.r, n)]);
            let h = &st.extra.as_ref().unwrap().horn;
            assert_eq!(h.succ.list.len(), i + 1);
            assert_eq!(h.succ.set.is_some(), i >= SMALL);
        }
        for &n in targets {
            let mut duplicate = Recording::default();
            assert!(
                !apply_rules::<_, Horn>(
                    &f.ix,
                    f.root,
                    &mut st,
                    Concl::Succ(f.r, n),
                    &mut duplicate
                ),
                "target {n}, hashed={hashed}"
            );
            assert!(duplicate.sent.is_empty());
            assert!(duplicate.local.is_empty());
            assert_eq!(
                st.extra.as_ref().unwrap().horn.succ.list.len(),
                targets.len()
            );
        }
        let mut out = Recording::default();
        assert!(apply_rules::<_, Horn>(
            &f.ix,
            f.root,
            &mut st,
            Concl::Succ(f.s, f.targets[0]),
            &mut out
        ));
        assert_eq!(out.sent, vec![(f.targets[0], Concl::Back(f.root, f.s))]);
        assert!(out.local.is_empty());
        assert_eq!(
            st.extra.as_ref().unwrap().horn.succ.list.len(),
            targets.len() + 1
        );
    }

    #[test]
    fn duplicate_horn_successors_are_not_new_in_list_sets() {
        check_successor_set(false);
    }

    #[test]
    fn duplicate_horn_successors_are_not_new_in_hash_sets() {
        check_successor_set(true);
    }

    #[test]
    fn exist_and_direct_successors_keep_their_own_insertion_and_horn_bookkeeping() {
        let f = fixture();
        for exist_first in [true, false] {
            let mut st = State::default();
            let h = &mut st.extra().horn;
            h.fills.push(f.targets[1]);
            h.alls.push((f.r, f.targets[2]));
            h.all_roles.push(f.r);
            h.atmost.push((f.r, TOP));
            let direct = Concl::Succ(f.r, f.targets[0]);
            let existential = Concl::Sub(f.exist);
            let mut first = Recording::default();
            assert!(apply_rules::<_, Horn>(
                &f.ix,
                f.root,
                &mut st,
                if exist_first { existential } else { direct },
                &mut first
            ));
            assert_eq!(
                first.sent,
                vec![
                    (f.targets[0], Concl::Back(f.root, f.r)),
                    (f.targets[0], Concl::PredIn(f.root, f.targets[1])),
                ]
            );
            assert_eq!(first.local, vec![Concl::Fwd(f.r, f.targets[0])]);
            let h = &st.extra.as_ref().unwrap().horn;
            assert_eq!(h.succ.list, vec![(f.r, f.targets[0])]);
            assert_eq!(h.pending, vec![(f.r, f.targets[0])]);
            assert_eq!(h.merges, vec![(f.r, TOP)]);
            let mut second = Recording::default();
            let new = apply_rules::<_, Horn>(
                &f.ix,
                f.root,
                &mut st,
                if exist_first { direct } else { existential },
                &mut second,
            );
            assert_eq!(new, !exist_first);
            if exist_first {
                assert!(second.sent.is_empty());
                assert!(second.local.is_empty());
            } else {
                // A new Sub still emits its EL links, but sent=true must not repeat
                // the already registered Horn predecessor, pending or merge work.
                assert_eq!(second.sent, vec![(f.targets[0], Concl::Back(f.root, f.r))]);
                assert_eq!(second.local, vec![Concl::Fwd(f.r, f.targets[0])]);
            }
            let h = &st.extra.as_ref().unwrap().horn;
            assert_eq!(h.pending.len(), 1);
            assert_eq!(h.merges.len(), 1);
            let mut again = Recording::default();
            assert!(!apply_rules::<_, Horn>(
                &f.ix,
                f.root,
                &mut st,
                existential,
                &mut again
            ));
            assert!(again.sent.is_empty());
            assert!(again.local.is_empty());
        }
    }

    pub(super) fn run<'a>(ix: &'a Index, ctx: &'a Contexts, bounds: &'a Bounds<'a>) -> Run<'a> {
        let serialized_admission =
            bounds.max_memory.is_some() || bounds.charge.is_some() || bounds.dl.is_some();
        let init_live = live_memory(bounds.base_memory, 1, bounds.dynamic, bounds.dl);
        Run {
            assembly_work: None,
            ix,
            ctx,
            universal: &[],
            roots: &[],
            next_root: AtomicUsize::new(0),
            queue: Mutex::default(),
            ready: Condvar::new(),
            pending: AtomicUsize::new(1),
            r3s: false,
            proofs: Default::default(),
            compact: false,
            templates: None,
            r3_links: Default::default(),
            held_head: AtomicU64::new(END),
            released_head: AtomicU64::new(END),
            held_n: AtomicUsize::new(0),
            #[cfg(test)]
            strata: AtomicUsize::new(0),
            idle: AtomicUsize::new(0),
            stop: AtomicU8::new(STOP_NONE),
            memory: AtomicUsize::new(bounds.base_memory),
            queued: AtomicIsize::new(1),
            peak: AtomicUsize::new(bounds.peak_memory),
            admitted_peak: AtomicUsize::new(bounds.peak_memory),
            track_admitted_peak: false,
            serialized_admission,
            credit_slab: 0,
            initial_dynamic: 0,
            admission: Mutex::new(MemLedger {
                committed: bounds.base_memory,
                queued: 1,
                committed_peak: init_live.unwrap_or(usize::MAX).max(bounds.base_memory),
                #[cfg(test)]
                committed_overflow: init_live.is_none(),
                paid: bounds.paid_memory,
            }),
            applied: AtomicUsize::new(0),
            merged: AtomicBool::new(false),
            batch: AtomicBool::new(false),
            plain: false,
            horn: true,
            disj: false,
            steps: false,
            dynamic: None,
            bounds,
            track: None,
            started: &STARTS,
            always_congested: false,
            helper_ran: AtomicBool::new(false),
            helper_worked: AtomicBool::new(false),
        }
    }

    #[test]
    fn nominal_unfolding_refuses_interner_growth_before_publishing_a_literal() {
        use crate::classify::dl_clause::{Clause, Lit};
        use crate::classify::dl_norm::DlAx;
        use crate::model::NamedIndividual;

        let mut it = Interner::new();
        let me = it.fresh_class();
        let r = it.fresh_role();
        let v = it.nominal(&NamedIndividual::new("urn:test:v"));
        let d = it.node(Node::Exist(r, v));
        let ax = Axioms {
            subs: vec![(me, d)],
            dl: Some(Box::new(DlAx {
                root: Some(it.fresh_class()),
                counting: true,
                atmost: vec![(TOP, 1, r, TOP)],
                ..Default::default()
            })),
            ..Default::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        assert!(dl_rules::into_nominal(&ix, d).is_some());
        for conditional in [false, true] {
            let dl = dl_rules::DlRun::default();
            // The clause fits, but the first segment of the literal interner does not.
            let b = Bounds {
                dl: Some(&dl),
                max_memory: Some(4096),
                ..bounds(false)
            };
            let ctx = (0..it.len()).map(|_| OnceLock::new()).collect();
            let run = run(&ix, &ctx, &b);
            let mut out = Out {
                run: &run,
                me,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            let mut st = State::default();
            if conditional {
                let clause = Clause::new(vec![], vec![Lit::x(me), Lit::x(d)]);
                dl_rules::ds(&mut st).store.add(clause).unwrap();
                assert_eq!(dl_rules::flush(&ix, me, &mut st, &mut out, 1), 1);
            } else {
                dl_rules::sub(&ix, me, &mut st, d, &mut out);
            }
            assert!(st.interrupted, "conditional={conditional}");
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!((dl.lits.len(), dl.lits.bytes()), (0, 0));
        }
    }

    /// Row 1231's repair after a stop of the run: an activation of the root that holds
    /// 4,096 notices of M-send, each of whose markers goes to 65 reached contexts, ends
    /// its sends within the first notice's polls whatever stopped the run, since the
    /// repair's handlers take no notice once it stopped.
    #[test]
    fn the_marker_repair_sends_nothing_once_the_run_stopped() {
        use crate::classify::dl_clause::{Made, RTerm, XLit};
        use crate::classify::dl_norm::DlAx;
        use crate::classify::dl_rules::{DlRun, MREPAIR_CF, MREPAIR_ON};
        use crate::model::NamedIndividual;
        for mode in [MREPAIR_ON, MREPAIR_ON | MREPAIR_CF] {
            for reason in [STOP_CANCEL, STOP_TIMEOUT, STOP_WORK, STOP_MEMORY] {
                let mut it = Interner::new();
                let root = it.class(&Class::new("urn:t:root"));
                let holder = it.class(&Class::new("urn:t:holder"));
                let nominal = it.nominal(&NamedIndividual::new("urn:t:u"));
                let dest: Vec<_> = (0..65)
                    .map(|i| it.class(&Class::new(format!("urn:t:dst{i}"))))
                    .collect();
                let atoms: Vec<_> = (0..4096)
                    .map(|i| it.class(&Class::new(format!("urn:t:A{i}"))))
                    .collect();
                let ax = Axioms {
                    dl: Some(Box::new(DlAx {
                        root: Some(root),
                        ..Default::default()
                    })),
                    ..Default::default()
                };
                let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
                let dx = ix.dl.as_deref().unwrap();
                let cu = dx.consts.iter().find(|(_, n)| *n == nominal).unwrap().0;
                let mut dl = DlRun::new(false, Default::default());
                dl.mrepair = mode;
                struct Prep<'a>(&'a DlRun);
                impl Sink for Prep<'_> {
                    fn send(&mut self, _: Ex, _: Concl) {}
                    fn me(&mut self, _: Concl) {}
                    fn dl(&self) -> &DlRun {
                        self.0
                    }
                }
                let ctx: Contexts = (0..it.len()).map(|_| OnceLock::new()).collect();
                let context = ctx[root as usize].get_or_init(Box::default);
                context.st.lock().init = true;
                {
                    let mut prep = Prep(&dl);
                    let mut st = context.st.lock();
                    for &d in &dest {
                        dl_root::redge(&mut st, d, cu, &mut prep);
                        dl_root::rreach(&ix, root, &mut st, d, &mut prep);
                    }
                }
                let msgs: Vec<Concl> = atoms
                    .iter()
                    .map(|&a| {
                        let Made::Lit(l) =
                            dl.lits.lit(XLit::Atom(a, RTerm::C(cu)), |r| dx.inv(&ix, r))
                        else {
                            panic!()
                        };
                        Concl::RMark(holder, l.xid())
                    })
                    .collect();
                context.todo.lock().extend(msgs);
                let cancel = || true;
                let mut b = bounds(false);
                b.dl = Some(&dl);
                match reason {
                    STOP_TIMEOUT => b.deadline = Some(Instant::now()),
                    STOP_WORK => dl.set_work_limit(1),
                    STOP_MEMORY => b.max_memory = Some(1),
                    _ => b.cancelled = Some(&cancel),
                }
                let mut r = run(&ix, &ctx, &b);
                r.disj = true;
                r.horn = false;
                r.set_queued(4096);
                let mut tally = Tally::default();
                r.process::<Disj>(
                    root,
                    &mut VecDeque::new(),
                    &mut tally,
                    &mut Vec::new(),
                    &mut Outbox::default(),
                    &mut Marks::default(),
                );
                let notices = dl.mcount[0].load(Ordering::Relaxed);
                let sends = dl.mcount[1].load(Ordering::Relaxed);
                assert!(r.stopped(), "mode {mode} reason {reason}");
                assert_eq!(r.stop.load(Ordering::Relaxed), reason, "mode {mode}");
                assert!(
                    notices <= 2 && sends <= 2 * 64,
                    "mode {mode} reason {reason}: {notices} notices, {sends} sends"
                );
            }
        }
    }

    #[test]
    fn skewed_shared_delivery_filters_only_the_held_destination_and_preserves_charges() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let hot = ctx[f.root as usize].get_or_init(Box::default);
        hot.st.lock().init = true;
        hot.st.lock().subs.insert(f.targets[1]);
        let cold = ctx[f.targets[0] as usize].get_or_init(Box::default);
        cold.st.lock().init = true;
        let b = Bounds {
            threads: 4,
            max_memory: Some(1 << 24),
            ..bounds(false)
        };
        let run = run(&f.ix, &ctx, &b);
        let mut out = Outbox::default();
        let (start, end) = out.shared(&vec![Concl::Sub(f.targets[1]); HOT_DESTINATION]);
        out.to(f.root, start, end);
        out.to(f.targets[0], start, end);
        out.push(f.root, Concl::Sub(f.targets[0]));
        let before = out.total;
        run.set_queued(before as isize);
        assert!(!run.congested());
        run.deliver(&mut out, &mut VecDeque::new());
        let after = run.queued.load(Ordering::Relaxed) as usize;
        assert_eq!(hot.todo.lock().as_slice(), &[Concl::Sub(f.targets[0])]);
        assert_eq!(cold.todo.lock().len(), HOT_DESTINATION);
        assert_eq!(after, HOT_DESTINATION + 1);
        assert_eq!(run.admission.lock().queued, after as isize);
        eprintln!(
            "skewed shared queue {} -> {} bytes, skipped {} duplicate applications",
            before * size_of::<Concl>(),
            after * size_of::<Concl>(),
            before - after
        );
    }

    #[test]
    fn skewed_delivery_observes_cancellation_before_filtering_the_first_hot_batch() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let polls = AtomicUsize::new(0);
        let cancel = || {
            polls.fetch_add(1, Ordering::Relaxed);
            true
        };
        let b = Bounds {
            cancelled: Some(&cancel),
            ..bounds(true)
        };
        let run = run(&f.ix, &ctx, &b);
        let mut out = Outbox::default();
        let (start, end) = out.shared(&vec![Concl::Sub(f.targets[1]); HOT_DESTINATION]);
        out.to(f.root, start, end);
        run.set_queued(out.total as isize);
        let now = Instant::now();
        run.deliver(&mut out, &mut VecDeque::new());
        eprintln!(
            "cancel and transfer {} queued rows: {:?}",
            HOT_DESTINATION,
            now.elapsed()
        );
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_CANCEL);
        assert_eq!(polls.load(Ordering::Relaxed), 1);
        assert_eq!(run.queued.load(Ordering::Relaxed), HOT_DESTINATION as isize);
        assert_eq!(run.get(f.root).todo.lock().len(), HOT_DESTINATION);
    }

    /// A congested delivery drops every kind of conclusion the context holds, the forward
    /// links and loops of chains included, and keeps the ones it does not (roadmap item
    /// 818).
    #[test]
    fn a_congested_delivery_drops_the_forward_links_and_loops_a_context_holds() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        {
            let mut st = root.st.lock();
            st.init = true;
            st.fwd.insert((f.r, f.targets[0]));
            st.loops.push(f.r);
            st.back_by(f.s).insert(f.targets[1]);
        }
        let bounds = Bounds {
            threads: 1,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        let run = run(&f.ix, &ctx, &bounds);
        let msgs = [
            Concl::Fwd(f.r, f.targets[0]),
            Concl::Loop(f.r),
            Concl::Back(f.targets[1], f.s),
            Concl::Fwd(f.r, f.targets[1]),
            Concl::Loop(f.s),
            Concl::Back(f.targets[0], f.s),
        ];
        // two runs to the one destination, as an outbox groups them
        let runs = [
            Dest {
                to: f.root,
                start: 0,
                end: 4,
            },
            Dest {
                to: f.root,
                start: 4,
                end: 6,
            },
        ];
        run.set_queued(msgs.len() as isize);
        assert!(run.deliver_new(root, &runs, &msgs));
        assert_eq!(
            *root.todo.lock(),
            vec![
                Concl::Fwd(f.r, f.targets[1]),
                Concl::Loop(f.s),
                Concl::Back(f.targets[0], f.s)
            ]
        );
        assert_eq!(run.queued.load(Ordering::Relaxed), 3);
    }

    /// Data that the rules keep waits in the activation until it passes a batch or the
    /// activation ends, a release nets against what waits first, and the run's count ends
    /// at what was kept and not released.
    #[test]
    fn kept_data_waits_for_a_batch_and_a_release_nets_against_it() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let bounds = Bounds {
            threads: 2,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        let run = run(&f.ix, &ctx, &bounds);
        let mut marks = Marks::default();
        let (mut local, mut woke, mut outbox) = (Vec::new(), VecDeque::new(), Outbox::default());
        let held = |run: &Run| run.memory.load(Ordering::Relaxed);
        {
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.keep_data(100);
            assert_eq!(held(out.run), 0);
            out.release_data(60);
            assert_eq!(held(out.run), 0);
            out.keep_data(KEEP_BATCH);
            assert_eq!(held(out.run), KEEP_BATCH + 40);
            out.keep_data(8);
            out.release_data(KEEP_BATCH);
            assert_eq!(held(out.run), 48);
            out.keep_data(24);
        }
        assert_eq!(held(&run), 72);
    }

    #[test]
    fn data_reservation_try_debit_concurrent_overflow_is_atomic() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let base = 4096usize;
        let bounds = Bounds {
            threads: 2,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: base,
            base_queued: 0,
            peak_memory: base,
            paid_memory: base,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        let run = run(&f.ix, &ctx, &bounds);
        // Individually representable (< isize::MAX), but base + 2 * bytes overflows usize.
        let bytes = isize::MAX as usize - 1024;
        assert!(base.checked_add(bytes).is_some());
        assert!(
            base.checked_add(bytes)
                .unwrap()
                .checked_add(bytes)
                .is_none()
        );
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let results: Vec<Option<usize>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let run = &run;
                    let barrier = std::sync::Arc::clone(&barrier);
                    s.spawn(move || {
                        BEFORE_DEBIT.with(|slot| *slot.borrow_mut() = Some(barrier));
                        let res = run.try_debit(bytes);
                        BEFORE_DEBIT.with(|slot| *slot.borrow_mut() = None);
                        // Leave the successful debit active until both attempts finish.
                        res
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(
            results.iter().filter(|r| r.is_some()).count(),
            1,
            "exactly one concurrent try_debit must succeed: {results:?}"
        );
        assert_eq!(
            results.iter().filter(|r| r.is_none()).count(),
            1,
            "the overflowing concurrent try_debit must return None: {results:?}"
        );
        assert_eq!(
            results.iter().flatten().copied().collect::<Vec<_>>(),
            vec![base + bytes]
        );
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_NONE);
        assert_eq!(run.memory.load(Ordering::Relaxed), base + bytes);
        run.credit(bytes);
        assert_eq!(run.memory.load(Ordering::Relaxed), base);
    }

    fn reserve_for_test(run: &Run<'_>, root: Ex, bytes: usize, memory_only: bool) -> bool {
        let mut out = Out {
            run,
            me: root,
            local: &mut Vec::new(),
            woke: &mut VecDeque::new(),
            outbox: &mut Outbox::default(),
            marks: &mut Marks::default(),
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        out.kept = 13;
        let ok = if memory_only {
            out.admit_data(bytes)
        } else {
            out.reserve_data(bytes)
        };
        assert_eq!(out.kept, 13);
        // The driver releases granted debits only after it has inspected both results.
        out.kept = 0;
        ok
    }

    #[test]
    fn data_reservation_panic_does_not_charge_pending_kept_again() {
        reservation_panic_does_not_charge_pending_kept_again(false);
    }

    #[test]
    fn data_reservation_checker_panic_does_not_charge_pending_kept_again() {
        reservation_panic_does_not_charge_pending_kept_again(true);
    }

    fn reservation_panic_does_not_charge_pending_kept_again(memory_only: bool) {
        use super::super::admission_test::{ChargePanic, FirstCharge, Point, WAIT, set_hook};
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let gate = FirstCharge::new();
        let charge = gate.charge(true);
        let bounds = Bounds {
            charge: Some(&charge),
            base_memory: 4096,
            peak_memory: 4096,
            paid_memory: 4096,
            ..bounds(false)
        };
        let run = run(&f.ix, &ctx, &bounds);
        run.set_queued(0);
        let root = f.root;
        let trace = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (requested, caught) = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                let events = trace.clone();
                set_hook(move |point| {
                    if matches!(point, Point::BeforeDebit | Point::BeforePanicWake) {
                        events.lock().push(point);
                    }
                });
                catch_unwind(AssertUnwindSafe(|| {
                    let _worker = HaltOnPanic::new(&run);
                    let mut out = Out {
                        run: &run,
                        me: root,
                        local: &mut Vec::new(),
                        woke: &mut VecDeque::new(),
                        outbox: &mut Outbox::default(),
                        marks: &mut Marks::default(),
                        pending: false,
                        sent: 0,
                        work: 0,
                        kept: 0,
                        wake_split: false,
                        already_panicking: std::thread::panicking(),
                        meter: Default::default(),
                    };
                    out.keep_data(13);
                    if memory_only {
                        out.admit_data(64)
                    } else {
                        out.reserve_data(64)
                    }
                }))
            });
            let requested = gate.entered.recv_timeout(WAIT);
            // Drive `credit` from a separate worker so it contends on the serialized
            // admission lock while `a` is paused inside `charge`, then release `a`.
            let (contended_tx, contended_rx) = std::sync::mpsc::channel();
            let b = scope.spawn(|| {
                set_hook(move |point| {
                    if point == Point::Contended {
                        let _ = contended_tx.send(());
                    }
                });
                run.credit(32);
            });
            contended_rx.recv_timeout(WAIT).unwrap();
            let _ = gate.release.send(());
            let res = a.join().unwrap();
            b.join().unwrap();
            (requested, res)
        });
        assert_eq!(requested.unwrap(), 64);
        let panic = caught.unwrap_err();
        assert_eq!(panic.downcast_ref::<ChargePanic>(), Some(&ChargePanic));
        assert_eq!(
            *trace.lock(),
            [
                Point::BeforeDebit,
                Point::BeforePanicWake,
                Point::BeforeDebit
            ]
        );
        assert_eq!(*gate.requests.lock(), [64]);
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_CANCEL);
        assert_eq!(run.memory.load(Ordering::Relaxed), 4077);
        assert_eq!(run.paid_memory(), 4096);
        assert_eq!(run.peak.load(Ordering::Relaxed), 4160);
    }

    #[test]
    fn data_reservation_panic_releases_debit_after_successful_payment() {
        use super::super::admission_test::ChargePanic;
        use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let requests = Mutex::new(Vec::new());
        let charge = |n| {
            requests.lock().push(n);
            true
        };
        let bounds = Bounds {
            charge: Some(&charge),
            cancelled: Some(&|| panic_any(ChargePanic)),
            base_memory: 4096,
            peak_memory: 4096,
            paid_memory: 4096,
            ..bounds(false)
        };
        let run = run(&f.ix, &ctx, &bounds);
        run.set_queued(0);
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let _worker = HaltOnPanic::new(&run);
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.reserve_data(64)
        }));
        assert_eq!(
            caught.unwrap_err().downcast_ref::<ChargePanic>(),
            Some(&ChargePanic)
        );
        assert_eq!(*requests.lock(), [64]);
        assert_eq!(run.paid_memory(), 4160);
        assert_eq!(run.memory.load(Ordering::Relaxed), 4096);
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_CANCEL);
    }

    #[test]
    fn pooled_charge_panic_stops_a_contender_before_waking_idle_workers() {
        use super::super::admission_test::{ChargePanic, FirstCharge, Point, WAIT, set_hook};
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::sync::mpsc;

        for prior_stop in [false, true] {
            let f = fixture();
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let first = FirstCharge::new();
            let charge = first.charge(true);
            let bounds = Bounds {
                charge: Some(&charge),
                base_memory: 4096,
                peak_memory: 4096,
                paid_memory: 4096,
                ..bounds(false)
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            run.pending.store(2, Ordering::Relaxed);
            std::thread::scope(|scope| {
                let r = &run;
                let (waiting, idle) = mpsc::channel();
                let (exited, left) = mpsc::channel();
                let waiter = scope.spawn(move || {
                    set_hook(move |point| {
                        if point == Point::Idle {
                            let _ = waiting.send(());
                        }
                    });
                    r.worker::<Plain>(None);
                    let _ = exited.send(r.stop.load(Ordering::Relaxed));
                });
                let idle = idle.recv_timeout(WAIT);
                // Taking the mutex after Idle confirms the worker released it in wait.
                // Keep it held until another worker has passed through paid admission.
                let queue = run.queue.lock();
                let (unlocked, unlocked_at) = mpsc::channel();
                let (wake, may_wake) = mpsc::channel();
                let a = scope.spawn(move || {
                    set_hook(move |point| {
                        if point == Point::BeforePanicWake {
                            let _ = unlocked.send(());
                            let _ = may_wake.recv_timeout(WAIT);
                        }
                    });
                    // Catch inside the outer guard so only paid admission can wake
                    // the idle worker when the charge unwinds.
                    let _worker = HaltOnPanic::new(r);
                    catch_unwind(AssertUnwindSafe(|| r.check(0, 64, 0)))
                });
                let requested = first.entered.recv_timeout(WAIT);
                let (blocked, contended) = mpsc::channel();
                let (finished, passed) = mpsc::channel();
                let b = scope.spawn(move || {
                    set_hook(move |point| {
                        if point == Point::Contended {
                            let _ = blocked.send(());
                        }
                    });
                    let ok = r.check(0, 0, 0);
                    let _ = finished.send((ok, r.stop.load(Ordering::Relaxed)));
                });
                let contended = contended.recv_timeout(WAIT);
                if prior_stop {
                    run.publish_stop(STOP_TIMEOUT);
                }
                let _ = first.release.send(());
                let unlocked_at = unlocked_at.recv_timeout(WAIT);
                let passed = passed.recv_timeout(WAIT);
                drop(queue);
                let _ = wake.send(());
                let left = left.recv_timeout(WAIT);
                if left.is_err() {
                    // Release the worker even if a regression removed the wakeup.
                    run.halt(STOP_CANCEL);
                }
                let caught = a.join().unwrap();
                b.join().unwrap();
                waiter.join().unwrap();

                let stop = if prior_stop {
                    STOP_TIMEOUT
                } else {
                    STOP_CANCEL
                };
                idle.unwrap();
                assert_eq!(requested.unwrap(), 64);
                contended.unwrap();
                unlocked_at.unwrap();
                assert_eq!(passed.unwrap(), (false, stop));
                assert_eq!(left.unwrap(), stop);
                assert_eq!(
                    caught.unwrap_err().downcast_ref::<ChargePanic>(),
                    Some(&ChargePanic)
                );
                assert_eq!(*first.requests.lock(), [64]);
                assert_eq!(run.paid_memory(), 4096);
            });
        }
    }

    #[test]
    fn data_reservation_waits_for_pool_admission() {
        data_reservation_race(false, false, false);
    }

    #[test]
    fn data_reservation_cannot_buy_an_unpaid_suffix() {
        data_reservation_race(true, false, false);
    }

    #[test]
    fn data_reservation_checker_waits_for_paid_coverage() {
        for smaller_first in [false, true] {
            for (first, second) in [(true, true), (true, false), (false, true)] {
                data_reservation_race(smaller_first, first, second);
            }
        }
    }

    fn data_reservation_race(
        smaller_first: bool,
        memory_only_first: bool,
        memory_only_second: bool,
    ) {
        use super::super::admission_test::Race;

        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        for accept in [false, true] {
            let race = Race::new(accept);
            let charge = race.charge();
            let bounds = Bounds {
                charge: Some(&charge),
                base_memory: 4096,
                base_queued: 0,
                peak_memory: 4096,
                paid_memory: 4096,
                ..bounds(false)
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            race.run_serial(
                || reserve_for_test(&run, f.root, 64, memory_only_first),
                || reserve_for_test(&run, f.root, 128, memory_only_second),
                smaller_first,
            );
            let want_peak = if accept {
                4288
            } else if smaller_first {
                4160
            } else {
                4224
            };
            assert_eq!(run.peak.load(Ordering::Relaxed), want_peak);
            assert_eq!(run.paid_memory(), if accept { 4288 } else { 4096 });
            assert_eq!(
                run.stop.load(Ordering::Relaxed),
                if accept { STOP_NONE } else { STOP_MEMORY }
            );
            if accept {
                assert_eq!(run.memory.load(Ordering::Relaxed), 4288);
                run.credit(192);
                assert!(reserve_for_test(&run, f.root, 192, memory_only_first));
                run.credit(192);
            }
            assert_eq!(run.memory.load(Ordering::Relaxed), 4096);
        }
    }

    #[test]
    fn data_reservation_checker_covers_live_bytes_below_an_attempted_peak() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let q = std::mem::size_of::<Concl>();
        let previously_paid = 4096 + q + 32;
        for accept in [false, true] {
            let requests = Mutex::new(Vec::new());
            let charge = |n| {
                requests.lock().push(n);
                accept
            };
            let bounds = Bounds {
                charge: Some(&charge),
                base_memory: 4096,
                peak_memory: 4288,
                paid_memory: previously_paid,
                ..bounds(false)
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            assert!(run.check(0, 0, 1));
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            assert!(out.admit_data(16));
            out.retain_shared(16);
            out.keep_data(16);
            // Flush the actual kept buffer. The queue, this flush and the
            // shared transfer still coexist when the next checker call arrives.
            let kept = std::mem::take(&mut out.kept);
            out.charge_kept(kept);
            out.keep_data(13);
            assert_eq!(out.admit_data(64), accept);
            assert_eq!(out.kept, 13);
            if accept {
                run.credit(64);
            } else {
                assert!(!out.admit_data(1));
                assert!(!out.admit_data(0));
            }
            assert_eq!(out.kept, 13);
            out.kept = 0;
            assert_eq!(run.memory.load(Ordering::Relaxed), 4096 + 32);
            assert_eq!(run.queued.load(Ordering::Relaxed), 1);
            assert_eq!(*requests.lock(), [64]);
            assert_eq!(
                run.paid_memory(),
                previously_paid + usize::from(accept) * 64
            );
            assert_eq!(run.peak.load(Ordering::Relaxed), 4288);
            assert_eq!(
                run.stop.load(Ordering::Relaxed),
                if accept { STOP_NONE } else { STOP_MEMORY }
            );
        }
    }

    #[test]
    fn data_reservation_checker_distinguishes_polling_from_memory_and_step_bounds() {
        use std::sync::Arc;

        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        for (deadline, why) in [(None, STOP_CANCEL), (Some(Instant::now()), STOP_TIMEOUT)] {
            let polls = AtomicUsize::new(0);
            let cancelled = || {
                polls.fetch_add(1, Ordering::Relaxed);
                true
            };
            let dl = super::dl_rules::DlRun::new(false, Arc::new(AtomicBool::new(false)));
            dl.set_work_limit(1);
            let bounds = Bounds {
                deadline,
                cancelled: Some(&cancelled),
                base_memory: 4096,
                dl: Some(&dl),
                steps: true,
                ..bounds(false)
            };
            let mut run = run(&f.ix, &ctx, &bounds);
            run.steps = bounds.steps;
            run.set_queued(0);
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            assert!(out.admit_data(0));
            assert!(out.admit_data(16));
            out.release_data(16);
            out.keep_data(13);
            out.work = 2;
            assert!(!out.admit_data(16));
            assert!(!out.admit_data(0));
            assert_eq!(out.kept, 13);
            assert_eq!(run.memory.load(Ordering::Relaxed), 4096);
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_NONE);
            assert_eq!(polls.load(Ordering::Relaxed), 0);
            assert!(!out.reserve_data(0));
            assert_eq!(run.stop.load(Ordering::Relaxed), why);
            assert_eq!(
                polls.load(Ordering::Relaxed),
                usize::from(deadline.is_none())
            );
        }
    }

    #[test]
    fn data_reservation_checker_hard_cap_and_overflow_keep_other_debits() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let q = std::mem::size_of::<Concl>();
        let dl = super::dl_rules::DlRun::new(false, std::sync::Arc::new(AtomicBool::new(false)));
        dl.grow(64);
        for (held, queued, bytes, max, dl, observed) in [
            (4096, 0, 64, Some(4159), None, 4160),
            (4096, 0, isize::MAX as usize + 1, None, None, usize::MAX),
            (usize::MAX - q, 1, 1, None, None, usize::MAX),
            (usize::MAX - dl.bytes(), 0, 1, None, Some(&dl), usize::MAX),
        ] {
            let charge = |_| panic!("hard cap and overflow must precede pool charge");
            let bounds = Bounds {
                max_memory: max,
                charge: Some(&charge),
                base_memory: held,
                peak_memory: held,
                paid_memory: held,
                dl,
                ..bounds(false)
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(queued);
            assert!(!reserve_for_test(&run, f.root, bytes, true));
            assert_eq!(run.memory.load(Ordering::Relaxed), held);
            assert_eq!(run.queued.load(Ordering::Relaxed), queued);
            assert_eq!(run.paid_memory(), held);
            assert_eq!(run.peak.load(Ordering::Relaxed), observed);
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
        }
    }

    #[test]
    fn data_reservation_orders_queue_and_data_even_with_no_charge_in_flight() {
        use super::super::admission_test::{Point, WAIT, set_hook};
        use std::sync::mpsc;

        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let q = std::mem::size_of::<Concl>();
        for accept in [false, true] {
            let requests = Mutex::new(Vec::new());
            let charge = |n| {
                requests.lock().push(n);
                accept
            };
            let bounds = Bounds {
                charge: Some(&charge),
                base_memory: 4096,
                base_queued: 0,
                peak_memory: 4096 + q,
                paid_memory: 4096 + q,
                ..bounds(false)
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            let (waiting, paused) = mpsc::channel();
            let (resume, proceed) = mpsc::channel();
            let (paused, queued, reservation) = std::thread::scope(|s| {
                let r = &run;
                let a = s.spawn(move || {
                    set_hook(move |point| {
                        if point == Point::BeforeDebit {
                            waiting.send(()).unwrap();
                            proceed.recv_timeout(WAIT).unwrap();
                        }
                    });
                    reserve_for_test(r, f.root, q, false)
                });
                let paused = paused.recv_timeout(WAIT);
                let queued = run.check(0, 0, 1);
                let _ = resume.send(());
                (paused, queued, a.join())
            });
            paused.unwrap();
            assert!(queued);
            assert_eq!(reservation.unwrap(), accept);
            assert_eq!(*requests.lock(), [q]);
            assert_eq!(run.queued.load(Ordering::Relaxed), 1);
            assert_eq!(run.peak.load(Ordering::Relaxed), 4096 + 2 * q);
            if accept {
                run.credit(q);
            }
            assert_eq!(run.memory.load(Ordering::Relaxed), 4096);
        }
    }

    #[test]
    fn data_reservation_keeps_successful_payment_when_cancellation_wins() {
        reservation_keeps_successful_payment_when_cancellation_wins(false);
    }

    #[test]
    fn data_reservation_checker_keeps_successful_payment_when_cancellation_wins() {
        reservation_keeps_successful_payment_when_cancellation_wins(true);
    }

    fn reservation_keeps_successful_payment_when_cancellation_wins(memory_only: bool) {
        use super::super::admission_test::WAIT;
        use std::sync::mpsc;

        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let (called, request) = mpsc::channel();
        let (allow, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let charge = |n| {
            called.send(n).unwrap();
            blocked.lock().recv_timeout(WAIT).unwrap();
            true
        };
        let bounds = Bounds {
            charge: Some(&charge),
            base_memory: 4096,
            peak_memory: 4096,
            paid_memory: 4096,
            ..bounds(false)
        };
        let run = run(&f.ix, &ctx, &bounds);
        run.set_queued(0);
        let (request, reservation) = std::thread::scope(|s| {
            let a = s.spawn(|| reserve_for_test(&run, f.root, 64, memory_only));
            let request = request.recv_timeout(WAIT);
            run.halt(STOP_CANCEL);
            let _ = allow.send(());
            (request, a.join())
        });
        assert_eq!(request.unwrap(), 64);
        assert!(!reservation.unwrap());
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_CANCEL);
        assert_eq!(run.paid_memory(), 4160);
        assert_eq!(run.memory.load(Ordering::Relaxed), 4096);
    }

    #[test]
    fn an_empty_pooled_round_admits_its_live_base_against_paid_coverage() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let charges = Mutex::new(Vec::new());
        let charge = |n| {
            charges.lock().push(n);
            true
        };
        let bounds = Bounds {
            charge: Some(&charge),
            base_memory: 4160,
            peak_memory: 4288,
            paid_memory: 4096,
            ..bounds(false)
        };
        let (totals, stop) = saturate_counted(&f.ix, &ctx, &[], &[], &[], &bounds);
        assert_eq!(stop, None);
        assert_eq!(*charges.lock(), [64]);
        assert_eq!(totals.peak, 4288);
        assert_eq!(totals.paid, 4160);
    }

    #[test]
    fn data_reservation_concurrent_overflow_stops_and_preserves_accounting() {
        for memory_only in [false, true] {
            concurrent_reservation_overflow(memory_only);
        }
    }

    fn concurrent_reservation_overflow(memory_only: bool) {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let base = 4096usize;
        let bounds = Bounds {
            threads: 2,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: base,
            base_queued: 0,
            peak_memory: base,
            paid_memory: base,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        let run = run(&f.ix, &ctx, &bounds);
        // Individually representable (< isize::MAX), but base + 2 * bytes overflows usize.
        let bytes = isize::MAX as usize - 1024;
        assert!(base.checked_add(bytes).is_some());
        assert!(
            base.checked_add(bytes)
                .unwrap()
                .checked_add(bytes)
                .is_none()
        );
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let results: Vec<bool> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let run = &run;
                    let barrier = std::sync::Arc::clone(&barrier);
                    let root = f.root;
                    s.spawn(move || {
                        BEFORE_DEBIT.with(|slot| *slot.borrow_mut() = Some(barrier));
                        let mut marks = Marks::default();
                        let (mut local, mut woke, mut outbox) =
                            (Vec::new(), VecDeque::new(), Outbox::default());
                        let mut out = Out {
                            run,
                            me: root,
                            local: &mut local,
                            woke: &mut woke,
                            outbox: &mut outbox,
                            marks: &mut marks,
                            pending: false,
                            sent: 0,
                            work: 0,
                            kept: 0,
                            wake_split: false,
                            already_panicking: std::thread::panicking(),
                            meter: Default::default(),
                        };
                        let ok = if memory_only {
                            out.admit_data(bytes)
                        } else {
                            out.reserve_data(bytes)
                        };
                        BEFORE_DEBIT.with(|slot| *slot.borrow_mut() = None);
                        // Leave any granted debit held until both attempts finish.
                        ok
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // Either the atomic winner finishes its check before the overflowing peer halts
        // (1 grant) or observes STOP_MEMORY first and credits its own debit back (0 grants).
        let granted = results.iter().filter(|&&ok| ok).count();
        assert!(
            granted <= 1,
            "at most one concurrent reservation may be granted: {results:?}"
        );
        assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
        assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
        assert_eq!(
            run.memory.load(Ordering::Relaxed),
            base + granted * bytes,
            "debited memory must match the granted reservation count ({granted})"
        );
        if granted == 1 {
            let mut marks = Marks::default();
            let (mut local, mut woke, mut outbox) =
                (Vec::new(), VecDeque::new(), Outbox::default());
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.release_data(bytes);
        }
        assert_eq!(run.memory.load(Ordering::Relaxed), base);
    }

    #[test]
    fn data_reservation_rejected_before_debit_preserves_other_debit_and_kept() {
        // 32 x 32 premises give premise lists and product tables that a return admits
        // past the remaining headroom (`room = dl.bytes() + 4096`), so `base + first +
        // dl.bytes()` fits in `usize` while the return's admission overflows `run.memory`
        // before debit.
        let (ix, dl, mut st, cid, _, _) =
            super::dl_root::tests::multi_list_return(super::dl_rules::MREPAIR_ON, &[32, 32]);
        let ctx: Contexts = (0..16).map(|_| OnceLock::new()).collect();
        let dl_bytes = dl.bytes();
        let room = dl_bytes + 4096;
        assert!(room < 150_000, "unexpected initial dl_bytes={dl_bytes}");
        let base = isize::MAX as usize;
        let first = usize::MAX - base - room;
        assert!(first <= isize::MAX as usize);
        let bounds = Bounds {
            threads: 2,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: base,
            base_queued: 0,
            peak_memory: base,
            paid_memory: base,
            dynamic: None,
            dl: Some(&dl),
            partial: false,
            steps: false,
        };
        let run = run(&ix, &ctx, &bounds);
        run.set_queued(0);
        let mut m1 = Marks::default();
        let (mut l1, mut w1, mut o1) = (Vec::new(), VecDeque::new(), Outbox::default());
        let mut out1 = Out {
            run: &run,
            me: TOP,
            local: &mut l1,
            woke: &mut w1,
            outbox: &mut o1,
            marks: &mut m1,
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        assert!(out1.reserve_data(first));
        assert_eq!(run.memory.load(Ordering::Relaxed), base + first);

        let before_st = st.bytes() + dl.mtab_bytes();
        let retained;
        {
            let mut m2 = Marks::default();
            let (mut l2, mut w2, mut o2) = (Vec::new(), VecDeque::new(), Outbox::default());
            let mut out2 = Out {
                run: &run,
                me: TOP,
                local: &mut l2,
                woke: &mut w2,
                outbox: &mut o2,
                marks: &mut m2,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out2.keep_data(500);
            assert_eq!(out2.kept, 500);
            // rret commits its small retained seen/MRep/rets growth into `run.memory`
            // (single ledger), admits the buffer of its lists' sizes, and then admits its
            // premise lists and its product's tables, which pass the remaining headroom
            // (`room`), so that admission overflows `run.memory` before debit; its cleanup
            // must leave out1's debit and the committed retained growth untouched. The
            // release of the sizes' buffer nets against out2's kept bytes first, as every
            // release of an activation does, so those bytes move from kept to the run's
            // count and their sum is unchanged.
            let sizes = dl.table.get(cid).body().len() * std::mem::size_of::<usize>();
            assert!(super::dl_root::rret(&ix, &mut st, cid, &mut out2));
            retained = st.bytes() + dl.mtab_bytes() - before_st;
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
            assert_eq!(
                dl.bytes(),
                dl_bytes,
                "single-ledger commit_dl must keep retained growth in run.memory, not dl.stores"
            );
            assert_eq!(
                run.memory.load(Ordering::Relaxed),
                base + first + retained + sizes,
                "overflow refusal in rret must not subtract from worker 1's debit"
            );
            assert_eq!(
                out2.kept,
                500 - sizes,
                "overflow refusal in rret must not lose worker 2's pending kept bytes"
            );
            // Also verify direct unrepresentable request leaves both untouched.
            assert!(!out2.reserve_data(isize::MAX as usize + 1));
            assert_eq!(
                run.memory.load(Ordering::Relaxed),
                base + first + retained + sizes
            );
            assert_eq!(out2.kept, 500 - sizes);
        }
        // Dropping out2 flushes its 500 kept bytes cleanly onto base + first + retained.
        assert_eq!(
            run.memory.load(Ordering::Relaxed),
            base + first + retained + 500
        );
        out1.release_data(first);
        assert_eq!(run.memory.load(Ordering::Relaxed), base + retained + 500);
    }

    #[test]
    fn data_reservation_used_sum_and_flush_overflow_stop_cleanly() {
        let f = fixture();
        // Case 1: held fits in usize, held + queue_bytes overflows usize.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let base = usize::MAX - 1024;
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: None,
                base_memory: base,
                base_queued: 0,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(200);
            let mut marks = Marks::default();
            let (mut local, mut woke, mut outbox) =
                (Vec::new(), VecDeque::new(), Outbox::default());
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.keep_data(120);
            assert!(!out.reserve_data(512));
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
            assert_eq!(
                run.memory.load(Ordering::Relaxed),
                base,
                "debit must be rolled back when used overflows"
            );
            assert_eq!(out.kept, 120);
            out.kept = 0;
        }
        // Case 2: held fits in usize, held + dl.bytes() overflows usize.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let dl = super::dl_rules::DlRun::default();
            dl.grow(4096);
            let base = usize::MAX - 1024;
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: None,
                base_memory: base,
                base_queued: 0,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: Some(&dl),
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            let mut marks = Marks::default();
            let (mut local, mut woke, mut outbox) =
                (Vec::new(), VecDeque::new(), Outbox::default());
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            assert!(!out.reserve_data(512));
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
            assert_eq!(run.memory.load(Ordering::Relaxed), base);
        }
        // Case 3: ordinary Run::flush (Run::check) overflowing memory stops cleanly.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let base = usize::MAX - 4;
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: None,
                base_memory: base,
                base_queued: 0,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            let mut tally = Tally {
                applied: 1,
                stored: 1,
                ..Tally::default()
            };
            assert!(!run.flush(&mut tally));
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
            assert_eq!(run.memory.load(Ordering::Relaxed), base);
        }
    }

    #[test]
    fn data_reservation_finite_refusal_reports_peak_charges_pool_and_rolls_back() {
        let f = fixture();
        let base = 4096usize;
        // Budget refusal: reports attempted peak, halts, rolls back debit, preserves kept.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: Some(base + 1000),
                cancelled: None,
                charge: None,
                base_memory: base,
                base_queued: 0,
                peak_memory: base,
                paid_memory: base,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            let mut marks = Marks::default();
            let (mut local, mut woke, mut outbox) =
                (Vec::new(), VecDeque::new(), Outbox::default());
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.keep_data(200);
            assert!(!out.reserve_data(5000));
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), base + 5000);
            assert_eq!(run.memory.load(Ordering::Relaxed), base);
            assert_eq!(out.kept, 200);
            // Already-stopped reservation also rolls back without consuming kept.
            assert!(!out.reserve_data(300));
            assert_eq!(run.memory.load(Ordering::Relaxed), base);
            assert_eq!(out.kept, 200);
        }
        // Pool refusal: bills high water, halts, rolls back debit, preserves kept.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let billed = AtomicUsize::new(0);
            let charge = |grown| {
                billed.fetch_add(grown, Ordering::Relaxed);
                false
            };
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: Some(&charge),
                base_memory: base,
                base_queued: 0,
                peak_memory: base,
                paid_memory: base,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            let mut marks = Marks::default();
            let (mut local, mut woke, mut outbox) =
                (Vec::new(), VecDeque::new(), Outbox::default());
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.keep_data(200);
            assert!(!out.reserve_data(5000));
            assert_eq!(billed.load(Ordering::Relaxed), 5000);
            assert_eq!(run.peak.load(Ordering::Relaxed), base + 5000);
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.memory.load(Ordering::Relaxed), base);
            assert_eq!(out.kept, 200);
        }
        // Granted reservation bills pool high water, and valid release nets against kept.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let billed = AtomicUsize::new(0);
            let charge = |grown| {
                billed.fetch_add(grown, Ordering::Relaxed);
                true
            };
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: Some(base + 10_000),
                cancelled: None,
                charge: Some(&charge),
                base_memory: base,
                base_queued: 0,
                peak_memory: base,
                paid_memory: base,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            run.set_queued(0);
            let mut marks = Marks::default();
            let (mut local, mut woke, mut outbox) =
                (Vec::new(), VecDeque::new(), Outbox::default());
            {
                let mut out = Out {
                    run: &run,
                    me: f.root,
                    local: &mut local,
                    woke: &mut woke,
                    outbox: &mut outbox,
                    marks: &mut marks,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: std::thread::panicking(),
                    meter: Default::default(),
                };
                out.keep_data(200);
                assert!(out.reserve_data(5000));
                assert_eq!(billed.load(Ordering::Relaxed), 5000);
                assert_eq!(run.memory.load(Ordering::Relaxed), base + 5000);
                out.release_data(5000);
                assert_eq!(out.kept, 0);
                assert_eq!(run.memory.load(Ordering::Relaxed), base + 200);
            }
            assert_eq!(run.memory.load(Ordering::Relaxed), base + 200);
        }
    }

    /// A flush of a context's link products pairs what is new since the marks with
    /// everything and what is old only with what is new, each pair once, and sends the
    /// messages in one run per source or target (roadmap item 818).
    #[test]
    fn a_flush_of_the_link_products_pairs_new_with_all_and_old_with_new_in_runs() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let [e_old, e_new, f_old, f_new, x_old, x_new] = [1, 2, 3, 4, 5, 6].map(|i| f.targets[i]);
        let mut st = State {
            init: true,
            ..Default::default()
        };
        st.back_by(f.s).insert(e_old);
        st.fwd.insert((f.r, f_old));
        st.props.push((f.s, x_old));
        // the marks stand where an activation set them, before the new entries
        let mut marks = Marks::default();
        marks.set(&st);
        st.back_by(f.s).insert(e_new);
        st.fwd.insert((f.r, f_new));
        st.props.push((f.s, x_new));
        let bounds = Bounds {
            threads: 2,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        let run = run(&f.ix, &ctx, &bounds);
        run.batch.store(true, Ordering::Relaxed);
        let (mut local, mut woke, mut outbox) = (Vec::new(), VecDeque::new(), Outbox::default());
        let mut out = Out {
            run: &run,
            me: f.root,
            local: &mut local,
            woke: &mut woke,
            outbox: &mut outbox,
            marks: &mut marks,
            pending: true,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        let mut tally = Tally::default();
        assert!(run.flush_links(&st, &mut out, &mut tally));
        assert_eq!(out.sent, 6);
        drop(out);
        let sent: Vec<(Ex, Vec<Concl>)> = outbox
            .runs
            .iter()
            .map(|d| (d.to, outbox.msgs[d.start as usize..d.end as usize].to_vec()))
            .collect();
        assert_eq!(
            sent,
            vec![
                // a new source takes every propagation, an old one the new propagation; the
                // chain s∘r ⊑ t keeps no forward link by t
                (e_new, vec![Concl::Sub(x_old), Concl::Sub(x_new)]),
                (e_old, vec![Concl::Sub(x_new)]),
                // a new target takes a backward link from every source, an old one from
                // the new source
                (
                    f_new,
                    vec![Concl::Back(e_old, f.t), Concl::Back(e_new, f.t)]
                ),
                (f_old, vec![Concl::Back(e_new, f.t)]),
            ]
        );
        assert_eq!(
            (marks.fwd, marks.props, marks.back.as_slice()),
            (2, 2, &[2][..])
        );
        // a second flush with nothing new sends nothing
        let mut out = Out {
            run: &run,
            me: f.root,
            local: &mut local,
            woke: &mut woke,
            outbox: &mut outbox,
            marks: &mut marks,
            pending: true,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: std::thread::panicking(),
            meter: Default::default(),
        };
        assert!(run.flush_links(&st, &mut out, &mut tally));
        assert_eq!(out.sent, 0);
    }

    /// A flush writes the products of one group of links into the outbox once, with one
    /// run header per destination, and a source that is the context itself takes them as
    /// its own conclusions. Each destination receives what it did when every message was
    /// written for it, in the same order. Without batching each destination's to-do
    /// list takes the products directly (roadmap item 889).
    #[test]
    fn a_flush_writes_each_run_once_for_all_its_destinations() {
        let f = fixture();
        let [e1, e2, f1, f2, x1, x2] = [1, 2, 3, 4, 5, 6].map(|i| f.targets[i]);
        let mut st = State {
            init: true,
            ..Default::default()
        };
        for e in [e1, f.root, e2] {
            st.back_by(f.s).insert(e);
        }
        st.fwd.insert((f.r, f1));
        st.fwd.insert((f.r, f2));
        st.props.push((f.s, x1));
        st.props.push((f.s, x2));
        let bounds = bounds(false);
        let products = [Concl::Sub(x1), Concl::Sub(x2)];
        let backs = [
            Concl::Back(e1, f.t),
            Concl::Back(f.root, f.t),
            Concl::Back(e2, f.t),
        ];
        for (batch, steps) in [(true, false), (false, false), (true, true)] {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let mut run = run(&f.ix, &ctx, &bounds);
            run.steps = steps;
            run.batch.store(batch, Ordering::Relaxed);
            let (mut local, mut woke, mut outbox, mut marks) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut local,
                woke: &mut woke,
                outbox: &mut outbox,
                marks: &mut marks,
                pending: true,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            assert!(run.flush_links(&st, &mut out, &mut Tally::default()));
            // the messages to other contexts, the context's own aside
            assert_eq!(out.sent, 2 * 2 + 2 * 3);
            drop(out);
            assert_eq!(local, products);
            let want = vec![
                (e1, products.to_vec()),
                (e2, products.to_vec()),
                (f1, backs.to_vec()),
                (f2, backs.to_vec()),
            ];
            if steps {
                // a run in steps keeps a message for each destination, in the order the
                // destinations took them one at a time
                let each: Vec<(Ex, Concl)> = want
                    .iter()
                    .flat_map(|(to, msgs)| msgs.iter().map(move |&c| (*to, c)))
                    .collect();
                assert_eq!(outbox.steps, each);
                assert!(outbox.msgs.is_empty());
            } else if batch {
                // one copy of the products and one of the backward links
                assert_eq!(outbox.msgs.len(), products.len() + backs.len());
                let mut by: Vec<(Ex, Vec<Concl>)> = Vec::new();
                for (to, c) in sent(&outbox) {
                    match by.iter_mut().find(|(t, _)| *t == to) {
                        Some((_, v)) => v.push(c),
                        None => by.push((to, vec![c])),
                    }
                }
                assert_eq!(by, want);
            } else {
                assert!(outbox.is_empty());
                for (to, msgs) in want {
                    assert_eq!(*ctx[to as usize].get().unwrap().todo.lock(), msgs);
                    assert!(woke.contains(&to));
                }
            }
        }
    }

    /// The check of a run against a context's tables keeps exactly the messages that
    /// [`State::holds`] does not answer, whatever the kinds and roles of the run and
    /// whether the context's sets are lists or hash sets (roadmap item 889).
    #[test]
    fn the_check_of_a_run_keeps_what_holds_does_not_answer() {
        let f = fixture();
        let roles = [f.r, f.s, f.t];
        let ids: Vec<Ex> = (0..40).collect();
        let mut st = State {
            init: true,
            ..Default::default()
        };
        // a short list of sources by r, a hash set by s, none by t
        for &e in &ids[..5] {
            st.back_by(f.r).insert(e);
        }
        for &e in ids.iter().step_by(2) {
            st.back_by(f.s).insert(e);
        }
        // a hash set of forward links by r
        for &e in ids.iter().skip(1).step_by(2) {
            st.fwd.insert((f.r, e));
        }
        assert!(st.fwd.set.is_some() && st.back[1].1.set.is_some());
        for &e in &ids[..7] {
            st.subs.insert(e);
        }
        st.loops.push(f.s);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut run = Vec::new();
        for _ in 0..2000 {
            let e = ids[next(ids.len())];
            let r = roles[next(roles.len())];
            // runs of backward links by one role, as the flush sends them, mixed with
            // the other kinds
            let c = match next(8) {
                0..=3 => Concl::Back(e, if next(4) == 0 { r } else { f.s }),
                4 | 5 => Concl::Fwd(r, e),
                6 => Concl::Sub(e),
                _ => Concl::Loop(r),
            };
            run.push(c);
        }
        let want: Vec<Concl> = run.iter().copied().filter(|c| !st.holds(c)).collect();
        assert!(!want.is_empty() && want.len() < run.len());
        let mut got = Vec::new();
        st.add_new(&run, &mut got);
        assert_eq!(got, want);
    }

    /// The messages an outbox holds, by destination, in the order sent.
    fn sent(outbox: &Outbox) -> Vec<(Ex, Concl)> {
        outbox
            .runs
            .iter()
            .flat_map(|d| {
                outbox.msgs[d.start as usize..d.end as usize]
                    .iter()
                    .map(move |&c| (d.to, c))
            })
            .collect()
    }

    fn bounds(partial: bool) -> Bounds<'static> {
        Bounds {
            threads: 2,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: None,
            partial,
            steps: false,
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn r3s_keeps_links_out_of_the_shared_context() {
        // Dynamic interning counts 64 bytes of metadata beside the context.
        assert_eq!(CONTEXT_BYTES, 320);
        assert_eq!(std::mem::size_of::<Ctx>() + 64, CONTEXT_BYTES);
        let f = fixture();
        let ctx = Contexts::new();
        let b = bounds(false);
        let mut r = run(&f.ix, &ctx, &b);
        assert!(r.r3_links.iter().all(|s| s.get().is_none()));
        r.r3s = true;
        assert!(
            r.prepare_link(f.root, |bytes| {
                assert_eq!(bytes, SEG0 * size_of::<AtomicU64>());
                false
            })
            .is_none()
        );
        assert!(r.r3_links[0].get().unwrap().is_empty());
        assert_eq!(r.held_head.load(Ordering::SeqCst), END);
    }

    #[test]
    fn worker_filler_table_respects_headroom_and_releases_its_grant() {
        let f = fixture();
        let ctx = Contexts::new();
        let minimum = super::super::horn_rules::FILLER_BYTES + WORKER_CREDIT_HEADROOM;
        let queued = (64 << 20) / size_of::<Concl>() + 1;
        for (headroom, waiting, admitted) in [
            (minimum, 1, false),
            (minimum + size_of::<Concl>(), 1, true),
            (64 << 20, queued, false),
            (minimum + queued * size_of::<Concl>(), queued, true),
        ] {
            let b = Bounds {
                base_memory: 1024,
                max_memory: Some(1024 + headroom),
                ..bounds(false)
            };
            let run = &run(&f.ix, &ctx, &b);
            run.admission.lock().queued = waiting as isize;
            run.queued.store(waiting as isize, Ordering::Relaxed);
            let root = f.root;
            let mut outbox = Outbox {
                cache_fillers: true,
                ..Outbox::default()
            };
            let retirement = OutboxRetirement {
                run,
                outbox: &mut outbox,
                tally: &mut Tally::default(),
                marks: &mut Marks::default(),
            };
            let mut out = Out {
                run,
                me: root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut *retirement.outbox,
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            for slot in [0, 1] {
                assert_eq!(out.filler_entry(slot).is_some(), admitted);
                let bytes = usize::from(admitted) * super::super::horn_rules::FILLER_BYTES;
                assert_eq!(run.memory.load(Ordering::Relaxed), 1024 + bytes);
            }
            drop(out);
            drop(retirement);
            assert_eq!(run.memory.load(Ordering::Relaxed), 1024);
            assert!(!run.stopped());
        }
    }

    // Use the same guard as the worker loop, including its unwind path.
    fn with_worker_credit<T>(r: &Run<'_>, f: impl FnOnce(&mut Out<'_, '_>) -> T) -> T {
        let mut outbox = Outbox {
            use_credit_slab: r.credit_slab != 0,
            ..Default::default()
        };
        let retirement = OutboxRetirement {
            run: r,
            outbox: &mut outbox,
            tally: &mut Tally::default(),
            marks: &mut Marks::default(),
        };
        let mut out = Out {
            run: r,
            me: TOP,
            local: &mut Vec::new(),
            woke: &mut VecDeque::new(),
            outbox: &mut *retirement.outbox,
            marks: &mut *retirement.marks,
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: false,
            meter: Default::default(),
        };
        f(&mut out)
    }

    #[test]
    fn worker_credit_exact_limit_and_retirement() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let f = fixture();
        let ctx = Contexts::new();
        const LIMIT: usize = 64 << 20;
        for mode in 0..5 {
            let cancelled = AtomicBool::new(false);
            let cancel = || cancelled.load(Ordering::Relaxed);
            let b = Bounds {
                threads: 8,
                base_memory: BASE,
                max_memory: Some(LIMIT),
                cancelled: Some(&cancel),
                ..bounds(false)
            };
            let mut r = run(&f.ix, &ctx, &b);
            r.credit_slab = WORKER_CREDIT_SLAB;
            let left = LIMIT - BASE - QUEUE_BYTES;
            let result = catch_unwind(AssertUnwindSafe(|| {
                with_worker_credit(&r, |out| {
                    assert!(out.reserve_data(1));
                    assert_eq!(out.outbox.local_credit, WORKER_CREDIT_SLAB - 1);
                    let held = r.memory.load(Ordering::Relaxed);
                    for _ in 0..1024 {
                        assert!(out.reserve_data(31));
                        out.release_data(31);
                    }
                    assert_eq!(r.memory.load(Ordering::Relaxed), held);
                    match mode {
                        0 => (),
                        1 => assert!(out.reserve_data(left - 1)),
                        2 => assert!(!out.reserve_data(left)),
                        3 => {
                            cancelled.store(true, Ordering::Relaxed);
                            assert!(!out.reserve_data(1));
                        }
                        _ => panic!("worker unwind"),
                    }
                })
            }));
            assert_eq!(result.is_err(), mode == 4);
            assert_eq!(
                r.stop.load(Ordering::Relaxed),
                match mode {
                    2 => STOP_MEMORY,
                    3 | 4 => STOP_CANCEL,
                    _ => STOP_NONE,
                }
            );
            let ledger = r.admission.lock();
            assert_eq!(ledger.committed, BASE + if mode == 1 { left } else { 1 });
            assert_eq!(ledger.committed, r.memory.load(Ordering::Relaxed));
            assert!(ledger.committed_peak <= LIMIT);
        }
    }

    #[test]
    fn worker_credit_rechecks_dynamic_growth_and_pool_refusal() {
        let f = fixture();
        let ctx = Contexts::new();
        let dynamic = Dynamic::with_profiles(f.size as Ex);
        let initial = dynamic.unadmitted_bytes();
        let b = Bounds {
            dynamic: Some(&dynamic),
            max_memory: Some(initial + QUEUE_BYTES),
            ..bounds(false)
        };
        let mut r = run(&f.ix, &ctx, &b);
        r.dynamic = Some(&dynamic);
        r.initial_dynamic = initial;
        r.credit_slab = WORKER_CREDIT_SLAB;
        with_worker_credit(&r, |out| {
            assert!(out.go_on());
            dynamic.unadmitted_bytes.fetch_add(1, Ordering::Relaxed);
            assert!(!out.go_on());
        });
        assert_eq!(r.stop.load(Ordering::Relaxed), STOP_MEMORY);

        let calls = AtomicUsize::new(0);
        let refuse = |_: usize| {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        };
        let b = Bounds {
            charge: Some(&refuse),
            ..bounds(false)
        };
        let r = run(&f.ix, &ctx, &b);
        assert!(r.freeze_proofs().is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(r.stop.load(Ordering::Relaxed), STOP_MEMORY);
        assert_eq!(r.memory.load(Ordering::Relaxed), 0);
        assert_eq!(r.admission.lock().paid, 0);
    }

    #[test]
    fn worker_credit_concurrent_refills_share_one_ceiling() {
        let f = fixture();
        let ctx = Contexts::new();
        let threads = 16;
        let limit = WORKER_CREDIT_MIN_CAP;
        let b = Bounds {
            threads,
            max_memory: Some(limit),
            ..bounds(false)
        };
        let mut r = run(&f.ix, &ctx, &b);
        r.credit_slab = WORKER_CREDIT_SLAB;
        let start = std::sync::Barrier::new(threads);
        let accepted = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    with_worker_credit(&r, |out| {
                        start.wait();
                        while out.reserve_data(1024) {
                            accepted.fetch_add(1024, Ordering::Relaxed);
                            assert!(r.memory.load(Ordering::Relaxed) <= limit - QUEUE_BYTES);
                        }
                    })
                });
            }
        });
        assert_eq!(r.stop.load(Ordering::Relaxed), STOP_MEMORY);
        let ledger = r.admission.lock();
        assert!(ledger.committed_peak <= limit);
        assert_eq!(ledger.committed, accepted.load(Ordering::Relaxed));
        assert_eq!(ledger.committed, r.memory.load(Ordering::Relaxed));
    }

    #[test]
    fn worker_credit_refunds_leave_room_for_peers_at_the_live_limit() {
        let f = fixture();
        let ctx = Contexts::new();
        const LIMIT: usize = 64 << 20;
        const OVERLAP: usize = 32 << 10;
        const REQUEST: usize = 16 << 10;
        for queued in [(9 << 20) / QUEUE_BYTES, 1] {
            // Either the queue or inherited dynamic storage fills the gap
            // between committed bytes and the cap. The fixture starts at one
            // queued message, and both workers keep their leases until drop.
            let dynamic = Dynamic::new(f.size as Ex);
            let inherited = (9 << 20) - queued * QUEUE_BYTES;
            dynamic.unadmitted_bytes.store(inherited, Ordering::Relaxed);
            let b = Bounds {
                base_memory: 55 << 20,
                max_memory: Some(LIMIT),
                dynamic: Some(&dynamic),
                ..bounds(false)
            };
            let mut r = run(&f.ix, &ctx, &b);
            r.dynamic = Some(&dynamic);
            r.credit_slab = WORKER_CREDIT_SLAB;
            r.adjust_queued(queued as isize - 1);
            assert!(r.check_initial_memory());
            with_worker_credit(&r, |owner| {
                owner.refund_local(OVERLAP);
                with_worker_credit(&r, |peer| {
                    assert!(
                        peer.reserve_data(REQUEST),
                        "queued={queued}, inherited={inherited}"
                    );
                });
                assert_eq!(owner.outbox.local_credit, 0);
            });
            assert_eq!(r.stop.load(Ordering::Relaxed), STOP_NONE);
            let ledger = r.admission.lock();
            assert_eq!(ledger.committed, b.base_memory - OVERLAP + REQUEST);
            assert_eq!(ledger.committed_peak, LIMIT);
        }
    }

    #[test]
    fn local_refunds_respect_the_slab_headroom_boundary() {
        let f = fixture();
        let ctx = Contexts::new();
        for (headroom, cached) in [
            (WORKER_CREDIT_HEADROOM - 1, 0),
            (WORKER_CREDIT_HEADROOM, 32),
        ] {
            let b = Bounds {
                base_memory: 1024,
                max_memory: Some(1024 + QUEUE_BYTES + headroom),
                ..bounds(false)
            };
            let run = &run(&f.ix, &ctx, &b);
            let root = f.root;
            let mut out = Out {
                run,
                me: root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            out.outbox.use_credit_slab = true;
            out.refund_local(32);
            assert_eq!(out.outbox.local_credit, cached);
            assert_eq!(run.memory.load(Ordering::Relaxed), 1024 - 32 + cached);
        }
    }

    fn horn_fixture() -> Fixture {
        // The accounting fixture builds an EL index that retains forward
        // links. Supply the Horn tables for tests that seed contexts directly.
        let mut f = fixture();
        f.ix.horn = Some(Box::new(HornIx {
            base: f.size as Ex,
            flags: Vec::new(),
            dominate: true,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        f
    }

    #[test]
    fn shared_coverage_polls_across_duplicate_existentials() {
        check_shared_coverage_poll(16, &[3]);
    }

    #[test]
    fn shared_coverage_polls_across_activations() {
        // Fifteen link visits and one conclusion per activation. Only the
        // second conclusion reaches the 32-step poll.
        check_shared_coverage_poll(15, &[1, 1]);
    }

    fn check_shared_coverage_poll(links_per_scan: usize, batches: &[usize]) {
        let mut f = horn_fixture();
        let hi = f.ix.horn.as_mut().unwrap();
        hi.share_successors = true;
        hi.dominate = false;
        assert!(f.ix.head(f.exist).pos);
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        {
            let mut st = root.st.lock();
            st.init = true;
            st.subs.insert(f.exist);
            let links = &mut st.extra.get_or_insert_with(Box::default).horn.succ;
            for &other in &f.targets[1..=links_per_scan] {
                links.insert((f.r, other));
            }
        }
        let b = Bounds {
            cancelled: Some(&|| true),
            ..bounds(false)
        };
        let mut r = run(&f.ix, &ctx, &b);
        r.r3s = true;
        r.proofs.set(SuccessorProofs::default()).ok().unwrap();
        r.set_queued(batches.iter().sum::<usize>() as isize);
        let mut tally = Tally::default();
        for &n in batches {
            assert!(!r.stopped());
            root.todo
                .lock()
                .extend(std::iter::repeat_n(Concl::Sub(f.exist), n));
            r.process::<Horn>(
                f.root,
                &mut VecDeque::new(),
                &mut tally,
                &mut Vec::new(),
                &mut Outbox::default(),
                &mut Marks::default(),
            );
        }
        assert_eq!(r.stop.load(Ordering::Relaxed), STOP_CANCEL);
        assert_eq!(tally.applied, 2);
    }

    #[test]
    fn r3s_four_worker_stress() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            let f = horn_fixture();
            with_force_helper_work(|| {
                for i in 0..1000 {
                    let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
                    let d = Dynamic::new(f.size as Ex);
                    let b = Bounds {
                        threads: 4,
                        dynamic: Some(&d),
                        ..bounds(false)
                    };
                    // Rootless, as in a seeded second phase. All four sources trigger
                    // the same extension and the new link needs another flush.
                    for &e in &f.targets[2..6] {
                        let c = ctx[e as usize].get_or_init(Box::default);
                        let mut st = c.st.lock();
                        st.init = true;
                        c.started.store(true, Ordering::Release);
                        let h = &mut st.extra.get_or_insert_with(Box::default).horn;
                        h.alls.push((f.r, f.targets[1]));
                        h.all_roles.push(f.r);
                        h.succ.insert((f.r, f.targets[0]));
                        h.dirty = true;
                    }
                    saturate(&f.ix, &ctx, &[], &f.targets[2..6], &[], &b).unwrap();
                    assert_eq!(d.len(), 1, "iteration {i}");
                    assert_eq!(d.core(d.base), &f.targets[..2]);
                    for &e in &f.targets[2..6] {
                        let c = ctx[e as usize].get().unwrap();
                        let st = c.st.lock();
                        assert!(
                            st.extra
                                .as_ref()
                                .unwrap()
                                .horn
                                .succ
                                .contains(&(f.r, d.base))
                        );
                    }
                }
            });
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(60)).unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn r3s_last_publisher_keeps_credit_across_spurious_wake() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let b = bounds(false);
        let mut r = run(&f.ix, &ctx, &b);
        r.r3s = true;
        r.pending.store(4, Ordering::SeqCst);
        let c = r.get(f.root);
        assert!(r.mark(c));
        r.link_hold(f.root, r.prepare_link(f.root, |_| true).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let _halt = HaltOnPanic::new(&r);
            for _ in 0..3 {
                let (r, barrier, tx) = (&r, &barrier, tx.clone());
                scope.spawn(move || {
                    barrier.wait();
                    with_hook(
                        move |point| {
                            if point == Point::Idle {
                                tx.send(()).unwrap();
                            }
                        },
                        || assert!(r.next_settled().is_none()),
                    );
                });
            }
            barrier.wait();
            for _ in 0..3 {
                rx.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            {
                let _q = r.queue.lock();
                assert_eq!(r.pending.load(Ordering::SeqCst), 1);
                assert_eq!(r.held_n.load(Ordering::SeqCst), 0);
                r.ready.notify_all();
            }
            for _ in 0..3 {
                rx.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            r.held_n.fetch_add(1, Ordering::SeqCst);
            c.active.store(false, Ordering::SeqCst);
            let (id, task) = r.next_settled().unwrap();
            assert!(task == Activation::Permit && id == f.root);
            assert!(r.claim_permit(id));
            c.active.store(false, Ordering::SeqCst);
            assert!(r.next_settled().is_none());
        });
        assert_eq!(r.strata.load(Ordering::Relaxed), 1);
        assert_eq!(r.pending.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn r3s_busy_collision_and_partial_stop_retire_both_lists() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let b = bounds(true);
        let mut r = run(&f.ix, &ctx, &b);
        r.r3s = true;
        let retire = FlushRetirement(&r, false);
        for &e in &f.targets[..2] {
            r.get(e);
            r.hold(e, r.prepare_link(e, |_| true).unwrap());
        }
        let (id, task) = r.next_settled().unwrap();
        assert!(task == Activation::Permit);
        let c = r.get(id);
        assert!(r.mark(c));
        assert!(!r.claim_permit(id));
        assert!(c.is_active());
        assert_eq!(r.held_n.load(Ordering::SeqCst), 1);
        c.active.store(false, Ordering::SeqCst);
        r.halt(STOP_WORK);
        drop(retire);
        for &e in &f.targets[..2] {
            let c = r.get(e);
            assert!(c.st.lock().interrupted);
            assert_eq!(r.r3_link(e).load(Ordering::SeqCst), 0);
        }
        assert_eq!(r.stop.load(Ordering::SeqCst), STOP_WORK);
    }

    #[test]
    fn compact_page_checks_full_ids_and_promotes_once() {
        let mut subs = Subs::default();
        for x in 0..SUBS_LIST {
            assert!(subs.insert(x as Ex * 64));
        }
        subs.promote_page();
        for x in SUBS_LIST..PAGE {
            assert!(subs.insert(x as Ex * 64));
            assert!(!subs.insert(x as Ex * 64));
        }
        assert!(!subs.contains(&4096));
        assert_eq!(
            subs.iter().copied().collect::<Vec<_>>(),
            (0..PAGE as Ex).map(|x| x * 64).collect::<Vec<_>>()
        );
        let (growth, overlap) = subs.projected_growth_bytes(1);
        assert_eq!(overlap, PAGE_BYTES);
        assert!(subs.insert(4096));
        assert_eq!(subs.bytes(), PAGE_BYTES + growth);
        assert!(matches!(subs, Subs::Set(_)));
        assert!(subs.contains(&4096));
    }

    #[test]
    fn compact_page_admits_overlap_and_refuses_before_mutation() {
        let f = horn_fixture();
        for refused in [true, false] {
            let mut st = State::default();
            for &x in &f.targets[..SUBS_LIST] {
                st.subs.insert(x);
            }
            let old = st.subs.bytes();
            let b = Bounds {
                base_memory: old,
                max_memory: Some(old + PAGE_BYTES - usize::from(refused)),
                ..bounds(false)
            };
            let ctx = Contexts::new();
            let mut r = run(&f.ix, &ctx, &b);
            r.compact = true;
            r.set_queued(0);
            let mut out = Out {
                run: &r,
                me: f.root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: false,
                meter: Default::default(),
            };
            let (stored, _) = r.apply_shared_sub::<Horn>(f.root, &mut st, TOP, &mut out, &mut 0);
            assert_eq!(stored, !refused);
            assert_eq!(
                matches!(&st.subs, Subs::Compact(Compact::Page(_))),
                !refused
            );
            assert_eq!(
                r.memory.load(Ordering::Relaxed),
                if refused { old } else { PAGE_BYTES }
            );
            assert_eq!(r.peak.load(Ordering::Relaxed), old + PAGE_BYTES);
        }
    }

    fn replay_fixture() -> (Index, Vec<Ex>, Ex) {
        posting_fixture(false)
    }

    fn posting_fixture(tier_d: bool) -> (Index, Vec<Ex>, Ex) {
        let mut it = Interner::new();
        let labels: Vec<_> = (0..512)
            .map(|i| it.class(&Class::new(format!("urn:replay:{i}"))))
            .collect();
        let trigger = it.class(&Class::new("urn:replay:trigger"));
        let mut subs: Vec<_> = labels.windows(2).map(|p| (p[0], p[1])).collect();
        for &partner in &labels {
            subs.push((it.conj(trigger, partner), labels[0]));
        }
        let collision = labels[0] + TEMPLATE_SLOTS as Ex;
        while it.len() <= collision as usize {
            it.class(&Class::new(format!("urn:padding:{}", it.len())));
        }
        subs.push((collision, labels[0]));
        let ax = Axioms {
            subs,
            dl: tier_d.then(Box::default),
            ..Default::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        assert_eq!(ix.conj_of(ix.head(trigger)).len(), labels.len());
        (ix, labels, trigger)
    }

    fn with_replay_out<T>(run: &Run<'_>, f: impl FnOnce(&mut Out<'_, '_>) -> T) -> T {
        let mut agenda = WorkerAgenda {
            run,
            items: Vec::new(),
        };
        f(&mut Out {
            run,
            me: 5000,
            local: &mut agenda.items,
            woke: &mut VecDeque::new(),
            outbox: &mut Outbox::default(),
            marks: &mut Marks::default(),
            pending: false,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: false,
            meter: Default::default(),
        })
    }

    #[test]
    fn stepped_conjunctions_finish_the_frontier_before_comparing_shared_work() {
        let (ix, labels, trigger) = posting_fixture(true);
        let mut expected = None;
        for threads in [1, 4, 8] {
            let dl = dl_rules::DlRun::new(false, Default::default());
            dl.set_work_limit(1);
            let crossed = AtomicBool::new(false);
            // Model a peer crossing the shared bound after this step began.
            let poll = || {
                if !crossed.swap(true, Ordering::Relaxed) {
                    assert!(dl.count(2));
                }
                false
            };
            let b = Bounds {
                threads,
                dl: Some(&dl),
                steps: true,
                cancelled: Some(&poll),
                ..bounds(false)
            };
            let ctx: Contexts = (0..=trigger).map(|_| OnceLock::new()).collect();
            let mut r = run(&ix, &ctx, &b);
            r.steps = true;
            r.disj = true;
            r.horn = false;
            let frontier = &labels[..8];
            for &e in frontier {
                let c = r.get(e);
                let mut state = c.st.lock();
                state.init = true;
                for &a in &labels {
                    state.subs.insert(a);
                }
                c.started.store(true, Ordering::Release);
                c.todo.lock().push(Concl::Sub(trigger));
                assert!(r.mark(c));
                r.queue.lock().push(e);
            }
            r.set_queued(frontier.len() as isize);
            r.steps::<Disj>(threads);
            assert!(crossed.load(Ordering::Relaxed));
            assert_eq!(r.stop.load(Ordering::Relaxed), STOP_WORK);
            for &e in frontier {
                let state = r.get(e).st.lock();
                assert!(!state.interrupted, "interrupted at {threads} threads");
                for &(_, k) in ix.conj_of(ix.head(trigger)) {
                    assert!(
                        state.subs.contains(&k),
                        "missing posting at {threads} threads"
                    );
                }
            }
            let result = (dl.work(), r.applied.load(Ordering::Relaxed));
            assert_eq!(&result, expected.get_or_insert(result));
        }
    }

    #[test]
    fn conjunction_postings_stop_inside_a_single_label() {
        let (ix, labels, trigger) = replay_fixture();
        for timeout in [false, true] {
            let deadline = crate::classify::admission_test::TestDeadline::future();
            let polls = AtomicUsize::new(0);
            let cancel = || {
                polls.fetch_add(1, Ordering::Relaxed);
                if timeout {
                    deadline.expire();
                }
                !timeout
            };
            let b = Bounds {
                cancelled: Some(&cancel),
                deadline: Some(deadline.instant()),
                ..bounds(false)
            };
            let ctx = Contexts::new();
            let r = run(&ix, &ctx, &b);
            let mut state = State::default();
            for &e in &labels {
                state.subs.insert(e);
            }
            with_replay_out(&r, |out| {
                assert!(apply_rules::<_, Plain>(
                    &ix,
                    out.me,
                    &mut state,
                    Concl::Sub(trigger),
                    out
                ));
                assert_eq!(
                    r.stop.load(Ordering::Relaxed),
                    if timeout { STOP_TIMEOUT } else { STOP_CANCEL }
                );
                assert_eq!(polls.load(Ordering::Relaxed), 1);
                assert!((1..=64).contains(&out.local.len()));
            });
        }
    }

    #[test]
    fn s1a_agenda_refuses_growth_before_allocating() {
        use crate::classify::numeric::tests::measure;
        let ix = Index::default();
        let ctx = Contexts::new();
        let b = Bounds {
            max_memory: Some(12 * size_of::<Concl>() - 1),
            ..bounds(false)
        };
        let mut r = run(&ix, &ctx, &b);
        r.set_queued(0);
        r.templates = Some(Templates::default());
        with_replay_out(&r, |out| {
            out.me_subs(&[1, 2, 3, 4]);
            assert_eq!(out.local.len(), 4);
            let (_, sample) = measure(|| out.me(Concl::Sub(5)));
            assert_eq!(sample.alloc_events + sample.realloc_events, 0);
            assert_eq!(r.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(out.local.len(), 4);
            assert_eq!(r.memory.load(Ordering::Relaxed), 4 * size_of::<Concl>());
        });
        assert_eq!(r.memory.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn s1a_chain_and_dense_conjunction_agenda_retire_on_stop() {
        let (ix, labels, trigger) = replay_fixture();
        for cancel in [false, true] {
            let ctx = Contexts::new();
            let interrupt = AtomicBool::new(false);
            let cancelled = || interrupt.load(Ordering::Relaxed);
            let b = Bounds {
                max_memory: Some((3 * labels.len() - usize::from(!cancel)) * size_of::<Concl>()),
                cancelled: Some(&cancelled),
                ..bounds(false)
            };
            let mut r = run(&ix, &ctx, &b);
            r.set_queued(0);
            r.templates = Some(Templates::default());
            // The immutable parent is already paid for. Measure only the worker agenda.
            let mut st = State {
                subs: Subs::Compact(Compact::Layer(Box::new(Layer {
                    parent: Arc::new(TemplatePage {
                        labels: labels.clone(),
                        generation: 0,
                    }),
                    visible: 0,
                    delta: Subs::default(),
                }))),
                ..State::default()
            };
            with_replay_out(&r, |out| {
                for &e in &labels {
                    assert!(apply_rules::<_, Plain>(
                        &ix,
                        out.me,
                        &mut st,
                        Concl::Sub(e),
                        out
                    ));
                }
                assert_eq!(out.local.len(), labels.len() - 1);
                let bytes = size_of::<Concl>() * labels.len();
                assert_eq!(r.memory.load(Ordering::Relaxed), bytes);
                interrupt.store(cancel, Ordering::Relaxed);
                assert!(apply_rules::<_, Plain>(
                    &ix,
                    out.me,
                    &mut st,
                    Concl::Sub(trigger),
                    out
                ));
                assert_eq!(
                    r.stop.load(Ordering::Relaxed),
                    if cancel { STOP_CANCEL } else { STOP_MEMORY }
                );
                assert_eq!(out.local.len(), labels.len());
                assert_eq!(r.memory.load(Ordering::Relaxed), bytes);
            });
            assert_eq!(r.memory.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn s1a_concurrent_publication_collision_and_cancel_match_cold() {
        use std::sync::Barrier;
        thread_local! {
            static POLLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        let (ix, labels, trigger) = replay_fixture();
        let donors = [labels[0], labels[0] + TEMPLATE_SLOTS as Ex];
        let cold = |core: &[Ex]| {
            let mut st = State::default();
            let mut out = Recording::default();
            init_conjunction(&ix, core, &mut st, &[], &mut out);
            while let Some(c) = out.local.pop() {
                apply_rules::<_, Plain>(&ix, 5000, &mut st, c, &mut out);
            }
            let mut row: Vec<_> = st.subs.iter().copied().collect();
            row.sort_unstable();
            row
        };
        let expected = donors.map(|d| cold(&[d, trigger]));
        let rows = donors.map(|d| cold(&[d]));
        let first_slot_poll = 1 + rows[0].len().div_ceil(32);
        assert_eq!(first_slot_poll, 1 + rows[1].len().div_ceil(32));
        for threads in [1, 4, 8] {
            for case in ["share", "collide", "cancel"] {
                // Synchronize while each worker holds its own unpublished table.
                let barrier = Barrier::new(threads);
                let cancelled = || {
                    let i = POLLS.get();
                    POLLS.set(i + 1);
                    if i == first_slot_poll {
                        barrier.wait();
                        return case == "cancel";
                    }
                    false
                };
                let ctx = Contexts::new();
                let dynamic = Dynamic::new(5000);
                let b = Bounds {
                    threads,
                    cancelled: Some(&cancelled),
                    dynamic: Some(&dynamic),
                    max_memory: Some(2 << 30),
                    ..bounds(false)
                };
                let mut r = run(&ix, &ctx, &b);
                r.dynamic = Some(&dynamic);
                r.compact = true;
                r.templates = Some(Templates::default());
                r.set_queued(0);
                let mut at = vec![0; donors[1] as usize + 2];
                at[donors[0] as usize + 1..].fill(rows[0].len());
                *at.last_mut().unwrap() += rows[1].len();
                assert!(
                    r.proofs
                        .set(SuccessorProofs {
                            at,
                            labels: rows.concat()
                        })
                        .is_ok()
                );
                let layers = AtomicUsize::new(0);
                let worker = |worker: usize| {
                    with_replay_out(&r, |out| {
                        for pass in 0..2 {
                            let which = if case == "collide" {
                                (worker + pass) % 2
                            } else {
                                0
                            };
                            let core = [donors[which], trigger];
                            let mut st = State::default();
                            let page = r.template(&core, &mut st, out);
                            if case == "cancel" {
                                assert!(page.is_none() && st.subs.is_empty());
                                return;
                            }
                            if let Some(page) = page {
                                layers.fetch_add(1, Ordering::Relaxed);
                                assert_eq!(page, rows[which]);
                                out.me(Concl::Sub(trigger));
                                for &d in page {
                                    assert!(apply_rules::<_, Plain>(
                                        &ix,
                                        out.me,
                                        &mut st,
                                        Concl::Sub(d),
                                        out
                                    ));
                                }
                            } else {
                                assert_eq!(case, "collide");
                                init_conjunction(&ix, &core, &mut st, &[], out);
                            }
                            while let Some(c) = out.local.pop() {
                                apply_rules::<_, Plain>(&ix, out.me, &mut st, c, out);
                            }
                            let mut actual: Vec<_> = st.subs.iter().copied().collect();
                            actual.sort_unstable();
                            assert_eq!(actual, expected[which]);
                        }
                    });
                };
                std::thread::scope(|scope| {
                    for w in 0..threads {
                        let worker = &worker;
                        scope.spawn(move || worker(w));
                    }
                });
                if case == "cancel" {
                    assert_eq!(r.stop.load(Ordering::Relaxed), STOP_CANCEL);
                    assert!(r.templates.as_ref().unwrap().get().is_none());
                    assert_eq!(dynamic.bytes(), 0);
                    assert_eq!(r.memory.load(Ordering::Relaxed), 0);
                    continue;
                }
                assert!(!r.stopped());
                let slots = r.templates.as_ref().unwrap().get().unwrap();
                let (key, page) = slots[donors[0] as usize % TEMPLATE_SLOTS].get().unwrap();
                assert!(donors.contains(key));
                let bytes = size_of_val(page.labels.as_slice())
                    + size_of::<TemplatePage>()
                    + 2 * size_of::<usize>();
                assert_eq!(dynamic.bytes(), bytes);
                let count = threads * if case == "collide" { 1 } else { 2 };
                assert_eq!(layers.load(Ordering::Relaxed), count);
                assert_eq!(
                    r.memory.load(Ordering::Relaxed),
                    TEMPLATE_BYTES + bytes + count * size_of::<Layer>()
                );
            }
        }
    }

    #[test]
    fn s1a_replays_in_the_child_and_charges_shared_storage_once() {
        let f = horn_fixture();
        let mut labels = vec![TOP, f.root, f.exist];
        labels.extend_from_slice(&f.targets[..SUBS_LIST]);
        labels.sort_unstable();
        let page_bytes =
            labels.len() * size_of::<Ex>() + size_of::<TemplatePage>() + 2 * size_of::<usize>();
        for case in [
            "eligible", "no-proof", "pruned", "refused", "cancel", "deadline",
        ] {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let d = Dynamic::new(f.size as Ex);
            let polls = AtomicUsize::new(0);
            let cancel = || case == "cancel" && polls.fetch_add(1, Ordering::Relaxed) == 2;
            let b = Bounds {
                dynamic: Some(&d),
                cancelled: Some(&cancel),
                deadline: (case == "deadline").then(Instant::now),
                max_memory: Some(
                    WORKER_CREDIT_HEADROOM
                        + TEMPLATE_BYTES
                        + size_of::<Layer>()
                        + page_bytes
                        + if case == "refused" { 0 } else { 4096 }
                        - 1,
                ),
                ..bounds(false)
            };
            let mut r = run(&f.ix, &ctx, &b);
            r.dynamic = Some(&d);
            r.compact = true;
            r.templates = Some(Templates::default());
            r.set_queued(0);
            if case != "no-proof" {
                let mut at = vec![0; f.size + 1];
                at[f.root as usize + 1..].fill(labels.len());
                r.proofs
                    .set(SuccessorProofs {
                        at,
                        labels: labels.clone(),
                    })
                    .ok()
                    .unwrap();
            }
            let mut out = Out {
                run: &r,
                me: f.size as Ex,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: false,
                meter: Default::default(),
            };
            let core = [
                if case == "pruned" {
                    f.targets[0]
                } else {
                    f.root
                },
                f.targets[SUBS_LIST],
            ];
            let mut first = State::default();
            let parent = r.template(&core, &mut first, &mut out);
            if case != "eligible" {
                assert!(parent.is_none() && matches!(first.subs, Subs::Compact(Compact::List(_))));
                assert_eq!(r.memory.load(Ordering::Relaxed), 0);
                assert_eq!(r.stopped(), matches!(case, "cancel" | "deadline"));
                continue;
            }
            let mut second = State::default();
            let again = r.template(&core, &mut second, &mut out).unwrap();
            assert!(std::ptr::eq(parent.unwrap(), again));
            assert_eq!(
                r.memory.load(Ordering::Relaxed),
                TEMPLATE_BYTES + page_bytes + 2 * size_of::<Layer>()
            );
            assert_eq!(d.bytes(), page_bytes);
            assert!(first.subs.is_empty());
            let mut seeded = Recording::default();
            let mut cold = Recording::default();
            let mut baseline = State::default();
            for &e in again {
                assert!(!first.subs.contains(&e));
                for (st, sink) in [(&mut first, &mut seeded), (&mut baseline, &mut cold)] {
                    assert!(apply_rules::<_, Horn>(
                        &f.ix,
                        out.me,
                        st,
                        Concl::Sub(e),
                        sink
                    ));
                    assert!(!apply_rules::<_, Horn>(
                        &f.ix,
                        out.me,
                        st,
                        Concl::Sub(e),
                        sink
                    ));
                }
            }
            assert_eq!(seeded.local, cold.local);
            assert_eq!(seeded.sent, cold.sent);
            assert!(
                seeded
                    .sent
                    .contains(&(f.targets[0], Concl::Back(out.me, f.r)))
            );
            assert!(first.subs.insert(core[1]));
            assert!(!second.subs.contains(&core[1]));
            assert_eq!(first.subs.len(), labels.len() + 1);
            assert_eq!(first.subs.iter().count(), labels.len() + 1);
        }
    }
    #[test]
    fn s1a_incremental_invalidation_retires_only_the_last_child_page() {
        use crate::classify::{Limits, Saturation};
        let f = horn_fixture();
        let mut sat = Saturation::new();
        sat.ctx = (0..f.size).map(|_| OnceLock::new()).collect();
        let mut d = Dynamic::new(f.size as Ex);
        let fillers = &f.targets[SUBS_LIST..SUBS_LIST + 2];
        let children = fillers
            .iter()
            .map(|&filler| d.intern(&[f.root, filler]))
            .collect::<Vec<_>>();
        let baseline = d.bytes();
        let retained = d.retained_bytes();
        let mut labels = vec![TOP, f.root];
        labels.extend_from_slice(&f.targets[..SUBS_LIST]);
        labels.sort_unstable();
        for round in 0..2 {
            {
                let b = Bounds {
                    dynamic: Some(&d),
                    max_memory: Some(2 << 30),
                    ..bounds(false)
                };
                let mut r = run(&f.ix, &sat.ctx, &b);
                r.dynamic = Some(&d);
                r.compact = true;
                r.templates = Some(Templates::default());
                r.set_queued(0);
                let mut at = vec![0; f.size + 1];
                at[f.root as usize + 1..].fill(labels.len());
                assert!(
                    r.proofs
                        .set(SuccessorProofs {
                            at,
                            labels: labels.clone()
                        })
                        .is_ok()
                );
                for &child in &children {
                    let mut state = d.ctx(child).st.lock();
                    with_replay_out(&r, |out| {
                        let parent = r.template(d.core(child), &mut state, out).unwrap();
                        for &e in parent {
                            assert!(state.subs.insert(e));
                        }
                    });
                    state.init = true;
                }
            }
            // The cache is gone. Only the two initialized dynamic children share the page.
            let shared = d.bytes();
            assert!(shared > baseline);
            if round == 0 {
                d.sync_unadmitted_on_begin_run();
            }
            for (i, &filler) in fillers.iter().enumerate() {
                let mut changed = vec![false; f.size];
                changed[filler as usize] = true;
                assert_eq!(
                    sat.invalidate_changed(
                        changed,
                        &f.ix,
                        Some(&d),
                        None,
                        &[],
                        &[],
                        false,
                        &Limits::default(),
                        d.retained_bytes(),
                        &mut 0
                    )
                    .unwrap(),
                    1
                );
                assert!(!d.ctx(children[i]).st.lock().init);
                assert_eq!(d.bytes(), if i == 0 { shared } else { baseline });
                assert_eq!(
                    d.unadmitted_bytes(),
                    if i == 0 && round == 0 {
                        shared
                    } else {
                        baseline
                    }
                );
            }
            assert_eq!(d.retained_bytes(), retained);
        }
    }

    #[test]
    fn s1a_r3_children_match_cold_at_each_width() {
        let mut f = fixture_with_labels(true);
        f.ix.horn = horn_fixture().ix.horn;
        f.ix.horn.as_mut().unwrap().share_successors = true;
        let mut expected = None;
        for enabled in [false, true] {
            for threads in [1, 4, 8] {
                let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
                let d = Dynamic::new(f.size as Ex);
                let b = Bounds {
                    threads,
                    dynamic: Some(&d),
                    max_memory: Some(2 << 30),
                    ..bounds(false)
                };
                let source = f.targets[SUBS_LIST + 1];
                let filler = f.targets[SUBS_LIST];
                let c = ctx[source as usize].get_or_init(Box::default);
                {
                    let mut st = c.st.lock();
                    st.init = true;
                    c.started.store(true, Ordering::Release);
                    let h = &mut st.extra().horn;
                    h.alls.push((f.r, filler));
                    h.all_roles.push(f.r);
                    h.succ.insert((f.r, f.root));
                    h.dirty = true;
                }
                let old = TEST_S1A.replace(enabled);
                let result = with_force_helper_work(|| {
                    saturate(&f.ix, &ctx, &[], &[source, f.root], &[], &b)
                });
                TEST_S1A.set(old);
                result.unwrap();
                let child = d.find(&[f.root, filler]).unwrap();
                let state = d.ctx(child).st.lock();
                assert_eq!(
                    matches!(state.subs, Subs::Compact(Compact::Layer(_))),
                    enabled
                );
                assert!(state.subs.contains(&filler));
                assert!(state.subs.contains(&f.exist));
                assert!(state.fwd.contains(&(f.r, f.targets[0])));
                assert!(!state.bottom);
                let target = ctx[f.targets[0] as usize].get().unwrap().st.lock();
                assert!(
                    target
                        .back
                        .iter()
                        .any(|(r, p)| *r == f.r && p.contains(&child))
                );
                let mut labels: Vec<_> = state.subs.iter().copied().collect();
                labels.sort_unstable();
                let graph = (
                    labels,
                    state.bottom,
                    state.fwd.list.clone(),
                    state.extra.as_ref().unwrap().horn.succ.list.clone(),
                );
                assert_eq!(&graph, expected.get_or_insert_with(|| graph.clone()));
            }
        }
    }

    #[test]
    fn shared_witness_admits_label_rehash_before_insert() {
        let f = fixture();
        for refused in [false, true] {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let mut st = State::default();
            for &x in f.targets.iter().take(SUBS_LIST) {
                st.subs.insert(x);
            }
            assert_eq!(st.subs.len(), SUBS_LIST);
            let initial = st.subs.bytes();
            let table = super::super::dl_clause::hash_table_bytes(28, size_of::<Ex>());
            #[cfg(target_arch = "x86_64")]
            assert_eq!((initial, table), (64, 176));
            let b = Bounds {
                base_memory: initial,
                max_memory: Some(initial + table - usize::from(refused)),
                ..bounds(false)
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut Vec::new(),
                woke: &mut VecDeque::new(),
                outbox: &mut Outbox::default(),
                marks: &mut Marks::default(),
                pending: true,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: false,
                meter: Default::default(),
            };
            let (stored, _) = run.apply_shared_sub::<Horn>(f.root, &mut st, TOP, &mut out, &mut 0);
            assert_eq!(stored, !refused);
            assert_eq!(st.subs.contains(&TOP), !refused);
            let retained = if refused { initial } else { table };
            assert_eq!(run.memory.load(Ordering::Relaxed), retained);
            assert_eq!(st.subs.bytes(), retained);
            assert_eq!(run.peak.load(Ordering::Relaxed), initial + table);
            assert_eq!(run.stopped(), refused);
        }
    }

    #[test]
    fn parallel_proof_freeze_matches_serial_and_refunds_on_stop() {
        let mut it = Interner::new();
        let class = it.class(&Class::new("urn:proof:class"));
        let roots: Vec<_> = (1..=32773).map(|i| it.node(Node::Fresh(i))).collect();
        let ax = Axioms {
            subs: roots.iter().map(|&e| (e, class)).collect(),
            horn: Some(Box::new(HornAx::default())),
            ..Axioms::default()
        };
        let mut ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let ctx: Contexts = (0..it.len()).map(|_| OnceLock::new()).collect();
        let b = bounds(false);
        let r = run(&ix, &ctx, &b);
        for &root in roots.iter().step_by(3).chain([&class]) {
            let mut st = r.get(root).st.lock();
            for &e in roots[..19].iter().rev() {
                st.subs.insert(e);
            }
        }
        ix.horn = horn_fixture().ix.horn;
        let flags = &mut ix.horn.as_mut().unwrap().flags;
        flags.resize(ctx.len(), 0);
        flags[TOP as usize] |= HornIx::FRESH_SUB;
        let b = Bounds {
            threads: 1,
            ..bounds(false)
        };
        let reference = run(&ix, &ctx, &b).freeze_proofs().unwrap();
        assert_eq!(reference.row(roots[0]), &roots[..19]);
        assert!(reference.row(roots[1]).contains(&class));
        assert!(!reference.row(roots[1]).contains(&roots[1]));
        for threads in [4, 8] {
            let b = Bounds {
                threads,
                max_memory: Some(64 << 20),
                ..bounds(false)
            };
            let r = run(&ix, &ctx, &b);
            let p = r.freeze_proofs().unwrap();
            assert_eq!(reference.at, p.at);
            assert_eq!(reference.labels, p.labels);
            assert_eq!(r.memory.load(Ordering::Relaxed), p.bytes());
            assert!(r.admission.lock().committed_peak <= 64 << 20);
        }

        ix.horn.as_mut().unwrap().flags[TOP as usize] &= !HornIx::FRESH_SUB;
        let exact = run(&ix, &ctx, &b).freeze_proofs().unwrap().bytes() + QUEUE_BYTES;
        for threads in [1, 4, 8] {
            for refuse in [false, true] {
                let limit = exact - usize::from(refuse);
                let b = Bounds {
                    threads,
                    max_memory: Some(limit),
                    ..bounds(false)
                };
                let r = run(&ix, &ctx, &b);
                let p = r.freeze_proofs();
                assert_eq!(p.is_none(), refuse);
                assert_eq!(
                    r.memory.load(Ordering::Relaxed),
                    p.as_ref().map_or(0, SuccessorProofs::bytes)
                );
                assert!(r.admission.lock().committed_peak <= limit);
                assert_eq!(r.peak.load(Ordering::Relaxed), exact);
            }
        }
        for timeout in [false, true] {
            let calls = AtomicUsize::new(0);
            // Pass the count phase and the admission poll before cancelling.
            let cancel = || calls.fetch_add(1, Ordering::Relaxed) > ctx.len() / 32 + 32;
            let b = Bounds {
                threads: 8,
                max_memory: Some(exact),
                deadline: timeout.then(Instant::now),
                cancelled: Some(&cancel),
                ..bounds(false)
            };
            let r = run(&ix, &ctx, &b);
            assert!(r.freeze_proofs().is_none());
            assert_eq!(
                r.stop.load(Ordering::Relaxed),
                if timeout { STOP_TIMEOUT } else { STOP_CANCEL }
            );
            assert_eq!(r.memory.load(Ordering::Relaxed), 0);
            if !timeout {
                assert_eq!(r.peak.load(Ordering::Relaxed), exact);
            }
        }
    }

    #[test]
    fn r3_proof_table_charges_before_copy_and_unwinds_on_cancellation() {
        let f = fixture();
        for mode in 0..3 {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let calls = AtomicUsize::new(0);
            let cancel = || calls.fetch_add(1, Ordering::Relaxed) > 0;
            let b = Bounds {
                max_memory: (mode == 0).then_some(1),
                cancelled: (mode == 1).then_some(&cancel),
                ..bounds(false)
            };
            let r = run(&f.ix, &ctx, &b);
            for x in 0..1024 {
                r.get(f.root).st.lock().subs.insert(x);
            }
            let initial = r.memory.load(Ordering::Relaxed);
            let proofs = r.freeze_proofs();
            if mode == 2 {
                let p = proofs.unwrap();
                assert_eq!(p.row(f.root), &(0..1024).collect::<Vec<_>>());
                assert_eq!(r.memory.load(Ordering::Relaxed), initial + p.bytes());
                r.credit(p.bytes());
            } else {
                assert!(proofs.is_none());
                assert_eq!(
                    r.stop.load(Ordering::SeqCst),
                    if mode == 0 { STOP_MEMORY } else { STOP_CANCEL }
                );
            }
            assert_eq!(r.memory.load(Ordering::Relaxed), initial);
        }
    }

    #[test]
    fn r3s_detached_poll_and_held_refusal_leave_partial_open() {
        let f = fixture();
        for mode in 0..4 {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let calls = AtomicUsize::new(0);
            let cancel = || {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    return false;
                }
                assert_ne!(mode, 1, "callback panic after detach");
                true
            };
            let b = Bounds {
                cancelled: (mode < 2).then_some(&cancel),
                deadline: (mode == 2).then(Instant::now),
                max_memory: (mode == 3).then_some(0),
                ..bounds(true)
            };
            let mut r = run(&f.ix, &ctx, &b);
            r.r3s = true;
            let c = r.get(f.root);
            r.hold(f.root, r.prepare_link(f.root, |_| true).unwrap());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _retire = FlushRetirement(&r, false);
                let _halt = HaltOnPanic::new(&r);
                if let Some((e, _)) = r.next_settled() {
                    assert!(mode < 2);
                    assert!(!r.claim_permit(e));
                }
            }));
            assert_eq!(result.is_err(), mode == 1);
            assert_eq!(
                r.stop.load(Ordering::SeqCst),
                [STOP_CANCEL, STOP_CANCEL, STOP_TIMEOUT, STOP_MEMORY][mode]
            );
            assert!(c.st.lock().interrupted);
            assert!(!c.is_active());
            assert_eq!(r.r3_link(f.root).load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn r3s_taxonomy_matches_immediate_in_eager_and_deferred_runs() {
        use crate::classify::{Limits, Saturation, horn};
        let ax = crate::ofn_read::parse(
            "Prefix(:=<urn:t:>) Ontology(
            SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)
            SubClassOf(:X ObjectSomeValuesFrom(:p :Y))
            SubClassOf(:Y ObjectSomeValuesFrom(:q :Z))
            SubClassOf(:X ObjectAllValuesFrom(:r :A))
            SubClassOf(ObjectSomeValuesFrom(:q ObjectIntersectionOf(:Z :A)) :B)
            SubClassOf(ObjectSomeValuesFrom(:p :B) :Goal)
            SubClassOf(:X ObjectSomeValuesFrom(:s :C))
            SubClassOf(:X ObjectSomeValuesFrom(:s :D))
            DisjointClasses(:C :D)
            IrreflexiveObjectProperty(:s)
            SubClassOf(:X ObjectSomeValuesFrom(:s :X))
            FunctionalObjectProperty(:f)
            SubClassOf(:M ObjectSomeValuesFrom(:f :C))
            SubClassOf(:M ObjectSomeValuesFrom(:f :D))
            ClassAssertion(:X :x)
            ObjectPropertyAssertion(:p :x :y)
            ObjectPropertyAssertion(:q :y :z)
            SameIndividual(:z :z2)
        )",
        )
        .unwrap()
        .axioms;
        let kinds: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let mut reference = None;
        for enabled in [false, true] {
            for blocks in [false, true] {
                for mode in [horn::DeferStates::Never, horn::DeferStates::Always] {
                    for threads in [1, 4] {
                        let old = R3S.replace(enabled);
                        let answer = with_force_helper_work(|| {
                            horn::with_holder_blocks(blocks, || {
                                horn::with_defer_states(mode, || {
                                    Saturation::new()
                                        .classify(
                                            &kinds,
                                            None,
                                            &Limits {
                                                threads,
                                                ..Default::default()
                                            },
                                        )
                                        .unwrap()
                                })
                            })
                        });
                        R3S.set(old);
                        assert!(answer.complete && answer.consistent);
                        assert_eq!(answer.stats.dl_work, 0);
                        let t = answer.taxonomy;
                        assert!(t.is_subclass(&Class::new("urn:t:X"), &Class::new("urn:t:Goal")));
                        assert!(t.is_unsatisfiable(&Class::new("urn:t:M")));
                        assert!(!t.is_unsatisfiable(&Class::new("urn:t:X")));
                        let rows = t.axioms();
                        assert_eq!(&rows, reference.get_or_insert_with(|| rows.clone()));
                    }
                }
            }
        }
    }
    /// An activation composes the links its rules store through the deferred flush: the
    /// first sends the backward link of the chain s∘r ⊑ t for the pair it finds, a later
    /// one only for its new forward link, and one with a new source pairs it with the old
    /// forward links (roadmap item 818).
    #[test]
    fn activations_compose_new_links_with_old_ones_once_through_the_flush() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        let [e1, e2, f1] = [1, 2, 3].map(|i| f.targets[i]);
        let bounds = bounds(false);
        let run = run(&f.ix, &ctx, &bounds);
        run.batch.store(true, Ordering::Relaxed);
        let (mut mine, mut tally, mut local, mut marks) = (
            VecDeque::new(),
            Tally::default(),
            Vec::new(),
            Marks::default(),
        );
        let mut outbox = Outbox::default();
        let mut activate = |todo: Vec<Concl>, outbox: &mut Outbox| {
            root.todo.lock().extend(todo);
            run.process::<Horn>(
                f.root, &mut mine, &mut tally, &mut local, outbox, &mut marks,
            );
            let mut s: Vec<(Ex, Concl)> = sent(outbox)
                .into_iter()
                .filter(|(_, c)| matches!(c, Concl::Back(..) | Concl::Fwd(..) | Concl::Sub(_)))
                .collect();
            s.sort();
            outbox.clear();
            s
        };
        // the root's told existential gives Fwd(r, target0) and the to-do list Back(e1, s)
        let mut want = vec![
            (f.targets[0], Concl::Back(e1, f.t)),
            (f.targets[0], Concl::Back(f.root, f.r)),
        ];
        want.sort();
        assert_eq!(activate(vec![Concl::Back(e1, f.s)], &mut outbox), want);
        assert_eq!(
            activate(vec![Concl::Fwd(f.r, f1)], &mut outbox),
            vec![(f1, Concl::Back(e1, f.t))]
        );
        let mut want = vec![
            (f.targets[0], Concl::Back(e2, f.t)),
            (f1, Concl::Back(e2, f.t)),
        ];
        want.sort();
        assert_eq!(activate(vec![Concl::Back(e2, f.s)], &mut outbox), want);
    }

    /// `flush_links` propagates memory refusal and cancellation during multi-row composition
    /// resolution instead of silently treating a refused lookup as an empty result.
    #[test]
    fn flush_links_propagates_composition_lookup_memory_refusal_and_cancellation() {
        let mut body = String::from("Prefix(:=<http://ex.org/>)\nOntology(\n");
        for i in 0..24 {
            body.push_str(&format!(
                "SubObjectPropertyOf(:L :a{i})\n\
                 SubObjectPropertyOf(:R :b{i})\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:a{i} :b{i}) :t{i})\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:a0 :t{i}) :t{i})\n"
            ));
        }
        body.push_str(
            "SubClassOf(:Src ObjectSomeValuesFrom(:L :Mid))\n\
             SubClassOf(:Mid ObjectSomeValuesFrom(:R :Dst))\n)",
        );
        let doc = crate::ofn_read::parse(&body).unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for a in &doc.axioms {
            assert!(crate::classify::index::normalize(&a.kind, &mut it, &mut ax).is_none());
        }
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let l = it
            .role_id(&RoleName::Object(ObjectProperty::new("http://ex.org/L")))
            .unwrap();
        let r = it
            .role_id(&RoleName::Object(ObjectProperty::new("http://ex.org/R")))
            .unwrap();
        let src = it.class(&Class::new("http://ex.org/Src"));
        let mid = it.class(&Class::new("http://ex.org/Mid"));
        let dst = it.class(&Class::new("http://ex.org/Dst"));

        let mut st = State::default();
        st.back_by(l).insert_ex(src);
        st.fwd.insert((r, dst));

        // 1. Memory refusal: tight cap already saturated so `comp_fwd_into_out` refuses growth.
        let ctx: Contexts = (0..it.nodes.len()).map(|_| OnceLock::new()).collect();
        let mut b_mem = bounds(true);
        b_mem.max_memory = Some(64);
        b_mem.base_memory = 64;
        let run_mem = run(&ix, &ctx, &b_mem);
        let mut local = Vec::new();
        let mut woke = VecDeque::new();
        let mut outbox = Outbox::default();
        let mut marks = Marks::default();
        let mut tally = Tally::default();
        let mut out = Out {
            run: &run_mem,
            me: mid,
            local: &mut local,
            woke: &mut woke,
            outbox: &mut outbox,
            marks: &mut marks,
            pending: true,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: false,
            meter: Default::default(),
        };
        let ok_mem = run_mem.flush_links(&st, &mut out, &mut tally);
        drop(out);
        assert!(
            !ok_mem,
            "flush_links must return false on composition scratch memory refusal"
        );
        assert!(run_mem.stopped());

        // 2. Cancellation: cancelled flag set so composition polling aborts `flush_links`.
        let stop = || true;
        let mut b_cancel = bounds(true);
        b_cancel.cancelled = Some(&stop);
        let run_cancel = run(&ix, &ctx, &b_cancel);
        let mut marks2 = Marks::default();
        let mut outbox2 = Outbox::default();
        let mut tally2 = Tally::default();
        let mut out2 = Out {
            run: &run_cancel,
            me: mid,
            local: &mut local,
            woke: &mut woke,
            outbox: &mut outbox2,
            marks: &mut marks2,
            pending: true,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: false,
            meter: Default::default(),
        };
        let ok_cancel = run_cancel.flush_links(&st, &mut out2, &mut tally2);
        drop(out2);
        assert!(
            !ok_cancel,
            "flush_links must return false when cancelled during composition lookup"
        );
        assert!(run_cancel.stopped());
        if marks2.comp_charged > 0 {
            run_cancel.credit(marks2.comp_charged);
        }
    }

    /// A run that answers in part and stops inside an activation still sends the products
    /// of the links the activation stored, and gives the conclusions it did not apply back
    /// to the to-do list (roadmap items 603 and 818).
    #[test]
    fn a_stopped_partial_activation_flushes_its_link_products() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        let e1 = f.targets[1];
        let bounds = bounds(true);
        let run = run(&f.ix, &ctx, &bounds);
        run.batch.store(true, Ordering::Relaxed);
        run.stop.store(STOP_CANCEL, Ordering::SeqCst);
        {
            let mut t = root.todo.lock();
            t.push(Concl::Back(e1, f.s));
            // enough repeats to reach a check of the bounds, which finds the run stopped
            t.extend(std::iter::repeat_n(Concl::Sub(TOP), CHECK_EVERY + 4));
        }
        let mut outbox = Outbox::default();
        run.process::<Horn>(
            f.root,
            &mut VecDeque::new(),
            &mut Tally::default(),
            &mut Vec::new(),
            &mut outbox,
            &mut Marks::default(),
        );
        assert!(sent(&outbox).contains(&(f.targets[0], Concl::Back(e1, f.t))));
        assert!(!root.todo.lock().is_empty());
    }

    /// A run that answers in part and stops inside an activation gives back the rest
    /// of the batch it took, last first, below the conclusions the rules gave the
    /// context, as it did when the batch went onto the context's own list reversed
    /// (roadmap item 889).
    #[test]
    fn a_stopped_partial_activation_gives_back_the_rest_of_its_batch() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        let [e1, x1, x2] = [1, 2, 3].map(|i| f.targets[i]);
        let bounds = bounds(true);
        let run = run(&f.ix, &ctx, &bounds);
        run.batch.store(true, Ordering::Relaxed);
        run.stop.store(STOP_CANCEL, Ordering::SeqCst);
        {
            let mut t = root.todo.lock();
            t.push(Concl::Back(e1, f.s));
            t.extend(std::iter::repeat_n(Concl::Sub(TOP), CHECK_EVERY + 4));
            t.push(Concl::Sub(x1));
            t.push(Concl::Sub(x2));
        }
        run.process::<Horn>(
            f.root,
            &mut VecDeque::new(),
            &mut Tally::default(),
            &mut Vec::new(),
            &mut Outbox::default(),
            &mut Marks::default(),
        );
        // the check after CHECK_EVERY conclusions found the run stopped, with the last
        // repeats and the two subsumers not applied
        let mut want = vec![Concl::Sub(x2), Concl::Sub(x1)];
        want.extend(std::iter::repeat_n(Concl::Sub(TOP), 9));
        assert_eq!(*root.todo.lock(), want);
        assert!(root.st.lock().interrupted);
    }

    /// An activation of a rooted run of Tier D ends at the first conclusion after a stop of
    /// the run, where it went on to its next check of the bounds and applied and stored up
    /// to [`CHECK_EVERY`] conclusions past the stop (roadmap item 1260). The same activation
    /// of a run that does not stop applies every conclusion of its batch.
    #[test]
    fn a_rooted_activation_ends_at_the_first_conclusion_after_a_stop() {
        use crate::classify::dl_norm::DlAx;
        use crate::classify::dl_rules::DlRun;
        const N: usize = CHECK_EVERY + 4;
        let activate = |stop: bool| -> (usize, usize) {
            let mut it = Interner::new();
            let root = it.class(&Class::new("urn:t:root"));
            let k = it.class(&Class::new("urn:t:k"));
            let atoms: Vec<Ex> = (0..N)
                .map(|i| it.class(&Class::new(format!("urn:t:A{i}"))))
                .collect();
            let ax = Axioms {
                dl: Some(Box::new(DlAx {
                    root: Some(root),
                    ..Default::default()
                })),
                ..Default::default()
            };
            let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
            let dl = DlRun::new(false, Default::default());
            let ctx: Contexts = (0..it.len()).map(|_| OnceLock::new()).collect();
            let context = ctx[k as usize].get_or_init(Box::default);
            context.st.lock().init = true;
            context
                .todo
                .lock()
                .extend(atoms.iter().map(|&a| Concl::Sub(a)));
            let mut b = bounds(false);
            b.dl = Some(&dl);
            let mut r = run(&ix, &ctx, &b);
            r.disj = true;
            r.horn = false;
            r.set_queued(N as isize);
            if stop {
                r.stop.store(STOP_CANCEL, Ordering::SeqCst);
            }
            let mut tally = Tally::default();
            r.process::<Disj>(
                k,
                &mut VecDeque::new(),
                &mut tally,
                &mut Vec::new(),
                &mut Outbox::default(),
                &mut Marks::default(),
            );
            // a check of the bounds moves the activation's count to the run's
            let applied = r.applied.load(Ordering::Relaxed) + tally.applied;
            let stored = context.st.lock().subs.len();
            (applied, stored)
        };
        assert_eq!(
            activate(false),
            (N, N),
            "a run that goes on applies its batch"
        );
        let (applied, stored) = activate(true);
        assert!(
            applied <= 1 && stored <= 1,
            "{applied} conclusions applied and {stored} stored after the stop"
        );
    }

    /// A stopped partial activation whose `flush_links` exceeds `SEND_EVERY` breaks promptly
    /// instead of fanning out unbounded messages, and sets `st.interrupted = true` so the
    /// dependency record marks the context open (roadmap item 714).
    #[test]
    fn a_stopped_partial_flush_links_breaks_at_send_every_and_marks_interrupted() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        let bounds = bounds(true);
        let run = run(&f.ix, &ctx, &bounds);
        run.batch.store(true, Ordering::Relaxed);
        run.stop.store(STOP_MEMORY, Ordering::SeqCst);
        // Many forward links + many backward sources produce far more than SEND_EVERY products.
        {
            let mut st = root.st.lock();
            st.init = true;
            for &t in &f.targets[..16] {
                st.fwd.insert((f.r, t));
            }
            for i in 0..2048u32 {
                let src = f.targets[(i as usize) % f.targets.len()];
                st.back_by(f.s).list.push(src);
            }
        }
        let mut marks = Marks::default();
        let mut outbox = Outbox::default();
        let mut local = Vec::new();
        let mut mine = VecDeque::new();
        let mut tally = Tally::default();
        let st = root.st.lock();
        let mut out = Out {
            run: &run,
            me: f.root,
            local: &mut local,
            woke: &mut mine,
            outbox: &mut outbox,
            marks: &mut marks,
            pending: true,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: false,
            meter: Default::default(),
        };
        let queued_before = run.queued.load(Ordering::Relaxed);
        let flushed = run.flush_links(&st, &mut out, &mut tally);
        let unflushed_sent = out.sent;
        drop(out);
        drop(st);
        assert!(
            !flushed,
            "flush_links must break on STOP_MEMORY past SEND_EVERY"
        );
        // `flush_sends` calls `self.flush(tally)` which moves `tally.queued` into `run.queued`
        // and resets `tally`, so measure actual fanout across `outbox.total`, `local`, and
        // the `run.queued` delta.
        let total_sent = (run.queued.load(Ordering::Relaxed) - queued_before)
            + unflushed_sent as isize
            + tally.queued;
        assert!(
            total_sent >= SEND_EVERY as isize && total_sent < 2 * SEND_EVERY as isize,
            "flush_links fanout out of bounds: total_sent={total_sent}, outbox.total={}",
            outbox.total
        );
        assert_eq!((outbox.total + local.len()) as isize, total_sent);

        // Verify `Run::process` records `st.interrupted = true` when `flush_links` breaks.
        run.process::<Plain>(
            f.root,
            &mut mine,
            &mut tally,
            &mut local,
            &mut outbox,
            &mut marks,
        );
        assert!(
            root.st.lock().interrupted,
            "Run::process must mark context interrupted when flush_links stops early"
        );
    }

    /// When `functional` is aborted by `!reserve_data`, `Run::process` marks
    /// `st.interrupted = true` in partial mode so the class stays incomplete.
    #[test]
    fn a_functional_data_refusal_marks_context_interrupted() {
        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:fn-int:>)
             Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
             Ontology(
                 FunctionalDataProperty(:p)
                 SubClassOf(:A DataHasValue(:p \"1\"^^xsd:integer))
                 SubClassOf(:A DataHasValue(:p \"2\"^^xsd:integer))
             )",
        )
        .unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for a in &doc.axioms {
            super::super::index::normalize(&a.kind, &mut it, &mut ax);
        }
        ax.classes.extend(it.met_classes());
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let a = ax.classes[0];
        let ctx: Contexts = (0..it.len()).map(|_| OnceLock::new()).collect();
        let bounds = Bounds {
            max_memory: Some(1),
            partial: true,
            ..bounds(true)
        };
        let (_, stop) = saturate_counted(&ix, &ctx, &[a], &[], &[], &bounds);
        assert!(matches!(stop, Some(Stop::Memory { .. })), "{stop:?}");
        assert!(
            ctx[a as usize]
                .get()
                .is_some_and(|c| c.st.lock().interrupted),
            "functional data refusal must mark context interrupted"
        );
    }

    /// When `horn_rules::flush` hits `sends.stop` during R3/R5 `send_named`, it returns
    /// `false` so `Run::process` breaks and marks `st.interrupted = true`.
    #[test]
    fn horn_flush_stop_marks_context_interrupted() {
        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:horn-flush-stop:>)
             Ontology(
                 SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:i)))
                 SubClassOf(:A ObjectAllValuesFrom(:r :B))
                 SubClassOf(owl:Thing :A)
             )",
        )
        .unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let mut out_el = Vec::new();
        for a in &doc.axioms {
            if super::super::el_break(&a.kind).is_some() {
                out_el.push(&a.kind);
            } else {
                super::super::index::normalize(&a.kind, &mut it, &mut ax);
            }
        }
        super::super::horn::normalize(&out_el, &mut it, &mut ax, None, &|| false).unwrap();
        ax.classes.extend(it.met_classes());
        let mut ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        super::super::horn::absorb(&mut ix, &|| false);
        let dyn_ctx = Dynamic::new(it.len() as Ex);
        let ctx: Contexts = (0..it.len()).map(|_| OnceLock::new()).collect();
        let stop_flag = AtomicBool::new(false);
        let bounds = Bounds {
            threads: 1,
            cancelled: Some(&|| stop_flag.load(Ordering::Relaxed)),
            dynamic: Some(&dyn_ctx),
            partial: true,
            ..bounds(true)
        };
        let run = run(&ix, &ctx, &bounds);
        let me = TOP;
        let c = run.get(me);
        // Pre-populate `st` so `horn_rules::flush` triggers `send_named` to individual `:i`
        // while `stop_flag` is already armed, triggering `sends.stop`.
        {
            let mut st = c.st.lock();
            st.init = true;
            st.real = true;
            let i_ex = ix.nominals[0];
            let r_role = 0;
            let b_ex = ax.classes.iter().copied().find(|&e| e != me).unwrap();
            let h = &mut st.extra().horn;
            h.succ.insert((r_role, i_ex));
            h.alls.push((r_role, b_ex));
            h.dirty = true;
        }
        stop_flag.store(true, Ordering::Relaxed);
        run.stop.store(STOP_CANCEL, Ordering::SeqCst);
        run.process::<HornFull>(
            me,
            &mut VecDeque::new(),
            &mut Tally::default(),
            &mut Vec::new(),
            &mut Outbox::default(),
            &mut Marks::default(),
        );
        assert!(
            c.st.lock().interrupted,
            "stopped HornFull flush must mark context interrupted"
        );
    }

    #[test]
    fn a_duplicate_successor_does_not_cross_the_storage_budget_after_flush() {
        let f = fixture();
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
        let root = ctx[f.root as usize].get_or_init(Box::default);
        root.st.lock().init = true;
        root.st.lock().extra().horn.succ.insert((f.r, f.targets[0]));
        root.todo.lock().push(Concl::Succ(f.r, f.targets[0]));
        let base = 4096;
        let cap = base + std::mem::size_of::<Concl>();
        let bounds = Bounds {
            threads: 1,
            deadline: None,
            max_memory: Some(cap),
            cancelled: None,
            charge: None,
            base_memory: base,
            base_queued: 0,
            peak_memory: cap,
            paid_memory: cap,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        let run = run(&f.ix, &ctx, &bounds);
        let mut tally = Tally::default();
        run.process::<Horn>(
            f.root,
            &mut VecDeque::new(),
            &mut tally,
            &mut Vec::new(),
            &mut Outbox::default(),
            &mut Marks::default(),
        );
        let ok = run.flush(&mut tally);
        eprintln!(
            "duplicate budget boundary: cap={cap} held={} queued={} peak={} attempted={} ok={ok}",
            run.memory.load(Ordering::Relaxed),
            run.queued.load(Ordering::Relaxed),
            run.peak.load(Ordering::Relaxed),
            run.applied.load(Ordering::Relaxed)
        );
        assert!(ok, "a duplicate alone must not stop the run as over budget");
        assert_eq!(run.memory.load(Ordering::Relaxed), base);
        assert_eq!(run.queued.load(Ordering::Relaxed), 0);
        assert_eq!(run.applied.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn real_horn_process_flush_counts_attempts_storage_queues_and_budget_refusals() {
        let f = fixture();
        let base = 4096;
        let queued_bytes = std::mem::size_of::<Concl>();
        for (label, c, held_pair, stored) in [
            ("duplicate", Concl::Succ(f.r, f.targets[0]), true, 0),
            ("first", Concl::Succ(f.r, f.targets[0]), false, 2),
            ("new-role", Concl::Succ(f.s, f.targets[0]), true, 1),
            ("new-target", Concl::Succ(f.r, f.targets[1]), true, 2),
        ] {
            for high_peak in [false, true] {
                for bounded in [false, true] {
                    let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
                    let root = ctx[f.root as usize].get_or_init(Box::default);
                    root.st.lock().init = true;
                    if held_pair {
                        assert!(root.st.lock().extra().horn.succ.insert((f.r, f.targets[0])));
                    }
                    root.todo.lock().push(c);
                    let initial_peak = if high_peak {
                        base + 8192
                    } else {
                        base + queued_bytes
                    };
                    let charged = AtomicUsize::new(0);
                    let charge = |bytes| {
                        charged.fetch_add(bytes, Ordering::Relaxed);
                        true
                    };
                    let bounds = Bounds {
                        threads: 1,
                        deadline: None,
                        max_memory: bounded.then_some(base + queued_bytes),
                        cancelled: None,
                        charge: Some(&charge),
                        base_memory: base,
                        base_queued: 0,
                        peak_memory: initial_peak,
                        paid_memory: initial_peak,
                        dynamic: None,
                        dl: None,
                        partial: false,
                        steps: false,
                    };
                    let run = run(&f.ix, &ctx, &bounds);
                    let mut tally = Tally::default();
                    run.process::<Horn>(
                        f.root,
                        &mut VecDeque::new(),
                        &mut tally,
                        &mut Vec::new(),
                        &mut Outbox::default(),
                        &mut Marks::default(),
                    );
                    let sent = usize::from(stored != 0);
                    // The source is initialized. The only extra local application is
                    // Fwd on r; the new remote Back remains in its target's todo.
                    assert_eq!(tally.applied, if stored == 2 { 2 } else { 1 }, "{label}");
                    assert_eq!(tally.stored, stored, "{label}");
                    assert_eq!(tally.queued, sent as isize - 1, "{label}");
                    assert_eq!(run.memory.load(Ordering::Relaxed), base);
                    assert!(root.todo.lock().is_empty());
                    assert_eq!(
                        ctx.iter()
                            .filter_map(|s| s.get())
                            .map(|s| s.todo.lock().len())
                            .sum::<usize>(),
                        sent
                    );
                    let applied = tally.applied;
                    let ok = run.flush(&mut tally);
                    let held = base + stored * CONCLUSION_BYTES;
                    let used = held + sent * queued_bytes;
                    assert_eq!(run.applied.load(Ordering::Relaxed), applied);
                    assert_eq!(run.memory.load(Ordering::Relaxed), held);
                    assert_eq!(run.queued.load(Ordering::Relaxed), sent as isize);
                    assert_eq!(run.peak.load(Ordering::Relaxed), initial_peak.max(used));
                    assert_eq!(ok, !bounded || stored == 0, "{label}");
                    assert_eq!(
                        run.stop.load(Ordering::Relaxed),
                        if ok { STOP_NONE } else { STOP_MEMORY }
                    );
                    let expected_charge = if ok {
                        used.saturating_sub(initial_peak)
                    } else {
                        0
                    };
                    assert_eq!(charged.load(Ordering::Relaxed), expected_charge);
                    assert_eq!((tally.applied, tally.stored, tally.queued), (0, 0, 0));
                    eprintln!(
                        "horn-accounting {label}: high_peak={high_peak} bounded={bounded} attempted={applied} stored={stored} held={held} queued={sent} peak={} ok={ok}",
                        initial_peak.max(used)
                    );
                }
            }
        }
        // An actual pool refusal must still stop genuine new storage, while a
        // duplicate below its previous peak has no fresh grant to refuse.
        for duplicate in [true, false] {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let root = ctx[f.root as usize].get_or_init(Box::default);
            root.st.lock().init = true;
            if duplicate {
                root.st.lock().extra().horn.succ.insert((f.r, f.targets[0]));
            }
            root.todo.lock().push(Concl::Succ(f.r, f.targets[0]));
            let calls = AtomicUsize::new(0);
            let charge = |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                false
            };
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: Some(&charge),
                base_memory: base,
                base_queued: 0,
                peak_memory: base + queued_bytes,
                paid_memory: base + queued_bytes,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &bounds);
            let mut tally = Tally::default();
            run.process::<Horn>(
                f.root,
                &mut VecDeque::new(),
                &mut tally,
                &mut Vec::new(),
                &mut Outbox::default(),
                &mut Marks::default(),
            );
            assert_eq!(run.flush(&mut tally), duplicate);
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(!duplicate));
            assert_eq!(
                run.memory.load(Ordering::Relaxed),
                base + if duplicate { 0 } else { 2 * CONCLUSION_BYTES }
            );
            assert_eq!(
                run.stop.load(Ordering::Relaxed),
                if duplicate { STOP_NONE } else { STOP_MEMORY }
            );
        }
    }

    /// Design v12 §4.3.4: `70 / 20 / 25` cap-100 interleaving in BOTH orders (under both
    /// hard cap and refusing pool), plus synthetic `usize::MAX - 20` near-overflow check.
    #[test]
    fn mem_ledger_70_20_25_both_orders_and_near_usize_max() {
        let f = fixture();
        for use_pool in [false, true] {
            let refuse_pool = |_: usize| false;
            let mk_bounds = |base: usize, max_mem: Option<usize>| Bounds {
                threads: 2,
                deadline: None,
                max_memory: max_mem,
                cancelled: None,
                charge: if use_pool { Some(&refuse_pool) } else { None },
                base_memory: base,
                base_queued: 0,
                peak_memory: base,
                paid_memory: if use_pool { 100 } else { base },
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };

            // B-before-A: committed=70, cap/paid=100. B commits 25 (95 <= 100), then A's
            // reserve_data(20) fails at 115 before allocation (preserving B's 95, zero
            // committed mutation by A).
            {
                let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
                let b = mk_bounds(70, if use_pool { None } else { Some(100) });
                let run = run(&f.ix, &ctx, &b);
                run.set_queued(0);
                let (mut l, mut w, mut o, mut m) = (
                    Vec::new(),
                    VecDeque::new(),
                    Outbox::default(),
                    Marks::default(),
                );
                let mut out = Out {
                    run: &run,
                    me: f.root,
                    local: &mut l,
                    woke: &mut w,
                    outbox: &mut o,
                    marks: &mut m,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: std::thread::panicking(),
                    meter: Default::default(),
                };
                assert_eq!(run.check_debit(0, 25, 0), (true, true));
                assert_eq!(run.memory.load(Ordering::Relaxed), 95);
                assert!(!out.reserve_data(20));
                assert_eq!(run.memory.load(Ordering::Relaxed), 95);
                assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
                assert_eq!(run.peak.load(Ordering::Relaxed), 115);
            }

            // A-before-B: committed=70, cap/paid=100. A's reserve_data(20) succeeds at 90,
            // then B's retained debit of 25 raises STOP_MEMORY at 115 while A's grant is live.
            {
                let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
                let b = mk_bounds(70, if use_pool { None } else { Some(100) });
                let run = run(&f.ix, &ctx, &b);
                run.set_queued(0);
                let (mut l, mut w, mut o, mut m) = (
                    Vec::new(),
                    VecDeque::new(),
                    Outbox::default(),
                    Marks::default(),
                );
                let mut out = Out {
                    run: &run,
                    me: f.root,
                    local: &mut l,
                    woke: &mut w,
                    outbox: &mut o,
                    marks: &mut m,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: std::thread::panicking(),
                    meter: Default::default(),
                };
                assert!(out.reserve_data(20));
                assert_eq!(run.memory.load(Ordering::Relaxed), 90);
                assert_eq!(run.check_debit(0, 25, 0), (true, false));
                assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
                assert_eq!(run.peak.load(Ordering::Relaxed), 115);
                out.release_data(20);
                assert_eq!(run.memory.load(Ordering::Relaxed), 95);
            }
        }

        // Near-`usize::MAX`: committed = usize::MAX - 20; A reserves 15, B commits 10 ->
        // refusal before wrap-around, peak == usize::MAX, STOP_MEMORY.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let base = usize::MAX - 20;
            let b = Bounds {
                threads: 2,
                deadline: None,
                max_memory: Some(usize::MAX),
                cancelled: None,
                charge: None,
                base_memory: base,
                base_queued: 0,
                peak_memory: base,
                paid_memory: base,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let (mut l, mut w, mut o, mut m) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut l,
                woke: &mut w,
                outbox: &mut o,
                marks: &mut m,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            assert!(out.reserve_data(15));
            assert_eq!(run.memory.load(Ordering::Relaxed), usize::MAX - 5);
            assert_eq!(run.check_debit(0, 10, 0), (false, false));
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
            assert_eq!(run.memory.load(Ordering::Relaxed), usize::MAX - 5);
            out.release_data(15);
        }
    }

    /// Design v12 §4.3.4 / r9 #1: ordinary `go_on()` cancellation panic and post-payment
    /// reservation panic with pending `kept` bytes on `Out` must unwind cleanly with zero
    /// double-panic abort, invoke `cancelled` ONCE, publish `STOP_CANCEL`, and record `kept`.
    #[test]
    fn ordinary_go_on_and_post_payment_reservation_panic_unwind_cleanly() {
        use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
        #[derive(Debug, PartialEq, Eq)]
        struct CancelBoom;

        let f = fixture();
        // 1. Ordinary `out.go_on()` panic with 4,096 committed + 13 kept bytes.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let cancel_calls = AtomicUsize::new(0);
            let cancelled = || {
                cancel_calls.fetch_add(1, Ordering::SeqCst);
                panic_any(CancelBoom);
            };
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: Some(1 << 20),
                cancelled: Some(&cancelled),
                charge: None,
                base_memory: 4096,
                base_queued: 0,
                peak_memory: 4096,
                paid_memory: 4096,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let (mut l, mut w, mut o, mut m) = (
                    Vec::new(),
                    VecDeque::new(),
                    Outbox::default(),
                    Marks::default(),
                );
                let mut out = Out {
                    run: &run,
                    me: f.root,
                    local: &mut l,
                    woke: &mut w,
                    outbox: &mut o,
                    marks: &mut m,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: std::thread::panicking(),
                    meter: Default::default(),
                };
                out.keep_data(13);
                let _ = out.go_on();
            }))
            .unwrap_err();
            assert_eq!(caught.downcast_ref::<CancelBoom>(), Some(&CancelBoom));
            assert_eq!(cancel_calls.load(Ordering::SeqCst), 1);
            assert_eq!(run.stop.load(Ordering::SeqCst), STOP_CANCEL);
            assert_eq!(run.memory.load(Ordering::Relaxed), 4109);
        }

        // 2. Post-payment `reserve_data(64)` panic in `cancelled` with 13 kept bytes.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let cancel_calls = AtomicUsize::new(0);
            let cancelled = || {
                cancel_calls.fetch_add(1, Ordering::SeqCst);
                panic_any(CancelBoom);
            };
            let charge = |_: usize| true;
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: Some(&cancelled),
                charge: Some(&charge),
                base_memory: 4096,
                base_queued: 0,
                peak_memory: 4096,
                paid_memory: 4096,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let (mut l, mut w, mut o, mut m) = (
                    Vec::new(),
                    VecDeque::new(),
                    Outbox::default(),
                    Marks::default(),
                );
                let mut out = Out {
                    run: &run,
                    me: f.root,
                    local: &mut l,
                    woke: &mut w,
                    outbox: &mut o,
                    marks: &mut m,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: std::thread::panicking(),
                    meter: Default::default(),
                };
                out.keep_data(13);
                let _ = out.reserve_data(64);
            }))
            .unwrap_err();
            assert_eq!(caught.downcast_ref::<CancelBoom>(), Some(&CancelBoom));
            assert_eq!(cancel_calls.load(Ordering::SeqCst), 1);
            assert_eq!(run.stop.load(Ordering::SeqCst), STOP_CANCEL);
            assert_eq!(run.paid_memory(), 4160);
            assert_eq!(run.memory.load(Ordering::Relaxed), 4109);
        }
    }

    /// Design v12 §4.3.4: peak survival across scratch release + `STOP_SPLIT`, plus
    /// simultaneous retained+queue peak surviving queue drain and `STOP_SPLIT`, plus
    /// `speculative_overflow` vs `retained_overflow` and `Sink` adapter forwarding.
    #[test]
    fn peak_survival_split_stop_queue_drain_and_overflow_split() {
        let f = fixture();

        // 1. Successful 105-byte pooled case: 70 committed + 20 live scratch (90),
        //    +15 committed -> paid rises to 105, scratch releases 20 -> committed=85,
        //    intervening STOP_SPLIT -> peak == 105, final committed == 85, zero 2nd charge.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let charge_calls = AtomicUsize::new(0);
            let charge = |bytes: usize| {
                charge_calls.fetch_add(1, Ordering::Relaxed);
                bytes <= 35
            };
            let b = Bounds {
                threads: 2,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: Some(&charge),
                base_memory: 70,
                base_queued: 0,
                peak_memory: 70,
                paid_memory: 90,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let (mut l, mut w, mut o, mut m) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut l,
                woke: &mut w,
                outbox: &mut o,
                marks: &mut m,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            assert!(out.reserve_data(20)); // committed=90, paid=90 (0 charge)
            assert_eq!(charge_calls.load(Ordering::Relaxed), 0);
            assert_eq!(run.check_debit(0, 15, 0), (true, true)); // committed=105, paid=105 (1 charge of 15)
            assert_eq!(charge_calls.load(Ordering::Relaxed), 1);
            assert_eq!(run.paid_memory(), 105);
            out.release_data(20); // committed=85, committed_peak stays 105!
            assert!(run.publish_stop(STOP_SPLIT));
            let ledger = run.admission.lock();
            assert_eq!(ledger.committed, 85);
            assert_eq!(ledger.committed_peak, 105);
            assert_eq!(ledger.paid, 105);
            assert_eq!(run.peak.load(Ordering::Relaxed), 105);
            assert_eq!(charge_calls.load(Ordering::Relaxed), 1);
        }

        // 2. Simultaneous retained + queue peak: H=60, q_bytes=2*size_of::<Concl>(),
        //    cap=60 + q_bytes. A commits +q_bytes retained while B queues +2 messages
        //    (used = 60 + 2*q_bytes > cap), queue drains before check -> STOP_MEMORY!
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let q_bytes = 2 * std::mem::size_of::<Concl>();
            let b = Bounds {
                threads: 2,
                deadline: None,
                max_memory: Some(60 + q_bytes),
                cancelled: None,
                charge: None,
                base_memory: 60,
                base_queued: 0,
                peak_memory: 60,
                paid_memory: 60,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            assert_eq!(run.check_debit(0, q_bytes, 2), (true, false));
            run.sub_queued(2);
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), 60 + 2 * q_bytes);
            // Intervening STOP_SPLIT cannot downgrade STOP_MEMORY.
            assert!(!run.publish_stop(STOP_SPLIT));
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
        }

        // 3. `speculative_overflow` vs `retained_overflow` + Sink forwarding via Guard,
        //    DlGuard, and CreditGuard.
        {
            let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: Some(1 << 20),
                cancelled: None,
                charge: None,
                base_memory: 64,
                base_queued: 0,
                peak_memory: 64,
                paid_memory: 64,
                dynamic: None,
                dl: None,
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            assert!(run.publish_stop(STOP_SPLIT));
            let (mut l, mut w, mut o, mut m) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut l,
                woke: &mut w,
                outbox: &mut o,
                marks: &mut m,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            // speculative_overflow via Guard must NOT upgrade STOP_SPLIT or raise peak to MAX!
            {
                let mut g = Guard::new(&mut out);
                g.speculative_overflow();
            }
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_SPLIT);
            assert_ne!(run.peak.load(Ordering::Relaxed), usize::MAX);

            // speculative_overflow via DlGuard and CreditGuard also preserve STOP_SPLIT.
            {
                let mut dg = DlGuard::new(&mut out);
                dg.speculative_overflow();
            }
            {
                let mut cg = CreditGuard::new(&mut out, 0);
                cg.speculative_overflow();
            }
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_SPLIT);

            // retained_overflow MUST upgrade STOP_SPLIT -> STOP_MEMORY and set peak = MAX!
            {
                let mut g = Guard::new(&mut out);
                g.retained_overflow();
            }
            assert_eq!(run.stop.load(Ordering::Relaxed), STOP_MEMORY);
            assert_eq!(run.peak.load(Ordering::Relaxed), usize::MAX);
        }
    }

    /// Design v12 §4.3.4: deferred payload construction (zero alloc on refusal, unchanged
    /// `next` ID) and segment-boundary admission refusal & panicking top-up refund on BOTH
    /// `Table::push_clause_admitted` and `Dynamic::intern_with_budget`.
    #[test]
    fn table_and_dynamic_deferred_alloc_segment_boundary_and_panicking_topup() {
        use super::super::dl_clause::{Clause, Lit, push_clause_admitted};
        use super::super::dl_rules::DlRun;
        use crate::classify::numeric::tests::measure;
        use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

        let f = fixture();
        let mut dl = DlRun::new(false, Default::default());
        let ctx: Contexts = (0..f.size).map(|_| OnceLock::new()).collect();

        // Pre-populate slot 0 so segment 0 already exists.
        let c0 = Clause::new(vec![Lit::x(1)], vec![Lit::x(2)]);
        let _ = dl.table.push(c0);
        dl.table.sync_unadmitted_on_begin_run();

        // 1. Deferred payload construction in existing segment with ZERO headroom:
        //    must perform 0 allocations inside `make` and leave `next` ID unchanged!
        {
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: Some(100),
                cancelled: None,
                charge: None,
                base_memory: 100,
                base_queued: 0,
                peak_memory: 100,
                paid_memory: 100,
                dynamic: None,
                dl: Some(&dl),
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let (mut l, mut w, mut o, mut m) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut l,
                woke: &mut w,
                outbox: &mut o,
                marks: &mut m,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            let next_before = dl.table.len();
            let built = AtomicBool::new(false);
            let (res, sample) = measure(|| {
                push_clause_admitted(&mut out, 256, || {
                    built.store(true, Ordering::Relaxed);
                    Clause::new(vec![Lit::x(3); 32], vec![Lit::x(4); 32])
                })
            });
            assert_eq!(res, None);
            assert!(
                !built.load(Ordering::Relaxed),
                "make closure must not run on refusal"
            );
            assert_eq!(
                sample.events, 0,
                "refused push_clause_admitted must allocate 0 bytes"
            );
            assert_eq!(
                dl.table.len(),
                next_before,
                "next ID must stay unchanged on refusal"
            );
        }

        // 2. Segment-boundary refusal + panicking top-up refund on `Table`:
        //    fill slots up to 1023 so slot 1024 crosses the segment boundary.
        while dl.table.len() < 1024 {
            let _ = dl.table.push(Clause::new(vec![Lit::x(1)], vec![Lit::x(2)]));
        }
        dl.table.sync_unadmitted_on_begin_run();
        {
            // Headroom allows clause payload (32 B) but NOT the new segment (~32 KiB).
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: Some(1024),
                cancelled: None,
                charge: None,
                base_memory: 100,
                base_queued: 0,
                peak_memory: 100,
                paid_memory: 100,
                dynamic: None,
                dl: Some(&dl),
                partial: false,
                steps: false,
            };
            let run = run(&f.ix, &ctx, &b);
            run.set_queued(0);
            let (mut l, mut w, mut o, mut m) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let mut out = Out {
                run: &run,
                me: f.root,
                local: &mut l,
                woke: &mut w,
                outbox: &mut o,
                marks: &mut m,
                pending: false,
                sent: 0,
                work: 0,
                kept: 0,
                wake_split: false,
                already_panicking: std::thread::panicking(),
                meter: Default::default(),
            };
            let bytes_before = dl.table.bytes();
            let (res, sample) = measure(|| {
                push_clause_admitted(&mut out, 32, || {
                    Clause::new(vec![Lit::x(5)], vec![Lit::x(6)])
                })
            });
            assert_eq!(res, None);
            assert_eq!(
                sample.events, 0,
                "segment-boundary refusal must allocate zero segment"
            );
            assert_eq!(dl.table.len(), 1024);
            assert_eq!(dl.table.bytes(), bytes_before);
            assert_eq!(run.memory.load(Ordering::Relaxed), 100);
        }

        // 3. `Dynamic::intern_with_budget` panicking second top-up refunds first grant cleanly.
        #[derive(Debug, PartialEq, Eq)]
        struct TopupBoom;
        {
            let mut dyn_tbl = Dynamic::new(100);
            // Fill slots 0..1023 so slot 1024 crosses the Dynamic segment boundary!
            for i in 0..1024u32 {
                let _ = dyn_tbl.intern(&[i, i + 10_000]);
            }
            dyn_tbl.sync_unadmitted_on_begin_run();
            let len_before = dyn_tbl.len();
            let bytes_before = dyn_tbl.bytes();

            struct PanicSecondBudget {
                calls: usize,
                net_committed: usize,
                paid: usize,
            }
            impl DynamicBudget for PanicSecondBudget {
                fn admit(&mut self, bytes: usize) -> bool {
                    self.calls += 1;
                    if self.calls == 1 {
                        self.net_committed += bytes;
                        self.paid += bytes;
                        true
                    } else {
                        panic_any(TopupBoom);
                    }
                }
                fn credit(&mut self, bytes: usize) {
                    self.net_committed -= bytes;
                }
                fn on_overflow(&mut self) {}
            }
            let budget = PanicSecondBudget {
                calls: 0,
                net_committed: 0,
                paid: 0,
            };
            // First: verify single-call refusal at segment boundary allocates 0 bytes.
            struct RefuseBudget;
            impl DynamicBudget for RefuseBudget {
                fn admit(&mut self, _: usize) -> bool {
                    false
                }
                fn credit(&mut self, _: usize) {}
                fn on_overflow(&mut self) {}
            }
            let mut rb = RefuseBudget;
            let (res, sample) = measure(|| dyn_tbl.intern_with_budget(&[99_998, 99_999], &mut rb));
            assert_eq!(res, None);
            assert_eq!(
                sample.events, 0,
                "Dynamic segment refusal must allocate 0 bytes"
            );
            assert_eq!(dyn_tbl.len(), len_before);
            assert_eq!(dyn_tbl.bytes(), bytes_before);

            // Second: simulate a concurrent writer filling the last slot (1023 -> 1024)
            // between pass 1 prediction and `alloc_lock` acquisition, so `intern_with_budget`
            // calls `admit` a second time for the segment top-up, and panics on call 2!
            let mut dyn_tbl2 = Dynamic::new(100);
            for i in 0..1023u32 {
                let _ = dyn_tbl2.intern(&[i, i + 20_000]);
            }
            dyn_tbl2.sync_unadmitted_on_begin_run();
            struct RaceTopupBudget<'a> {
                tbl: &'a Dynamic,
                calls: usize,
                net_committed: usize,
                paid: usize,
            }
            impl DynamicBudget for RaceTopupBudget<'_> {
                fn admit(&mut self, bytes: usize) -> bool {
                    self.calls += 1;
                    if self.calls == 1 {
                        self.net_committed += bytes;
                        self.paid += bytes;
                        // Concurrent writer takes slot 1023 before we acquire `alloc_lock`!
                        let _ = self.tbl.intern(&[88_000, 88_001]);
                        true
                    } else {
                        panic_any(TopupBoom);
                    }
                }
                fn credit(&mut self, bytes: usize) {
                    self.net_committed -= bytes;
                }
                fn on_overflow(&mut self) {}
            }
            let mut rtb = RaceTopupBudget {
                tbl: &dyn_tbl2,
                calls: 0,
                net_committed: 0,
                paid: 0,
            };
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let _ = dyn_tbl2.intern_with_budget(&[99_000, 99_001], &mut rtb);
            }))
            .unwrap_err();
            assert_eq!(caught.downcast_ref::<TopupBoom>(), Some(&TopupBoom));
            assert_eq!(
                rtb.calls, 2,
                "must have triggered segment-boundary top-up on call 2"
            );
            assert_eq!(
                rtb.net_committed, 0,
                "panicking second top-up must refund first grant completely"
            );
            assert!(
                rtb.paid > 0,
                "prior successful pool payment must remain in paid"
            );
            assert_eq!(dyn_tbl2.len(), 1024, "failed writer must publish no ID");
            let _ = budget.calls;
        }

        // 4. `Table::push_clause_admitted` panicking second top-up refunds first grant cleanly.
        {
            let mut dl_t = DlRun::new(false, Default::default());
            for _ in 0..1023 {
                let _ = dl_t
                    .table
                    .push(Clause::new(vec![Lit::x(1)], vec![Lit::x(2)]));
            }
            dl_t.table.sync_unadmitted_on_begin_run();
            let charge_calls = std::sync::atomic::AtomicUsize::new(0);
            let charge_cb = |more: usize| -> bool {
                let n = charge_calls.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 {
                    assert!(more > 0);
                    // Concurrent writer claims slot 1023 so the next attempt crosses 1024.
                    let _ = dl_t
                        .table
                        .push(Clause::new(vec![Lit::x(9)], vec![Lit::x(10)]));
                    true
                } else {
                    panic_any(TopupBoom);
                }
            };
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: Some(&charge_cb),
                base_memory: 100,
                base_queued: 0,
                peak_memory: 100,
                paid_memory: 100,
                dynamic: None,
                dl: Some(&dl_t),
                partial: false,
                steps: false,
            };
            let run_t = run(&f.ix, &ctx, &b);
            run_t.set_queued(0);
            let (mut l, mut w, mut o, mut m) = (
                Vec::new(),
                VecDeque::new(),
                Outbox::default(),
                Marks::default(),
            );
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let mut out = Out {
                    run: &run_t,
                    me: f.root,
                    local: &mut l,
                    woke: &mut w,
                    outbox: &mut o,
                    marks: &mut m,
                    pending: false,
                    sent: 0,
                    work: 0,
                    kept: 0,
                    wake_split: false,
                    already_panicking: std::thread::panicking(),
                    meter: Default::default(),
                };
                let _ = push_clause_admitted(&mut out, 32, || {
                    Clause::new(vec![Lit::x(7)], vec![Lit::x(8)])
                });
            }))
            .unwrap_err();
            assert_eq!(caught.downcast_ref::<TopupBoom>(), Some(&TopupBoom));
            assert_eq!(
                charge_calls.load(Ordering::Relaxed),
                2,
                "Table top-up must invoke charge twice across segment boundary"
            );
            assert_eq!(
                dl_t.table.len(),
                1024,
                "failed Table writer must publish no slot 1024"
            );
            let ledger = run_t.admission.lock();
            assert_eq!(
                ledger.committed, 100,
                "panicking second Table top-up must refund first grant completely"
            );
            assert!(
                ledger.paid > 100,
                "prior successful pool payment must remain in paid"
            );
        }
    }

    /// Real production-path barrier race for `Run::try_probe_split` (Sol r1 P2 #1 +
    /// Neon r1 NB1):
    /// 1. Worker A validates liveness under `root_st`, pauses inside the critical section
    ///    before `publish_split_stop`, proving a concurrent mutator cannot enter `root_st`
    ///    until AFTER `STOP_SPLIT` and `slot.winner` are committed.
    /// 2. Mutator then kills the clause and rescans/clears `slot.best`; `winner` survives.
    /// 3. When a rescan in `EagerPureThenProbe` mode downgrades from prio 2 to prio 1 while
    ///    `dl.work() < dl.split_probe()`, `try_probe_split` refreshes `best` and does NOT
    ///    publish `STOP_SPLIT`.
    #[test]
    fn try_probe_split_barrier_race_holds_root_lock_through_cas_and_rechecks_threshold() {
        use super::super::dl_clause::{Clause, Made, RTerm, XLit};
        use super::super::dl_root::rescan_split_cand;
        use super::super::dl_rules::{DlRun, DlSt, SplitCand, SplitMode};
        use crate::classify::{Limits, Saturation};

        // Build a minimal rooted Index so `ix.dl.root` is `Some(root_ex)`.
        let ofn = "Prefix(:=<http://example.org/p#>)\nOntology(<http://example.org/p>\n  ClassAssertion(ObjectOneOf(:a :b) :a)\n  SubClassOf(:A ObjectUnionOf(:B :C))\n)";
        let doc = crate::ofn_read::parse(ofn).unwrap();
        let refs: Vec<&crate::model::AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let limits = Limits {
            threads: 1,
            rooted: true,
            ..Limits::default()
        };
        let _ = sat.saturate(&refs, None, &limits).unwrap();
        let ix = sat.index.as_ref().expect("saturated index");
        let root_ex = ix.dl.as_deref().and_then(|d| d.root).expect("rooted index");
        let n_ctx = sat.interner.len();

        // 1. Barrier race on production `Run::try_probe_split`.
        {
            let ctx: Contexts = (0..n_ctx).map(|_| OnceLock::new()).collect();
            let mut dl = DlRun::new(false, Default::default());
            dl.configure_split(
                SplitMode::ProbeOnly,
                10,
                7,
                vec![0, 1].into_boxed_slice(),
                Vec::new().into_boxed_slice(),
            );
            dl.count(10);
            let mk = |xl: XLit| match dl.lits.lit(xl, |_| None) {
                Made::Lit(l) => l,
                other => panic!("expected literal, got {other:?}"),
            };
            let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
            let atom = mk(XLit::Atom(10, RTerm::C(0)));
            let mut dl_st = DlSt::default();
            let _ = dl_st.store.add(Clause::new(Vec::new(), vec![eq01, atom]));
            let cand = SplitCand {
                epoch: 7,
                prio: 1,
                head_len: 2,
                rank_lo: 0,
                rank_hi: 1,
                u_id: 0,
                v_id: 1,
                clause_id: 0,
            };
            dl.record_split_cand(cand);
            let root_box = Box::new(Ctx::default());
            {
                let mut st = root_box.st.lock();
                st.extra = Some(Box::new(Extra {
                    dl: Some(Box::new(dl_st)),
                    ..Extra::default()
                }));
            }
            let _ = ctx[root_ex as usize].set(root_box);
            let b = Bounds {
                threads: 2,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: None,
                base_memory: 0,
                base_queued: 0,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: Some(&dl),
                partial: false,
                steps: false,
            };
            let run_obj = run(ix, &ctx, &b);
            let (tx_in, rx_in) = std::sync::mpsc::channel::<()>();
            let (tx_go, rx_go) = std::sync::mpsc::channel::<()>();
            struct ReleaseOnDrop(Option<std::sync::mpsc::Sender<()>>);
            impl ReleaseOnDrop {
                fn release(&mut self) {
                    if let Some(tx) = self.0.take() {
                        let _ = tx.send(());
                    }
                }
            }
            impl Drop for ReleaseOnDrop {
                fn drop(&mut self) {
                    self.release();
                }
            }
            std::thread::scope(|s| {
                let run_ref = &run_obj;
                let worker_a = s.spawn(move || {
                    super::with_probe_publish_hook(
                        move || {
                            let _ = tx_in.send(());
                            let _ = rx_go.recv_timeout(std::time::Duration::from_secs(5));
                        },
                        || run_ref.try_probe_split(),
                    );
                });

                // Always release Worker A before asserting so a regression panic can never
                // deadlock `std::thread::scope`'s join.
                let mut release_a = ReleaseOnDrop(Some(tx_go));
                let entered = rx_in
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .is_ok();
                let root_ctx = ctx[root_ex as usize].get().unwrap();
                let lock_held_in_hook = root_ctx.st.try_lock().is_none();
                let stopped_before_cas = run_obj.stopped();
                // Release Worker A to commit winner + publish_split_stop and drop root_st.
                release_a.release();
                worker_a.join().unwrap();

                assert!(
                    entered,
                    "try_probe_split did not enter publish hook in time"
                );
                assert!(
                    lock_held_in_hook,
                    "try_probe_split must hold root_st across liveness check and publication"
                );
                assert!(
                    !stopped_before_cas,
                    "STOP_SPLIT must not be published before critical-section CAS"
                );
                // Mutator enters `root_st` immediately after Worker A releases it.
                let mut st = root_ctx.st.lock();
                assert_eq!(
                    run_obj.stop.load(Ordering::Acquire),
                    STOP_SPLIT,
                    "STOP_SPLIT must already be published before root_st is released"
                );
                let x = st.extra.as_mut().unwrap().dl.as_mut().unwrap();
                x.store.clauses[0].set_dead_for_test(true);
                let rescanned = rescan_split_cand(ix, x, &dl, &mut || true);
                assert!(rescanned.is_none());
                {
                    let mut slot = dl.split_slot.lock();
                    dl.refresh_split_best_locked(&mut slot, rescanned);
                    assert!(slot.best.is_none());
                    assert_eq!(slot.winner, Some(cand));
                }
                drop(st);
            });
            assert_eq!(dl.take_winning_split(), Some(cand));
        }

        // 2. Rescan downgrading prio 2 -> prio 1 while `work < split_probe` in
        //    `EagerPureThenProbe` mode must refresh `best` and NOT publish `STOP_SPLIT`.
        {
            let ctx: Contexts = (0..n_ctx).map(|_| OnceLock::new()).collect();
            let mut dl = DlRun::new(false, Default::default());
            dl.configure_split(
                SplitMode::EagerPureThenProbe,
                1000,
                9,
                vec![0, 1, 2].into_boxed_slice(),
                Vec::new().into_boxed_slice(),
            );
            dl.count(10); // strictly below probe=1000
            let mk = |xl: XLit| match dl.lits.lit(xl, |_| None) {
                Made::Lit(l) => l,
                other => panic!("expected literal, got {other:?}"),
            };
            let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
            let eq02 = mk(XLit::Eq(RTerm::C(0), RTerm::C(2)));
            let atom = mk(XLit::Atom(10, RTerm::C(0)));
            let mut dl_st = DlSt::default();
            let _ = dl_st.store.add(Clause::new(Vec::new(), vec![eq01, eq02]));
            let _ = dl_st.store.add(Clause::new(Vec::new(), vec![eq01, atom]));
            assert_eq!(dl_st.store.clauses.len(), 2);
            // Slot 0 (prio 2) is dead; slot 1 (prio 1 mixed) is live.
            dl_st.store.clauses[0].set_dead_for_test(true);
            dl.record_split_cand(SplitCand {
                epoch: 9,
                prio: 2,
                head_len: 2,
                rank_lo: 0,
                rank_hi: 1,
                u_id: 0,
                v_id: 1,
                clause_id: 0,
            });
            assert!(
                dl.split_probe_reached(),
                "stale prio-2 hint triggers probe entry"
            );
            let root_box = Box::new(Ctx::default());
            {
                let mut st = root_box.st.lock();
                st.extra = Some(Box::new(Extra {
                    dl: Some(Box::new(dl_st)),
                    ..Extra::default()
                }));
            }
            let _ = ctx[root_ex as usize].set(root_box);
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: None,
                base_memory: 0,
                base_queued: 0,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: Some(&dl),
                partial: false,
                steps: false,
            };
            let run_obj = run(ix, &ctx, &b);
            run_obj.try_probe_split();
            assert!(
                !run_obj.stopped(),
                "downgraded prio-1 rescan below probe threshold must not publish STOP_SPLIT"
            );
            assert_eq!(dl.best_split_prio.load(Ordering::Acquire), 1);
            let slot = dl.split_slot.lock();
            assert_eq!(slot.best.map(|c| c.prio), Some(1));
            assert!(slot.winner.is_none());
        }

        // 3. Fast-path stale-priority probe race (Sol r2 P2 #1 / Neon r2 NB1):
        //    Worker A passes `split_probe_reached()` on a stale prio-2 hint while
        //    `work < split_probe`, waits for `root_st`, and sees a live prio-1 `slot.best`
        //    after Worker B downgraded it. Fast path must check the threshold on the locked
        //    candidate and NOT publish `STOP_SPLIT`.
        {
            let ctx: Contexts = (0..n_ctx).map(|_| OnceLock::new()).collect();
            let mut dl = DlRun::new(false, Default::default());
            dl.configure_split(
                SplitMode::EagerPureThenProbe,
                1000,
                11,
                vec![0, 1].into_boxed_slice(),
                Vec::new().into_boxed_slice(),
            );
            dl.count(10); // strictly below probe=1000
            let mk = |xl: XLit| match dl.lits.lit(xl, |_| None) {
                Made::Lit(l) => l,
                other => panic!("expected literal, got {other:?}"),
            };
            let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
            let atom = mk(XLit::Atom(10, RTerm::C(0)));
            let mut dl_st = DlSt::default();
            let _ = dl_st.store.add(Clause::new(Vec::new(), vec![eq01, atom]));
            // Put a live prio-1 candidate in `slot.best` while the lock-free hint still
            // reports prio 2 (simulating Worker A entering before Worker B's downgrade).
            dl.record_split_cand(SplitCand {
                epoch: 11,
                prio: 1,
                head_len: 2,
                rank_lo: 0,
                rank_hi: 1,
                u_id: 0,
                v_id: 1,
                clause_id: 0,
            });
            dl.best_split_prio.store(2, Ordering::Release);
            assert!(
                dl.split_probe_reached(),
                "stale prio-2 hint lets Worker A enter try_probe_split below split_probe"
            );
            let root_box = Box::new(Ctx::default());
            {
                let mut st = root_box.st.lock();
                st.extra = Some(Box::new(Extra {
                    dl: Some(Box::new(dl_st)),
                    ..Extra::default()
                }));
            }
            let _ = ctx[root_ex as usize].set(root_box);
            let b = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: None,
                charge: None,
                base_memory: 0,
                base_queued: 0,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: Some(&dl),
                partial: false,
                steps: false,
            };
            let run_obj = run(ix, &ctx, &b);
            run_obj.try_probe_split();
            assert!(
                !run_obj.stopped(),
                "fast path must not publish STOP_SPLIT for live prio-1 candidate below split_probe"
            );
            let slot = dl.split_slot.lock();
            assert_eq!(slot.best.map(|c| c.prio), Some(1));
            assert!(slot.winner.is_none());
        }
    }
}

#[cfg(test)]
mod numeric_resource_tests {
    use super::*;
    use crate::classify::numeric::tests::measure;
    use crate::classify::{Limits, Saturation};

    struct DataSink {
        admit: bool,
        held: usize,
    }
    impl Sink for DataSink {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn reserve_data(&mut self, bytes: usize) -> bool {
            if self.admit {
                self.held += bytes;
            }
            self.admit
        }
        fn release_data(&mut self, bytes: usize) {
            self.held -= bytes;
        }
    }
    #[test]
    fn functional_group_refusal_precedes_box_vector_and_handle_storage() {
        let doc = crate::ofn_read::parse(include_str!(
            "../../tests/fixtures/precision663/functional-equal.ofn"
        ))
        .unwrap();
        let refs: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&refs, None, &Limits::default()).unwrap();
        let ix = sat.index.as_ref().unwrap();
        let (role, value) = sat
            .interner
            .nodes
            .iter()
            .find_map(|n| match n {
                Node::DataSome(r, w)
                    if !ix.roles.functional(*r).is_empty()
                        && ix.vals[*w as usize].single().is_some() =>
                {
                    Some((*r, *w))
                }
                _ => None,
            })
            .unwrap();
        let mut state = State::default();
        let mut sink = DataSink {
            admit: false,
            held: 0,
        };
        let (_, stats) = measure(|| functional(ix, &mut state, role, value, &mut sink));
        assert_eq!(stats.events, 0);
        assert!(state.extra.is_none());
        let retained = sat.interner.ranges.ledger.as_ref().unwrap().bytes();
        sink.admit = true;
        functional(ix, &mut state, role, value, &mut sink);
        assert_eq!(sink.held, state.bytes());
        assert_eq!(state.extra.as_ref().unwrap().groups.len(), 1);
        assert_eq!(
            sat.interner.ranges.ledger.as_ref().unwrap().bytes(),
            retained
        );
    }
}

#[cfg(test)]
mod horn_delivery_tests {
    //! The delivery orders behind the review of roadmap item 692 (F24, "The Horn rules
    //! with individuals"): a Horn successor made after its source became real, a member
    //! registering after its individual has loops and Horn successors, and the filler of
    //! a counted loop arriving last. A saturation's order of activation does not pin these
    //! down, so each test delivers the conclusions to one context in a chosen order and
    //! checks what the context sends, against the other orders of the same conclusions.
    use super::*;
    use crate::classify::horn;
    use crate::classify::index::{self, Axioms, Interner, RoleName};
    use crate::model::{AxiomKind, Class, ObjectProperty};

    const EX: &str = "http://ex.org/delivery#";

    struct Fixture {
        ix: Index,
        it: Interner,
    }

    impl Fixture {
        /// The index of an ontology, through the EL normalization and then the Horn
        /// normalization of what it left out, as the classifier builds it.
        fn new(body: &str) -> Fixture {
            let doc = crate::ofn_read::parse(&format!(
                "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
            ))
            .unwrap();
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let mut outside: Vec<&AxiomKind> = Vec::new();
            for a in &doc.axioms {
                if index::normalize(&a.kind, &mut it, &mut ax).is_some() {
                    outside.push(&a.kind);
                }
            }
            let taken = horn::normalize(&outside, &mut it, &mut ax, None, &|| false).unwrap();
            assert!(taken.iter().all(|t| *t), "the Horn rules take every axiom");
            ax.classes.extend(it.met_classes());
            let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
            assert!(ix.horn.is_some(), "the index has the Horn rules");
            Fixture { ix, it }
        }

        fn class(&self, name: &str) -> Ex {
            self.it
                .class_ex(&Class::new(format!("{EX}{name}")))
                .unwrap()
        }

        fn role(&self, name: &str) -> Role {
            self.it
                .role_id(&RoleName::Object(ObjectProperty::new(format!(
                    "{EX}{name}"
                ))))
                .unwrap()
        }

        /// The at-most restriction among the told subsumers of `e`, with its role and its
        /// filler as the index holds them.
        fn at_most_of(&self, e: Ex) -> (Ex, Role, Ex) {
            let h = self.ix.head(e);
            for &d in self.ix.told_of(h) {
                if let Node::AtMost1(s, b) = self.ix.head(d).node {
                    return (d, s, b);
                }
            }
            panic!("no at-most restriction among the told subsumers");
        }

        fn nominal(&self) -> Ex {
            let mut noms = self.it.nominals();
            let n = noms.next().expect("one individual");
            assert!(noms.next().is_none(), "one individual");
            n
        }
    }

    #[derive(Default)]
    struct Recording {
        sent: Vec<(Ex, Concl)>,
        local: Vec<Concl>,
    }

    impl Sink for Recording {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, c: Concl) {
            self.local.push(c);
        }
        /// every context here stands for one named expression
        fn core(&self, _ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.push(e);
        }
    }

    /// Delivers the conclusions to the context in order and returns what each one made the
    /// context send.
    fn deliver(f: &Fixture, me: Ex, seq: &[Concl]) -> Vec<Recording> {
        let mut st = State::default();
        seq.iter()
            .map(|&c| {
                let mut out = Recording::default();
                apply_rules::<_, HornFull>(&f.ix, me, &mut st, c, &mut out);
                out
            })
            .collect()
    }

    fn sent_to(outs: &[Recording], to: Ex, c: Concl) -> usize {
        outs.iter()
            .flat_map(|o| o.sent.iter())
            .filter(|&&(t, d)| t == to && d == c)
            .count()
    }

    fn local(outs: &[Recording], c: Concl) -> usize {
        outs.iter()
            .flat_map(|o| o.local.iter())
            .filter(|&&d| d == c)
            .count()
    }

    /// Finding 2 of the implementation review: a Horn successor that R3, R5 or R6 makes
    /// after its source became real learns that the source is real, as a successor made
    /// before does when the source becomes real.
    #[test]
    fn a_horn_successor_of_a_real_source_learns_the_source_is_real_in_either_order() {
        // the at-most restriction counts a predecessor linked by r, so the link carries
        // the realness of its source (roadmap item 1025)
        let f = Fixture::new(
            "SubClassOf(:M ObjectSomeValuesFrom(:r :N))
             SubClassOf(:N ObjectAllValuesFrom(:s :N))
             SubClassOf(:N ObjectMaxCardinality(1 :s))
             SubObjectPropertyOf(ObjectInverseOf(:r) :s)
             ClassAssertion(:M :a)",
        );
        let (m, n, r) = (f.class("M"), f.class("N"), f.role("r"));
        let real_first = [Concl::Real(REAL_ROOT), Concl::Succ(r, n)];
        let succ_first = [Concl::Succ(r, n), Concl::Real(REAL_ROOT)];
        for (name, seq) in [
            ("real first", &real_first),
            ("successor first", &succ_first),
        ] {
            let outs = deliver(&f, m, seq);
            assert_eq!(sent_to(&outs, n, Concl::Back(m, r)), 1, "{name}: the link");
            assert_eq!(
                sent_to(&outs, n, Concl::Real(m)),
                1,
                "{name}: the successor is real"
            );
            assert_eq!(
                sent_to(&outs, n, Concl::RealBack(m)),
                1,
                "{name}: the successor learns the source is real"
            );
            // the message comes with the step that completes the pair
            assert_eq!(
                sent_to(&outs[..1], n, Concl::RealBack(m)),
                0,
                "{name}: not before"
            );
        }
    }

    /// Finding 3 of the implementation review: a context that registers as a member of an
    /// individual after the individual's context has loops and Horn successors takes
    /// them, as a member registered before takes them as they come.
    #[test]
    fn a_member_that_registers_late_takes_the_loops_and_horn_successors() {
        let f = Fixture::new(
            "ClassAssertion(:C :a)
             SubClassOf(:C ObjectHasSelf(:l))
             SubClassOf(:C ObjectSomeValuesFrom(:r :N))
             SubObjectPropertyOf(ObjectInverseOf(:r) :s)",
        );
        let (a, k, n) = (f.nominal(), f.class("C"), f.class("N"));
        let (l, r) = (f.role("l"), f.role("r"));
        let member_last = [Concl::Loop(l), Concl::Succ(r, n), Concl::Nom(k)];
        let member_first = [Concl::Nom(k), Concl::Loop(l), Concl::Succ(r, n)];
        for (name, seq) in [
            ("member last", &member_last),
            ("member first", &member_first),
        ] {
            let outs = deliver(&f, a, seq);
            assert_eq!(sent_to(&outs, k, Concl::Loop(l)), 1, "{name}: the loop");
            assert_eq!(
                sent_to(&outs, k, Concl::Succ(r, n)),
                1,
                "{name}: the successor"
            );
        }
        // the late member takes both in the step it registers
        let outs = deliver(&f, a, &member_last);
        assert_eq!(sent_to(&outs[..2], k, Concl::Loop(l)), 0);
        assert_eq!(sent_to(&outs[..2], k, Concl::Succ(r, n)), 0);
    }

    /// Finding 4 of the implementation review: a loop that an at-most restriction of a
    /// singular context counts, beside a real predecessor the restriction counts, makes R7
    /// identify the predecessor with the context, whichever of the filler, the loop and
    /// the restriction the context learns last. The filler last is the order the round-1
    /// probe did not reach.
    #[test]
    fn r7_identifies_a_real_predecessor_with_a_counted_loop_whatever_comes_last() {
        let f = Fixture::new(
            "SubClassOf(:M ObjectMaxCardinality(1 :s :B))
             SubClassOf(:M ObjectHasSelf(:l))
             SubObjectPropertyOf(:l :s)
             SubObjectPropertyOf(ObjectInverseOf(:r) :s)
             SubClassOf(:P ObjectSomeValuesFrom(:r :M))
             ClassAssertion(:B :a)",
        );
        let (m, p) = (f.class("M"), f.class("P"));
        let (r, l) = (f.role("r"), f.role("l"));
        let (at_most, _, b) = f.at_most_of(m);
        assert!(
            f.ix.horn.as_ref().unwrap().is(b, HornIx::FILLER),
            "the filler is marked"
        );
        let filler_last = [
            Concl::Singular,
            Concl::Sub(at_most),
            Concl::Back(p, r),
            Concl::PredIn(p, b),
            Concl::RealBack(p),
            Concl::Loop(l),
            Concl::Sub(b),
        ];
        let loop_last = [
            Concl::Singular,
            Concl::Sub(at_most),
            Concl::Back(p, r),
            Concl::PredIn(p, b),
            Concl::RealBack(p),
            Concl::Sub(b),
            Concl::Loop(l),
        ];
        let restriction_last = [
            Concl::Singular,
            Concl::Back(p, r),
            Concl::PredIn(p, b),
            Concl::RealBack(p),
            Concl::Loop(l),
            Concl::Sub(b),
            Concl::Sub(at_most),
        ];
        for (name, seq) in [
            ("filler last", &filler_last),
            ("loop last", &loop_last),
            ("restriction last", &restriction_last),
        ] {
            let outs = deliver(&f, m, seq);
            let before = &outs[..seq.len() - 1];
            assert_eq!(
                sent_to(before, p, Concl::Same(m)),
                0,
                "{name}: nothing before the last step"
            );
            assert_eq!(
                local(before, Concl::Same(p)),
                0,
                "{name}: nothing before the last step"
            );
            assert_eq!(
                sent_to(&outs, p, Concl::Same(m)),
                1,
                "{name}: the predecessor is told"
            );
            assert_eq!(
                local(&outs, Concl::Same(p)),
                1,
                "{name}: the context is told"
            );
            // R6 also makes the predecessor the instance, with the loops
            assert_eq!(
                sent_to(&outs, p, Concl::Loop(l)),
                1,
                "{name}: R6 gives the loop"
            );
            assert_eq!(
                sent_to(&outs, p, Concl::Sub(m)),
                1,
                "{name}: R6 gives the conjunction"
            );
        }
    }

    /// Roadmap item 1025: the table of the roles whose links no at-most restriction
    /// counts from the successor's side follows the restrictions of the index, a subrole
    /// of a counted role included, and a role past its end counts.
    #[test]
    fn the_roles_whose_links_carry_realness_are_those_an_at_most_restriction_counts() {
        let f = Fixture::new(
            "SubClassOf(:N ObjectMaxCardinality(1 :s))
             SubObjectPropertyOf(ObjectInverseOf(:r) :s)
             SubObjectPropertyOf(:p :r)
             SubObjectPropertyOf(ObjectInverseOf(:q) :t)
             SubClassOf(:M ObjectSomeValuesFrom(:r :N))
             SubClassOf(:M ObjectSomeValuesFrom(:q :N))
             SubClassOf(:M ObjectSomeValuesFrom(:p :N))
             SubClassOf(:M ObjectSomeValuesFrom(:s :N))
             ClassAssertion(:M :a)",
        );
        let h = f.ix.horn.as_ref().unwrap();
        assert!(h.counts_back(f.role("r")), "r⁻ is under s");
        assert!(h.counts_back(f.role("p")), "p⁻ is under r⁻, under s");
        assert!(!h.counts_back(f.role("q")), "q⁻ is under t only");
        assert!(
            !h.counts_back(f.role("s")),
            "s⁻ is under no restriction's role"
        );
        assert!(h.counts_back(Role::MAX - 2), "a role past the table counts");
    }

    /// Roadmap item 1025: a real source tells a successor that it is real along a link
    /// that an at-most restriction counts, whichever of the realness and the link comes
    /// first, and not along a link that none counts. Both successors learn that they are
    /// real.
    #[test]
    fn a_real_source_tells_only_a_counted_successor_that_it_is_real_in_either_order() {
        let f = Fixture::new(
            "SubClassOf(:N ObjectMaxCardinality(1 :s))
             SubClassOf(:N ObjectAllValuesFrom(:s :N))
             SubObjectPropertyOf(ObjectInverseOf(:r) :s)
             SubObjectPropertyOf(ObjectInverseOf(:q) :t)
             SubClassOf(:M ObjectSomeValuesFrom(:r :N))
             SubClassOf(:M ObjectSomeValuesFrom(:q :O))
             ClassAssertion(:M :a)",
        );
        let (m, n, o) = (f.class("M"), f.class("N"), f.class("O"));
        let (r, q) = (f.role("r"), f.role("q"));
        let filtered = true;
        let orders = [
            [Concl::Real(REAL_ROOT), Concl::Succ(r, n), Concl::Succ(q, o)],
            [Concl::Succ(r, n), Concl::Succ(q, o), Concl::Real(REAL_ROOT)],
            [Concl::Succ(q, o), Concl::Real(REAL_ROOT), Concl::Succ(r, n)],
        ];
        for seq in &orders {
            let outs = deliver(&f, m, seq);
            assert_eq!(sent_to(&outs, n, Concl::Real(m)), 1, "{seq:?}: n is real");
            assert_eq!(sent_to(&outs, o, Concl::Real(m)), 1, "{seq:?}: o is real");
            assert_eq!(
                sent_to(&outs, n, Concl::RealBack(m)),
                1,
                "{seq:?}: the counted link carries the realness"
            );
            assert_eq!(
                sent_to(&outs, o, Concl::RealBack(m)),
                usize::from(!filtered),
                "{seq:?}: the uncounted link carries none"
            );
        }
        // the rule of an existential restriction does the same for the told successors
        let (exist_r, exist_q) = {
            let mut r_ex = None;
            let mut q_ex = None;
            for &d in f.ix.told_of(f.ix.head(m)) {
                if let Node::Exist(s, _) = f.ix.head(d).node {
                    if s == r {
                        r_ex = Some(d);
                    } else if s == q {
                        q_ex = Some(d);
                    }
                }
            }
            (r_ex.unwrap(), q_ex.unwrap())
        };
        let (sn, so) = (f.ix.head(exist_r).succ, f.ix.head(exist_q).succ);
        let outs = deliver(
            &f,
            m,
            &[
                Concl::Real(REAL_ROOT),
                Concl::Sub(exist_r),
                Concl::Sub(exist_q),
            ],
        );
        assert_eq!(sent_to(&outs, sn, Concl::RealBack(m)), 1);
        assert_eq!(
            sent_to(&outs, so, Concl::RealBack(m)),
            usize::from(!filtered)
        );
        // a sink outside the global run, as a world's, still tells an individual or
        // owl:Thing that it is real
        assert_eq!(sent_to(&outs, sn, Concl::Real(m)), 1);
        assert_eq!(sent_to(&outs, so, Concl::Real(m)), 1);
    }

    /// Roadmap item 1025: the rule of an existential restriction at a real context tells
    /// an individual that it is real through a sink that does not answer for its run,
    /// such as a world's, since the individual can be one the global saturation never
    /// initialized.
    #[test]
    fn an_individual_successor_learns_it_is_real_outside_the_global_run() {
        let f = Fixture::new(
            "SubClassOf(:M ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
             SubClassOf(:M ObjectAllValuesFrom(:r :N))
             ClassAssertion(:N :b)",
        );
        let m = f.class("M");
        let exist =
            f.ix.told_of(f.ix.head(m))
                .iter()
                .copied()
                .find(|&d| matches!(f.ix.head(d).node, Node::Exist(..)))
                .unwrap();
        let a = f.ix.head(exist).succ;
        assert!(
            matches!(f.ix.head(a).node, Node::Nominal(_)),
            "the successor is a"
        );
        let outs = deliver(&f, m, &[Concl::Real(REAL_ROOT), Concl::Sub(exist)]);
        assert_eq!(sent_to(&outs, a, Concl::Real(m)), 1);
    }

    /// Roadmap item 1025: a singular context tells a predecessor that it is singular
    /// exactly when an at-most restriction counts it, in every order of the context
    /// becoming singular, the restriction, the links and the filler of the predecessor.
    #[test]
    fn a_singular_context_tells_each_counted_predecessor_once_in_every_order() {
        let f = Fixture::new(
            "SubClassOf(:M ObjectMaxCardinality(1 :s :B))
             SubObjectPropertyOf(ObjectInverseOf(:r) :s)
             SubObjectPropertyOf(ObjectInverseOf(:q) :t)
             SubClassOf(:P ObjectSomeValuesFrom(:r :M))
             SubClassOf(:X ObjectSomeValuesFrom(:q :M))
             SubClassOf(:Y ObjectSomeValuesFrom(:r :M))
             ClassAssertion(:B :a)",
        );
        let (m, p, x, y) = (f.class("M"), f.class("P"), f.class("X"), f.class("Y"));
        let (r, q) = (f.role("r"), f.role("q"));
        let (at_most, _, b) = f.at_most_of(m);
        let items = [
            Concl::Singular,
            Concl::Sub(at_most),
            Concl::Back(p, r),
            Concl::PredIn(p, b),
            Concl::Back(x, q),
            Concl::PredIn(x, b),
            Concl::Back(y, r),
        ];
        // every order of the seven, by the factorial number system
        let mut orders = 0;
        for k in 0..(1..=items.len()).product::<usize>() {
            let mut pool: Vec<Concl> = items.to_vec();
            let mut seq = Vec::with_capacity(items.len());
            let mut code = k;
            for left in (1..=items.len()).rev() {
                seq.push(pool.remove(code % left));
                code /= left;
            }
            let outs = deliver(&f, m, &seq);
            assert_eq!(
                sent_to(&outs, p, Concl::Singular),
                1,
                "{seq:?}: p is counted by r and holds B"
            );
            assert_eq!(
                sent_to(&outs, x, Concl::Singular),
                0,
                "{seq:?}: x is linked by q, which the restriction does not count"
            );
            assert_eq!(
                sent_to(&outs, y, Concl::Singular),
                0,
                "{seq:?}: y does not hold B"
            );
            // the message comes with the step that completes what counts p
            let last = [
                Concl::Singular,
                Concl::Sub(at_most),
                Concl::Back(p, r),
                Concl::PredIn(p, b),
            ]
            .iter()
            .map(|c| seq.iter().position(|d| d == c).unwrap())
            .max()
            .unwrap();
            assert_eq!(sent_to(&outs[..last], p, Concl::Singular), 0, "{seq:?}");
            orders += 1;
        }
        assert_eq!(orders, 5040);
    }
}

/// Left-linear composition of transitive roles (roadmap item 956).
#[cfg(test)]
mod linear_chain_tests {
    use super::*;
    use crate::classify::index::{Axioms, Interner, RoleName};
    use crate::model::{Class, ObjectProperty};

    /// The roles of a case: which are transitive, which are under which, and the other
    /// chains, by index.
    struct Case {
        roles: usize,
        transitive: &'static [usize],
        subs: &'static [(usize, usize)],
        chains: &'static [(usize, usize, usize)],
        /// the roles that should compose left-linearly
        linear: &'static [usize],
    }

    const CASES: &[Case] = &[
        // one transitive role
        Case {
            roles: 1,
            transitive: &[0],
            subs: &[],
            chains: &[],
            linear: &[0],
        },
        // a strict subrole of a transitive role composes with its links into the role
        Case {
            roles: 2,
            transitive: &[0],
            subs: &[(1, 0)],
            chains: &[],
            linear: &[0],
        },
        // equivalent roles, of which the first stays the least result
        Case {
            roles: 2,
            transitive: &[0],
            subs: &[(1, 0), (0, 1)],
            chains: &[],
            linear: &[0],
        },
        // a chain into the transitive role from other roles keeps it linear
        Case {
            roles: 3,
            transitive: &[0],
            subs: &[],
            chains: &[(1, 2, 0)],
            linear: &[0],
        },
        // a chain with the transitive role on its right into the role keeps it linear
        Case {
            roles: 2,
            transitive: &[0],
            subs: &[],
            chains: &[(1, 0, 0)],
            linear: &[0],
        },
        // and into the left role, as regulates ∘ part_of ⊑ regulates
        Case {
            roles: 2,
            transitive: &[0],
            subs: &[],
            chains: &[(1, 0, 1)],
            linear: &[0],
        },
        // but not into a third role that no chain composes again with the role
        Case {
            roles: 3,
            transitive: &[0],
            subs: &[],
            chains: &[(1, 0, 2)],
            linear: &[],
        },
        // a chain with the transitive role on its left keeps it linear, and two
        // transitive roles under a third
        Case {
            roles: 4,
            transitive: &[0, 2],
            subs: &[(0, 3), (2, 3)],
            chains: &[(0, 1, 1)],
            linear: &[0, 2],
        },
    ];

    struct Built {
        ix: Index,
        size: usize,
        classes: Vec<Ex>,
        roles: Vec<Role>,
    }

    /// The case's roles over `n` classes with pseudo-random existential restrictions,
    /// two thirds of them on the first role, and a negative existential over each role
    /// so that the links propagate a subsumer.
    fn build(case: &Case, n: usize, seed: u64) -> Built {
        let mut it = Interner::new();
        let classes: Vec<Ex> = (0..n)
            .map(|i| it.class(&Class::new(format!("urn:linear:C{i}"))))
            .collect();
        let roles: Vec<Role> = (0..case.roles)
            .map(|i| {
                it.role(RoleName::Object(ObjectProperty::new(format!(
                    "urn:linear:r{i}"
                ))))
            })
            .collect();
        let mut x = seed | 1;
        let mut next = move |m: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % m as u64) as usize
        };
        let mut subs = Vec::new();
        for _ in 0..3 * n {
            let (a, b) = (classes[next(n)], classes[next(n)]);
            let r = if next(3) < 2 {
                roles[0]
            } else {
                roles[next(case.roles)]
            };
            let e = it.node(Node::Exist(r, b));
            subs.push((a, e));
        }
        for (i, &r) in roles.iter().enumerate() {
            let goal = it.class(&Class::new(format!("urn:linear:G{i}")));
            let e = it.node(Node::Exist(r, classes[next(n)]));
            subs.push((e, goal));
        }
        let mut chains: Vec<(Vec<Role>, Role)> = case
            .transitive
            .iter()
            .map(|&t| (vec![roles[t], roles[t]], roles[t]))
            .collect();
        chains.extend(
            case.chains
                .iter()
                .map(|&(a, b, t)| (vec![roles[a], roles[b]], roles[t])),
        );
        let ax = Axioms {
            subs,
            role_subs: case
                .subs
                .iter()
                .map(|&(a, b)| (roles[a], roles[b]))
                .collect(),
            chains,
            ..Axioms::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        Built {
            ix,
            size: it.len(),
            classes,
            roles,
        }
    }

    /// What a saturation of every class leaves: each context's subsumers and backward
    /// links, sorted, and the forward links stored in all.
    /// A context's subsumers and backward links.
    type Held = (Vec<Ex>, Vec<(Role, Ex)>);

    fn saturated(b: &Built, threads: usize) -> (Vec<Held>, usize) {
        let ctx: Contexts = (0..b.size).map(|_| OnceLock::new()).collect();
        let bounds = Bounds {
            threads,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        };
        saturate(&b.ix, &ctx, &b.classes, &[], &[], &bounds).unwrap();
        let mut fwd = 0;
        let states = ctx
            .iter()
            .map(|c| {
                let Some(c) = c.get() else {
                    return (Vec::new(), Vec::new());
                };
                let st = c.st.lock();
                fwd += st.fwd.list.len();
                let mut subs: Vec<Ex> = st.subs.iter().copied().collect();
                subs.sort_unstable();
                let mut back: Vec<(Role, Ex)> = st
                    .back
                    .iter()
                    .flat_map(|(r, v)| v.list.iter().map(move |&e| (*r, e)))
                    .collect();
                back.sort_unstable();
                (subs, back)
            })
            .collect();
        (states, fwd)
    }

    #[test]
    fn transitive_roles_without_other_chains_on_their_right_are_linear() {
        for (i, case) in CASES.iter().enumerate() {
            let b = build(case, 4, 7);
            let want: Vec<bool> = (0..case.roles).map(|r| case.linear.contains(&r)).collect();
            let got: Vec<bool> = b
                .roles
                .iter()
                .map(|&r| b.ix.roles.linear[r as usize])
                .collect();
            assert_eq!(got, want, "case {i}");
        }
    }

    /// The rules applied one conclusion at a time with a sink that does not defer the
    /// products of links, as a world's does, to a fixpoint on one thread.
    fn immediate(b: &Built) -> Vec<Held> {
        struct Queue {
            me: Ex,
            out: Vec<(Ex, Concl)>,
        }
        impl Sink for Queue {
            fn send(&mut self, to: Ex, c: Concl) {
                self.out.push((to, c));
            }
            fn me(&mut self, c: Concl) {
                self.out.push((self.me, c));
            }
        }
        let mut states = vec![State::default(); b.size];
        let mut q = Queue {
            me: 0,
            out: Vec::new(),
        };
        let mut todo: VecDeque<(Ex, Concl)> = VecDeque::new();
        for &c in &b.classes {
            q.me = c;
            init(&b.ix, c, &mut states[c as usize], &[], &mut q);
            todo.extend(q.out.drain(..));
        }
        while let Some((e, c)) = todo.pop_front() {
            q.me = e;
            let st = &mut states[e as usize];
            if !st.init {
                init(&b.ix, e, st, &[], &mut q);
            }
            apply(&b.ix, e, st, c, &mut q);
            todo.extend(q.out.drain(..));
        }
        states
            .iter()
            .map(|st| {
                if !st.init {
                    return (Vec::new(), Vec::new());
                }
                let mut subs: Vec<Ex> = st.subs.iter().copied().collect();
                subs.sort_unstable();
                let mut back: Vec<(Role, Ex)> = st
                    .back
                    .iter()
                    .flat_map(|(r, v)| v.list.iter().map(move |&e| (*r, e)))
                    .collect();
                back.sort_unstable();
                (subs, back)
            })
            .collect()
    }

    /// The rules without the deferred flush give the same subsumers and backward links
    /// with left-linear composition as without it, and as the concurrent saturation.
    #[test]
    fn immediate_composition_stores_the_same_backward_links() {
        for (i, case) in CASES.iter().enumerate() {
            for seed in [3, 17] {
                let lin = build(case, 32, seed);
                let mut all = build(case, 32, seed);
                all.ix.roles.without_linear();
                let a = immediate(&lin);
                assert!(a == immediate(&all), "case {i} seed {seed}");
                assert!(
                    a == saturated(&lin, 1).0,
                    "case {i} seed {seed} against a run"
                );
            }
        }
    }

    /// A run that keeps the contexts of another compares the linear roles of the two
    /// indexes, since a kept context of a linear role lacks the forward links that a run
    /// without it composes with.
    #[test]
    fn indexes_with_other_linear_roles_do_not_share_their_contexts() {
        let a = build(&CASES[0], 8, 5);
        let mut b = build(&CASES[0], 8, 5);
        assert!(a.ix.same_tables(&b.ix) && b.ix.same_tables(&a.ix));
        b.ix.roles.without_linear();
        assert!(!a.ix.same_tables(&b.ix));
        assert!(!b.ix.same_tables(&a.ix));
    }

    /// The saturation with left-linear composition stores the subsumers and backward
    /// links of the one that composes every pair, on one thread and on several, with
    /// and without congested deliveries, and stores fewer forward links where a role is
    /// linear.
    #[test]
    fn left_linear_composition_stores_the_same_backward_links() {
        for (i, case) in CASES.iter().enumerate() {
            for seed in [3, 11, 29] {
                let lin = build(case, 48, seed);
                let mut all = build(case, 48, seed);
                all.ix.roles.without_linear();
                for threads in [1, 3] {
                    for congested in [false, true] {
                        ALWAYS_CONGESTED.set(congested);
                        let (a, fa) = saturated(&lin, threads);
                        let (b, fb) = saturated(&all, threads);
                        ALWAYS_CONGESTED.set(false);
                        let label = format!("case {i} seed {seed} {threads} threads {congested}");
                        assert!(a == b, "{label}");
                        assert!(fa <= fb, "{label}");
                        if !case.linear.is_empty() {
                            assert!(fa < fb, "{label}: {fa} against {fb}");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod subs_tests {
    use super::*;

    /// `has` matches every present member and rejects absent ones across every length
    /// around the four-element vector chunk boundary and `SUBS_LIST`.
    #[test]
    fn subs_has_all_chunk_boundaries() {
        for len in 0..=20u32 {
            let list: Vec<Ex> = (0..len).map(|i| 100 + i * 3).collect();
            for &x in &list {
                assert!(has(&list, x), "len={len} missing {x}");
            }
            for absent in [0, 99, 101, 102, 100 + len * 3, u32::MAX] {
                assert!(!has(&list, absent), "len={len} false hit {absent}");
            }
        }
        let mut subs = Subs::default();
        for i in 0..=(SUBS_LIST as u32 + 4) {
            let x = 50 + i * 2;
            assert!(!subs.contains(&x));
            assert!(subs.insert(x));
            assert!(!subs.insert(x));
            for j in 0..=i {
                assert!(subs.contains(&(50 + j * 2)));
            }
            assert!(!subs.contains(&(51 + i * 2)));
        }
    }
}

#[cfg(test)]
mod hot_loop_opt_tests {
    use super::*;
    use crate::classify::index::{Axioms, Index, Interner, RoleName};
    use crate::model::{Class, Individual, NamedIndividual, ObjectProperty};

    fn test_bounds(threads: usize) -> Bounds<'static> {
        Bounds {
            threads,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: None,
            partial: false,
            steps: false,
        }
    }

    #[test]
    fn proof_rows_sort_exactly_and_can_stop_mid_partition() {
        for n in [0, 1, 12, 13, 32, 129, 4096] {
            let mut row: Vec<Ex> = (0..n).map(|x: Ex| x.wrapping_mul(0x9e37_79b9)).collect();
            let mut expected = row.clone();
            expected.sort_unstable();
            for depth in [32, 1] {
                partition_ids(&mut row, depth, &mut |_| Ok(())).unwrap();
                assert_eq!(row, expected);
                row.reverse();
            }
        }
        let mut repeats: Vec<Ex> = (0..256).map(|i| (i * 7) % 17).collect();
        let mut reference = repeats.clone();
        reference.sort_unstable();
        sort_expression_ids(&mut repeats, &mut |_| Ok(())).unwrap();
        assert_eq!(repeats, reference);
        let mut row: Vec<Ex> = (0..256).rev().collect();
        let mut visits = 0;
        assert!(
            partition_ids(&mut row, 16, &mut |_| {
                visits += 1;
                if visits == 32 { Err(()) } else { Ok(()) }
            })
            .is_err()
        );
        assert_eq!(visits, 32);
        row.sort_unstable();
        assert!(row.into_iter().eq(0..256));
    }

    #[test]
    fn small_ex_and_role_sub_sup_boundaries() {
        let mut small: Small<Ex> = Small::default();
        for i in 0..=(SMALL as u32 + 24) {
            let x = 10 + i * 3;
            assert!(!small.contains_ex(x));
            assert!(small.insert_ex(x));
            assert!(!small.insert_ex(x));
            assert!(small.contains_ex(x));
            assert!(small.contains(&x));
            for j in 0..=i {
                assert!(small.contains_ex(10 + j * 3));
            }
            assert!(!small.contains_ex(11 + i * 3));
        }
        // Duplicate insertion at hash-set capacity must not trigger a rehash.
        while let Some(set) = &small.set {
            if set.len() == set.capacity() {
                break;
            }
            let next = 10_000 + set.len() as u32;
            assert!(small.insert_ex(next));
        }
        let cap_before = small.set.as_ref().unwrap().capacity();
        assert!(!small.insert_ex(10));
        assert_eq!(small.set.as_ref().unwrap().capacity(), cap_before);

        // role_sub_sup across empty, singleton, small-list, and binary-search regimes.
        assert!(role_sub_sup(5, &[], 5));
        assert!(!role_sub_sup(5, &[], 6));
        assert!(role_sub_sup(5, &[5], 5));
        assert!(!role_sub_sup(5, &[5], 6));
        for len in 2..=24u32 {
            let sup: Vec<Role> = (0..len).map(|i| i * 2).collect();
            let r = sup[0];
            for s in 0..=(len * 2 + 2) {
                let want = r == s || sup.binary_search(&s).is_ok();
                assert_eq!(role_sub_sup(r, &sup, s), want, "len={len} s={s}");
            }
        }
    }

    fn build_rich_el_plus_ontology(with_individuals: bool) -> (Index, Vec<Ex>, usize) {
        fn role(it: &mut Interner, name: &str) -> Role {
            it.role(RoleName::Object(ObjectProperty::new(format!(
                "urn:hotloop:{name}"
            ))))
        }
        fn cls(it: &mut Interner, name: &str) -> Ex {
            it.class(&Class::new(format!("urn:hotloop:{name}")))
        }

        let mut it = Interner::new();

        // Role hierarchy with > SUBS_LIST (15) levels so role_sub_sup exercises both paths.
        let p: Vec<Role> = (0..16).map(|i| role(&mut it, &format!("p{i}"))).collect();
        let part_of = role(&mut it, "partOf");
        let self_r = role(&mut it, "selfR");
        let tail_l = role(&mut it, "tailL");
        let tail_out = role(&mut it, "tailOut");
        let bad_l = role(&mut it, "badL");
        let bad_r = role(&mut it, "badR");
        let bottom_role = it.role(RoleName::Object(ObjectProperty::new(
            crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY,
        )));
        // 64 composed roles that keep forward links (right operand of tail_l ∘ q_j ⊑ tail_out)
        // so that 65 forward links * 64 composed roles = 4,160 > RUN_CHUNK (4,096) products.
        let q: Vec<Role> = (0..64).map(|i| role(&mut it, &format!("q{i}"))).collect();

        let mut role_subs = Vec::new();
        for i in 0..15 {
            role_subs.push((p[i], p[i + 1]));
        }
        let mut chains = vec![
            (vec![part_of, part_of], part_of),
            (vec![p[0], part_of], p[15]),
            (vec![self_r, self_r], self_r),
            (vec![bad_l, bad_r], bottom_role),
        ];
        for &qj in &q {
            chains.push((vec![p[0], part_of], qj));
            chains.push((vec![tail_l, qj], tail_out));
        }
        let reflexive = vec![self_r];

        let mut subs = Vec::new();
        let mut roots = Vec::new();

        // Chain of 20 classes to push subsumers past SUBS_LIST (12) into Subs::Set.
        let chain: Vec<Ex> = (0..21)
            .map(|i| cls(&mut it, &format!("Chain{i}")))
            .collect();
        roots.extend_from_slice(&chain);
        for i in 0..20 {
            subs.push((chain[i], chain[i + 1]));
        }

        // Multiple conjunction rules on both small-list and hash-set contexts.
        let conj_small = cls(&mut it, "ConjSmall");
        let conj_big = cls(&mut it, "ConjBig");
        let conj_both = cls(&mut it, "ConjBoth");
        roots.extend([conj_small, conj_big, conj_both]);
        let c_0_10 = it.conj(chain[0], chain[10]);
        let c_5_18 = it.conj(chain[5], chain[18]);
        let c_both = it.conj(conj_small, conj_big);
        subs.push((c_0_10, conj_small));
        subs.push((c_5_18, conj_big));
        subs.push((c_both, conj_both));

        let mid = cls(&mut it, "Mid");
        let leaf = cls(&mut it, "Leaf");
        let end = cls(&mut it, "End");
        let reached_end = cls(&mut it, "ReachedEnd");
        let reached_mid = cls(&mut it, "ReachedMid");
        let has_self_marker = cls(&mut it, "HasSelfMarker");
        roots.extend([mid, leaf, end, reached_end, reached_mid, has_self_marker]);

        // 24 distinct source classes linking into a shared target via p[0],
        // exceeding SMALL = 16 backward links per role.
        let ex_p0_mid = it.node(Node::Exist(p[0], mid));
        for i in 0..24 {
            let src = cls(&mut it, &format!("Src{i}"));
            roots.push(src);
            subs.push((src, ex_p0_mid));
            subs.push((src, chain[0]));
        }
        let ex_part_leaf = it.node(Node::Exist(part_of, leaf));
        let ex_part_end = it.node(Node::Exist(part_of, end));
        subs.push((mid, ex_part_leaf));
        subs.push((leaf, ex_part_end));
        // 65 additional forward links on `mid` via `part_of`, pushing total roots above
        // EAGER_ROOTS (64) and source-side composition products past RUN_CHUNK (4,096).
        for i in 0..65 {
            let fwd_target = cls(&mut it, &format!("FwdTarget{i}"));
            roots.push(fwd_target);
            let ex_part_f = it.node(Node::Exist(part_of, fwd_target));
            subs.push((mid, ex_part_f));
        }

        // Composition yielding bottom via OWL_BOTTOM_OBJECT_PROPERTY (NO_ROLE in comp_fwd).
        let bad_src = cls(&mut it, "BadSrc");
        let bad_mid = cls(&mut it, "BadMid");
        let bad_leaf = cls(&mut it, "BadLeaf");
        roots.extend([bad_src, bad_mid, bad_leaf]);
        let ex_bad_l = it.node(Node::Exist(bad_l, bad_mid));
        let ex_bad_r = it.node(Node::Exist(bad_r, bad_leaf));
        subs.push((bad_src, ex_bad_l));
        subs.push((bad_mid, ex_bad_r));

        // Existential propagations through superroles and chains.
        let ex_p15_end = it.node(Node::Exist(p[15], end));
        let ex_p10_mid = it.node(Node::Exist(p[10], mid));
        subs.push((ex_p15_end, reached_end));
        subs.push((ex_p10_mid, reached_mid));

        // ObjectHasSelf trigger.
        let self_node = it.node(Node::SelfLoop(self_r));
        subs.push((self_node, has_self_marker));

        // Disjointness producing an unsatisfiable class and bottom propagation.
        let disj_a = cls(&mut it, "DisjA");
        let disj_b = cls(&mut it, "DisjB");
        let unsat = cls(&mut it, "Unsat");
        let unsat_parent = cls(&mut it, "UnsatParent");
        roots.extend([disj_a, disj_b, unsat, unsat_parent]);
        let disjoint = vec![vec![disj_a, disj_b]];
        subs.push((unsat, disj_a));
        subs.push((unsat, disj_b));
        let ex_p0_unsat = it.node(Node::Exist(p[0], unsat));
        subs.push((unsat_parent, ex_p0_unsat));

        let mut individuals = Vec::new();
        if with_individuals {
            let ind_a = it.individual(&Individual::Named(NamedIndividual::new("urn:hotloop:a")));
            let ind_b = it.individual(&Individual::Named(NamedIndividual::new("urn:hotloop:b")));
            let nom_holder = cls(&mut it, "NomHolder");
            roots.extend([ind_a, ind_b, nom_holder]);
            individuals.extend([ind_a, ind_b]);
            subs.push((ind_a, chain[0]));
            let ex_p0_b = it.node(Node::Exist(p[0], ind_b));
            subs.push((ind_a, ex_p0_b));
            subs.push((nom_holder, ind_a));
        }

        let ax = Axioms {
            subs,
            disjoint,
            role_subs,
            chains,
            reflexive,
            individuals,
            classes: roots.clone(),
            ..Axioms::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        (ix, roots, it.len())
    }

    type Snapshot = Vec<(
        bool,
        bool,
        Vec<Ex>,
        Vec<(Role, Ex)>,
        Vec<(Role, Ex)>,
        Vec<Role>,
    )>;

    fn run_snapshot(ix: &Index, roots: &[Ex], size: usize, threads: usize) -> (Snapshot, bool) {
        let ctx: Contexts = (0..size).map(|_| OnceLock::new()).collect();
        let bounds = test_bounds(threads);
        let (totals, stop) = saturate_counted(ix, &ctx, roots, &[], &[], &bounds);
        assert!(
            stop.is_none(),
            "unexpected stop {stop:?} on {threads} threads"
        );
        let snap = ctx
            .iter()
            .map(|cell| {
                let Some(c) = cell.get() else {
                    return (false, false, Vec::new(), Vec::new(), Vec::new(), Vec::new());
                };
                let st = c.st.lock();
                if !st.init {
                    return (false, false, Vec::new(), Vec::new(), Vec::new(), Vec::new());
                }
                let mut subs: Vec<Ex> = st.subs.iter().copied().collect();
                subs.sort_unstable();
                let mut back: Vec<(Role, Ex)> = st
                    .back
                    .iter()
                    .flat_map(|(r, v)| v.list.iter().map(move |&e| (*r, e)))
                    .collect();
                back.sort_unstable();
                let mut fwd = st.fwd.list.clone();
                fwd.sort_unstable();
                let mut loops = st.loops.clone();
                loops.sort_unstable();
                (st.bottom, st.real, subs, back, fwd, loops)
            })
            .collect();
        (snap, totals.merged)
    }

    #[test]
    fn el_plus_saturation_deterministic_across_thread_counts() {
        for with_individuals in [false, true] {
            let (ix, roots, size) = build_rich_el_plus_ontology(with_individuals);
            assert!(
                roots.len() >= EAGER_ROOTS + 32,
                "expected at least 96 roots to trigger eager helper threads, got {}",
                roots.len()
            );
            assert_eq!(plain(&ix), !with_individuals);
            let baseline = run_snapshot(&ix, &roots, size, 1);
            // Sanity check that unsatisfiable classes (disjoint + empty-role composition),
            // Subs::Set, Small<Ex> hash promotion, and > RUN_CHUNK forward links all fired.
            assert!(
                baseline.0.iter().filter(|(bottom, ..)| *bottom).count() >= 3,
                "expected disjoint and empty-role-chain unsatisfiable contexts"
            );
            assert!(
                baseline
                    .0
                    .iter()
                    .any(|(_, _, subs, ..)| subs.len() > SUBS_LIST),
                "expected at least one context promoted to Subs::Set"
            );
            assert!(
                baseline
                    .0
                    .iter()
                    .any(|(_, _, _, back, _, _)| back.len() > SMALL),
                "expected at least one context promoted past SMALL backward links"
            );
            assert!(
                baseline
                    .0
                    .iter()
                    .any(|(_, _, _, _, fwd, _)| fwd.len() > RUN_CHUNK),
                "expected at least one context to cross RUN_CHUNK composed forward links"
            );
            for threads in [1, 4, 8] {
                for congested in [false, true] {
                    ALWAYS_CONGESTED.set(congested);
                    let got = run_snapshot(&ix, &roots, size, threads);
                    ALWAYS_CONGESTED.set(false);
                    assert_eq!(
                        got, baseline,
                        "mismatch with_individuals={with_individuals} threads={threads} congested={congested}"
                    );
                }
            }
        }
    }

    #[test]
    fn el_plus_saturation_memory_budget_refusal_across_thread_counts() {
        let (ix, roots, size) = build_rich_el_plus_ontology(false);
        // First measure unconstrained peak memory, then set a tight cap well below it.
        let full_ctx: Contexts = (0..size).map(|_| OnceLock::new()).collect();
        let (full_totals, full_stop) =
            saturate_counted(&ix, &full_ctx, &roots, &[], &[], &test_bounds(1));
        assert!(full_stop.is_none());
        let tight_cap = (full_totals.peak / 4).max(1);

        for threads in [1, 4, 8] {
            let ctx: Contexts = (0..size).map(|_| OnceLock::new()).collect();
            let mut bounds = test_bounds(threads);
            bounds.max_memory = Some(tight_cap);
            let (_, stop) = saturate_counted(&ix, &ctx, &roots, &[], &[], &bounds);
            assert!(
                matches!(stop, Some(Stop::Memory { used }) if used > tight_cap),
                "expected memory refusal for threads={threads}, got {stop:?} (cap={tight_cap})"
            );

            // Also verify pooled `charge` refusal respects the granted budget.
            let ctx2: Contexts = (0..size).map(|_| OnceLock::new()).collect();
            let charged = AtomicUsize::new(0);
            let charge = |more: usize| -> bool {
                let mut cur = charged.load(Ordering::Relaxed);
                loop {
                    let next = cur.saturating_add(more);
                    if next > tight_cap {
                        return false;
                    }
                    match charged.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::SeqCst,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => return true,
                        Err(actual) => cur = actual,
                    }
                }
            };
            let mut bounds2 = test_bounds(threads);
            bounds2.charge = Some(&charge);
            let (totals2, stop2) = saturate_counted(&ix, &ctx2, &roots, &[], &[], &bounds2);
            assert!(
                matches!(stop2, Some(Stop::Memory { .. })),
                "expected pooled charge refusal for threads={threads}, got {stop2:?}"
            );
            assert!(
                totals2.paid <= tight_cap,
                "paid {} exceeded tight_cap {} on threads={threads}",
                totals2.paid,
                tight_cap
            );
        }
    }

    #[test]
    fn stop_work_reports_dl_work_units_and_memory_peak() {
        let mut it = Interner::new();
        let a = it.class(&Class::new("http://ex.org/sw#A"));
        let ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        let ctx: Contexts = (0..it.nodes.len()).map(|_| OnceLock::new()).collect();
        let dl = dl_rules::DlRun::new(false, std::sync::Arc::new(AtomicBool::new(false)));
        dl.set_work_limit(5);
        dl.count(7);
        let bounds = Bounds {
            threads: 1,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 1_000_000,
            base_queued: 0,
            peak_memory: 2_000_000,
            paid_memory: 0,
            dynamic: None,
            dl: Some(&dl),
            partial: false,
            steps: false,
        };
        let (totals, stop) = saturate_counted(&ix, &ctx, &[a], &[], &[], &bounds);
        assert!(totals.peak >= 2_000_000);
        assert_eq!(
            stop,
            Some(Stop::Work {
                work: 7,
                peak: totals.peak,
            })
        );
    }

    #[test]
    fn flush_links_holder_block_r4_binary_search_sends_each_role_once() {
        let mut body = String::from(
            "Prefix(:=<http://ex.org/r4dup#>)\nOntology(\n\
             SubObjectPropertyOf(:b0 :b_sup)\n\
             InverseObjectProperties(:p0 :b0)\n\
             InverseObjectProperties(:p_sup :b_sup)\n\
             SubClassOf(:H ObjectAllValuesFrom(:p0 :TargetSelf))\n\
             SubClassOf(:H ObjectAllValuesFrom(:p_sup :TargetSup))\n",
        );
        for k in 1..=25 {
            body.push_str(&format!(
                "InverseObjectProperties(:p{k} :b{k})\n\
                 SubClassOf(:H ObjectAllValuesFrom(:p{k} :Other{k}))\n"
            ));
        }
        body.push_str("ClassAssertion(:Src :s)\n)");

        let doc = crate::ofn_read::parse(&body).unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let mut out_el = Vec::new();
        for a in &doc.axioms {
            if crate::classify::el_break(&a.kind).is_some() {
                out_el.push(&a.kind);
            } else {
                crate::classify::index::normalize(&a.kind, &mut it, &mut ax);
            }
        }
        crate::classify::horn::normalize(&out_el, &mut it, &mut ax, None, &|| false).unwrap();
        ax.classes.extend(it.met_classes());
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

        let h_ex = it.class(&Class::new("http://ex.org/r4dup#H"));
        let src_ex = it.class(&Class::new("http://ex.org/r4dup#Src"));
        let target_self = it.class(&Class::new("http://ex.org/r4dup#TargetSelf"));
        let target_sup = it.class(&Class::new("http://ex.org/r4dup#TargetSup"));
        let b0 = it
            .role_id(&RoleName::Object(ObjectProperty::new(
                "http://ex.org/r4dup#b0",
            )))
            .unwrap();

        let hi = ix.horn.as_ref().expect("horn index");
        let r4 = hi.blocks.r4_of(h_ex);
        let r1_sup = ix.roles.sup[b0 as usize].as_slice();
        assert!(
            r1_sup.contains(&b0),
            "roles.sup[b0] must already include b0"
        );
        assert!(
            r4.len() > 16 && r4.len() > (r1_sup.len() + 1) * 4,
            "test fixture must exercise the 17+-entry binary-search path (r4.len()={}, r1_sup.len()={})",
            r4.len(),
            r1_sup.len()
        );

        let mut st = State::default();
        st.back_by(b0).insert_ex(src_ex);
        st.extra().horn.holders.push(h_ex);

        let ctx: Contexts = (0..it.nodes.len()).map(|_| OnceLock::new()).collect();
        let b = test_bounds(1);
        let run = super::horn_accounting_tests::run(&ix, &ctx, &b);
        let mut local = Vec::new();
        let mut woke = VecDeque::new();
        let mut outbox = Outbox::default();
        let mut marks = Marks::default();
        let mut tally = Tally::default();
        let mut out = Out {
            run: &run,
            me: h_ex,
            local: &mut local,
            woke: &mut woke,
            outbox: &mut outbox,
            marks: &mut marks,
            pending: true,
            sent: 0,
            work: 0,
            kept: 0,
            wake_split: false,
            already_panicking: false,
            meter: Default::default(),
        };
        assert!(run.flush_links(&st, &mut out, &mut tally));
        drop(out);

        let delivered: Vec<Concl> = ctx[src_ex as usize]
            .get()
            .expect("source context must receive R4 conclusions")
            .todo
            .lock()
            .clone();
        let self_count = delivered
            .iter()
            .filter(|&&c| c == Concl::Sub(target_self))
            .count();
        let sup_count = delivered
            .iter()
            .filter(|&&c| c == Concl::Sub(target_sup))
            .count();
        assert_eq!(
            self_count, 1,
            "R4 filler for b0 must be delivered exactly once, got {self_count} in {delivered:?}"
        );
        assert_eq!(
            sup_count, 1,
            "R4 filler for superrole b_sup must be delivered exactly once, got {sup_count} in {delivered:?}"
        );
        assert_eq!(
            delivered.len(),
            2,
            "expected zero duplicate or spurious R4 sends, got {delivered:?}"
        );
    }
}

#[cfg(test)]
mod r3s_model {
    use std::collections::HashSet;

    // Workers are interchangeable. Keep the transient extra credit of a fast
    // pop visible until the decrement and distinguish retiring from sleeping.
    #[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
    enum Worker {
        Late,
        Busy,
        Publish(u8),
        Fast(u8),
        Detached(u8),
        Retired,
        Waiting,
    }
    use Worker::*;

    #[derive(Clone, Debug, Hash, PartialEq, Eq)]
    struct Model {
        workers: Vec<Worker>,
        credits: u8,
        held: u8,
        counted: u8,
        released: u8,
        generation: u8,
        done: u8,
        stopped: bool,
    }

    impl Model {
        fn visit(mut self, seen: &mut HashSet<Self>, broken: bool) -> bool {
            self.workers.sort_unstable();
            if !seen.insert(self.clone()) {
                return true;
            }
            let mut credits = self.released.count_ones() as u8;
            let mut owned = self.held | self.released | self.done;
            assert_eq!(self.held & self.released, 0);
            for &w in &self.workers {
                credits += match w {
                    Fast(_) => 2,
                    Late | Busy | Publish(_) | Detached(_) => 1,
                    _ => 0,
                };
                if let Fast(id) | Detached(id) = w {
                    assert_eq!(owned & id, 0);
                    owned |= id;
                }
            }
            assert_eq!(credits, self.credits);
            if self.stopped {
                return true;
            }
            if self.credits == 0 {
                return self.done == 3
                    && self.held == 0
                    && self.generation == 2
                    && !self.workers.contains(&Waiting);
            }
            let mut stop = self.clone();
            stop.stopped = true;
            if !stop.visit(seen, broken) {
                return false;
            }
            let mut progressed = false;
            for (i, &w) in self.workers.iter().enumerate() {
                if i > 0 && self.workers[i - 1] == w {
                    continue;
                }
                let mut next = self.clone();
                let worker = &mut next.workers[i];
                match w {
                    Late => *worker = Busy,
                    Publish(id) => {
                        next.counted |= id;
                        *worker = Busy;
                        if broken {
                            let mut early = self.clone();
                            early.workers[i] = Busy;
                            if !early.visit(seen, broken) {
                                return false;
                            }
                        }
                    }
                    Fast(id) => {
                        next.credits -= 1;
                        *worker = Detached(id);
                    }
                    Detached(id) => {
                        if self.generation == 2 {
                            next.done |= id;
                            *worker = Busy;
                        } else {
                            next.held |= id;
                            *worker = Publish(id);
                        }
                    }
                    Busy if self.released != 0 => {
                        let id = self.released & self.released.wrapping_neg();
                        next.released ^= id;
                        *worker = Fast(id);
                    }
                    Busy if self.credits > 1 => {
                        next.credits -= 1;
                        *worker = Retired;
                    }
                    Busy => {
                        if self.held != self.counted {
                            return false;
                        }
                        next.credits = self.counted.count_ones() as u8;
                        next.released = self.held;
                        next.held = 0;
                        next.counted = 0;
                        next.generation += u8::from(next.released != 0);
                        *worker = Retired;
                        for worker in &mut next.workers {
                            if *worker == Waiting {
                                *worker = Retired;
                            }
                        }
                    }
                    Retired if self.released != 0 => {
                        let id = self.released & self.released.wrapping_neg();
                        next.released ^= id;
                        *worker = Detached(id);
                    }
                    Retired => *worker = Waiting,
                    Waiting => continue,
                }
                progressed = true;
                if !next.visit(seen, broken) {
                    return false;
                }
            }
            progressed
        }
    }

    #[test]
    fn count_must_precede_retirement() {
        for n in [2, 4] {
            let mut workers = vec![Late; n];
            workers[0] = Publish(1);
            workers[1] = Publish(2);
            let initial = Model {
                workers,
                credits: n as u8,
                held: 3,
                counted: 0,
                released: 0,
                generation: 0,
                done: 0,
                stopped: false,
            };
            assert!(initial.clone().visit(&mut HashSet::new(), false));
            assert!(!initial.visit(&mut HashSet::new(), true));
        }
    }
}
