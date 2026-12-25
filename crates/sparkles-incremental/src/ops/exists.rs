//! A filter whose condition has a correlated `EXISTS` (spec F13 §4.2): the condition
//! reads outer bindings that no join key carries, such as a variable in a filter of the
//! inner pattern or one the outer rows do not always bind, so the condition is evaluated
//! by substitution, as a one-off query evaluates it, for the rows it can have changed.
//!
//! The state holds each input row with its weight and the condition's last answer, indexed
//! by every distinct outer-variable projection its probes read (including partially unbound
//! rows) so a scoped pass looks up candidate rows by projected key instead of scanning
//! every stored row. A commit changes an answer only through the quads the condition's
//! patterns read, so a pass outside their footprint keeps every answer. A pass inside it
//! scopes the rows to evaluate again: each changed quad is matched against the condition's
//! triple patterns, and a match binds the outer variables the pattern names, so only rows
//! with those bindings, or without them, can have a new answer. A pattern that no triple
//! pattern scopes, such as a property path, a property function, a `GRAPH` whose body reads
//! no triple or that holds another `GRAPH`, or one of ARQ's special graphs, sends every row
//! to the engine again. The rows the input changes are evaluated when they are new, and
//! keep their answer otherwise.
//!
//! The evaluation runs the query engine on the inner pattern with the row's bindings
//! substituted, so the answer is the engine's own, with its treatment of nested scopes
//! and paths. The engine does not report the derivations of an answer, so with a
//! provenance setting every row's derivations are unknown, as they are for a `recompute`
//! node.

use super::super::budget::ScratchLease;
use super::super::footprint::{Footprint, Resolved};
use super::super::pass::{GraphSel, Pass, Which};
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann, Provenance};
use super::super::zset::{Changes, Row};
use super::Node;
use hashbrown::{HashMap as HbMap, HashSet as HbSet, HashTable};
use oxrdf::Term;
use rustc_hash::FxBuildHasher;
use spargebra::algebra::{AggregateExpression, Expression, GraphPattern, OrderExpression};
use spargebra::term::{NamedNodePattern, TermPattern};
use sparkles_budget::sizes::{table_bytes_for, table_grown, vec_grown};
use sparkles_core::error::{Error, Result};
use sparkles_core::id::Id;
use std::hash::{BuildHasher, Hash};

type FxHbMap<K, V> = HbMap<K, V, FxBuildHasher>;
type FxHbSet<T> = HbSet<T, FxBuildHasher>;

#[inline]
fn hash_row(row: &[Id]) -> u64 {
    FxBuildHasher.hash_one(row)
}

/// Fixed-size key for a probe's projected outer columns (at most 4: graph, subject,
/// predicate, object). Unused trailing slots (`arity..4`) are always [`Id::UNDEF`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ProjKey([Id; 4]);

impl ProjKey {
    #[inline]
    fn masked(self, mask: u8) -> ProjKey {
        ProjKey([
            if (mask & 1) != 0 {
                self.0[0]
            } else {
                Id::UNDEF
            },
            if (mask & 2) != 0 {
                self.0[1]
            } else {
                Id::UNDEF
            },
            if (mask & 4) != 0 {
                self.0[2]
            } else {
                Id::UNDEF
            },
            if (mask & 8) != 0 {
                self.0[3]
            } else {
                Id::UNDEF
            },
        ])
    }
}

/// Compact posting list for one projected key: stores a single live row id inline with no
/// heap allocation and spills to a `Vec<u32>` only when 2 or more rows share the key.
#[derive(Clone, Debug)]
enum PostingList {
    One(u32),
    Many(Vec<u32>),
}

impl PostingList {
    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            PostingList::One(id) => std::slice::from_ref(id),
            PostingList::Many(v) => v.as_slice(),
        }
    }
}

/// One live row stored in [`ExistsOp`].
#[derive(Clone, Debug)]
struct RowEntry {
    row: Row,
    weight: i64,
    held: bool,
}

/// Projection-indexed posting table over live left rows for a distinct sorted set of
/// 1..=4 outer column indices.
///
/// Each live row is indexed once under its exact projected tuple (with [`Id::UNDEF`] for
/// unbound columns). Lookup expands a concrete quad binding across only the boundness
/// masks currently present among live rows (`present_masks`), so partially unbound rows
/// match every compatible binding while fully bound workloads perform a single hash probe.
#[derive(Debug)]
struct ProjectionIndex {
    /// Sorted unique input column indices (`0..arity` are active).
    cols: [usize; 4],
    arity: u8,
    /// Projected key -> live `RowId`s in `ExistsOp::entries`.
    postings: FxHbMap<ProjKey, PostingList>,
    /// High-water physical capacity of `postings` for sizing rehashes when `growth_left == 0`.
    postings_cap: usize,
    /// Parallel to `ExistsOp::entries`: each live `row_id`'s index in its posting list.
    positions: Vec<u32>,
    /// Live row count per 4-bit boundness mask (`0..(1 << arity)`).
    mask_counts: [usize; 16],
    /// Bitset of masks with a non-zero count in `mask_counts`.
    present_masks: u16,
    /// Sum of `Vec::capacity()` across all `PostingList::Many` entries in `postings`.
    posting_cap_total: usize,
}

impl Clone for ProjectionIndex {
    fn clone(&self) -> Self {
        let postings = self.postings.clone();
        let posting_cap_total = postings
            .values()
            .map(|list| match list {
                PostingList::One(_) => 0,
                PostingList::Many(v) => v.capacity(),
            })
            .sum();
        // Hashbrown's `Clone` preserves the underlying bucket allocation and tombstones,
        // so preserve the physical capacity high-water mark when sizing future resizes.
        let postings_cap = self.postings_cap.max(postings.capacity());
        ProjectionIndex {
            cols: self.cols,
            arity: self.arity,
            postings,
            postings_cap,
            positions: self.positions.clone(),
            mask_counts: self.mask_counts,
            present_masks: self.present_masks,
            posting_cap_total,
        }
    }
}

impl ProjectionIndex {
    fn new(cols: [usize; 4], arity: u8) -> ProjectionIndex {
        debug_assert!((1..=4).contains(&arity));
        ProjectionIndex {
            cols,
            arity,
            postings: FxHbMap::default(),
            postings_cap: 0,
            positions: Vec::new(),
            mask_counts: [0; 16],
            present_masks: 0,
            posting_cap_total: 0,
        }
    }

    fn clear(&mut self) {
        self.postings = FxHbMap::default();
        self.postings_cap = 0;
        self.positions = Vec::new();
        self.mask_counts = [0; 16];
        self.present_masks = 0;
        self.posting_cap_total = 0;
    }

    #[inline]
    fn key_and_mask(&self, row: &[Id]) -> (ProjKey, u8) {
        let mut vals = [Id::UNDEF; 4];
        let mut mask = 0u8;
        let n = self.arity as usize;
        for j in 0..n {
            let v = row[self.cols[j]];
            vals[j] = v;
            if !v.is_undef() {
                mask |= 1u8 << j;
            }
        }
        (ProjKey(vals), mask)
    }

    fn bytes(&self) -> u64 {
        let table = self.postings.allocation_size() as u64;
        let postings =
            (self.posting_cap_total as u64).saturating_mul(std::mem::size_of::<u32>() as u64);
        let positions =
            (self.positions.capacity() as u64).saturating_mul(std::mem::size_of::<u32>() as u64);
        table.saturating_add(postings).saturating_add(positions)
    }

    /// Extra transient/peak bytes needed before inserting `row` into this index.
    fn extra_peak_for_insert(&self, row: &[Id]) -> u64 {
        let mut extra = 0u64;
        let pos_cap = self.positions.capacity();
        let next_pos_cap = vec_grown(pos_cap, self.positions.len(), 1, std::mem::size_of::<u32>());
        if next_pos_cap > pos_cap {
            extra = extra.saturating_add(
                (next_pos_cap as u64).saturating_mul(std::mem::size_of::<u32>() as u64),
            );
        }
        let (key, _) = self.key_and_mask(row);
        match self.postings.get(&key) {
            None => {
                // `capacity() - len()` is hashbrown's exact `growth_left`; a resize/rehash
                // is only possible when `growth_left == 0` (`len >= capacity`).
                if self.postings.len() >= self.postings.capacity() {
                    let phys_cap = self.postings_cap.max(self.postings.capacity());
                    let next_p_cap = table_grown(phys_cap, phys_cap, 1);
                    extra = extra.saturating_add(table_bytes_for::<(ProjKey, PostingList)>(
                        next_p_cap,
                    ) as u64);
                }
            }
            Some(PostingList::One(_)) => {
                let init_cap = vec_grown(0, 0, 2, std::mem::size_of::<u32>());
                extra = extra.saturating_add(
                    (init_cap as u64).saturating_mul(std::mem::size_of::<u32>() as u64),
                );
            }
            Some(PostingList::Many(v)) => {
                let v_cap = v.capacity();
                let next_v_cap = vec_grown(v_cap, v.len(), 1, std::mem::size_of::<u32>());
                if next_v_cap > v_cap {
                    extra = extra.saturating_add(
                        (next_v_cap as u64).saturating_mul(std::mem::size_of::<u32>() as u64),
                    );
                }
            }
        }
        extra
    }

    fn insert(&mut self, row: &[Id], row_id: u32) {
        let init_cap = vec_grown(0, 0, 2, std::mem::size_of::<u32>());
        self.insert_with_init_cap(row, row_id, init_cap);
    }

    /// Restore `row` during rollback, promoting a downgraded `PostingList::One` with exact
    /// capacity 2 (8 bytes) so rollback never exceeds the `>= 8` bytes freed by downgrading
    /// a `PostingList::Many` (which may have held exact `cap == 2` from `Clone` or compaction).
    fn insert_for_rollback(&mut self, row: &[Id], row_id: u32) {
        self.insert_with_init_cap(row, row_id, 2);
    }

    fn insert_with_init_cap(&mut self, row: &[Id], row_id: u32, many_init_cap: usize) {
        debug_assert_eq!(self.positions.len(), row_id as usize);
        let (key, mask) = self.key_and_mask(row);
        let pos = if let Some(slot) = self.postings.get_mut(&key) {
            match slot {
                PostingList::One(first) => {
                    let first = *first;
                    let mut v = Vec::with_capacity(many_init_cap);
                    v.push(first);
                    v.push(row_id);
                    self.posting_cap_total += v.capacity();
                    *slot = PostingList::Many(v);
                    1u32
                }
                PostingList::Many(v) => {
                    let old_cap = v.capacity();
                    let idx = v.len() as u32;
                    v.push(row_id);
                    self.posting_cap_total += v.capacity() - old_cap;
                    idx
                }
            }
        } else {
            self.postings.insert(key, PostingList::One(row_id));
            self.postings_cap = self.postings_cap.max(self.postings.capacity());
            0u32
        };
        self.positions.push(pos);
        self.mask_counts[mask as usize] += 1;
        self.present_masks |= 1u16 << mask;
    }

    fn detach(&mut self, row: &[Id], row_id: u32) {
        let (key, mask) = self.key_and_mask(row);
        let pos = self.positions[row_id as usize] as usize;
        let remove_key = {
            let slot = self
                .postings
                .get_mut(&key)
                .expect("indexed row missing from posting");
            match slot {
                PostingList::One(id) => {
                    debug_assert_eq!(*id, row_id);
                    debug_assert_eq!(pos, 0);
                    true
                }
                PostingList::Many(v) => {
                    debug_assert_eq!(v[pos], row_id);
                    v.swap_remove(pos);
                    if pos < v.len() {
                        let swapped = v[pos];
                        self.positions[swapped as usize] = pos as u32;
                    }
                    if v.len() == 1 {
                        let only = v[0];
                        debug_assert_eq!(self.positions[only as usize], 0);
                        let old_cap = v.capacity();
                        self.posting_cap_total -= old_cap;
                        *slot = PostingList::One(only);
                    }
                    false
                }
            }
        };
        if remove_key {
            self.postings.remove(&key);
        }
        self.mask_counts[mask as usize] -= 1;
        if self.mask_counts[mask as usize] == 0 {
            self.present_masks &= !(1u16 << mask);
        }
    }

    fn relocate(&mut self, moved_row: &[Id], new_id: u32, old_id: u32) {
        let _ = self.positions.swap_remove(new_id as usize);
        let moved_pos = self.positions[new_id as usize] as usize;
        let (key, _) = self.key_and_mask(moved_row);
        let slot = self
            .postings
            .get_mut(&key)
            .expect("relocated row missing from posting");
        match slot {
            PostingList::One(id) => {
                debug_assert_eq!(*id, old_id);
                debug_assert_eq!(moved_pos, 0);
                *id = new_id;
            }
            PostingList::Many(v) => {
                debug_assert_eq!(v[moved_pos], old_id);
                v[moved_pos] = new_id;
            }
        }
    }

    fn pop_position(&mut self) {
        self.positions.pop();
    }

    /// Returns true if inserting `row` during rollback could trigger either a tombstoned
    /// `postings` table resize or a `PostingList::Many` vector doubling (with transient
    /// old+new overlap). In either case, [`Self::rebuild_in_place`] restores the exact
    /// pre-pass index without exceeding the pre-pass allocation footprint.
    fn needs_rebuild_for_rollback(&self, row: &[Id]) -> bool {
        let (key, _) = self.key_and_mask(row);
        match self.postings.get(&key) {
            None => self.postings.len() >= self.postings.capacity() && !self.postings.is_empty(),
            Some(PostingList::One(_)) => false,
            Some(PostingList::Many(v)) => v.len() >= v.capacity(),
        }
    }

    /// Clear tombstones in-place (preserving `postings`'s backing table allocation with
    /// zero table reallocation) and rebuild exact-sized posting entries from `entries`.
    ///
    /// Pass 1 counts occurrences per key using `PostingList::One(count)` (zero `Vec`
    /// allocations), the middle pass allocates each `PostingList::Many` with its exact
    /// final capacity (`<=` its pre-pass capacity, with no doubling overlap), and Pass 2
    /// populates ids and positions into the already-sized buffers.
    fn rebuild_in_place(&mut self, entries: &[RowEntry]) {
        debug_assert!(!self.postings.is_empty());
        self.postings.clear();
        self.posting_cap_total = 0;
        self.positions.clear();
        self.mask_counts = [0; 16];
        self.present_masks = 0;

        for entry in entries {
            let (key, _) = self.key_and_mask(&entry.row);
            match self.postings.get_mut(&key) {
                Some(PostingList::One(count)) => *count += 1,
                None => {
                    self.postings.insert(key, PostingList::One(1));
                }
                Some(PostingList::Many(_)) => unreachable!(),
            }
        }
        self.postings_cap = self.postings_cap.max(self.postings.capacity());

        for list in self.postings.values_mut() {
            match *list {
                PostingList::One(1) => {}
                PostingList::One(count) => {
                    let v = Vec::with_capacity(count as usize);
                    self.posting_cap_total += v.capacity();
                    *list = PostingList::Many(v);
                }
                PostingList::Many(_) => unreachable!(),
            }
        }

        for (id, entry) in entries.iter().enumerate() {
            let (key, mask) = self.key_and_mask(&entry.row);
            let slot = self
                .postings
                .get_mut(&key)
                .expect("counted key missing during rebuild");
            let pos = match slot {
                PostingList::One(only) => {
                    *only = id as u32;
                    0u32
                }
                PostingList::Many(v) => {
                    let idx = v.len() as u32;
                    debug_assert!(v.len() < v.capacity());
                    v.push(id as u32);
                    idx
                }
            };
            self.positions.push(pos);
            self.mask_counts[mask as usize] += 1;
            self.present_masks |= 1u16 << mask;
        }
    }
}

/// A value paired with the [`ScratchLease`] covering its heap allocation.
/// `value` is declared before `lease` so Rust always drops the allocation before
/// releasing credit on normal exit, early `?`, or unwind.
#[derive(Debug)]
struct Guarded<T> {
    value: T,
    lease: ScratchLease,
}

impl<T> Guarded<T> {
    fn new(value: T, lease: ScratchLease) -> Self {
        Self { value, lease }
    }
}

/// A `Vec<T>` guarded by a [`ScratchLease`]. `inner` drops before `lease`.
struct TrackedVec<T> {
    inner: Vec<T>,
    lease: ScratchLease,
}

impl<T> TrackedVec<T> {
    fn new(p: &Pass) -> Self {
        Self {
            inner: Vec::new(),
            lease: p.scratch_lease(),
        }
    }

    fn with_capacity(p: &Pass, cap: usize) -> Result<Self> {
        let mut lease = p.scratch_lease();
        let bytes = (cap as u64).saturating_mul(std::mem::size_of::<T>() as u64);
        lease.try_set(bytes)?;
        Ok(Self {
            inner: Vec::with_capacity(cap),
            lease,
        })
    }

    fn push(&mut self, val: T) -> Result<()> {
        let slot = std::mem::size_of::<T>();
        let old_cap = self.inner.capacity();
        let next_cap = vec_grown(old_cap, self.inner.len(), 1, slot);
        if next_cap > old_cap {
            let peak = (old_cap.saturating_add(next_cap) as u64).saturating_mul(slot as u64);
            if peak > self.lease.bytes() {
                self.lease.try_set(peak)?;
            }
        }
        self.inner.push(val);
        let settled = (self.inner.capacity() as u64).saturating_mul(slot as u64);
        if settled < self.lease.bytes() {
            self.lease.release(self.lease.bytes() - settled);
        }
        Ok(())
    }

    fn into_parts(self) -> (Vec<T>, ScratchLease) {
        (self.inner, self.lease)
    }
}

/// A `hashbrown::HashSet` guarded by a [`ScratchLease`]. `inner` drops before `lease`.
struct TrackedSet<T> {
    inner: FxHbSet<T>,
    cap: usize,
    lease: ScratchLease,
}

impl<T: Eq + Hash> TrackedSet<T> {
    fn new(p: &Pass) -> Self {
        Self {
            inner: FxHbSet::default(),
            cap: 0,
            lease: p.scratch_lease(),
        }
    }

    fn insert(&mut self, val: T) -> Result<bool> {
        if self.inner.contains(&val) {
            return Ok(false);
        }
        if self.inner.len() >= self.inner.capacity() {
            let next_cap = table_grown(self.cap.max(self.inner.capacity()), self.inner.len(), 1);
            let cur_bytes = table_bytes_for::<T>(self.cap) as u64;
            let next_bytes = table_bytes_for::<T>(next_cap) as u64;
            let peak = cur_bytes.saturating_add(next_bytes);
            if peak > self.lease.bytes() {
                self.lease.try_set(peak)?;
            }
        }
        let inserted = self.inner.insert(val);
        self.cap = self.cap.max(self.inner.capacity());
        let settled = table_bytes_for::<T>(self.cap) as u64;
        if settled < self.lease.bytes() {
            self.lease.release(self.lease.bytes() - settled);
        }
        Ok(inserted)
    }
}

/// A `hashbrown::HashMap` guarded by a [`ScratchLease`]. `inner` drops before `lease`.
struct TrackedMap<K, V> {
    inner: FxHbMap<K, V>,
    cap: usize,
    lease: ScratchLease,
}

impl<K: Eq + Hash, V> TrackedMap<K, V> {
    fn new(p: &Pass) -> Self {
        Self {
            inner: FxHbMap::default(),
            cap: 0,
            lease: p.scratch_lease(),
        }
    }

    fn insert(&mut self, key: K, val: V) -> Result<Option<V>> {
        if !self.inner.contains_key(&key) && self.inner.len() >= self.inner.capacity() {
            let next_cap = table_grown(self.cap.max(self.inner.capacity()), self.inner.len(), 1);
            let cur_bytes = table_bytes_for::<(K, V)>(self.cap) as u64;
            let next_bytes = table_bytes_for::<(K, V)>(next_cap) as u64;
            let peak = cur_bytes.saturating_add(next_bytes);
            if peak > self.lease.bytes() {
                self.lease.try_set(peak)?;
            }
        }
        let prev = self.inner.insert(key, val);
        self.cap = self.cap.max(self.inner.capacity());
        let settled = table_bytes_for::<(K, V)>(self.cap) as u64;
        if settled < self.lease.bytes() {
            self.lease.release(self.lease.bytes() - settled);
        }
        Ok(prev)
    }
}

fn take_leases_since(p: &mut Pass, mark: usize) -> ScratchLease {
    let mut total = 0u64;
    for mut l in p.take_output_leases_since(mark) {
        total = total.saturating_add(l.take_bytes());
    }
    ScratchLease::from_reserved(p.budget_handle(), total)
}

/// The graph a probe's quads are in.
#[derive(Clone, Debug)]
enum PGraph {
    /// the default graph, or any named graph when the dataset reads their union as the
    /// default graph
    Default,
    /// any named graph (`GRAPH ?g` with `?g` not an outer variable)
    Named,
    Graph(Term),
    /// `GRAPH ?g` with `?g` this input column
    Var(usize),
}

/// A position of a triple pattern.
#[derive(Clone, Debug)]
enum Slot {
    Any,
    Const(Term),
    /// an outer variable, bound from this input column
    Col(usize),
}

/// A triple pattern of the condition: the quads it reads and the input columns a
/// matching quad binds.
#[derive(Clone, Debug)]
struct Probe {
    g: PGraph,
    s: Slot,
    p: Slot,
    o: Slot,
}

impl Probe {
    /// Sorted unique input column indices referenced by this probe (`0..arity`).
    fn cols(&self) -> ([usize; 4], u8) {
        let mut cols = [0usize; 4];
        let mut n = 0usize;
        let mut push = |c: usize| {
            if !cols[..n].contains(&c) {
                cols[n] = c;
                n += 1;
            }
        };
        if let PGraph::Var(c) = self.g {
            push(c);
        }
        for slot in [&self.s, &self.p, &self.o] {
            if let Slot::Col(c) = *slot {
                push(c);
            }
        }
        cols[..n].sort_unstable();
        (cols, n as u8)
    }
}

/// One hop toward a projected probe within a mandatory BGP. A single
/// shared variable suffices for a conservative candidate set.
#[derive(Clone, Copy, Debug)]
struct Hop {
    probe: usize,
    from: usize,
    to: usize,
}

fn anchors(expr: &Expression, projections: &[Option<usize>]) -> Vec<Option<Hop>> {
    let Expression::Exists(gp) = expr else {
        return Vec::new();
    };
    let body = match gp.as_ref() {
        GraphPattern::Filter { inner, .. } => inner.as_ref(),
        other => other,
    };
    let GraphPattern::Bgp { patterns } = body else {
        return Vec::new();
    };
    if patterns.len() != projections.len()
        || patterns.len() > 32
        || projections.iter().all(Option::is_some)
    {
        return Vec::new();
    }
    let vars: Vec<_> = patterns
        .iter()
        .map(|t| {
            [
                match &t.subject {
                    TermPattern::Variable(v) => Some(v),
                    _ => None,
                },
                match &t.predicate {
                    NamedNodePattern::Variable(v) => Some(v),
                    _ => None,
                },
                match &t.object {
                    TermPattern::Variable(v) => Some(v),
                    _ => None,
                },
            ]
        })
        .collect();
    let mut hops = vec![None; patterns.len()];
    let mut queue = std::collections::VecDeque::new();
    for (i, pr) in projections.iter().enumerate() {
        if pr.is_some() {
            queue.push_back((i, 0));
        }
    }
    while let Some((probe, depth)) = queue.pop_front() {
        if depth == 4 {
            continue;
        }
        for (i, slots) in vars.iter().enumerate() {
            if projections[i].is_some() || hops[i].is_some() {
                continue;
            }
            for (from, v) in slots.iter().enumerate() {
                if v.is_some()
                    && let Some(to) = vars[probe].iter().position(|x| x == v)
                {
                    hops[i] = Some(Hop { probe, from, to });
                    queue.push_back((i, depth + 1));
                    break;
                }
            }
        }
    }
    hops
}

/// A probe with its constants resolved to ids of a snapshot.
#[derive(Clone, Copy, Debug)]
enum RSlot {
    Any,
    Const(Id),
    Col(usize),
}

#[derive(Clone, Copy, Debug)]
enum RGraph {
    Default,
    Named,
    Graph(Id),
    Var(usize),
}

#[derive(Clone, Copy, Debug)]
struct RProbe {
    g: RGraph,
    s: RSlot,
    p: RSlot,
    o: RSlot,
    /// Index into `ExistsOp::projections`, or `None` when the probe binds 0 outer columns.
    proj: Option<usize>,
}

/// The triple patterns of `patterns` as probes, and whether a part of them escapes the
/// probes. `outer` names the input columns' variables.
pub struct Probes {
    probes: Vec<Probe>,
    unscoped: bool,
    /// inside a `GRAPH`
    nested: bool,
}

impl Probes {
    pub fn of(patterns: &[GraphPattern], outer: &[String]) -> Probes {
        let mut out = Probes {
            probes: Vec::new(),
            unscoped: false,
            nested: false,
        };
        let cols: Vec<(String, usize)> = outer
            .iter()
            .enumerate()
            .map(|(i, v)| (v.clone(), i))
            .collect();
        for p in patterns {
            out.walk(p, &PGraph::Default, &cols);
        }
        out
    }

    fn walk(&mut self, gp: &GraphPattern, g: &PGraph, cols: &[(String, usize)]) {
        use GraphPattern as GP;
        let col = |v: &str| cols.iter().find(|(n, _)| n == v).map(|(_, i)| *i);
        let term = |t: &TermPattern| match t {
            TermPattern::Variable(v) => col(v.as_str()).map_or(Slot::Any, Slot::Col),
            TermPattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
            TermPattern::Literal(l) => Slot::Const(Term::Literal(l.clone())),
            TermPattern::BlankNode(_) | TermPattern::Triple(_) => Slot::Any,
        };
        match gp {
            GP::Bgp { patterns } => {
                for t in patterns {
                    // a property function or a computed GeoSPARQL predicate reads triples
                    // its pattern does not name
                    if let NamedNodePattern::NamedNode(n) = &t.predicate
                        && super::super::compile::computed_predicate(n.as_str())
                    {
                        self.unscoped = true;
                        continue;
                    }
                    self.probes.push(Probe {
                        g: g.clone(),
                        s: term(&t.subject),
                        p: match &t.predicate {
                            NamedNodePattern::NamedNode(n) => {
                                Slot::Const(Term::NamedNode(n.clone()))
                            }
                            NamedNodePattern::Variable(v) => {
                                col(v.as_str()).map_or(Slot::Any, Slot::Col)
                            }
                        },
                        o: term(&t.object),
                    });
                }
            }
            GP::Path { .. } => self.unscoped = true,
            GP::Join { left, right }
            | GP::Union { left, right }
            | GP::Minus { left, right }
            | GP::Lateral { left, right }
            | GP::SemiJoin { left, right }
            | GP::AntiJoin { left, right } => {
                self.walk(left, g, cols);
                self.walk(right, g, cols);
            }
            GP::LeftJoin {
                left,
                right,
                expression,
            } => {
                self.walk(left, g, cols);
                self.walk(right, g, cols);
                if let Some(e) = expression {
                    self.expr(e, g, cols);
                }
            }
            GP::Filter { expr, inner } => {
                self.expr(expr, g, cols);
                self.walk(inner, g, cols);
            }
            GP::Extend {
                inner, expression, ..
            }
            | GP::Assign {
                inner, expression, ..
            }
            | GP::Unfold {
                inner, expression, ..
            } => {
                self.expr(expression, g, cols);
                self.walk(inner, g, cols);
            }
            GP::Graph { name, inner } => {
                let g = match name {
                    // the special graphs of ARQ read other graphs
                    NamedNodePattern::NamedNode(n) if n.as_str().starts_with("urn:x-arq:") => {
                        self.unscoped = true;
                        return;
                    }
                    NamedNodePattern::NamedNode(n) => PGraph::Graph(Term::NamedNode(n.clone())),
                    NamedNodePattern::Variable(v) => {
                        col(v.as_str()).map_or(PGraph::Named, PGraph::Var)
                    }
                };
                // a GRAPH inside a GRAPH still ranges over every graph, and a GRAPH
                // whose body can match without a quad depends on which graphs exist
                if self.nested || matches_without_quads(inner) {
                    self.unscoped = true;
                }
                let before = self.probes.len();
                let outer = std::mem::replace(&mut self.nested, true);
                self.walk(inner, &g, cols);
                self.nested = outer;
                if self.probes.len() == before {
                    self.unscoped = true;
                }
            }
            // the engine substitutes a subquery's projected variables only
            GP::Project { inner, variables } => {
                let kept: Vec<(String, usize)> = cols
                    .iter()
                    .filter(|(n, _)| variables.iter().any(|v| v.as_str() == n))
                    .cloned()
                    .collect();
                self.walk(inner, g, &kept);
            }
            GP::Group {
                inner,
                variables,
                aggregates,
            } => {
                for (_, a) in aggregates {
                    match a {
                        AggregateExpression::FunctionCall { expr, .. } => self.expr(expr, g, cols),
                        AggregateExpression::Call { args, .. } => {
                            for arg in args {
                                self.expr(arg, g, cols);
                            }
                        }
                        AggregateExpression::Fold {
                            expr, value, order, ..
                        } => {
                            self.expr(expr, g, cols);
                            if let Some(v) = value {
                                self.expr(v, g, cols);
                            }
                            for o in order {
                                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                                self.expr(e, g, cols);
                            }
                        }
                        AggregateExpression::CountSolutions { .. } => {}
                    }
                }
                let kept: Vec<(String, usize)> = cols
                    .iter()
                    .filter(|(n, _)| variables.iter().any(|v| v.as_str() == n))
                    .cloned()
                    .collect();
                self.walk(inner, g, &kept);
            }
            GP::OrderBy { inner, expression } => {
                for o in expression {
                    let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                    self.expr(e, g, cols);
                }
                self.walk(inner, g, cols);
            }
            GP::Distinct { inner } | GP::Reduced { inner } | GP::Slice { inner, .. } => {
                self.walk(inner, g, cols)
            }
            GP::Values { .. } => {}
            _ => self.unscoped = true,
        }
    }

    /// The patterns of the `EXISTS` in `e`.
    fn expr(&mut self, e: &Expression, g: &PGraph, cols: &[(String, usize)]) {
        let mut found = Vec::new();
        exists_patterns(e, &mut found);
        for p in found {
            self.walk(p, g, cols);
        }
    }
}

/// Whether `gp` can have a solution that matches no quad, such as an empty group, an
/// `OPTIONAL` over one, `VALUES` or an implicit group, so that a `GRAPH` around it has a
/// solution for every graph that exists.
pub(crate) fn matches_without_quads(gp: &GraphPattern) -> bool {
    use GraphPattern as GP;
    match gp {
        GP::Bgp { patterns } => patterns.is_empty(),
        GP::Path { .. } => false,
        GP::Join { left, right } | GP::Lateral { left, right } => {
            matches_without_quads(left) && matches_without_quads(right)
        }
        GP::LeftJoin { left, .. } | GP::Minus { left, .. } | GP::AntiJoin { left, .. } => {
            matches_without_quads(left)
        }
        GP::SemiJoin { left, right } => matches_without_quads(left) && matches_without_quads(right),
        GP::Union { left, right } => matches_without_quads(left) || matches_without_quads(right),
        GP::Filter { inner, .. }
        | GP::Extend { inner, .. }
        | GP::Assign { inner, .. }
        | GP::Unfold { inner, .. }
        | GP::Graph { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. }
        | GP::OrderBy { inner, .. } => matches_without_quads(inner),
        GP::Group {
            inner, variables, ..
        } => variables.is_empty() || matches_without_quads(inner),
        _ => true,
    }
}

/// The patterns of every `EXISTS` in `e`, outermost first.
pub fn exists_patterns<'a>(e: &'a Expression, out: &mut Vec<&'a GraphPattern>) {
    use Expression as E;
    match e {
        E::Exists(p) => out.push(p),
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
            exists_patterns(a, out);
            exists_patterns(b, out);
        }
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => exists_patterns(a, out),
        E::In(a, l) => {
            exists_patterns(a, out);
            l.iter().for_each(|x| exists_patterns(x, out));
        }
        E::If(a, b, c) => {
            exists_patterns(a, out);
            exists_patterns(b, out);
            exists_patterns(c, out);
        }
        E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|x| exists_patterns(x, out)),
        _ => {}
    }
}

#[derive(Clone, Copy, Debug)]
enum AskTarget {
    Existing(u32),
    Inserted(usize),
}

/// Output buffer built in Phase 1 of [`ExistsOp::apply_core`] before mutating operator state.
enum ApplyOutput {
    Plain {
        rows: Changes,
        lease: ScratchLease,
    },
    Annotated {
        rows: AChanges,
        ann_bytes: u64,
        lease: ScratchLease,
        mode: Provenance,
    },
}

fn unknown_ann_bytes(mode: Provenance) -> u64 {
    match mode {
        Provenance::Lineage => 48,
        Provenance::Why { .. } => 40,
        _ => 8,
    }
}

impl ApplyOutput {
    fn new(p: &Pass, prov: Option<Provenance>) -> Self {
        match prov {
            None => ApplyOutput::Plain {
                rows: Changes::new(),
                lease: p.scratch_lease(),
            },
            Some(mode) => ApplyOutput::Annotated {
                rows: AChanges::new(),
                ann_bytes: 0,
                lease: p.scratch_lease(),
                mode,
            },
        }
    }

    fn push(&mut self, width: usize, row: &[Id], weight: i64) -> Result<()> {
        let row_sz = (width as u64).saturating_mul(8);
        match self {
            ApplyOutput::Plain { rows, lease } => {
                let slot = std::mem::size_of::<(Row, i64)>();
                let old_cap = rows.capacity();
                let next_cap = vec_grown(old_cap, rows.len(), 1, slot);
                let vec_peak = if next_cap > old_cap {
                    (old_cap.saturating_add(next_cap) as u64).saturating_mul(slot as u64)
                } else {
                    (old_cap as u64).saturating_mul(slot as u64)
                };
                let next_payload = (rows.len() as u64 + 1).saturating_mul(row_sz);
                let peak = vec_peak.saturating_add(next_payload);
                if peak > lease.bytes() {
                    lease.try_set(peak)?;
                }
                rows.push((row.into(), weight));
                let settled = (rows.capacity() as u64)
                    .saturating_mul(slot as u64)
                    .saturating_add(next_payload);
                if settled < lease.bytes() {
                    lease.release(lease.bytes() - settled);
                }
            }
            ApplyOutput::Annotated {
                rows,
                ann_bytes,
                lease,
                mode,
            } => {
                let slot = std::mem::size_of::<(Row, i64, Ann)>();
                let old_cap = rows.capacity();
                let next_cap = vec_grown(old_cap, rows.len(), 1, slot);
                let vec_peak = if next_cap > old_cap {
                    (old_cap.saturating_add(next_cap) as u64).saturating_mul(slot as u64)
                } else {
                    (old_cap as u64).saturating_mul(slot as u64)
                };
                let ann_est = unknown_ann_bytes(*mode);
                let next_payload = (rows.len() as u64 + 1).saturating_mul(row_sz);
                let next_ann = ann_bytes.saturating_add(ann_est);
                let peak = vec_peak
                    .saturating_add(next_payload)
                    .saturating_add(next_ann);
                if peak > lease.bytes() {
                    lease.try_set(peak)?;
                }
                let ann = Ann::unknown(*mode, weight);
                debug_assert_eq!(ann.bytes(), ann_est);
                rows.push((row.into(), weight, ann));
                *ann_bytes = next_ann;
                let settled = (rows.capacity() as u64)
                    .saturating_mul(slot as u64)
                    .saturating_add(next_payload)
                    .saturating_add(next_ann);
                if settled < lease.bytes() {
                    lease.release(lease.bytes() - settled);
                }
            }
        }
        Ok(())
    }

    fn case_a_row(&self, idx: usize) -> &[Id] {
        match self {
            ApplyOutput::Plain { rows, .. } => &rows[idx].0,
            ApplyOutput::Annotated { rows, .. } => &rows[idx].0,
        }
    }
}

#[derive(Debug)]
pub struct ExistsOp {
    pub inner: Node,
    /// the condition, over the inner's rows
    pub expr: Expression,
    /// the footprint of the condition's patterns
    pub footprint: Footprint,
    probes: Vec<Probe>,
    /// For each probe in `probes`, its deduplicated projection index in `projections`
    /// (`None` when `unscoped` or when the probe binds 0 outer columns).
    probe_proj: Vec<Option<usize>>,
    anchors: Vec<Option<Hop>>,
    unscoped: bool,
    /// Dense table of live input rows (`weight != 0`) and whether the condition held.
    entries: Vec<RowEntry>,
    /// Lookup from row slice to dense `RowId` in `entries` (no duplicate `Row` allocation).
    row_index: HashTable<u32>,
    /// High-water physical capacity of `row_index` for sizing rehashes when `growth_left == 0`.
    row_index_cap: usize,
    /// Projection-indexed posting tables, one per distinct non-empty probe column tuple.
    projections: Vec<ProjectionIndex>,
    resolved: Option<Resolved>,
    prov: Provenance,
    /// Number of left rows inspected by the most recent `affected` call, for tests.
    #[cfg(test)]
    last_inspected: u64,
}

impl Clone for ExistsOp {
    fn clone(&self) -> Self {
        let row_index = self.row_index.clone();
        // Hashbrown's `Clone` preserves the underlying bucket allocation and tombstones,
        // so preserve the physical capacity high-water mark when sizing future resizes.
        let row_index_cap = self.row_index_cap.max(row_index.capacity());
        ExistsOp {
            inner: self.inner.clone(),
            expr: self.expr.clone(),
            footprint: self.footprint.clone(),
            probes: self.probes.clone(),
            probe_proj: self.probe_proj.clone(),
            anchors: self.anchors.clone(),
            unscoped: self.unscoped,
            entries: self.entries.clone(),
            row_index,
            row_index_cap,
            projections: self.projections.clone(),
            resolved: self.resolved.clone(),
            prov: self.prov,
            #[cfg(test)]
            last_inspected: self.last_inspected,
        }
    }
}

impl ExistsOp {
    pub fn new(inner: Node, expr: Expression, footprint: Footprint, probes: Probes) -> ExistsOp {
        let mut projections: Vec<ProjectionIndex> = Vec::new();
        let mut probe_proj: Vec<Option<usize>> = Vec::with_capacity(probes.probes.len());
        if probes.unscoped {
            probe_proj.resize(probes.probes.len(), None);
        } else {
            for pr in &probes.probes {
                let (cols, arity) = pr.cols();
                if arity == 0 {
                    probe_proj.push(None);
                } else if let Some(idx) = projections.iter().position(|p| {
                    p.arity == arity && p.cols[..arity as usize] == cols[..arity as usize]
                }) {
                    probe_proj.push(Some(idx));
                } else {
                    let idx = projections.len();
                    projections.push(ProjectionIndex::new(cols, arity));
                    probe_proj.push(Some(idx));
                }
            }
        }
        ExistsOp {
            inner,
            anchors: anchors(&expr, &probe_proj),
            expr,
            footprint,
            probes: probes.probes,
            probe_proj,
            unscoped: probes.unscoped,
            entries: Vec::new(),
            row_index: HashTable::new(),
            row_index_cap: 0,
            projections,
            resolved: None,
            prov: Provenance::None,
            #[cfg(test)]
            last_inspected: 0,
        }
    }

    pub fn enable_prov(&mut self, mode: Provenance) {
        self.prov = mode;
    }

    /// Whether the condition's answers can scope to fewer than every row, for EXPLAIN.
    pub fn scoped(&self) -> bool {
        !self.unscoped
    }

    #[cfg(test)]
    pub(crate) fn last_inspected(&self) -> u64 {
        self.last_inspected
    }

    #[cfg(test)]
    pub(crate) fn live_rows(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn assert_invariants(&self) {
        assert_eq!(self.entries.len(), self.row_index.len());
        assert!(self.row_index_cap >= self.row_index.capacity());
        for (idx, entry) in self.entries.iter().enumerate() {
            assert_ne!(entry.weight, 0, "zero-weight row stored at {idx}");
            assert_eq!(
                entry.row.len(),
                self.inner.schema.len(),
                "row width mismatch at {idx}"
            );
            assert_eq!(
                self.find_row(&entry.row),
                Some(idx as u32),
                "row_index mismatch at {idx}"
            );
        }
        for (p_idx, proj) in self.projections.iter().enumerate() {
            assert_eq!(
                proj.positions.len(),
                self.entries.len(),
                "projection {p_idx} positions length mismatch"
            );
            assert!(proj.postings_cap >= proj.postings.capacity());
            let mut total_ids = 0usize;
            let mut total_cap = 0usize;
            for list in proj.postings.values() {
                match list {
                    PostingList::One(_) => total_ids += 1,
                    PostingList::Many(v) => {
                        assert!(
                            v.len() >= 2,
                            "projection {p_idx} Many posting must hold >= 2 ids"
                        );
                        total_ids += v.len();
                        total_cap += v.capacity();
                    }
                }
            }
            assert_eq!(
                total_ids,
                self.entries.len(),
                "projection {p_idx} posting id count mismatch"
            );
            assert_eq!(
                total_cap, proj.posting_cap_total,
                "projection {p_idx} posting_cap_total drift"
            );
            let mut expected_masks = [0usize; 16];
            for (id, entry) in self.entries.iter().enumerate() {
                let (key, mask) = proj.key_and_mask(&entry.row);
                expected_masks[mask as usize] += 1;
                let pos = proj.positions[id] as usize;
                let slice = proj
                    .postings
                    .get(&key)
                    .expect("live row missing from projection")
                    .as_slice();
                assert_eq!(
                    slice[pos], id as u32,
                    "projection {p_idx} position mismatch for row {id}"
                );
            }
            assert_eq!(
                proj.mask_counts, expected_masks,
                "projection {p_idx} mask_counts mismatch"
            );
            let mut expected_bits = 0u16;
            for (m, &c) in expected_masks.iter().enumerate() {
                if c > 0 {
                    expected_bits |= 1u16 << m;
                }
            }
            assert_eq!(
                proj.present_masks, expected_bits,
                "projection {p_idx} present_masks mismatch"
            );
        }
    }

    #[inline]
    fn find_row(&self, row: &[Id]) -> Option<u32> {
        let h = hash_row(row);
        self.row_index
            .find(h, |&id| self.entries[id as usize].row.as_ref() == row)
            .copied()
    }

    fn clear_state(&mut self) {
        self.entries = Vec::new();
        self.row_index = HashTable::new();
        self.row_index_cap = 0;
        for proj in &mut self.projections {
            proj.clear();
        }
    }

    fn bytes_for_insert(&self, row: &[Id]) -> u64 {
        let mut peak = self.bytes();
        let width_bytes = (self.inner.schema.len() as u64).saturating_mul(8);
        peak = peak.saturating_add(width_bytes);

        let entry_sz = std::mem::size_of::<RowEntry>();
        let entries_cap = self.entries.capacity();
        let next_entries_cap = vec_grown(entries_cap, self.entries.len(), 1, entry_sz);
        if next_entries_cap > entries_cap {
            peak = peak.saturating_add((next_entries_cap as u64).saturating_mul(entry_sz as u64));
        }

        // `capacity() - len()` is hashbrown's exact `growth_left`; a resize/rehash
        // is only possible when `growth_left == 0` (`len >= capacity`).
        if self.row_index.len() >= self.row_index.capacity() {
            let phys_cap = self.row_index_cap.max(self.row_index.capacity());
            let next_ri_cap = table_grown(phys_cap, phys_cap, 1);
            peak = peak.saturating_add(table_bytes_for::<u32>(next_ri_cap) as u64);
        }

        for proj in &self.projections {
            peak = peak.saturating_add(proj.extra_peak_for_insert(row));
        }
        peak
    }

    fn insert_row(&mut self, row: Row, weight: i64, held: bool) {
        debug_assert_ne!(weight, 0);
        debug_assert!(self.find_row(&row).is_none());
        let row_id = self.entries.len() as u32;
        let h = hash_row(&row);
        for proj in &mut self.projections {
            proj.insert(&row, row_id);
        }
        self.entries.push(RowEntry { row, weight, held });
        let entries = &self.entries;
        self.row_index
            .insert_unique(h, row_id, |&other| hash_row(&entries[other as usize].row));
        self.row_index_cap = self.row_index_cap.max(self.row_index.capacity());
    }

    fn remove_row(&mut self, row: &[Id]) {
        let h = hash_row(row);
        let entry = self
            .row_index
            .find_entry(h, |&id| self.entries[id as usize].row.as_ref() == row)
            .expect("removing missing row from ExistsOp");
        let row_id = *entry.get();
        entry.remove();

        let last_id = (self.entries.len() - 1) as u32;
        {
            let removed_row = &self.entries[row_id as usize].row;
            for proj in &mut self.projections {
                proj.detach(removed_row, row_id);
            }
        }
        self.entries.swap_remove(row_id as usize);
        if row_id != last_id {
            let moved_row = &self.entries[row_id as usize].row;
            let moved_h = hash_row(moved_row);
            let slot = self
                .row_index
                .find_mut(moved_h, |&id| id == last_id)
                .expect("relocated row missing from ExistsOp::row_index");
            *slot = row_id;
            for proj in &mut self.projections {
                proj.relocate(moved_row, row_id, last_id);
            }
        } else {
            for proj in &mut self.projections {
                proj.pop_position();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rollback_phase2(
        &mut self,
        dl: &[(Row, i64)],
        applied_deletes: &[(usize, bool)],
        applied_inserts: &[(usize, bool)],
        applied_surviving: &[(usize, bool, bool)],
        output: &ApplyOutput,
        applied_case_a: usize,
        p: &mut Pass,
        tracked: &mut u64,
        base: u64,
    ) {
        // 1. Undo case-A held flips in place (zero allocation).
        for ca_idx in 0..applied_case_a {
            let id = self
                .find_row(output.case_a_row(ca_idx))
                .expect("case-A row missing");
            self.entries[id as usize].held = !self.entries[id as usize].held;
        }
        // 2. Undo surviving dl weight/held updates in place (zero allocation).
        for &(dl_idx, old_held, _) in applied_surviving {
            let (r, dw) = &dl[dl_idx];
            let id = self.find_row(r).expect("surviving dl row missing");
            let entry = &mut self.entries[id as usize];
            entry.weight -= *dw;
            entry.held = old_held;
        }
        // 3. Remove newly inserted rows in reverse order (zero allocation).
        for &(dl_idx, _) in applied_inserts.iter().rev() {
            self.remove_row(&dl[dl_idx].0);
        }
        // 4. Restore physically deleted rows without exceeding admitted `tracked` bytes.
        //    `entries` already has capacity for all pre-pass rows, row payloads and any
        //    downgraded posting capacity were kept reserved in `freed_for_undo`, and any
        //    tombstoned hash table or `Many` growth is cleared/rebuilt in-place.
        if !applied_deletes.is_empty() {
            let start_id = self.entries.len();
            for &(dl_idx, old_held) in applied_deletes {
                let (r, dw) = &dl[dl_idx];
                self.entries.push(RowEntry {
                    row: r.clone(),
                    weight: -*dw,
                    held: old_held,
                });
            }
            for id in start_id..self.entries.len() {
                if self.row_index.len() >= self.row_index.capacity() && !self.row_index.is_empty() {
                    self.row_index.clear();
                    let entries = &self.entries;
                    for prev_id in 0..id {
                        let prev_h = hash_row(&entries[prev_id].row);
                        self.row_index
                            .insert_unique(prev_h, prev_id as u32, |&other| {
                                hash_row(&entries[other as usize].row)
                            });
                    }
                }
                let entries = &self.entries;
                let h = hash_row(&entries[id].row);
                self.row_index.insert_unique(h, id as u32, |&other| {
                    hash_row(&entries[other as usize].row)
                });
                self.row_index_cap = self.row_index_cap.max(self.row_index.capacity());
            }
            for proj in &mut self.projections {
                for id in start_id..self.entries.len() {
                    if proj.needs_rebuild_for_rollback(&self.entries[id].row) {
                        proj.rebuild_in_place(&self.entries);
                        break;
                    }
                    proj.insert_for_rollback(&self.entries[id].row, id as u32);
                }
            }
        }
        debug_assert!(
            self.bytes() <= *tracked,
            "rollback must never exceed admitted bytes ({} > {})",
            self.bytes(),
            *tracked
        );
        let target = self.bytes().max(base);
        if target < *tracked {
            let _ = p.sync_op_state(tracked, target);
        }
    }

    /// For a positive two-edge chain with a single inequality, group
    /// the candidate rows by their bound start node. Read the extremum
    /// from the current snapshot, so deleting one of several equal maxima
    /// still leaves the others. Other comparison domains use substitution.
    fn integer_extrema(&self, p: &Pass, refs: &[&[Id]]) -> Result<Option<Vec<bool>>> {
        use spargebra::algebra::Expression as E;
        use sparkles_core::id::Tag;
        if self.unscoped || p.inference.is_some() || p.new.union_default_graph {
            return Ok(None);
        }
        let E::Exists(gp) = &self.expr else {
            return Ok(None);
        };
        let GraphPattern::Filter { expr, inner } = gp.as_ref() else {
            return Ok(None);
        };
        let GraphPattern::Bgp { patterns } = inner.as_ref() else {
            return Ok(None);
        };
        let [edge, value] = patterns.as_slice() else {
            return Ok(None);
        };
        let (lhs, rhs, max, equal) = match expr {
            E::Greater(a, b) => (a, b, true, false),
            E::GreaterOrEqual(a, b) => (a, b, true, true),
            E::Less(a, b) => (a, b, false, false),
            E::LessOrEqual(a, b) => (a, b, false, true),
            _ => return Ok(None),
        };
        let (
            E::Variable(test),
            E::Variable(limit),
            TermPattern::Variable(start),
            TermPattern::Variable(mid),
            TermPattern::Variable(join),
            TermPattern::Variable(end),
            NamedNodePattern::NamedNode(link),
            NamedNodePattern::NamedNode(attr),
        ) = (
            lhs.as_ref(),
            rhs.as_ref(),
            &edge.subject,
            &edge.object,
            &value.subject,
            &value.object,
            &edge.predicate,
            &value.predicate,
        )
        else {
            return Ok(None);
        };
        let col = |name: &str| {
            self.inner
                .schema
                .iter()
                .position(|&v| p.vars[v as usize] == name)
        };
        if mid != join
            || end != test
            || mid == end
            || col(mid.as_str()).is_some()
            || col(end.as_str()).is_some()
        {
            return Ok(None);
        }
        let (Some(start), Some(limit), Some(link), Some(attr)) = (
            col(start.as_str()),
            col(limit.as_str()),
            p.new.lookup_iri(link.as_str()),
            p.new.lookup_iri(attr.as_str()),
        ) else {
            return Ok(None);
        };
        let mut values = TrackedMap::new(p);
        let mut flags = Vec::with_capacity(refs.len());
        for r in refs {
            p.tick()?;
            let key = r[start];
            if key.is_undef() || key.tag() == Tag::Local || r[limit].tag() != Tag::Int {
                return Ok(None);
            }
            let limit = r[limit].as_i64();
            let best = if let Some(&v) = values.inner.get(&key) {
                v
            } else {
                let mut best: Option<i64> = None;
                let mut valid = true;
                p.scan(
                    Which::New,
                    Some(key),
                    Some(link),
                    None,
                    GraphSel::Default,
                    &mut |q| {
                        p.tick()?;
                        p.scan(
                            Which::New,
                            Some(q[2]),
                            Some(attr),
                            None,
                            GraphSel::Default,
                            &mut |q| {
                                p.tick()?;
                                if q[2].tag() != Tag::Int {
                                    valid = false;
                                    return Ok(false);
                                }
                                let v = q[2].as_i64();
                                best = Some(
                                    best.map_or(v, |old| if max { old.max(v) } else { old.min(v) }),
                                );
                                Ok(true)
                            },
                        )?;
                        Ok(valid)
                    },
                )?;
                if !valid {
                    return Ok(None);
                }
                // A bounded memo suffices for repeated thresholds at one key.
                if values.inner.len() < 1024 {
                    values.insert(key, best)?;
                }
                best
            };
            flags.push(
                best.is_some_and(|v| {
                    (equal && v == limit) || if max { v > limit } else { v < limit }
                }),
            );
        }
        Ok(Some(flags))
    }

    /// Evaluate the condition on borrowed row slices, pre-admitting the returned flags.
    fn eval_refs(&self, p: &mut Pass, refs: &[&[Id]]) -> Result<Guarded<Vec<bool>>> {
        let mut lease = p.scratch_lease();
        if refs.is_empty() {
            return Ok(Guarded::new(Vec::new(), lease));
        }
        lease.try_set(refs.len() as u64)?;
        if let Some(flags) = self.integer_extrema(p, refs)? {
            return Ok(Guarded::new(flags, lease));
        }
        let v = p.eval(&self.inner.schema, refs, &self.expr, true)?;
        let out: Vec<bool> = v
            .into_iter()
            .map(|b| b == Some(Id::from_bool(true)))
            .collect();
        lease.try_set(out.capacity() as u64)?;
        Ok(Guarded::new(out, lease))
    }

    /// The probes with their constants as ids of the pass's new snapshot. A probe whose
    /// constant the snapshot lacks matches nothing.
    fn resolved_probes(&self, p: &Pass) -> Result<TrackedVec<RProbe>> {
        let slot = |s: &Slot| -> Option<RSlot> {
            Some(match s {
                Slot::Any => RSlot::Any,
                Slot::Col(c) => RSlot::Col(*c),
                Slot::Const(t) => RSlot::Const(p.constant(t)?),
            })
        };
        let mut out = TrackedVec::with_capacity(p, self.probes.len())?;
        for (pr, &proj) in self.probes.iter().zip(&self.probe_proj) {
            let g = match &pr.g {
                PGraph::Default => RGraph::Default,
                PGraph::Named => RGraph::Named,
                PGraph::Var(c) => RGraph::Var(*c),
                PGraph::Graph(t) => match p.constant(t) {
                    Some(id) => RGraph::Graph(id),
                    None => continue,
                },
            };
            let (Some(s), Some(pred), Some(o)) = (slot(&pr.s), slot(&pr.p), slot(&pr.o)) else {
                continue;
            };
            out.push(RProbe {
                g,
                s,
                p: pred,
                o,
                proj,
            })?;
        }
        Ok(out)
    }

    /// Match quad `q` against resolved probe `pr`. For a probe with `arity > 0`, returns
    /// its projected key ordered by `cols[0..arity]`. For `arity == 0`, returns
    /// `Some(ProjKey::EMPTY)` when `q` matches.
    fn match_probe(
        pr: &RProbe,
        cols: &[usize; 4],
        arity: u8,
        q: &[Id; 4],
        union: bool,
    ) -> Option<ProjKey> {
        let mut vals = [Id::UNDEF; 4];
        let mut bound = 0u8;
        let n = arity as usize;
        let mut bind = |c: usize, v: Id| -> bool {
            let mut j = 0;
            while j < n {
                if cols[j] == c {
                    let bit = 1u8 << j;
                    if (bound & bit) != 0 {
                        return vals[j] == v;
                    }
                    vals[j] = v;
                    bound |= bit;
                    return true;
                }
                j += 1;
            }
            unreachable!("probe column missing from projection")
        };
        let ok = match pr.g {
            RGraph::Default => q[3] == Id::DEFAULT_GRAPH || (union && q[3] != Id::DEFAULT_GRAPH),
            RGraph::Named => q[3] != Id::DEFAULT_GRAPH,
            RGraph::Graph(g) => q[3] == g,
            RGraph::Var(c) => q[3] != Id::DEFAULT_GRAPH && bind(c, q[3]),
        };
        if !ok {
            return None;
        }
        for (slot, v) in [(pr.s, q[0]), (pr.p, q[1]), (pr.o, q[2])] {
            let ok = match slot {
                RSlot::Any => true,
                RSlot::Const(x) => x == v,
                RSlot::Col(c) => bind(c, v),
            };
            if !ok {
                return None;
            }
        }
        Some(ProjKey(vals))
    }

    fn collect_postings(
        &self,
        pidx: usize,
        pr: &RProbe,
        q: &[Id; 4],
        union: bool,
        matched_postings: &mut TrackedSet<(u32, ProjKey)>,
    ) -> Result<()> {
        let proj = &self.projections[pidx];
        if proj.present_masks == 0 {
            return Ok(());
        }
        if let Some(binding) = Self::match_probe(pr, &proj.cols, proj.arity, q, union) {
            let full_mask = (1u8 << proj.arity) - 1;
            if proj.present_masks == (1u16 << full_mask) {
                if proj.postings.contains_key(&binding) {
                    matched_postings.insert((pidx as u32, binding))?;
                }
            } else {
                let mut masks = proj.present_masks;
                while masks != 0 {
                    let mask = masks.trailing_zeros() as u8;
                    masks &= masks - 1;
                    let probe_key = binding.masked(mask);
                    if proj.postings.contains_key(&probe_key) {
                        matched_postings.insert((pidx as u32, probe_key))?;
                    }
                }
            }
        }

        Ok(())
    }

    /// Follow the same complete path on each side of a commit. Each
    /// changed solution has a witness entirely on one side. Extra joins
    /// ignored here are enforced by the normal evaluator.
    #[allow(clippy::too_many_arguments)]
    fn reverse(
        &self,
        p: &Pass,
        side: Which,
        probes: &[RProbe],
        i: usize,
        q: &[Id; 4],
        remaining: &mut usize,
        hits: &mut TrackedSet<(u32, ProjKey)>,
    ) -> Result<bool> {
        let Some(Some(hop)) = self.anchors.get(i) else {
            return Ok(false);
        };
        let next = &probes[hop.probe];
        let mut bounds = [next.s, next.p, next.o].map(|r| match r {
            RSlot::Const(v) => Some(v),
            _ => None,
        });
        bounds[hop.to] = Some(q[hop.from]);
        let [s, pred, o] = bounds;
        let union = p.new.union_default_graph;
        let graph = if union {
            GraphSel::Named
        } else {
            GraphSel::Default
        };
        let mut complete = true;
        p.scan_examined(side, s, pred, o, graph, &mut |row, visible| {
            p.tick()?;
            if *remaining == 0 {
                complete = false;
                return Ok(false);
            }
            *remaining -= 1;
            if visible {
                if let Some(idx) = next.proj {
                    self.collect_postings(idx, next, &row, union, hits)?;
                } else {
                    complete = self.reverse(p, side, probes, hop.probe, &row, remaining, hits)?;
                }
            }
            Ok(complete)
        })?;
        Ok(complete)
    }

    /// The live row ids whose answer the pass can have changed: none when its changes miss
    /// the condition's footprint, all live rows on an unscoped change, and otherwise the
    /// deduplicated union of projection-indexed posting lists for every compatible binding
    /// (including partially unbound rows).
    fn affected(&mut self, p: &mut Pass) -> Result<Guarded<Vec<u32>>> {
        #[cfg(test)]
        {
            self.last_inspected = 0;
        }
        if p.full || (p.added.is_empty() && p.removed.is_empty()) || self.entries.is_empty() {
            return Ok(Guarded::new(Vec::new(), p.scratch_lease()));
        }
        if !self.resolved.as_ref().is_some_and(|r| r.current(&p.new)) {
            self.resolved = Some(self.footprint.resolve(&p.new));
        }
        let r = self.resolved.as_ref().expect("resolved above");
        if !r.touches(p.added.iter().chain(p.removed.iter())) {
            return Ok(Guarded::new(Vec::new(), p.scratch_lease()));
        }

        let mut all = self.unscoped;
        let mut matched_postings: TrackedSet<(u32, ProjKey)> = TrackedSet::new(p);
        if !all {
            let probes = self.resolved_probes(p)?;
            let union = p.new.union_default_graph;
            let mut remaining = 16_384;
            'quads: for q in p.added.iter().chain(p.removed.iter()) {
                p.tick()?;
                for (i, pr) in probes.inner.iter().enumerate() {
                    match pr.proj {
                        None => {
                            if Self::match_probe(pr, &[0; 4], 0, q, union).is_some() {
                                if p.inference.is_some() || probes.inner.len() != self.anchors.len()
                                {
                                    all = true;
                                    break 'quads;
                                }
                                for side in [Which::Old, Which::New] {
                                    if !self.reverse(
                                        p,
                                        side,
                                        &probes.inner,
                                        i,
                                        q,
                                        &mut remaining,
                                        &mut matched_postings,
                                    )? {
                                        all = true;
                                        break 'quads;
                                    }
                                }
                            }
                        }
                        Some(pidx) => {
                            self.collect_postings(pidx, pr, q, union, &mut matched_postings)?;
                        }
                    }
                }
            }
            drop(probes);
        }

        if all {
            drop(matched_postings);
            let mut out = TrackedVec::with_capacity(p, self.entries.len())?;
            for (id, entry) in self.entries.iter().enumerate() {
                p.tick()?;
                #[cfg(test)]
                {
                    self.last_inspected += 1;
                }
                if entry.weight != 0 {
                    out.push(id as u32)?;
                }
            }
            let (rows, lease) = out.into_parts();
            return Ok(Guarded::new(rows, lease));
        }

        if matched_postings.inner.is_empty() {
            drop(matched_postings);
            return Ok(Guarded::new(Vec::new(), p.scratch_lease()));
        }

        // Single posting list: live row ids inside one posting list are already unique.
        if matched_postings.inner.len() == 1 {
            let &(pidx, key) = matched_postings.inner.iter().next().expect("len == 1");
            let slice = self.projections[pidx as usize]
                .postings
                .get(&key)
                .expect("verified posting key")
                .as_slice();
            let mut out = TrackedVec::with_capacity(p, slice.len())?;
            for &row_id in slice {
                p.tick()?;
                #[cfg(test)]
                {
                    self.last_inspected += 1;
                }
                out.push(row_id)?;
            }
            drop(matched_postings);
            let (rows, lease) = out.into_parts();
            return Ok(Guarded::new(rows, lease));
        }

        // Multiple posting lists: union and deduplicate candidate row ids before weight updates.
        let mut seen_rows: TrackedSet<u32> = TrackedSet::new(p);
        let mut out: TrackedVec<u32> = TrackedVec::new(p);
        for &(pidx, key) in &matched_postings.inner {
            let slice = self.projections[pidx as usize]
                .postings
                .get(&key)
                .expect("verified posting key")
                .as_slice();
            for &row_id in slice {
                p.tick()?;
                #[cfg(test)]
                {
                    self.last_inspected += 1;
                }
                if seen_rows.insert(row_id)? {
                    out.push(row_id)?;
                }
            }
        }
        drop(seen_rows);
        drop(matched_postings);
        let (rows, lease) = out.into_parts();
        Ok(Guarded::new(rows, lease))
    }

    fn apply_core(
        &mut self,
        p: &mut Pass,
        dl: Guarded<Changes>,
        affected: Guarded<Vec<u32>>,
        prov_out: Option<Provenance>,
    ) -> Result<ApplyOutput> {
        let width = self.inner.schema.len();

        // Phase 1: read-only analysis, evaluation, and output construction. Any error or
        // memory refusal here leaves `self` completely untouched.
        let mut dl_by_id: TrackedMap<u32, usize> = TrackedMap::new(p);
        for (dl_idx, (r, dw)) in dl.value.iter().enumerate() {
            p.tick()?;
            if *dw != 0
                && let Some(id) = self.find_row(r)
            {
                dl_by_id.insert(id, dl_idx)?;
            }
        }

        let mut ask_targets: TrackedVec<AskTarget> = TrackedVec::new(p);
        let mut ask_refs: TrackedVec<&[Id]> = TrackedVec::new(p);
        for &row_id in &affected.value {
            p.tick()?;
            if let Some(&dl_idx) = dl_by_id.inner.get(&row_id)
                && self.entries[row_id as usize].weight + dl.value[dl_idx].1 == 0
            {
                // Row is deleted in this pass; its new `EXISTS` answer does not affect output.
                continue;
            }
            ask_targets.push(AskTarget::Existing(row_id))?;
            ask_refs.push(&self.entries[row_id as usize].row[..])?;
        }
        for (dl_idx, (r, dw)) in dl.value.iter().enumerate() {
            p.tick()?;
            if *dw != 0 && self.find_row(r).is_none() {
                ask_targets.push(AskTarget::Inserted(dl_idx))?;
                ask_refs.push(&r[..])?;
            }
        }

        let answers = self.eval_refs(p, &ask_refs.inner)?;
        drop(ask_refs);
        drop(affected);

        let mut affected_in_dl: TrackedMap<u32, bool> = TrackedMap::new(p);
        let mut insert_answers: TrackedVec<(usize, bool)> = TrackedVec::new(p);
        let mut deleted_undo: TrackedVec<(usize, bool)> = TrackedVec::new(p);
        let mut surviving_dl: TrackedVec<(usize, bool, bool)> = TrackedVec::new(p);
        let mut output = ApplyOutput::new(p, prov_out);
        let mut case_a_count = 0usize;

        for (target, &nh) in ask_targets.inner.iter().zip(&answers.value) {
            p.tick()?;
            match *target {
                AskTarget::Existing(id) => {
                    if dl_by_id.inner.contains_key(&id) {
                        affected_in_dl.insert(id, nh)?;
                    } else {
                        let entry = &self.entries[id as usize];
                        if entry.held != nh {
                            let delta_w = if nh { entry.weight } else { -entry.weight };
                            output.push(width, &entry.row, delta_w)?;
                            case_a_count += 1;
                        }
                    }
                }
                AskTarget::Inserted(dl_idx) => {
                    insert_answers.push((dl_idx, nh))?;
                }
            }
        }

        drop(ask_targets);
        drop(answers);
        drop(dl_by_id);

        let mut ins_pos = 0usize;
        for (dl_idx, (r, dw)) in dl.value.iter().enumerate() {
            p.tick()?;
            if *dw == 0 {
                continue;
            }
            match self.find_row(r) {
                Some(id) => {
                    let entry = &self.entries[id as usize];
                    let ow = entry.weight;
                    let oh = entry.held;
                    let nw = ow + *dw;
                    let nh = if nw == 0 {
                        false
                    } else {
                        affected_in_dl.inner.get(&id).copied().unwrap_or(oh)
                    };
                    let before = if oh { ow } else { 0 };
                    let after = if nh { nw } else { 0 };
                    if after != before {
                        output.push(width, r, after - before)?;
                    }
                    if nw == 0 {
                        deleted_undo.push((dl_idx, oh))?;
                    } else {
                        surviving_dl.push((dl_idx, oh, nh))?;
                    }
                }
                None => {
                    let (ins_dl_idx, nh) = insert_answers.inner[ins_pos];
                    debug_assert_eq!(ins_dl_idx, dl_idx);
                    ins_pos += 1;
                    if nh {
                        output.push(width, r, *dw)?;
                    }
                }
            }
        }
        drop(affected_in_dl);

        // Phase 2: mutate live state with exact pre-admission, cooperative cancellation
        // on every loop, and budget-preserving rollback. Physical deletions run first so
        // same-delta replacements reuse vacated hash-table slots, while `freed_for_undo`
        // keeps deletion-freed bytes reserved until commit so rollback never exceeds
        // admitted credit even when a surviving structure grows before a later failure.
        let base = self.bytes();
        let mut tracked = base;
        let mut freed_for_undo = 0u64;

        // Phase 2a: physical deletions (polled on every row; zero allocation).
        for (del_idx, &(dl_idx, _)) in deleted_undo.inner.iter().enumerate() {
            if let Err(e) = p.tick() {
                self.rollback_phase2(
                    &dl.value,
                    &deleted_undo.inner[..del_idx],
                    &[],
                    &[],
                    &output,
                    0,
                    p,
                    &mut tracked,
                    base,
                );
                return Err(e);
            }
            let bytes_before = self.bytes();
            self.remove_row(&dl.value[dl_idx].0);
            freed_for_undo =
                freed_for_undo.saturating_add(bytes_before.saturating_sub(self.bytes()));
        }

        // Phase 2b: insertions (polled on every row; reuses vacated slots while keeping
        // `freed_for_undo` reserved until commit).
        for (idx, &(dl_idx, nh)) in insert_answers.inner.iter().enumerate() {
            if let Err(e) = p.tick() {
                self.rollback_phase2(
                    &dl.value,
                    &deleted_undo.inner,
                    &insert_answers.inner[..idx],
                    &[],
                    &output,
                    0,
                    p,
                    &mut tracked,
                    base,
                );
                return Err(e);
            }
            if self.entries.len() >= u32::MAX as usize {
                self.rollback_phase2(
                    &dl.value,
                    &deleted_undo.inner,
                    &insert_answers.inner[..idx],
                    &[],
                    &output,
                    0,
                    p,
                    &mut tracked,
                    base,
                );
                return Err(Error::BudgetExceeded(sparkles_core::error::Budget {
                    kind: sparkles_core::error::BudgetKind::Memory,
                    limit: u64::MAX,
                    requested: u64::MAX,
                }));
            }
            let (r, dw) = &dl.value[dl_idx];
            let peak = self.bytes_for_insert(r).saturating_add(freed_for_undo);
            if peak > tracked
                && let Err(e) = p.sync_op_state(&mut tracked, peak)
            {
                self.rollback_phase2(
                    &dl.value,
                    &deleted_undo.inner,
                    &insert_answers.inner[..idx],
                    &[],
                    &output,
                    0,
                    p,
                    &mut tracked,
                    base,
                );
                return Err(e);
            }
            self.insert_row(r.clone(), *dw, nh);
            let settled = self.bytes().saturating_add(freed_for_undo).max(base);
            if settled < tracked {
                let _ = p.sync_op_state(&mut tracked, settled);
            }
        }

        // Phase 2c: in-place updates on surviving pre-existing rows (zero allocation).
        for (surv_idx, &(dl_idx, _old_held, nh)) in surviving_dl.inner.iter().enumerate() {
            if let Err(e) = p.tick() {
                self.rollback_phase2(
                    &dl.value,
                    &deleted_undo.inner,
                    &insert_answers.inner,
                    &surviving_dl.inner[..surv_idx],
                    &output,
                    0,
                    p,
                    &mut tracked,
                    base,
                );
                return Err(e);
            }
            let (r, dw) = &dl.value[dl_idx];
            let id = self.find_row(r).expect("surviving dl row missing");
            let entry = &mut self.entries[id as usize];
            entry.weight += *dw;
            entry.held = nh;
        }
        for ca_idx in 0..case_a_count {
            if let Err(e) = p.tick() {
                self.rollback_phase2(
                    &dl.value,
                    &deleted_undo.inner,
                    &insert_answers.inner,
                    &surviving_dl.inner,
                    &output,
                    ca_idx,
                    p,
                    &mut tracked,
                    base,
                );
                return Err(e);
            }
            let id = self
                .find_row(output.case_a_row(ca_idx))
                .expect("surviving affected row missing");
            self.entries[id as usize].held = !self.entries[id as usize].held;
        }

        // Commit point: release `freed_for_undo` and collapse completely empty state.
        if self.entries.is_empty() {
            self.clear_state();
        }
        p.sync_op_state(&mut tracked, self.bytes().max(base))?;

        drop(deleted_undo);
        drop(insert_answers);
        drop(surviving_dl);
        drop(dl);
        Ok(output)
    }

    /// Discard input annotations and consolidate logical weights into plain [`Changes`]
    /// using pre-admitted storage.
    fn consolidate_annotated_to_plain(
        &self,
        p: &mut Pass,
        width: usize,
        raw: AChanges,
        mut raw_lease: ScratchLease,
    ) -> Result<Guarded<Changes>> {
        let row_sz = (width as u64).saturating_mul(8);
        let slot_sz = std::mem::size_of::<(Row, i64)>() as u64;
        if raw.len() <= 1 {
            let mut iter = raw.into_iter();
            let item = iter.next().and_then(|(r, w, ann)| {
                drop(ann);
                (w != 0).then_some((r, w))
            });
            drop(iter);
            let Some((r, w)) = item else {
                drop(raw_lease);
                return Ok(Guarded::new(Changes::new(), p.scratch_lease()));
            };
            // Transfer the surviving row's payload credit into `lease` before dropping
            // `raw_lease` so `r` is never live while uncharged.
            let mut lease = p.scratch_lease();
            let carry = row_sz.min(raw_lease.bytes());
            if carry > 0 {
                raw_lease.transfer_to(&mut lease, carry);
            }
            drop(raw_lease);
            let need = slot_sz.saturating_add(row_sz);
            if need > lease.bytes()
                && let Err(e) = lease.try_set(need)
            {
                drop(r);
                return Err(e);
            }
            let out = vec![(r, w)];
            return Ok(Guarded::new(out, lease));
        }

        // Keep `raw_lease` alive until `raw` finishes draining on every exit path.
        let _raw_lease = raw_lease;

        let mut weights: Guarded<FxHbMap<Row, i64>> =
            Guarded::new(FxHbMap::default(), p.scratch_lease());
        let mut map_cap = 0usize;
        let mut map_payload = 0u64;
        for (r, w, ann) in raw {
            p.tick()?;
            drop(ann);
            if w == 0 {
                continue;
            }
            if let Some(slot) = weights.value.get_mut(&r) {
                *slot += w;
                if *slot == 0 {
                    weights.value.remove(&r);
                    map_payload = map_payload.saturating_sub(row_sz);
                    let settled =
                        (weights.value.allocation_size() as u64).saturating_add(map_payload);
                    if settled < weights.lease.bytes() {
                        weights.lease.release(weights.lease.bytes() - settled);
                    }
                }
            } else {
                let cur_table = weights.value.allocation_size() as u64;
                let next_payload = map_payload.saturating_add(row_sz);
                if weights.value.len() >= weights.value.capacity() {
                    let phys_cap = map_cap.max(weights.value.capacity());
                    let next_cap = table_grown(phys_cap, phys_cap, 1);
                    let next_table = table_bytes_for::<(Row, i64)>(next_cap) as u64;
                    let peak = cur_table
                        .saturating_add(next_table)
                        .saturating_add(next_payload);
                    if peak > weights.lease.bytes() {
                        weights.lease.try_set(peak)?;
                    }
                } else {
                    let need = cur_table.saturating_add(next_payload);
                    if need > weights.lease.bytes() {
                        weights.lease.try_set(need)?;
                    }
                }
                weights.value.insert(r, w);
                map_cap = map_cap.max(weights.value.capacity());
                map_payload = next_payload;
                let settled = (weights.value.allocation_size() as u64).saturating_add(map_payload);
                if settled < weights.lease.bytes() {
                    weights.lease.release(weights.lease.bytes() - settled);
                }
            }
        }
        drop(_raw_lease);

        let n = weights.value.len();
        if n == 0 {
            drop(weights);
            return Ok(Guarded::new(Changes::new(), p.scratch_lease()));
        }
        let mut out_lease = p.scratch_lease();
        out_lease.try_reserve((n as u64).saturating_mul(slot_sz))?;
        weights.lease.transfer_to(&mut out_lease, map_payload);
        let mut out = Vec::with_capacity(n);
        for (r, w) in weights.value.drain() {
            out.push((r, w));
        }
        drop(weights);
        Ok(Guarded::new(out, out_lease))
    }

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        self.clear_state();
        let mark = p.output_lease_mark();
        let raw = self.inner.init(p)?;
        let mut dl_lease = take_leases_since(p, mark);
        let dl = crate::circuit::consolidate_budgeted(
            raw,
            self.inner.schema.len(),
            p.budget_handle(),
            &mut dl_lease,
        )?;
        let dl = Guarded::new(dl, dl_lease);
        let empty = Guarded::new(Vec::new(), p.scratch_lease());
        let out = self.apply_core(p, dl, empty, None)?;
        match out {
            ApplyOutput::Plain { rows, lease } => {
                p.push_output_lease(lease);
                Ok(rows)
            }
            ApplyOutput::Annotated { .. } => unreachable!(),
        }
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        let mark = p.output_lease_mark();
        let raw = self.inner.delta(p)?;
        let mut dl_lease = take_leases_since(p, mark);
        let dl = crate::circuit::consolidate_budgeted(
            raw,
            self.inner.schema.len(),
            p.budget_handle(),
            &mut dl_lease,
        )?;
        let dl = Guarded::new(dl, dl_lease);
        let affected = self.affected(p)?;
        if dl.value.is_empty() && affected.value.is_empty() {
            return Ok(Changes::new());
        }
        let out = self.apply_core(p, dl, affected, None)?;
        match out {
            ApplyOutput::Plain { rows, lease } => {
                p.push_output_lease(lease);
                Ok(rows)
            }
            ApplyOutput::Annotated { .. } => unreachable!(),
        }
    }

    /// [`init`](Self::init) with annotations. The engine does not report why the
    /// condition holds, so every derivation's atoms are unknown.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let mode = p.prov;
        let width = self.inner.schema.len();
        self.clear_state();
        let mark = p.output_lease_mark();
        let raw = self.inner.init_a(p)?;
        let raw_lease = take_leases_since(p, mark);
        let plain = self.consolidate_annotated_to_plain(p, width, raw, raw_lease)?;
        let empty = Guarded::new(Vec::new(), p.scratch_lease());
        let out = self.apply_core(p, plain, empty, Some(mode))?;
        match out {
            ApplyOutput::Annotated { rows, lease, .. } => {
                p.push_output_lease(lease);
                Ok(rows)
            }
            ApplyOutput::Plain { .. } => unreachable!(),
        }
    }

    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let mode = p.prov;
        let width = self.inner.schema.len();
        let mark = p.output_lease_mark();
        let raw = self.inner.delta_a(p)?;
        let raw_lease = take_leases_since(p, mark);
        let dl = self.consolidate_annotated_to_plain(p, width, raw, raw_lease)?;
        let affected = self.affected(p)?;
        if dl.value.is_empty() && affected.value.is_empty() {
            return Ok(Vec::new());
        }
        let out = self.apply_core(p, dl, affected, Some(mode))?;
        match out {
            ApplyOutput::Annotated { rows, lease, .. } => {
                p.push_output_lease(lease);
                Ok(rows)
            }
            ApplyOutput::Plain { .. } => unreachable!(),
        }
    }

    pub fn bytes(&self) -> u64 {
        let width_bytes = (self.inner.schema.len() as u64).saturating_mul(8);
        let entries_buf =
            (self.entries.capacity() as u64).saturating_mul(std::mem::size_of::<RowEntry>() as u64);
        let row_payloads = (self.entries.len() as u64).saturating_mul(width_bytes);
        let row_index = self.row_index.allocation_size() as u64;
        let proj_bytes: u64 = self
            .projections
            .iter()
            .fold(0u64, |acc, proj| acc.saturating_add(proj.bytes()));
        entries_buf
            .saturating_add(row_payloads)
            .saturating_add(row_index)
            .saturating_add(proj_bytes)
    }

    pub fn clear(&mut self) {
        self.clear_state();
        self.resolved = None;
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.u64(self.entries.len() as u64);
        for e in &self.entries {
            w.row(&e.row)?;
            w.i64(e.weight);
            w.u64(u64::from(e.held));
        }
        Ok(())
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.clear_state();
        let width = self.inner.schema.len();
        let mut charged = 0u64;
        for _ in 0..r.u64()? {
            let row = r.row()?;
            if row.len() != width {
                return Err(Error::Corrupt(
                    "an EXISTS operator state holds a row of another width".into(),
                ));
            }
            let n = r.i64()?;
            let h = r.u64()? != 0;
            if n == 0 {
                continue;
            }
            if self.find_row(&row).is_some() {
                return Err(Error::Corrupt(
                    "an EXISTS operator state holds a duplicate row".into(),
                ));
            }
            if self.entries.len() >= u32::MAX as usize {
                return Err(Error::BudgetExceeded(sparkles_core::error::Budget {
                    kind: sparkles_core::error::BudgetKind::Memory,
                    limit: u64::MAX,
                    requested: u64::MAX,
                }));
            }
            let peak = self.bytes_for_insert(&row);
            if peak > charged {
                r.charge_state(peak - charged)?;
                charged = peak;
            }
            self.insert_row(row, n, h);
        }
        self.resolved = None;
        Ok(())
    }
}

#[cfg(test)]
#[path = "exists_tests.rs"]
mod tests;
