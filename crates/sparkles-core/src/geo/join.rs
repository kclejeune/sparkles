//! Spatial joins: pairs of geometries from two inputs that pass a spatial test.
//!
//! Each input is a table (a child plan's rows, grouped by their distinct geometry) or an
//! indexed scan, searched in the spatial index. Two tables are joined by packing the
//! larger one's boxes into a tree for the query and probing it with each box of the
//! smaller one. An indexed scan is probed per geometry of the other input (index nested
//! loop) when that input is small next to it; otherwise its rows near the other input
//! are read once and joined like a table. Every candidate pair is then tested exactly
//! with the relation code the `geof:` functions use, the outer geometry prepared once
//! when it has more than a few candidates, so the join answers as the cross product and
//! the filter it replaces do.
//!
//! Geometries in a CRS that cannot be placed on the globe are kept apart: they can only
//! be in a relation with geometries of the same CRS, and are tested against those.

use super::GeomRef;
use super::column::{ColumnEntry, round_out};
use super::config::DistanceModel;
use super::exec::{Counters, config, radius_windows, state, transpose};
use super::geom::Geom;
use super::ops::distance;
use super::ops::relate::{self, Prepared};
use super::rect::{self, contains_point as rectangular_contains};
use super::search::{self, Hit, SearchStats};
use super::tree::{PackedTree, SubtreeEvent};
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::id::Id;
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::geojoin::{JoinSide, JoinTest, OutputMap, SpatialJoinSpec};
use crate::sparql::geopf::ScanShape;
use crate::sparql::plan::{PathEnd, ScanSpec};
use crate::sparql::table::{Table, VarId};
use parking_lot::Mutex;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use sparkles_budget::sizes::{table_bytes_for, table_grown, vec_grown};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// A geometry of one join input: where it came from and its geometry.
#[derive(Clone)]
pub struct JoinItem {
    /// the input's row (a table row, or a candidate of an index side)
    pub row: u32,
    /// the literal's id
    pub id: Id,
    /// CRS84 envelope (internal lon/lat); NaN for a geometry whose CRS cannot be placed
    /// on the globe, which is only tested against such geometries of the same CRS
    pub bbox84: [f64; 4],
    pub geom: GeomRef,
}

/// A pair of input rows `(left.row, right.row)`.
pub type Pair = (u32, u32);

/// Candidates of one outer geometry at or above which it is prepared for its tests.
const PREPARE_ABOVE: usize = 2;
/// Minimum placed items on both sides to run synchronous dual-tree R-tree join.
pub(crate) const DUAL_TREE_MIN: usize = 16;
/// Default cap on cached [`Prepared`] acceleration structures per spatial join.
pub(crate) const PREPARED_CACHE_BYTES: usize = 16 << 20;
/// Minimum vertices for a geometry to benefit from `Prepared` caching (small polygons such
/// as rectangles have trivial topology graphs where unprepared `relate` is much faster than
/// building and LRU-caching a `Prepared` structure).
pub(super) const PREPARE_MIN_VERTICES: u32 = 16;
/// Vertex count above which a geometry is prepared and cached on its first candidate test;
/// smaller polygons (`4..16` vertices) are cached once seen at least twice.
const PREPARE_IMMEDIATE_VERTICES: u32 = 16;
/// Exact tests between two cancellation checks.
const CHECK_TESTS: u64 = 256;
/// Candidates between two cancellation checks.
const CHECK_CANDIDATES: u64 = 4096;
/// An indexed scan is probed per geometry of the other input when it has at least this
/// many rows per such geometry; otherwise its rows are read once.
const PROBE_RATIO: usize = 32;
/// Outer geometries handed to the workers at once (their pairs then go to the sink).
const WAVE: usize = 16_384;

const PREP_NIL: usize = usize::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PrepKey {
    Id(Id),
    Ptr(usize),
}

impl PrepKey {
    #[inline]
    fn of(id: Id, geom: &GeomRef) -> Self {
        if id.is_undef() || id.0 == 0 {
            PrepKey::Ptr(Arc::as_ptr(geom) as usize)
        } else {
            PrepKey::Id(id)
        }
    }
}

struct PrepSlot {
    key: PrepKey,
    prep: Option<Prepared>,
    bytes: usize,
    prev: usize,
    next: usize,
}

type PrepHashMap<K, V> = hashbrown::HashMap<K, V, rustc_hash::FxBuildHasher>;

/// Bounded LRU cache of [`Prepared`] geometries for spatial joins (single-owner per Rayon
/// worker or per pull of a resumable cursor).
///
/// Memory admission is optional: if a new prepared structure cannot fit within the
/// query's remaining memory budget, caching is skipped and the caller falls back cleanly
/// to unprepared evaluation without failing the query.
pub(crate) struct PreparedCache {
    map: PrepHashMap<PrepKey, usize>,
    slots: Vec<PrepSlot>,
    free: Vec<usize>,
    head: usize,
    tail: usize,
    bytes: usize,
    budget: usize,
    /// Sightings of small geometries (`4..16` vertices) so single-hit tiny polygons are
    /// not prepared needlessly; bounded and admitted alongside cached `Prepared` entries.
    seen: PrepHashMap<PrepKey, u8>,
    max_seen: usize,
}

impl PreparedCache {
    /// A disabled cache (zero budget, zero allocations).
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self::new_budget(0)
    }

    /// A cache with a fixed byte budget whose admissions are handled by the caller's
    /// scoped [`Charge`].
    pub(crate) fn new_budget(budget: usize) -> Self {
        let max_seen = if budget == 0 {
            0
        } else {
            (budget / 128).min(4096)
        };
        Self {
            map: PrepHashMap::default(),
            slots: Vec::new(),
            free: Vec::new(),
            head: PREP_NIL,
            tail: PREP_NIL,
            bytes: 0,
            budget,
            seen: PrepHashMap::default(),
            max_seen,
        }
    }

    /// A cache for one worker (or one cursor pull), dividing at most an eighth of the
    /// query's memory budget across concurrent workers so combined optional caches
    /// cannot starve sibling workers' required allocations.
    pub(crate) fn for_worker(ctx: &Ctx, workers: usize) -> Self {
        let workers = workers.max(1);
        let limit_cap = (ctx.mem_limit / 8).min(PREPARED_CACHE_BYTES as u64) as usize;
        Self::new_budget(limit_cap / workers)
    }

    /// Drop all cached prepared geometries and deallocate backing buffers so zero spare
    /// capacity outlives released query memory credit.
    pub(crate) fn clear(&mut self) {
        self.map = PrepHashMap::default();
        self.slots = Vec::new();
        self.free = Vec::new();
        self.seen = PrepHashMap::default();
        self.head = PREP_NIL;
        self.tail = PREP_NIL;
        self.bytes = 0;
    }

    #[cfg(test)]
    pub(crate) fn backing_capacity(&self) -> (usize, usize, usize, usize) {
        (
            self.map.allocation_size(),
            self.slots.capacity(),
            self.free.capacity(),
            self.seen.allocation_size(),
        )
    }

    /// Exact physical heap allocation of `self.map` (immune to tombstone capacity shrinkage).
    #[inline]
    fn map_bytes(&self) -> usize {
        self.map.allocation_size()
    }

    #[inline]
    fn slots_bytes(&self) -> usize {
        self.slots.capacity().saturating_mul(size_of::<PrepSlot>())
    }

    #[inline]
    fn free_bytes(&self) -> usize {
        self.free.capacity().saturating_mul(size_of::<usize>())
    }

    /// Exact physical heap allocation of `self.seen`.
    #[inline]
    fn seen_bytes(&self) -> usize {
        self.seen.allocation_size()
    }

    #[inline]
    fn container_bytes(&self) -> usize {
        self.map_bytes()
            .saturating_add(self.slots_bytes())
            .saturating_add(self.free_bytes())
            .saturating_add(self.seen_bytes())
    }

    #[inline]
    fn live_total_bytes(&self) -> u64 {
        self.bytes.saturating_add(self.container_bytes()) as u64
    }

    /// Peak extra bytes transiently allocated when inserting one new slot + key into
    /// `slots` (when `free` is empty) and `map` (covering both bucket-doubling growth and
    /// tombstone-triggered rehashes where old and replacement bucket tables coexist).
    #[inline]
    fn insert_container_peak_add(&self) -> usize {
        let slots_grow = if self.free.is_empty() && self.slots.len() == self.slots.capacity() {
            vec_grown(
                self.slots.capacity(),
                self.slots.len(),
                1,
                size_of::<PrepSlot>(),
            )
            .saturating_mul(size_of::<PrepSlot>())
        } else {
            0
        };
        let map_grow = if self.map.len() == self.map.capacity() {
            let cur_alloc = self.map.allocation_size();
            if cur_alloc == 0 {
                table_bytes_for::<(PrepKey, usize)>(table_grown(0, 0, 1))
            } else {
                // Doubling the physical bucket table allocates at most `2 * cur_alloc`,
                // while in-place tombstone rehash allocates `cur_alloc`.
                cur_alloc.saturating_mul(2)
            }
        } else {
            0
        };
        slots_grow.saturating_add(map_grow)
    }

    /// Retained byte increase of `slots` + `map` after inserting one new entry.
    #[inline]
    fn insert_container_retained_delta(&self) -> usize {
        let slots_delta = if self.free.is_empty() && self.slots.len() == self.slots.capacity() {
            vec_grown(
                self.slots.capacity(),
                self.slots.len(),
                1,
                size_of::<PrepSlot>(),
            )
            .saturating_sub(self.slots.capacity())
            .saturating_mul(size_of::<PrepSlot>())
        } else {
            0
        };
        let map_delta = if self.map.len() == self.map.capacity() {
            let cur_alloc = self.map.allocation_size();
            if cur_alloc == 0 {
                table_bytes_for::<(PrepKey, usize)>(table_grown(0, 0, 1))
            } else {
                cur_alloc
            }
        } else {
            0
        };
        slots_delta.saturating_add(map_delta)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn live_slot_count(&self) -> usize {
        self.slots.iter().filter(|s| s.prep.is_some()).count()
    }

    fn unlink(&mut self, i: usize) {
        let (prev, next) = (self.slots[i].prev, self.slots[i].next);
        match prev {
            PREP_NIL => self.head = next,
            p => self.slots[p].next = next,
        }
        match next {
            PREP_NIL => self.tail = prev,
            n => self.slots[n].prev = prev,
        }
    }

    fn push_front(&mut self, i: usize) {
        self.slots[i].prev = PREP_NIL;
        self.slots[i].next = self.head;
        match self.head {
            PREP_NIL => self.tail = i,
            h => self.slots[h].prev = i,
        }
        self.head = i;
    }

    fn touch(&mut self, i: usize) {
        if self.head != i {
            self.unlink(i);
            self.push_front(i);
        }
    }

    fn should_prepare(
        &mut self,
        key: PrepKey,
        geom: &GeomRef,
        admit: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        if self.budget == 0 || geom.empty || geom.vertices < PREPARE_MIN_VERTICES {
            return false;
        }
        if self.map.contains_key(&key) {
            return true;
        }
        if geom.vertices >= PREPARE_IMMEDIATE_VERTICES {
            return true;
        }
        if self.max_seen == 0 {
            return false;
        }
        if let Some(count) = self.seen.get_mut(&key) {
            *count = count.saturating_add(1);
            return *count >= PREPARE_ABOVE as u8;
        }
        // Keep `seen` bounded and admit old + new bucket tables before growing it.
        if self.seen.len() >= self.max_seen {
            self.seen.clear();
        }
        let growing = self.seen.len() == self.seen.capacity();
        if growing {
            let cur_alloc = self.seen.allocation_size();
            let next_seen_b = if cur_alloc == 0 {
                table_bytes_for::<(PrepKey, u8)>(table_grown(0, 0, 1))
            } else {
                cur_alloc.saturating_mul(2)
            };
            let retained_after = self
                .bytes
                .saturating_add(self.container_bytes())
                .saturating_sub(cur_alloc)
                .saturating_add(next_seen_b);
            let peak_target = self.live_total_bytes().saturating_add(next_seen_b as u64);
            if retained_after > self.budget || !admit(peak_target) {
                return false;
            }
        }
        self.seen.insert(key, 1);
        if growing {
            let _ = admit(self.live_total_bytes());
        }
        1 >= PREPARE_ABOVE as u8
    }

    /// Evict least-recently-used entries (never evicting `pin`) until
    /// `self.bytes + self.container_bytes() + need <= self.budget`, dropping each evicted
    /// `Prepared` before reclaiming its accounted bytes and admitting any `free`-list growth.
    fn evict_for(
        &mut self,
        need: usize,
        pin: Option<usize>,
        admit: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        while self
            .bytes
            .saturating_add(self.container_bytes())
            .saturating_add(need)
            > self.budget
        {
            let mut victim = self.tail;
            if Some(victim) == pin {
                if victim == PREP_NIL {
                    return false;
                }
                victim = self.slots[victim].prev;
            }
            if victim == PREP_NIL {
                return false;
            }
            self.unlink(victim);
            self.map.remove(&self.slots[victim].key);
            // Drop the evicted `PreparedGeometry` (and any owned `RegionApprox`) before
            // reclaiming its accounted bytes so free slots never hold live graphs.
            self.slots[victim].prep = None;
            let freed = self.slots[victim].bytes;
            self.slots[victim].bytes = 0;
            self.bytes = self.bytes.saturating_sub(freed);
            let free_growing = self.free.len() == self.free.capacity();
            if free_growing {
                let next_free_b =
                    vec_grown(self.free.capacity(), self.free.len(), 1, size_of::<usize>())
                        .saturating_mul(size_of::<usize>());
                let peak = self.live_total_bytes().saturating_add(next_free_b as u64);
                if !admit(peak) {
                    // Cannot admit even `free` list growth; clear all backing storage so
                    // nothing outlives released credit.
                    self.clear();
                    let _ = admit(0);
                    return false;
                }
            }
            self.free.push(victim);
            let _ = admit(self.live_total_bytes());
        }
        true
    }

    fn ensure(
        &mut self,
        key: PrepKey,
        geom: &GeomRef,
        pin: Option<usize>,
        force_prepare: bool,
        admit: &mut dyn FnMut(u64) -> bool,
    ) -> Option<usize> {
        if let Some(&i) = self.map.get(&key) {
            self.touch(i);
            return Some(i);
        }
        if self.budget == 0 || geom.empty || geom.vertices < PREPARE_MIN_VERTICES {
            return None;
        }
        if !force_prepare && !self.should_prepare(key, geom, admit) {
            return None;
        }
        let est_retained = Prepared::estimate_retained_mem_size(geom);
        let est_peak = Prepared::estimate_mem_size(geom);
        let cont_delta = self.insert_container_retained_delta();
        let cont_peak = self.insert_container_peak_add();
        if est_retained
            .saturating_add(self.container_bytes())
            .saturating_add(cont_delta)
            > self.budget
        {
            return None;
        }
        if !self.evict_for(est_retained.saturating_add(cont_delta), pin, admit) {
            let _ = admit(self.live_total_bytes());
            return None;
        }
        // Recompute container growth after evictions (which may have populated `self.free`
        // or left tombstones in `self.map`), and admit full construction peak before
        // calling `Prepared::new`.
        let cont_peak = cont_peak.max(self.insert_container_peak_add());
        let est_target = self
            .live_total_bytes()
            .saturating_add(est_peak as u64)
            .saturating_add(cont_peak as u64);
        if !admit(est_target) {
            let _ = admit(self.live_total_bytes());
            return None;
        }
        let prep = Prepared::new(geom.clone());
        let actual = prep.mem_size();
        let cont_delta = self.insert_container_retained_delta();
        let cont_peak = self.insert_container_peak_add();
        // Never clamp oversized entries to hide them; drop and fall back unprepared.
        if actual
            .saturating_add(self.container_bytes())
            .saturating_add(cont_delta)
            > self.budget
        {
            drop(prep);
            let _ = admit(self.live_total_bytes());
            return None;
        }
        if self
            .bytes
            .saturating_add(self.container_bytes())
            .saturating_add(actual)
            .saturating_add(cont_delta)
            > self.budget
            && !self.evict_for(actual.saturating_add(cont_delta), pin, admit)
        {
            drop(prep);
            let _ = admit(self.live_total_bytes());
            return None;
        }
        let cont_peak = cont_peak.max(self.insert_container_peak_add());
        // Admit `actual` plus any simultaneous old+new container growth for `slots`/`map`.
        let insert_peak = self
            .live_total_bytes()
            .saturating_add(actual as u64)
            .saturating_add(cont_peak as u64);
        if !admit(insert_peak) {
            drop(prep);
            let _ = admit(self.live_total_bytes());
            return None;
        }
        let slot = PrepSlot {
            key,
            prep: Some(prep),
            bytes: actual,
            prev: PREP_NIL,
            next: PREP_NIL,
        };
        let i = match self.free.pop() {
            Some(i) => {
                self.slots[i] = slot;
                i
            }
            None => {
                self.slots.push(slot);
                self.slots.len() - 1
            }
        };
        self.map.insert(key, i);
        self.push_front(i);
        self.bytes = self.bytes.saturating_add(actual);
        // Settle charge down from construction/rehash peak to exact retained bytes.
        let _ = admit(self.live_total_bytes());
        Some(i)
    }

    /// Fetch or prepare both geometries for a candidate pair, admitting growth (and
    /// releasing evictions) against a scoped [`Charge`].
    #[cfg(test)]
    pub(crate) fn get_pair_scoped(
        &mut self,
        charge: &Charge<'_>,
        charged: &mut u64,
        id_a: Id,
        geom_a: &GeomRef,
        id_b: Id,
        geom_b: &GeomRef,
    ) -> (Option<&Prepared>, Option<&Prepared>) {
        self.get_pair_scoped_opt(
            charge,
            charged,
            Some((id_a, geom_a, false)),
            Some((id_b, geom_b, false)),
        )
    }

    /// Fetch or prepare up to two geometries for a candidate pair, admitting growth (and
    /// releasing evictions) against a scoped [`Charge`]. Either side may pass `None` to opt
    /// out of caching — e.g. when a geometry comes from a query-leased [`super::column::ColumnEntry`] that
    /// may drop its lease before this pull-local cache is cleared.
    pub(crate) fn get_pair_scoped_opt(
        &mut self,
        charge: &Charge<'_>,
        charged: &mut u64,
        a: Option<(Id, &GeomRef, bool)>,
        b: Option<(Id, &GeomRef, bool)>,
    ) -> (Option<&Prepared>, Option<&Prepared>) {
        if self.budget == 0 || (a.is_none() && b.is_none()) {
            return (None, None);
        }
        let ka = a.map(|(id_a, geom_a, _)| PrepKey::of(id_a, geom_a));
        let kb = b.map(|(id_b, geom_b, _)| PrepKey::of(id_b, geom_b));
        let mut admit = |target: u64| {
            if target == *charged {
                return true;
            }
            if charge.resize(target).is_ok() {
                *charged = target;
                true
            } else {
                false
            }
        };
        let ia = match (ka, a) {
            (Some(k), Some((_, geom_a, force_a))) => {
                self.ensure(k, geom_a, None, force_a, &mut admit)
            }
            _ => None,
        };
        let ib = match (kb, b) {
            (Some(k), Some((_, geom_b, force_b))) => {
                if ka == Some(k) {
                    ia
                } else {
                    self.ensure(k, geom_b, ia, force_b, &mut admit)
                }
            }
            _ => None,
        };
        (
            ia.and_then(|i| self.slots[i].prep.as_ref()),
            ib.and_then(|i| self.slots[i].prep.as_ref()),
        )
    }
}

/// Internal harness for the process-wide counting-allocator audit test (`global_alloc_audit`)
/// to verify `PreparedCache` physical peak and retained allocations against its admitted and
/// settled charges across insertions, hits, multi-victim evictions, oversized refusals, and
/// `clear()`.
#[doc(hidden)]
pub fn audit_prepared_cache_ops(
    ctx: &Ctx,
    budget: usize,
    ops: &[(Id, GeomRef, bool)],
    mut on_step: impl FnMut(usize, u64, u64, (usize, usize, usize)),
) {
    let mut cache = PreparedCache::new_budget(budget);
    let charge = ctx.charge(0).expect("initial zero charge");
    let mut charged = 0u64;
    let mut peak_admitted = 0u64;
    let mut run_admit = |cache: &mut PreparedCache, id: Id, g: &GeomRef, force: bool| {
        let key = PrepKey::of(id, g);
        let mut step_peak = charged;
        let mut admit = |target: u64| {
            if target == charged {
                step_peak = step_peak.max(target);
                peak_admitted = peak_admitted.max(target);
                return true;
            }
            if charge.resize(target).is_ok() {
                charged = target;
                step_peak = step_peak.max(target);
                peak_admitted = peak_admitted.max(target);
                true
            } else {
                false
            }
        };
        let _ = cache.ensure(key, g, None, force, &mut admit);
        (
            step_peak,
            charged,
            (
                cache.map.len(),
                cache.map.capacity(),
                cache.map.allocation_size(),
            ),
        )
    };
    for (idx, (id, g, force)) in ops.iter().enumerate() {
        let (step_peak, settled, map_stats) = run_admit(&mut cache, *id, g, *force);
        on_step(idx, step_peak, settled, map_stats);
    }
    cache.clear();
    let _ = charge.resize(0);
    charged = 0;
    on_step(
        usize::MAX,
        peak_admitted,
        charged,
        (
            cache.map.len(),
            cache.map.capacity(),
            cache.map.allocation_size(),
        ),
    );
    drop(cache);
    drop(charge);
}

/// The exact test of a pair, `test(a, b)` with `a` from the left input, as the `geof:`
/// function computes it: over the operation limit, or on an error, it fails, as the
/// function's error fails a FILTER.
/// Whole execution borrows the plan's predicate. A cursor owns it across pulls.
pub(super) struct Exact<T> {
    pub(super) test: T,
    /// the `relate` pattern of the converse, for a prepared right geometry
    transposed: Option<String>,
    model: DistanceModel,
    op_vertices: u64,
}

/// Whether `a` and `b` have the same internal coordinates: the same CRS, or both
/// longitude/latitude (a transform changes nothing).
pub(super) fn same_frame(a: &Geom, b: &Geom) -> bool {
    a.crs == b.crs
        || matches!((a.crs.known(), b.crs.known()),
            (Some(x), Some(y)) if x.is_wgs84() && y.is_wgs84())
}

impl<T: std::borrow::Borrow<JoinTest>> Exact<T> {
    pub(super) fn new(ctx: &Ctx, test: T) -> Result<Self> {
        test.borrow().check_config(ctx)?;
        let transposed = match test.borrow() {
            JoinTest::Relate(p) => Some(transpose(p)),
            _ => None,
        };
        Ok(Self {
            test,
            transposed,
            model: config(ctx).distance,
            op_vertices: ctx.geo.op_vertices(),
        })
    }

    fn sized(&self, a: &Geom, b: &Geom) -> bool {
        u64::from(a.vertices) + u64::from(b.vertices) <= self.op_vertices
    }

    /// Refine two indexed rows before allocating either polygon. Only WGS 84
    /// entries share the tree's frame without needing a coordinate transform.
    pub(super) fn indexed_rectangles(
        &self,
        ctx: &Ctx,
        a: &ColumnEntry,
        b: &ColumnEntry,
    ) -> Option<bool> {
        let JoinTest::Relation(r) = self.test.borrow() else {
            return None;
        };
        let (ra, rb) = (a.rectangle()?, b.rectangle()?);
        super::memo::note_entry_crs(ctx, a);
        super::memo::note_entry_crs(ctx, b);
        Some(
            u64::from(a.vertices()) + u64::from(b.vertices()) <= self.op_vertices
                && rect::holds(ra, rb, *r),
        )
    }

    /// Returns `(holds, skipped_exact)`.
    pub(super) fn holds(&self, a: &Geom, b: &Geom) -> (bool, bool) {
        if !self.sized(a, b) {
            return (false, true);
        }
        match self.test.borrow() {
            JoinTest::Relation(r) => rect::relation(a, b, *r).map_or_else(
                || relate::relation_tracked(a, b, *r).unwrap_or((false, false)),
                |answer| (answer, true),
            ),
            JoinTest::Relate(p) => (relate::relate(a, b, p).unwrap_or(false), false),
            JoinTest::Within { metres, inclusive } => (
                distance::distance_m(a, b, self.model)
                    .is_ok_and(|d| d < *metres || *inclusive && d == *metres),
                false,
            ),
        }
    }

    /// The test with the left geometry prepared. Returns `(holds, skipped_exact)`.
    fn holds_left(&self, a: &Prepared, b: &Geom) -> (bool, bool) {
        if !self.sized(a.geom(), b) {
            return (false, true);
        }
        match self.test.borrow() {
            JoinTest::Relation(r) => a.relation_tracked(b, *r).unwrap_or((false, false)),
            JoinTest::Relate(p) => a.relate_tracked(b, p).unwrap_or((false, false)),
            JoinTest::Within { .. } => self.holds(a.geom(), b),
        }
    }

    /// The test with the right geometry prepared: the converse question, when the two
    /// share their coordinates (otherwise the left one's CRS decides, as in the
    /// function). Returns `(holds, skipped_exact)`.
    fn holds_right(&self, a: &Geom, b: &Prepared) -> (bool, bool) {
        if !self.sized(a, b.geom()) {
            return (false, true);
        }
        if !same_frame(a, b.geom()) {
            return self.holds(a, b.geom());
        }
        match (self.test.borrow(), &self.transposed) {
            (JoinTest::Relation(r), _) => match r.converse() {
                Some(c) => b.relation_tracked(a, c).unwrap_or((false, false)),
                None => self.holds(a, b.geom()),
            },
            (JoinTest::Relate(_), Some(tp)) => b.relate_tracked(a, tp).unwrap_or((false, false)),
            _ => self.holds(a, b.geom()),
        }
    }

    /// The test with both geometries prepared, reusing both edge indexes when they share
    /// a coordinate frame. Returns `(holds, skipped_exact)`.
    fn holds_both(&self, a: &Prepared, b: &Prepared) -> (bool, bool) {
        if !self.sized(a.geom(), b.geom()) {
            return (false, true);
        }
        match self.test.borrow() {
            JoinTest::Relation(r) => a.relation_prepared_tracked(b, *r).unwrap_or((false, false)),
            JoinTest::Relate(p) => a.relate_prepared_tracked(b, p).unwrap_or((false, false)),
            JoinTest::Within { .. } => self.holds(a.geom(), b.geom()),
        }
    }

    /// Evaluate `(a, b)` using the worker's bounded [`PreparedCache`] for both sides.
    pub(super) fn holds_cached(
        &self,
        cache: &mut PreparedCache,
        charge: &Charge<'_>,
        charged: &mut u64,
        (id_a, a): (Id, &GeomRef),
        (id_b, b): (Id, &GeomRef),
    ) -> (bool, bool) {
        self.holds_cached_hint(cache, charge, charged, (id_a, a, false), (id_b, b, false))
    }

    /// Like [`Self::holds_cached`], allowing the caller to hint immediate preparation
    /// for an outer geometry known to have multiple candidates (routed through the
    /// bounded cache and query memory admission).
    fn holds_cached_hint(
        &self,
        cache: &mut PreparedCache,
        charge: &Charge<'_>,
        charged: &mut u64,
        (id_a, a, force_a): (Id, &GeomRef, bool),
        (id_b, b, force_b): (Id, &GeomRef, bool),
    ) -> (bool, bool) {
        self.holds_cached_opts(
            cache,
            charge,
            charged,
            (id_a, a, force_a, true),
            (id_b, b, force_b, true),
        )
    }

    pub(super) fn holds_cached_opts(
        &self,
        cache: &mut PreparedCache,
        charge: &Charge<'_>,
        charged: &mut u64,
        (id_a, a, force_a, allow_a): (Id, &GeomRef, bool, bool),
        (id_b, b, force_b, allow_b): (Id, &GeomRef, bool, bool),
    ) -> (bool, bool) {
        if !self.sized(a, b) {
            return (false, true);
        }
        // Both join engines reach this point after candidate and vertex
        // admission. Avoid constructing a topology graph, cell grid and
        // edge tree for a test that needs none of them.
        let rectangular = match self.test.borrow() {
            JoinTest::Relation(super::Relation::SfContains) => rectangular_contains(a, b),
            JoinTest::Relation(super::Relation::SfWithin) => rectangular_contains(b, a),
            _ => None,
        };
        if let Some(answer) = rectangular {
            return (answer, true);
        }
        if !self.prepares()
            || (a.vertices < PREPARE_MIN_VERTICES && b.vertices < PREPARE_MIN_VERTICES)
        {
            return self.holds(a, b);
        }
        if let JoinTest::Relation(r) = self.test.borrow()
            && let Some(answer) = rect::relation(a, b, *r)
        {
            return (answer, true);
        }
        match cache.get_pair_scoped_opt(
            charge,
            charged,
            allow_a.then_some((id_a, a, force_a)),
            allow_b.then_some((id_b, b, force_b)),
        ) {
            (Some(pa), Some(pb)) => self.holds_both(pa, pb),
            (Some(pa), None) => self.holds_left(pa, b),
            (None, Some(pb)) => self.holds_right(a, pb),
            (None, None) => self.holds(a, b),
        }
    }

    /// Whether preparing an outer geometry helps its tests.
    fn prepares(&self) -> bool {
        !matches!(self.test.borrow(), JoinTest::Within { .. })
    }
}

/// The windows holding every geometry that can pass `test` with one whose box is `b`.
pub(super) fn windows(test: &JoinTest, b: [f64; 4]) -> Vec<[f64; 4]> {
    match test {
        JoinTest::Within { metres, .. } => radius_windows(b, *metres),
        _ => vec![b],
    }
}

pub(super) fn placed(b: &[f64; 4]) -> bool {
    !b[0].is_nan()
}

/// The candidate-pair budget of a join (the query's row limit), shared by the workers.
struct Candidates<'a> {
    ctx: &'a Ctx,
    total: AtomicU64,
}

impl Candidates<'_> {
    fn add(&self, n: u64) -> Result<()> {
        let before = self.total.fetch_add(n, Ordering::Relaxed);
        let total = before + n;
        if total > self.ctx.max_rows as u64 {
            // a candidate pair is an intermediate row
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Rows,
                limit: self.ctx.max_rows as u64,
                requested: total,
            }));
        }
        if before / CHECK_CANDIDATES != total / CHECK_CANDIDATES {
            self.ctx.check()?;
        }
        Ok(())
    }
}

#[cfg(test)]
static PREP_CACHE_RELEASES: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn resize_charge_releasing_prep(
    charge: &Charge<'_>,
    cache: &mut PreparedCache,
    prep_charge: &Charge<'_>,
    prep_charged: &mut u64,
    target: u64,
) -> Result<()> {
    match charge.resize(target) {
        Ok(()) => Ok(()),
        Err(_) if *prep_charged > 0 => {
            #[cfg(test)]
            PREP_CACHE_RELEASES.fetch_add(1, Ordering::Relaxed);
            cache.clear();
            let _ = prep_charge.resize(0);
            *prep_charged = 0;
            charge.resize(target)
        }
        Err(e) => Err(e),
    }
}

#[inline]
fn vec_push_charged<T>(v: &mut Vec<T>, charge: &Charge<'_>, item: T) -> Result<()> {
    if v.len() == v.capacity() {
        let next = vec_grown(v.capacity(), v.len(), 1, size_of::<T>());
        let bytes = (next * size_of::<T>()) as u64;
        charge.resize(bytes)?;
        v.reserve_exact(next - v.len());
    }
    v.push(item);
    Ok(())
}

#[inline]
fn vec_push_charged_or_drop_prep<T>(
    v: &mut Vec<T>,
    charge: &Charge<'_>,
    cache: &mut PreparedCache,
    prep_charge: &Charge<'_>,
    prep_charged: &mut u64,
    item: T,
) -> Result<()> {
    if v.len() == v.capacity() {
        let next = vec_grown(v.capacity(), v.len(), 1, size_of::<T>());
        let bytes = (next * size_of::<T>()) as u64;
        resize_charge_releasing_prep(charge, cache, prep_charge, prep_charged, bytes)?;
        v.reserve_exact(next - v.len());
    }
    v.push(item);
    Ok(())
}

/// Synchronous dual-tree R-tree join over two placed item subsets (`lb` of `left`, `rb`
/// of `right`), expanding top levels and refining subtree pairs in parallel with per-worker
/// bounded [`PreparedCache`]s.
///
/// Returns `Ok(false)` (without calling `sink` or modifying `st`) if admitting optional
/// pre-emission dual-tree traversal state exceeds the query memory budget, allowing
/// [`pairs`] to fall back cleanly to the one-tree probe path.
#[allow(clippy::too_many_arguments)]
fn dual_tree_pairs(
    ctx: &Ctx,
    exact: &Exact<&JoinTest>,
    left: &[JoinItem],
    right: &[JoinItem],
    lb: &[usize],
    rb: &[usize],
    tree_charge: Charge<'_>,
    caller_budget: &Candidates<'_>,
    st: &mut SearchStats,
    sink: &mut dyn FnMut(&[Pair]) -> Result<()>,
) -> Result<bool> {
    ctx.check()?;
    // Expand the smaller side exactly as the one-tree probe does. Packing
    // the expanded leaves makes *every* parent, sweep and resumed descent
    // conservative. A split window would duplicate leaves, so retain the
    // single-tree path for those joins before emitting any pairs.
    let distance = matches!(exact.test, JoinTest::Within { .. });
    let pack = |items: &[JoinItem], ids: &[usize], expand: bool| {
        let mut split = false;
        let tree = PackedTree::pack(ids.iter().map(|&i| {
            let b = items[i].bbox84;
            if distance && expand {
                let w = windows(exact.test, b);
                if let [one] = w.as_slice() {
                    return round_out(*one);
                }
                split = true;
            }
            round_out(b)
        }));
        tree.filter(|_| !split)
    };
    let Some(tree_l) = pack(left, lb, lb.len() <= rb.len()) else {
        return Ok(false);
    };
    ctx.check()?;
    let Some(tree_r) = pack(right, rb, rb.len() < lb.len()) else {
        return Ok(false);
    };
    // Settle packing scratch to retained tree storage before admitting traversal state.
    tree_charge.resize(tree_l.bytes().saturating_add(tree_r.bytes()))?;
    let workers = rayon::current_num_threads().max(1);
    let min_tasks = (workers * 8).clamp(8, 256);
    let queue_charge = ctx.charge(0)?;
    let top_charge = ctx.charge(0)?;
    let mut top_pairs: Vec<(u32, u32)> = Vec::new();
    let mut top_leaf_steps = 0u64;
    let mut local_st = SearchStats::default();
    let tasks = match tree_l.dual_tree_expand(
        &tree_r,
        min_tasks,
        &mut local_st.nodes,
        &mut |b| queue_charge.resize(b),
        &mut || ctx.check(),
        &mut |ia, ib| {
            top_leaf_steps += 1;
            if top_leaf_steps.is_multiple_of(CHECK_TESTS) {
                ctx.check()?;
            }
            vec_push_charged(&mut top_pairs, &top_charge, (ia, ib))
        },
    ) {
        Ok(tasks) => tasks,
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory => {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };

    let budget = Candidates {
        ctx,
        total: AtomicU64::new(0),
    };
    let mut emitted = false;
    if !top_pairs.is_empty() {
        let prep_charge = ctx.charge(0)?;
        let mut prep_charged = 0u64;
        let mut cache = PreparedCache::for_worker(ctx, 1);
        let out_charge = ctx.charge(0)?;
        let mut out = Vec::new();
        for &(ia, ib) in &top_pairs {
            local_st.candidates += 1;
            budget.add(1)?;
            local_st.refined += 1;
            if local_st.refined.is_multiple_of(CHECK_TESTS) {
                ctx.check()?;
            }
            let a = &left[lb[ia as usize]];
            let b = &right[rb[ib as usize]];
            let (ok, skipped) = exact.holds_cached(
                &mut cache,
                &prep_charge,
                &mut prep_charged,
                (a.id, &a.geom),
                (b.id, &b.geom),
            );
            local_st.approx_skipped += u64::from(skipped);
            if ok {
                local_st.matched += 1;
                match vec_push_charged_or_drop_prep(
                    &mut out,
                    &out_charge,
                    &mut cache,
                    &prep_charge,
                    &mut prep_charged,
                    (a.row, b.row),
                ) {
                    Ok(()) => {}
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory => {
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        drop(cache);
        drop(prep_charge);
        drop(top_pairs);
        drop(top_charge);
        if !out.is_empty() {
            add_stats(st, &local_st);
            local_st = SearchStats::default();
            emitted = true;
            sink(&out)?;
        }
        drop(out);
        drop(out_charge);
    } else {
        drop(top_pairs);
        drop(top_charge);
    }

    if !tasks.is_empty() {
        let chunk_size = (tasks.len() / (workers * 2)).clamp(1, 16);
        let cand_batch = (ctx.max_rows as u64 / (workers as u64 * 2)).clamp(1, 64);
        let parts_res: Result<Vec<(Vec<Pair>, Charge<'_>, SearchStats)>> = tasks
            .par_chunks(chunk_size)
            .map(|chunk| {
                ctx.check()?;
                let mut wst = SearchStats::default();
                let mut pending_cands = 0u64;
                let out_charge = ctx.charge(0)?;
                let mut out = Vec::new();
                let stack_charge = ctx.charge(0)?;
                let prep_charge = ctx.charge(0)?;
                let mut prep_charged = 0u64;
                let mut cache = PreparedCache::for_worker(ctx, workers);
                for &root in chunk {
                    tree_l.dual_tree_subtree(
                        &tree_r,
                        root,
                        &mut wst.nodes,
                        &mut || ctx.check(),
                        &mut |ev| match ev {
                            SubtreeEvent::StackBytes(b) => resize_charge_releasing_prep(
                                &stack_charge,
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                b,
                            ),
                            SubtreeEvent::Leaf(ia, ib) => {
                                wst.candidates += 1;
                                pending_cands += 1;
                                if pending_cands >= cand_batch {
                                    budget.add(pending_cands)?;
                                    pending_cands = 0;
                                }
                                wst.refined += 1;
                                if wst.refined.is_multiple_of(CHECK_TESTS) {
                                    ctx.check()?;
                                }
                                let a = &left[lb[ia as usize]];
                                let b = &right[rb[ib as usize]];
                                let (ok, skipped) = exact.holds_cached(
                                    &mut cache,
                                    &prep_charge,
                                    &mut prep_charged,
                                    (a.id, &a.geom),
                                    (b.id, &b.geom),
                                );
                                wst.approx_skipped += u64::from(skipped);
                                if ok {
                                    vec_push_charged_or_drop_prep(
                                        &mut out,
                                        &out_charge,
                                        &mut cache,
                                        &prep_charge,
                                        &mut prep_charged,
                                        (a.row, b.row),
                                    )?;
                                }
                                Ok::<(), Error>(())
                            }
                        },
                    )?;
                }
                if pending_cands > 0 {
                    budget.add(pending_cands)?;
                }
                wst.matched = out.len() as u64;
                drop(cache);
                drop(prep_charge);
                drop(stack_charge);
                Ok((out, out_charge, wst))
            })
            .collect();
        let parts = match parts_res {
            Ok(p) => p,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory && !emitted => {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        drop(tasks);
        drop(queue_charge);
        add_stats(st, &local_st);
        for (out, out_charge, s) in parts {
            add_stats(st, &s);
            if !out.is_empty() {
                sink(&out)?;
            }
            drop(out);
            drop(out_charge);
        }
    } else {
        add_stats(st, &local_st);
    }
    // Commit the completed dual-tree attempt's candidate total to the caller's cumulative
    // budget so subsequent unplaced pairs share the exact same row/candidate limit.
    let used = budget.total.load(Ordering::Relaxed);
    if used > 0 {
        caller_budget.add(used)?;
    }
    Ok(true)
}

/// Stream a single-tree probe in the same DFS order as PackedTree::search_into.
/// The tree has u32 item indices. With fanout 16 there are at most eight
/// internal levels, each leaving at most fifteen siblings on the stack.
fn probe_batches(
    ctx: &Ctx,
    tree: &PackedTree,
    test: &JoinTest,
    b: [f64; 4],
    nodes: &mut u64,
    mut visit: impl FnMut(&[u32]) -> Result<()>,
) -> Result<()> {
    use super::tree::{NODE_SIZE, boxes_overlap, round_out};
    const FANOUT: usize = NODE_SIZE as usize;
    const LEVELS: usize = u32::BITS.div_ceil(FANOUT.ilog2()) as usize;
    let mut stack = [0usize; 1 + (FANOUT - 1) * LEVELS];
    let mut found = [0u32; 256];
    let mut len = 0;
    let mut boxes = [round_out(b); 3];
    let count = if matches!(test, JoinTest::Within { .. }) {
        let ws = windows(test, b);
        for (slot, &w) in boxes.iter_mut().zip(&ws) {
            *slot = round_out(w);
        }
        ws.len()
    } else {
        1
    };
    let t = tree.tree();
    let hits = |pos| {
        boxes[..count]
            .iter()
            .any(|w| boxes_overlap(t.bbox(pos), *w))
    };
    let root = t.root();
    if t.is_item(root) {
        if hits(root) {
            visit(&[t.item(root) as u32])?;
        }
        return Ok(());
    }
    stack[0] = root;
    let mut top = 1;
    while top != 0 {
        top -= 1;
        *nodes += 1;
        if nodes.is_multiple_of(64) {
            ctx.check()?;
        }
        for child in t.children(stack[top]) {
            if !hits(child) {
                continue;
            }
            if t.is_item(child) {
                found[len] = t.item(child) as u32;
                len += 1;
                if len == found.len() {
                    visit(&found)?;
                    len = 0;
                }
            } else {
                stack[top] = child;
                top += 1;
            }
        }
    }
    if len > 0 {
        visit(&found[..len])?;
    }
    Ok(())
}

/// The pairs `(left.row, right.row)` whose geometries pass `test` (left first), in
/// chunks; `ctx`'s budgets bound the candidates.
///
/// When both inputs have enough placed geometries for a topological relation and both
/// trees fit the query memory budget, both are packed into Hilbert R-trees and joined
/// via synchronous dual-tree traversal with per-worker bounded [`PreparedCache`]s.
/// Otherwise the larger input is packed and probed by the smaller one. Geometries
/// without a place on the globe (a NaN box) are tested against those of the other input
/// in the same CRS.
pub fn pairs(
    ctx: &Ctx,
    left: &[JoinItem],
    right: &[JoinItem],
    test: &JoinTest,
    st: &mut SearchStats,
    sink: &mut dyn FnMut(&[Pair]) -> Result<()>,
) -> Result<()> {
    let exact = Exact::new(ctx, test)?;
    let budget = Candidates {
        ctx,
        total: AtomicU64::new(0),
    };
    let boxed = |items: &[JoinItem]| -> Vec<usize> {
        (0..items.len())
            .filter(|&i| placed(&items[i].bbox84))
            .collect()
    };
    let (lb, rb) = (boxed(left), boxed(right));
    let mut ran_dual = false;
    let has_complex = lb
        .iter()
        .any(|&i| left[i].geom.vertices >= PREPARE_MIN_VERTICES)
        || rb
            .iter()
            .any(|&i| right[i].geom.vertices >= PREPARE_MIN_VERTICES);
    if lb.len().min(rb.len()) >= if has_complex { DUAL_TREE_MIN } else { 256 } {
        let tree_est = PackedTree::estimate_bytes(lb.len())
            .saturating_add(PackedTree::estimate_bytes(rb.len()));
        match ctx.charge(tree_est) {
            Ok(tree_charge) => {
                ran_dual = dual_tree_pairs(
                    ctx,
                    &exact,
                    left,
                    right,
                    &lb,
                    &rb,
                    tree_charge,
                    &budget,
                    st,
                    sink,
                )?;
            }
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory => {
                // Optional second tree did not fit the memory budget: fall back cleanly
                // to the one-tree probe path instead of refusing a query that fits it.
            }
            Err(e) => return Err(e),
        }
    }
    if !ran_dual {
        let left_outer = lb.len() <= rb.len();
        let (outer, inner, ob, ib) = if left_outer {
            (left, right, lb, rb)
        } else {
            (right, left, rb, lb)
        };
        let tree_charge = ctx.charge(PackedTree::estimate_bytes(ib.len()))?;
        if let Some(tree) = super::index::pack_tree(ib.iter().map(|&i| round_out(inner[i].bbox84)))?
        {
            tree_charge.resize(tree.bytes())?;
            let workers = rayon::current_num_threads().max(1);
            let size = (ob.len() / (workers * 4)).clamp(1, 256);
            for wave in ob.chunks(WAVE) {
                let parts: Vec<(Vec<Pair>, Charge<'_>, SearchStats)> = wave
                    .par_chunks(size)
                    .map(|chunk| {
                        let mut st = SearchStats::default();
                        let out_charge = ctx.charge(0)?;
                        let mut out: Vec<Pair> = Vec::new();
                        let mut out_charged = 0u64;
                        let mut local_cands = 0u64;
                        let mut outer_seen = 0usize;
                        if !has_complex {
                            let cand_batch = ctx.max_rows == 0 || ctx.max_rows > 100_000;
                            for &o in chunk {
                                let it = &outer[o];
                                let process = |found: &[u32]| {
                                    let n = found.len() as u64;
                                    st.candidates += n;
                                    if cand_batch {
                                        local_cands += n;
                                        outer_seen += 1;
                                        if outer_seen.is_multiple_of(64) || local_cands >= 4096 {
                                            budget.add(local_cands)?;
                                            local_cands = 0;
                                        }
                                    } else {
                                        budget.add(n)?;
                                    }
                                    for &c in found {
                                        let other = &inner[ib[c as usize]];
                                        st.refined += 1;
                                        if st.refined.is_multiple_of(CHECK_TESTS) {
                                            ctx.check()?;
                                        }
                                        let (ok, skipped) = if left_outer {
                                            exact.holds(&it.geom, &other.geom)
                                        } else {
                                            exact.holds(&other.geom, &it.geom)
                                        };
                                        st.approx_skipped += u64::from(skipped);
                                        if ok {
                                            let pair = if left_outer {
                                                (it.row, other.row)
                                            } else {
                                                (other.row, it.row)
                                            };
                                            if out.len() == out.capacity() {
                                                let next_cap =
                                                    out.capacity().saturating_mul(2).max(4);
                                                let want = (next_cap as u64).saturating_mul(
                                                    std::mem::size_of::<Pair>() as u64,
                                                );
                                                if want > out_charged {
                                                    out_charge.add(want - out_charged)?;
                                                    out_charged = want;
                                                }
                                                out.reserve(next_cap - out.len());
                                            }
                                            out.push(pair);
                                        }
                                    }
                                    Ok(())
                                };
                                probe_batches(ctx, &tree, test, it.bbox84, &mut st.nodes, process)?;
                            }
                            if local_cands > 0 {
                                budget.add(local_cands)?;
                            }
                            st.matched = out.len() as u64;
                            return Ok((out, out_charge, st));
                        }
                        let cand_batch = ctx.max_rows == 0 || ctx.max_rows > 100_000;
                        let prep_charge = ctx.charge(0)?;
                        let mut prep_charged = 0u64;
                        let mut cache = PreparedCache::for_worker(ctx, workers);
                        for &o in chunk {
                            let it = &outer[o];
                            probe_batches(ctx, &tree, test, it.bbox84, &mut st.nodes, |found| {
                                let n = found.len() as u64;
                                st.candidates += n;
                                if cand_batch {
                                    local_cands += n;
                                    outer_seen += 1;
                                    if outer_seen.is_multiple_of(64) || local_cands >= 4096 {
                                        budget.add(local_cands)?;
                                        local_cands = 0;
                                    }
                                } else {
                                    budget.add(n)?;
                                }
                                let hint_outer = exact.prepares()
                                    && found.len() >= PREPARE_ABOVE
                                    && it.geom.vertices >= PREPARE_MIN_VERTICES;
                                for &c in found {
                                    let other = &inner[ib[c as usize]];
                                    st.refined += 1;
                                    if st.refined.is_multiple_of(CHECK_TESTS) {
                                        ctx.check()?;
                                    }
                                    let (ok, skipped) = if left_outer {
                                        exact.holds_cached_hint(
                                            &mut cache,
                                            &prep_charge,
                                            &mut prep_charged,
                                            (it.id, &it.geom, hint_outer),
                                            (other.id, &other.geom, false),
                                        )
                                    } else {
                                        exact.holds_cached_hint(
                                            &mut cache,
                                            &prep_charge,
                                            &mut prep_charged,
                                            (other.id, &other.geom, false),
                                            (it.id, &it.geom, hint_outer),
                                        )
                                    };
                                    st.approx_skipped += u64::from(skipped);
                                    if ok {
                                        let pair = if left_outer {
                                            (it.row, other.row)
                                        } else {
                                            (other.row, it.row)
                                        };
                                        vec_push_charged_or_drop_prep(
                                            &mut out,
                                            &out_charge,
                                            &mut cache,
                                            &prep_charge,
                                            &mut prep_charged,
                                            pair,
                                        )?;
                                    }
                                }
                                Ok(())
                            })?;
                        }
                        if local_cands > 0 {
                            budget.add(local_cands)?;
                        }
                        st.matched = out.len() as u64;
                        drop(cache);
                        drop(prep_charge);
                        Ok((out, out_charge, st))
                    })
                    .collect::<Result<_>>()?;
                for (out, out_charge, s) in parts {
                    add_stats(st, &s);
                    if !out.is_empty() {
                        sink(&out)?;
                    }
                    drop(out);
                    drop(out_charge);
                }
            }
        }
    }
    // geometries off the globe: only those of the same CRS can be in a relation
    let unplaced = |items: &[JoinItem]| -> Vec<usize> {
        (0..items.len())
            .filter(|&i| !placed(&items[i].bbox84))
            .collect()
    };
    let (lu, ru) = (unplaced(left), unplaced(right));
    let mut out = Vec::new();
    for &i in &lu {
        for &j in &ru {
            let (a, b) = (&left[i], &right[j]);
            if a.geom.crs != b.geom.crs {
                continue;
            }
            st.candidates += 1;
            st.refined += 1;
            budget.add(1)?;
            let (ok, skipped) = exact.holds(&a.geom, &b.geom);
            st.approx_skipped += u64::from(skipped);
            if ok {
                st.matched += 1;
                out.push((a.row, b.row));
            }
        }
    }
    if !out.is_empty() {
        sink(&out)?;
    }
    Ok(())
}

fn add_stats(st: &mut SearchStats, s: &SearchStats) {
    st.candidates += s.candidates;
    st.refined += s.refined;
    st.approx_skipped += s.approx_skipped;
    st.matched += s.matched;
    st.nodes += s.nodes;
    st.rechecked += s.rechecked;
    st.fallback |= s.fallback;
}

// ------------------------------------------------------------------- the operator --

/// One input's rows and its distinct geometries (item `i` is `items[i]`, its rows
/// `rows[i]` of `table`). `_charge` is declared last so `table`, `items`, `rows`,
/// and `by_id` all drop before their retained credit.
struct Side<'a> {
    table: Table,
    items: Vec<JoinItem>,
    rows: Vec<Vec<u32>>,
    /// literal → its item, for the rows read from the index
    by_id: FxHashMap<Id, u32>,
    bytes: u64,
    step: u64,
    _charge: Charge<'a>,
}

/// The box a join gives a geometry (`None`: it passes no test, being empty).
pub(super) fn item_box(g: &Geom) -> Option<[f64; 4]> {
    if g.empty {
        return None;
    }
    Some(match (g.bbox84(), g.crs.known()) {
        (Some(b), _) => b,
        // a built-in CRS whose envelope has no place in longitude and latitude: every
        // window meets it
        (None, Some(_)) => [-180.0, -90.0, 180.0, 90.0],
        (None, None) => [f64::NAN; 4],
    })
}

impl<'a> Side<'a> {
    fn new(ctx: &'a Ctx, table: Table) -> Result<Side<'a>> {
        Ok(Side {
            table,
            items: Vec::new(),
            rows: Vec::new(),
            by_id: FxHashMap::default(),
            bytes: 0,
            step: ctx.reservation_step(),
            _charge: ctx.charge(0)?,
        })
    }

    fn admit(&mut self, added: u64) -> Result<()> {
        let next = self.bytes.saturating_add(added);
        self._charge.cover(next, self.step)?;
        self.bytes = next;
        Ok(())
    }

    /// A child's rows, grouped by their geometry `v` as the functions read it (rows
    /// whose `v` is unbound or not a geometry pass no test and are dropped).
    fn of_table(ctx: &'a Ctx, table: Table, v: VarId) -> Result<Side<'a>> {
        let mut s = Side::new(ctx, table)?;
        let Some(c) = s.table.col_of(v) else {
            return Ok(s);
        };
        // literal → its item (u32::MAX: no geometry); `seen_charge` covers only `seen`
        let seen_charge = ctx.charge(0)?;
        let mut seen: FxHashMap<Id, u32> = FxHashMap::default();
        for i in 0..s.table.len() {
            if i % CHECK_CANDIDATES as usize == 0 {
                ctx.check()?;
            }
            let id = s.table.cols[c][i];
            if id.is_undef() {
                continue;
            }
            let item = if let Some(&cached) = seen.get(&id) {
                cached
            } else {
                let g = super::memo::by_id_checked(ctx, id)?;
                let idx = match g.as_ref().and_then(|g| item_box(g)) {
                    Some(b) => {
                        let g = g.expect("checked Some");
                        s.admit((g.mem_size() as u64).saturating_add(128))?;
                        s.items.push(JoinItem {
                            row: s.items.len() as u32,
                            id,
                            bbox84: b,
                            geom: g,
                        });
                        s.rows.push(Vec::new());
                        (s.items.len() - 1) as u32
                    }
                    None => u32::MAX,
                };
                seen_charge.add(32)?;
                seen.insert(id, idx);
                idx
            };
            if item != u32::MAX {
                let row_vec = &mut s.rows[item as usize];
                if row_vec.len() == row_vec.capacity() {
                    let grow = (row_vec.capacity().max(4) as u64).saturating_mul(4);
                    s.admit(grow)?;
                }
                s.rows[item as usize].push(i as u32);
            }
        }
        drop(seen);
        drop(seen_charge);
        ctx.check()?;
        Ok(s)
    }

    /// Add the index's rows of a literal not seen before (all its rows come together:
    /// a search hands out every row of a literal whose box meets a window).
    fn add_hits(&mut self, ctx: &Ctx, ix: &IndexSide, hits: &[Hit]) -> Result<Option<u32>> {
        let Some(first) = hits.first() else {
            return Ok(None);
        };
        let o = first.o;
        if let Some(&i) = self.by_id.get(&o) {
            return Ok(Some(i));
        }
        let Ok(g) = super::memo::noted(ctx, first.entry.geom(&ctx.snap)) else {
            return Ok(None);
        };
        let Some(b) = item_box(&g) else {
            return Ok(None);
        };
        let row_bytes = (hits.len() as u64)
            .saturating_mul(4u64.saturating_add((ix.cols.len() as u64).saturating_mul(8)));
        self.admit(
            (g.mem_size() as u64)
                .saturating_add(row_bytes)
                .saturating_add(160),
        )?;
        let item = self.items.len() as u32;
        self.items.push(JoinItem {
            row: item,
            id: o,
            bbox84: b,
            geom: g,
        });
        let mut rows = Vec::with_capacity(hits.len());
        for h in hits {
            rows.push(self.table.len() as u32);
            let row: Vec<Id> = ix
                .cols
                .iter()
                .map(|c| match c {
                    0 => h.s,
                    1 => h.o,
                    _ => h.g,
                })
                .collect();
            self.table.push_row(&row);
        }
        self.rows.push(rows);
        self.by_id.insert(o, item);
        Ok(Some(item))
    }

    /// Union of the boxes of the placed items, expanded for the test (`None`: no item).
    fn reach(&self, test: &JoinTest) -> Option<Vec<[f64; 4]>> {
        let mut u: Option<[f64; 4]> = None;
        for it in self.items.iter().filter(|it| placed(&it.bbox84)) {
            let b = it.bbox84;
            u = Some(match u {
                None => b,
                Some(x) => [
                    x[0].min(b[0]),
                    x[1].min(b[1]),
                    x[2].max(b[2]),
                    x[3].max(b[3]),
                ],
            });
        }
        u.map(|b| windows(test, b))
    }
}

/// An input read from the spatial index.
struct IndexSide<'a> {
    scan: &'a ScanSpec,
    pred: Id,
    /// the scan's subject when it is a constant
    subj: Option<Id>,
    graph: crate::sparql::plan::GraphFilter,
    /// the side's variables and the hit component of each (0 subject, 1 object, 2
    /// graph)
    vars: Vec<VarId>,
    cols: Vec<u8>,
}

impl<'a> IndexSide<'a> {
    fn of(s: &'a JoinSide) -> Result<IndexSide<'a>> {
        let JoinSide::Index {
            scan,
            pred,
            geom_var,
            subj_var,
            graph_var,
        } = s
        else {
            unreachable!("an index side")
        };
        let shape = ScanShape::of(scan)
            .ok_or_else(|| Error::invalid("spatial join of an unexpected pattern"))?;
        let mut vars = Vec::new();
        let mut cols = Vec::new();
        for (v, c) in [(*subj_var, 0u8), (Some(*geom_var), 1), (*graph_var, 2)] {
            if let Some(v) = v
                && !vars.contains(&v)
            {
                vars.push(v);
                cols.push(c);
            }
        }
        Ok(IndexSide {
            scan,
            pred: *pred,
            subj: match shape.subj {
                Some(PathEnd::Const(s)) => Some(s),
                _ => None,
            },
            graph: shape.graph_filter(scan),
            vars,
            cols,
        })
    }

    /// The scan's rows whose box meets one of `windows`, grouped by literal, through
    /// `f`.
    fn search(
        &self,
        ctx: &Ctx,
        windows: &[[f64; 4]],
        st: &mut SearchStats,
        f: &mut dyn FnMut(&[Hit]) -> Result<()>,
    ) -> Result<()> {
        let mut hits: Vec<Hit> = Vec::new();
        search::window_with(
            ctx,
            &[self.pred],
            windows,
            &self.graph,
            self.scan.dedup,
            st,
            &mut |found| {
                hits.extend(
                    found
                        .iter()
                        .filter(|h| self.subj.is_none_or(|s| s == h.s))
                        .cloned(),
                );
                Ok(())
            },
        )?;
        hits.sort_unstable_by_key(|h| (h.o, h.s, h.g));
        for group in hits.chunk_by(|a, b| a.o == b.o) {
            f(group)?;
        }
        Ok(())
    }

    /// Every row of the scan near `windows`, as a side.
    fn read<'c>(
        &self,
        ctx: &'c Ctx,
        windows: &[[f64; 4]],
        st: &mut SearchStats,
    ) -> Result<Side<'c>> {
        let mut side = Side::new(ctx, Table::new(self.vars.clone()))?;
        self.search(ctx, windows, st, &mut |group| {
            side.add_hits(ctx, self, group)?;
            ctx.check_output(side.table.len(), side.table.width())
        })?;
        Ok(side)
    }

    /// Rows of the scan (an upper bound on what the index holds for it).
    fn rows(&self, ctx: &Ctx) -> u64 {
        ctx.snap
            .count(self.scan.perm, &self.scan.prefix)
            .unwrap_or(u64::MAX)
    }
}

/// The index nested loop: each item of `outer` searches the index side, and its
/// candidates are tested; returns the index side's rows read and the passing pairs
/// `(outer item, inner item)`.
fn probe<'c>(
    ctx: &'c Ctx,
    exact: &Exact<&JoinTest>,
    outer: &Side<'_>,
    ix: &IndexSide<'_>,
    outer_is_left: bool,
    st: &mut SearchStats,
) -> Result<(Side<'c>, Vec<Pair>)> {
    let budget = Candidates {
        ctx,
        total: AtomicU64::new(0),
    };
    let test = exact.test;
    let outer_items = &outer.items;
    let placed_items: Vec<usize> = (0..outer_items.len())
        .filter(|&i| placed(&outer_items[i].bbox84))
        .collect();
    let workers = rayon::current_num_threads().max(1);
    let size = (placed_items.len() / (workers * 4)).clamp(1, 64);
    // per outer item, the index rows of the literals that pass
    type Found = Vec<(u32, Vec<Hit>)>;
    let mut side = Side::new(ctx, Table::new(ix.vars.clone()))?;
    let mut out = Vec::new();
    for wave in placed_items.chunks(WAVE) {
        let parts: Vec<(Found, SearchStats)> = wave
            .par_chunks(size)
            .map(|chunk| {
                let mut st = SearchStats::default();
                let mut found: Found = Vec::new();
                let prep_charge = ctx.charge(0)?;
                let mut prep_charged = 0u64;
                let mut cache = PreparedCache::for_worker(ctx, workers);
                for &o in chunk {
                    let it = &outer_items[o];
                    let mut cands = 0usize;
                    let mut groups: Vec<Vec<Hit>> = Vec::new();
                    ix.search(ctx, &windows(test, it.bbox84), &mut st, &mut |g| {
                        cands += 1;
                        groups.push(g.to_vec());
                        Ok(())
                    })?;
                    budget.add(cands as u64)?;
                    let hint_outer = exact.prepares()
                        && cands >= PREPARE_ABOVE
                        && it.geom.vertices >= PREPARE_MIN_VERTICES;
                    let mut pass = Vec::new();
                    for g in groups {
                        st.refined += 1;
                        if st.refined.is_multiple_of(CHECK_TESTS) {
                            ctx.check()?;
                        }
                        let Ok(geom) = super::memo::noted(ctx, g[0].entry.geom(&ctx.snap)) else {
                            continue;
                        };
                        let allow_inner = !g[0].entry.has_query_lease();
                        let (ok, skipped) = if outer_is_left {
                            exact.holds_cached_opts(
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                (it.id, &it.geom, hint_outer, true),
                                (g[0].o, &geom, false, allow_inner),
                            )
                        } else {
                            exact.holds_cached_opts(
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                (g[0].o, &geom, false, allow_inner),
                                (it.id, &it.geom, hint_outer, true),
                            )
                        };
                        st.approx_skipped += u64::from(skipped);
                        if ok {
                            st.matched += 1;
                            pass.extend(g);
                        }
                    }
                    if !pass.is_empty() {
                        found.push((o as u32, pass));
                    }
                }
                drop(cache);
                drop(prep_charge);
                Ok((found, st))
            })
            .collect::<Result<_>>()?;
        for (found, s) in parts {
            add_stats(st, &s);
            for (o, hits) in found {
                for g in hits.chunk_by(|a, b| a.o == b.o) {
                    if let Some(i) = side.add_hits(ctx, ix, g)? {
                        out.push(if outer_is_left { (o, i) } else { (i, o) });
                    }
                }
            }
            ctx.check_output(side.table.len(), side.table.width())?;
        }
    }
    st.candidates = st.candidates.max(budget.total.load(Ordering::Relaxed));
    Ok((side, out))
}

/// Execute a [`SpatialJoinSpec`] over the tables of the node's children (`inputs`, in
/// child order).
pub fn spatial_join(
    ctx: &Ctx,
    spec: &SpatialJoinSpec,
    inputs: Vec<Table>,
    vars: &[VarId],
) -> Result<(Table, Counters)> {
    let state = state(ctx);
    let exact = Exact::new(ctx, &spec.test)?;
    let mut st = SearchStats::default();
    let mut probes = false;
    let mut inputs: Vec<Option<Table>> = inputs.into_iter().map(Some).collect();
    let mut table_side = |s: &JoinSide| -> Result<Option<Side<'_>>> {
        match s {
            JoinSide::Plan { child, geom_var } => {
                let t = inputs
                    .get_mut(*child)
                    .and_then(Option::take)
                    .ok_or_else(|| Error::invalid("spatial join without its input"))?;
                Side::of_table(ctx, t, *geom_var).map(Some)
            }
            JoinSide::Index { .. } => Ok(None),
        }
    };
    let (mut ls, mut rs) = (table_side(&spec.left)?, table_side(&spec.right)?);
    // every row, wherever it is written
    let world = [[-1e30, -1e30, 1e30, 1e30]];
    // Direct dual-tree join over the persisted `base.tree` when both inputs are served by
    // the spatial index (clean base snapshot, topological test, no cross-graph dedup).
    if let (None, None) = (&ls, &rs) {
        let (l, r) = (IndexSide::of(&spec.left)?, IndexSide::of(&spec.right)?);
        if let Some((t, npairs)) = try_dual_tree_index_index(ctx, &exact, &l, &r, vars, &mut st)? {
            return finish_spatial_join(ctx, spec, t, npairs, &st, false, state);
        }
        if l.rows(ctx) <= r.rows(ctx) {
            ls = Some(l.read(ctx, &world, &mut st)?);
        } else {
            rs = Some(r.read(ctx, &world, &mut st)?);
        }
    }
    let (ls, rs, pairs_found) = match (ls, rs) {
        (Some(l), Some(r)) => {
            let mut found = Vec::new();
            pairs(ctx, &l.items, &r.items, &spec.test, &mut st, &mut |p| {
                found.extend_from_slice(p);
                Ok(())
            })?;
            (l, r, found)
        }
        (Some(l), None) => {
            let ix = IndexSide::of(&spec.right)?;
            let (r, found) = with_index(ctx, &exact, &l, &ix, true, &mut st, &mut probes)?;
            (l, r, found)
        }
        (None, Some(r)) => {
            let ix = IndexSide::of(&spec.left)?;
            let (l, found) = with_index(ctx, &exact, &r, &ix, false, &mut st, &mut probes)?;
            (l, r, found)
        }
        (None, None) => unreachable!("one index side was read"),
    };
    let t = assemble(ctx, &ls, &rs, &pairs_found, vars)?;
    let npairs = pairs_found.len();
    finish_spatial_join(ctx, spec, t, npairs, &st, probes, state)
}

fn finish_spatial_join(
    ctx: &Ctx,
    spec: &SpatialJoinSpec,
    mut t: Table,
    npairs: usize,
    st: &SearchStats,
    probes: bool,
    state: super::config::IndexState,
) -> Result<(Table, Counters)> {
    if !spec.filter.is_empty() {
        use crate::sparql::expr::{Row, ebv};
        let map = t.var_map(ctx.nvars());
        let mut keep = Vec::with_capacity(t.len());
        for i in 0..t.len() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            let row = Row {
                table: &t,
                i,
                map: &map,
                dec: None,
                exists: None,
            };
            let mut ok = true;
            for e in &spec.filter {
                match ebv(e, &row, ctx) {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(_) => {
                        if ctx.has_memory_failure() {
                            ctx.check()?;
                        }
                        ok = false;
                        break;
                    }
                }
            }
            keep.push(ok);
        }
        ctx.check()?;
        t.filter_rows(&keep);
    }
    let mut c = Counters::new();
    c.insert("candidates".into(), st.candidates.into());
    c.insert("refined".into(), st.refined.into());
    c.insert("approxSkipped".into(), st.approx_skipped.into());
    c.insert("matched".into(), (t.len() as u64).into());
    c.insert("pairs".into(), (npairs as u64).into());
    c.insert("treeNodesVisited".into(), st.nodes.into());
    c.insert("rechecked".into(), st.rechecked.into());
    c.insert("indexProbes".into(), probes.into());
    c.insert("index".into(), state.to_string().into());
    c.insert("fallback".into(), st.fallback.into());
    Ok((t, c))
}

/// Direct synchronous dual-tree R-tree join over the persisted `base.tree` when both
/// sides of a spatial join are index scans on a clean base snapshot (no throwaway tree
/// packing or full-side read).
fn try_dual_tree_index_index(
    ctx: &Ctx,
    exact: &Exact<&JoinTest>,
    l: &IndexSide<'_>,
    r: &IndexSide<'_>,
    vars: &[VarId],
    st: &mut SearchStats,
) -> Result<Option<(Table, usize)>> {
    try_dual_tree_index_index_inner(ctx, exact, l, r, vars, st, usize::MAX, &|| ctx.check())
}

/// Internal abort error for `try_dual_tree_index_index_inner`: separates a clean fallback
/// to the grouped-by-literal probe path from fatal query errors.
enum DualIndexErr {
    Fallback,
    Fatal(Error),
}

impl From<Error> for DualIndexErr {
    fn from(e: Error) -> Self {
        DualIndexErr::Fatal(e)
    }
}

/// Sharded shared literal-pair memo that serializes the first refinement of each distinct
/// `(o_a, o_b)` key across Rayon workers so candidate counting is 100% deterministic
/// regardless of thread scheduling, and signals fallback if saturated or memory-refused.
type LitMemoShard = Mutex<FxHashMap<(u64, u64), Arc<OnceLock<bool>>>>;

struct SharedLitMemo<'a> {
    shards: [LitMemoShard; 64],
    charge: Mutex<(Charge<'a>, u64)>,
    entries: AtomicUsize,
    cap: usize,
}

enum Claim {
    Wait(Arc<OnceLock<bool>>),
    Evaluate(Arc<OnceLock<bool>>),
    Fallback,
}

/// RAII guard guaranteeing any claimed [`OnceLock<bool>`] is filled (with `false`) if the
/// owner returns early on cancellation or error, preventing waiters from blocking.
struct CellGuard<'a>(&'a OnceLock<bool>);

impl Drop for CellGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.set(false);
    }
}

impl<'a> SharedLitMemo<'a> {
    fn new(ctx: &'a Ctx, cap: usize) -> Result<Self> {
        Ok(Self {
            shards: std::array::from_fn(|_| Mutex::new(FxHashMap::default())),
            charge: Mutex::new((ctx.charge(0)?, 0)),
            entries: AtomicUsize::new(0),
            cap,
        })
    }

    #[inline]
    fn shard_idx(key: (u64, u64)) -> usize {
        let h = key
            .0
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(key.1.wrapping_mul(0xbf58_476d_1ce4_e5b9));
        ((h ^ (h >> 32)) as usize) & 63
    }

    fn claim(
        &self,
        key: (u64, u64),
        budget: &Candidates<'_>,
        cache: &mut PreparedCache,
        prep_charge: &Charge<'_>,
        prep_charged: &mut u64,
    ) -> std::result::Result<Claim, Error> {
        let mut map = self.shards[Self::shard_idx(key)].lock();
        if let Some(cell) = map.get(&key) {
            return Ok(Claim::Wait(cell.clone()));
        }
        if self.entries.load(Ordering::Relaxed) >= self.cap {
            return Ok(Claim::Fallback);
        }
        // Admit Arc<OnceLock<bool>> allocation plus the full replacement bucket table
        // during hash-table growth (old and new bucket arrays coexist until rehash
        // finishes, per `sparql/charged.rs`), then settle back to retained bytes after
        // `map.insert` drops the old bucket array.
        let prev_cap = map.capacity();
        let next_cap = table_grown(prev_cap, map.len(), 1);
        let growing = next_cap > prev_cap;
        let prev_tb = table_bytes_for::<((u64, u64), Arc<OnceLock<bool>>)>(prev_cap) as u64;
        let next_tb = table_bytes_for::<((u64, u64), Arc<OnceLock<bool>>)>(next_cap) as u64;
        let cell_overhead = (size_of::<OnceLock<bool>>() + 24) as u64;
        let peak_add = if growing {
            next_tb.saturating_add(cell_overhead)
        } else {
            cell_overhead
        };
        {
            let mut cg = self.charge.lock();
            let peak_target = cg.1.saturating_add(peak_add);
            if resize_charge_releasing_prep(&cg.0, cache, prep_charge, prep_charged, peak_target)
                .is_err()
            {
                return Ok(Claim::Fallback);
            }
            cg.1 = peak_target;
        }
        if let Err(e) = budget.add(1) {
            let mut cg = self.charge.lock();
            cg.1 = cg.1.saturating_sub(peak_add);
            let _ = cg.0.resize(cg.1);
            return Err(e);
        }
        let cell = Arc::new(OnceLock::new());
        map.insert(key, cell.clone());
        self.entries.fetch_add(1, Ordering::Relaxed);
        if growing {
            let actual_tb =
                table_bytes_for::<((u64, u64), Arc<OnceLock<bool>>)>(map.capacity()) as u64;
            let actual_retained_add = actual_tb
                .saturating_sub(prev_tb)
                .saturating_add(cell_overhead);
            let release = peak_add.saturating_sub(actual_retained_add);
            let mut cg = self.charge.lock();
            cg.1 = cg.1.saturating_sub(release);
            let _ = cg.0.resize(cg.1);
        }
        Ok(Claim::Evaluate(cell))
    }
}

#[allow(clippy::too_many_arguments)]
fn try_dual_tree_index_index_inner(
    ctx: &Ctx,
    exact: &Exact<&JoinTest>,
    l: &IndexSide<'_>,
    r: &IndexSide<'_>,
    vars: &[VarId],
    st: &mut SearchStats,
    memo_cap: usize,
    on_check: &(dyn Fn() -> Result<()> + Sync),
) -> Result<Option<(Table, usize)>> {
    if matches!(exact.test, JoinTest::Within { .. })
        || l.scan.dedup
        || r.scan.dedup
        || l.subj.is_some()
        || r.subj.is_some()
    {
        return Ok(None);
    }
    let (lrows, rrows) = (l.rows(ctx), r.rows(ctx));
    if lrows.min(rrows).saturating_mul(PROBE_RATIO as u64) <= lrows.max(rrows) {
        return Ok(None);
    }
    let Some((view, base)) = search::indexed(&ctx.snap, &[l.pred, r.pred]) else {
        return Ok(None);
    };
    if !view.overlay.rows.is_empty()
        || view.tail.len() != 0
        || !base.skipped.is_empty()
        || view.skipped.len() != 0
    {
        return Ok(None);
    }
    let Some(tree) = &base.tree else {
        return Ok(Some((Table::new(vars.to_vec()), 0)));
    };
    let del = &ctx.snap.delta.del[crate::index::Perm::Pso.index()];
    let row_ok = |side: &IndexSide<'_>, row: &super::index::Row| -> bool {
        row.p == side.pred.0
            && side.subj.is_none_or(|s| s.0 == row.s)
            && side.graph.accepts(row.g)
            && !super::wgs84::is_pair(row.o)
            && (del.is_empty() || !del.contains(&row.pso()))
    };
    let budget = Candidates {
        ctx,
        total: AtomicU64::new(0),
    };
    let matched_total = AtomicU64::new(0);
    let workers = rayon::current_num_threads().max(1);
    let min_tasks = (workers * 8).clamp(8, 256);
    let queue_charge = ctx.charge(0)?;
    let top_charge = ctx.charge(0)?;
    let mut top_pairs: Vec<(u32, u32)> = Vec::new();
    let mut top_leaf_steps = 0u64;
    let mut local_st = SearchStats::default();
    let tasks = match tree.dual_tree_expand(
        tree,
        min_tasks,
        &mut local_st.nodes,
        &mut |b| queue_charge.resize(b),
        &mut || on_check(),
        &mut |ia, ib| {
            top_leaf_steps += 1;
            if top_leaf_steps.is_multiple_of(CHECK_TESTS) {
                on_check()?;
            }
            vec_push_charged(&mut top_pairs, &top_charge, (ia, ib))
        },
    ) {
        Ok(tasks) => tasks,
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory => return Ok(None),
        Err(e) => return Err(e),
    };

    const LOCAL_MEMO_CAP: usize = 16_384;
    let shared_memo = SharedLitMemo::new(ctx, memo_cap)?;

    let insert_local_memo = |memo: &mut FxHashMap<(u64, u64), bool>,
                             charge: &Charge<'_>,
                             key: (u64, u64),
                             val: bool| {
        if memo.len() >= LOCAL_MEMO_CAP || memo.contains_key(&key) {
            return;
        }
        let prev_cap = memo.capacity();
        let next_cap = table_grown(prev_cap, memo.len(), 1);
        let growing = next_cap > prev_cap;
        if growing {
            let prev_tb = table_bytes_for::<((u64, u64), bool)>(prev_cap) as u64;
            let next_tb = table_bytes_for::<((u64, u64), bool)>(next_cap) as u64;
            if charge.resize(prev_tb.saturating_add(next_tb)).is_err() {
                return;
            }
        }
        memo.insert(key, val);
        if growing {
            let settled = table_bytes_for::<((u64, u64), bool)>(memo.capacity()) as u64;
            let _ = charge.resize(settled);
        }
    };

    #[allow(clippy::too_many_arguments)]
    let refine_one = |ia: u32,
                      ib: u32,
                      raw_visits: &mut u64,
                      wst: &mut SearchStats,
                      cache: &mut PreparedCache,
                      prep_charge: &Charge<'_>,
                      prep_charged: &mut u64,
                      pair_memo: &mut FxHashMap<(u64, u64), bool>,
                      memo_charge: &Charge<'_>,
                      out: &mut Vec<(u32, u32)>,
                      out_charge: &Charge<'_>|
     -> std::result::Result<(), DualIndexErr> {
        *raw_visits += 1;
        if (*raw_visits).is_multiple_of(CHECK_TESTS) {
            on_check()?;
        }
        let ra = &base.rows[ia as usize];
        if !row_ok(l, ra) {
            return Ok(());
        }
        let rb = &base.rows[ib as usize];
        if !row_ok(r, rb) {
            return Ok(());
        }
        let key = (ra.o, rb.o);
        let ok = if let Some(&cached) = pair_memo.get(&key) {
            cached
        } else {
            match shared_memo.claim(key, &budget, cache, prep_charge, prep_charged)? {
                Claim::Fallback => return Err(DualIndexErr::Fallback),
                Claim::Wait(cell) => {
                    let ok = *cell.wait();
                    insert_local_memo(pair_memo, memo_charge, key, ok);
                    ok
                }
                Claim::Evaluate(cell) => {
                    let _guard = CellGuard(&cell);
                    wst.candidates += 1;
                    wst.refined += 1;
                    if wst.refined.is_multiple_of(CHECK_TESTS) {
                        on_check()?;
                    }
                    let ok = if let (Some(ea), Some(eb)) =
                        (base.column.base_entry(ra.o), base.column.base_entry(rb.o))
                    {
                        if let Some(ok) = exact.indexed_rectangles(ctx, &ea, &eb) {
                            wst.approx_skipped += 1;
                            ok
                        } else if let (Ok(ga), Ok(gb)) = (
                            super::memo::noted(ctx, ea.geom(&ctx.snap)),
                            super::memo::noted(ctx, eb.geom(&ctx.snap)),
                        ) {
                            let (ok, skipped) = exact.holds_cached(
                                cache,
                                prep_charge,
                                prep_charged,
                                (Id(ra.o), &ga),
                                (Id(rb.o), &gb),
                            );
                            wst.approx_skipped += u64::from(skipped);
                            ok
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let _ = cell.set(ok);
                    insert_local_memo(pair_memo, memo_charge, key, ok);
                    ok
                }
            }
        };
        if ok {
            let total_out = matched_total.fetch_add(1, Ordering::Relaxed) + 1;
            if total_out > ctx.max_rows as u64 {
                return Err(DualIndexErr::Fatal(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::Rows,
                    limit: ctx.max_rows as u64,
                    requested: total_out,
                })));
            }
            vec_push_charged_or_drop_prep(
                out,
                out_charge,
                cache,
                prep_charge,
                prep_charged,
                (ia, ib),
            )?;
        }
        Ok(())
    };

    let matched_charge = ctx.charge(0)?;
    let mut matched: Vec<(u32, u32)> = Vec::new();
    if !top_pairs.is_empty() {
        let prep_charge = ctx.charge(0)?;
        let mut prep_charged = 0u64;
        let mut cache = PreparedCache::for_worker(ctx, 1);
        let memo_charge = ctx.charge(0)?;
        let mut pair_memo = FxHashMap::default();
        let mut raw_visits = 0u64;
        for &(ia, ib) in &top_pairs {
            match refine_one(
                ia,
                ib,
                &mut raw_visits,
                &mut local_st,
                &mut cache,
                &prep_charge,
                &mut prep_charged,
                &mut pair_memo,
                &memo_charge,
                &mut matched,
                &matched_charge,
            ) {
                Ok(()) => {}
                Err(DualIndexErr::Fallback) => return Ok(None),
                Err(DualIndexErr::Fatal(e)) => return Err(e),
            }
        }
    }
    drop(top_pairs);
    drop(top_charge);
    if !tasks.is_empty() {
        let chunk_size = (tasks.len() / (workers * 2)).clamp(1, 16);
        let parts_res: std::result::Result<
            Vec<(Vec<Pair>, Charge<'_>, SearchStats)>,
            DualIndexErr,
        > = tasks
            .par_chunks(chunk_size)
            .map(|chunk| {
                on_check()?;
                let mut wst = SearchStats::default();
                let out_charge = ctx.charge(0)?;
                let mut out = Vec::new();
                let stack_charge = ctx.charge(0)?;
                let prep_charge = ctx.charge(0)?;
                let mut prep_charged = 0u64;
                let mut cache = PreparedCache::for_worker(ctx, workers);
                let memo_charge = ctx.charge(0)?;
                let mut pair_memo = FxHashMap::default();
                let mut nodes = 0u64;
                let mut raw_visits = 0u64;
                for &root in chunk {
                    tree.dual_tree_subtree(
                        tree,
                        root,
                        &mut nodes,
                        &mut || on_check().map_err(DualIndexErr::Fatal),
                        &mut |ev| match ev {
                            SubtreeEvent::StackBytes(b) => resize_charge_releasing_prep(
                                &stack_charge,
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                b,
                            )
                            .map_err(DualIndexErr::Fatal),
                            SubtreeEvent::Leaf(ia, ib) => refine_one(
                                ia,
                                ib,
                                &mut raw_visits,
                                &mut wst,
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                &mut pair_memo,
                                &memo_charge,
                                &mut out,
                                &out_charge,
                            ),
                        },
                    )?;
                }
                wst.nodes += nodes;
                wst.matched = out.len() as u64;
                drop(pair_memo);
                drop(memo_charge);
                drop(cache);
                drop(prep_charge);
                drop(stack_charge);
                Ok((out, out_charge, wst))
            })
            .collect();
        let parts = match parts_res {
            Ok(p) => p,
            Err(DualIndexErr::Fallback) => return Ok(None),
            Err(DualIndexErr::Fatal(e)) => return Err(e),
        };
        drop(tasks);
        drop(queue_charge);
        drop(shared_memo);
        add_stats(st, &local_st);
        for (out, out_charge, s) in parts {
            add_stats(st, &s);
            if !out.is_empty() {
                let next_cap = vec_grown(
                    matched.capacity(),
                    matched.len(),
                    out.len(),
                    size_of::<(u32, u32)>(),
                );
                matched_charge.resize((next_cap * size_of::<(u32, u32)>()) as u64)?;
                matched.extend(out);
            }
            drop(out_charge);
        }
    } else {
        drop(tasks);
        drop(queue_charge);
        drop(shared_memo);
        add_stats(st, &local_st);
    }

    ctx.check_output(matched.len(), vars.len())?;
    let _table_charge =
        ctx.charge((matched.len().saturating_mul(vars.len()) * size_of::<Id>()) as u64)?;
    let map = OutputMap::new(vars, &l.vars, &r.vars);
    let mut t = Table::new(vars.to_vec());
    for col in &mut t.cols {
        col.reserve(matched.len());
    }
    let val_of = |row: &super::index::Row, c: u8| match c {
        0 => Id(row.s),
        1 => Id(row.o),
        _ => Id(row.g),
    };
    for (n, &(ia, ib)) in matched.iter().enumerate() {
        if n % CHECK_CANDIDATES as usize == 0 {
            ctx.check()?;
        }
        let ra = &base.rows[ia as usize];
        let rb = &base.rows[ib as usize];
        map.append(|i| val_of(ra, l.cols[i]), |j| val_of(rb, r.cols[j]), &mut t);
    }
    let npairs = matched.len();
    drop(matched);
    drop(matched_charge);
    Ok(Some((t, npairs)))
}

/// A table joined with an index side: probed per geometry of the table when the table is
/// small next to the scan (and the index can serve it), else the scan's rows near the
/// table read once and joined as a table. Returns the index side's rows and the pairs.
fn with_index<'c>(
    ctx: &'c Ctx,
    exact: &Exact<&JoinTest>,
    table: &Side<'_>,
    ix: &IndexSide<'_>,
    table_is_left: bool,
    st: &mut SearchStats,
    probes: &mut bool,
) -> Result<(Side<'c>, Vec<Pair>)> {
    let usable = search::indexed(&ctx.snap, &[ix.pred]).is_some();
    if usable && (table.items.len() as u64).saturating_mul(PROBE_RATIO as u64) <= ix.rows(ctx) {
        *probes = true;
        return probe(ctx, exact, table, ix, table_is_left, st);
    }
    let Some(reach) = table.reach(exact.test) else {
        return Ok((Side::new(ctx, Table::new(ix.vars.clone()))?, Vec::new()));
    };
    let other = ix.read(ctx, &reach, st)?;
    let (l, r) = if table_is_left {
        (&table.items, &other.items)
    } else {
        (&other.items, &table.items)
    };
    let mut found = Vec::new();
    pairs(ctx, l, r, exact.test, st, &mut |p| {
        found.extend_from_slice(p);
        Ok(())
    })?;
    Ok((other, found))
}

/// The joined rows: each passing pair's rows of both sides, in `vars` order.
fn assemble(
    ctx: &Ctx,
    l: &Side<'_>,
    r: &Side<'_>,
    found: &[Pair],
    vars: &[VarId],
) -> Result<Table> {
    // Both inputs are scans when they share keys, so every key is bound.
    // Count compatible rows before reserving memory, including duplicates.
    let map = OutputMap::new(vars, &l.table.vars, &r.table.vars);
    let left_id = |row: u32, i: usize| l.table.cols[i][row as usize];
    let right_id = |row: u32, i: usize| r.table.cols[i][row as usize];
    let mut total = 0usize;
    let mut ticks = 0usize;
    for &(a, b) in found {
        let left = &l.rows[a as usize];
        let right = &r.rows[b as usize];
        if !map.shared() {
            total = total.saturating_add(left.len().saturating_mul(right.len()));
        } else {
            for &lr in left {
                for &rr in right {
                    ticks += 1;
                    if ticks.is_multiple_of(CHECK_CANDIDATES as usize) {
                        ctx.check()?;
                    }
                    total = total.saturating_add(usize::from(
                        map.matches(|i| left_id(lr, i), |j| right_id(rr, j)),
                    ));
                }
            }
        }
    }
    ctx.check_output(total, vars.len())?;
    let mut t = Table::new(vars.to_vec());
    for col in &mut t.cols {
        col.reserve(total);
    }
    for (n, &(a, b)) in found.iter().enumerate() {
        if n % CHECK_CANDIDATES as usize == 0 {
            ctx.check()?;
        }
        for &lr in &l.rows[a as usize] {
            for &rr in &r.rows[b as usize] {
                if map.shared() {
                    ticks += 1;
                    if ticks.is_multiple_of(CHECK_CANDIDATES as usize) {
                        ctx.check()?;
                    }
                }
                map.append(|i| left_id(lr, i), |j| right_id(rr, j), &mut t);
            }
        }
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::config::GeoConfig;
    use crate::geo::vocab::{Relation, WKT_LITERAL};
    use crate::io::{RdfFormat, Source as RdfSource};
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use oxrdf::Term;

    /// Build a subdivided rectangular polygon with `4 * segs + 1` vertices so each
    /// county-like cell has enough vertices to exercise `Prepared` + `RegionApprox`.
    fn grid_cell_wkt(x0: f64, y0: f64, x1: f64, y1: f64, segs: usize) -> String {
        let mut pts = Vec::with_capacity(4 * segs + 1);
        for i in 0..segs {
            let t = i as f64 / segs as f64;
            pts.push(format!("{:.5} {:.5}", x0 + (x1 - x0) * t, y0));
        }
        for i in 0..segs {
            let t = i as f64 / segs as f64;
            pts.push(format!("{:.5} {:.5}", x1, y0 + (y1 - y0) * t));
        }
        for i in 0..segs {
            let t = i as f64 / segs as f64;
            pts.push(format!("{:.5} {:.5}", x1 - (x1 - x0) * t, y1));
        }
        for i in 0..segs {
            let t = i as f64 / segs as f64;
            pts.push(format!("{:.5} {:.5}", x0, y1 - (y1 - y0) * t));
        }
        pts.push(pts[0].clone());
        format!("POLYGON(({}))", pts.join(", "))
    }

    fn make_grid_items(rows: usize, cols: usize, segs: usize) -> Vec<JoinItem> {
        let mut items = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            for c in 0..cols {
                let wkt = grid_cell_wkt(c as f64, r as f64, (c + 1) as f64, (r + 1) as f64, segs);
                let mut g = crate::geo::parse(&wkt, WKT_LITERAL).unwrap();
                g.build_approx();
                let bbox84 = g.bbox84().unwrap();
                let idx = items.len() as u32;
                items.push(JoinItem {
                    row: idx,
                    id: Id::new(crate::id::Tag::Vocab, idx as u64 + 1),
                    bbox84,
                    geom: Arc::new(g),
                });
            }
        }
        items
    }

    #[test]
    fn review_r2_rectangle_extremes_match_scalar_and_prepared() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let charge = ctx.charge(0).unwrap();
        let mut charged = 0;
        let mut cache = PreparedCache::for_worker(&ctx, 1);
        let parse = |s: &str| Arc::new(crate::geo::parse(s, WKT_LITERAL).unwrap());
        for (end, mid) in [
            ("1e-200", "5e-201"),
            ("1e200", "5e199"),
            ("1e-310", "5e-311"),
        ] {
            let poly = parse(&format!("POLYGON((0 0,{end} 0,{end} {end},0 {end},0 0))"));
            let point = parse(&format!("POINT({mid} {mid})"));
            for (r, a, b) in [
                (Relation::SfContains, &poly, &point),
                (Relation::SfWithin, &point, &poly),
            ] {
                let scalar = relate::relation(a, b, r).unwrap_or(false);
                let prepared = Prepared::new(a.clone()).relation(b, r).unwrap_or(false);
                assert_eq!(prepared, scalar, "{end} {r:?}");
                let test = Exact::new(&ctx, JoinTest::Relation(r)).unwrap();
                let joined =
                    test.holds_cached(&mut cache, &charge, &mut charged, (Id(1), a), (Id(2), b));
                assert_eq!(joined.0, scalar, "{end} {r:?}");
            }
            assert_eq!(rectangular_contains(&poly, &point), None);
        }
    }

    #[test]
    fn q5_state_refinement_matches_scalar_without_preparing_rectangles() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let charge = ctx.charge(0).unwrap();
        let mut charged = 0;
        let mut cache = PreparedCache::for_worker(&ctx, 1);
        let parse = |s: &str| Arc::new(crate::geo::parse(s, WKT_LITERAL).unwrap());
        let state = grid_cell_wkt(0., 0., 1., 1., 13);
        for shell in [state.as_str(), "POLYGON((1 1,1 0,0 0,0 1,1 1))"] {
            let region = parse(shell);
            for text in [
                "POINT(0.5 0.5)",
                "POINT(0 0)",
                "POINT(0 0.5)",
                "POINT(0.5 1)",
                "POINT(0.9999999999999999 0.5)",
                "POINT(1.0000000000000002 0.5)",
            ] {
                let q = parse(text);
                for (r, a, b) in [
                    (Relation::SfContains, &region, &q),
                    (Relation::SfWithin, &q, &region),
                ] {
                    let expected = relate::relation(a, b, r).unwrap();
                    let test = Exact::new(&ctx, JoinTest::Relation(r)).unwrap();
                    assert_eq!(
                        test.holds_cached(
                            &mut cache,
                            &charge,
                            &mut charged,
                            (Id::UNDEF, a),
                            (Id::UNDEF, b)
                        ),
                        (expected, true),
                        "{text}"
                    );
                }
            }
        }
        assert_eq!(charged, 0);
        assert_eq!(cache.backing_capacity(), (0, 0, 0, 0));
        let q = parse("POINT(0.5 0.5)");
        for shell in [
            "POLYGON((0 0,1 0,0.8 1,0 1,0 0))",
            "POLYGON((0 0,1 0,1 1,0 1,0 0),(0.2 0.2,0.2 0.8,0.8 0.8,0.8 0.2,0.2 0.2))",
            "POLYGON((0 0,1 0,0.5 0,0.5 1,0 1,0 0))",
            "POLYGON((0 0,1 0,1 1,0.5 1,0.5 0.2,0 0.2,0 0))",
            "<http://www.opengis.net/def/crs/EPSG/0/3857> POLYGON((0 0,1 0,1 1,0 1,0 0))",
        ] {
            assert_eq!(rectangular_contains(&parse(shell), &q), None);
        }
    }

    /// Compare the old per-state preparation and the join's point test
    /// independently of parsing, SPARQL planning and result serialization.
    #[test]
    #[ignore = "local geo-q5 refinement diagnostic"]
    fn q5_state_refinement_cost() {
        use std::hint::black_box;
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let test = Exact::new(&ctx, JoinTest::Relation(Relation::SfContains)).unwrap();
        let points: Vec<_> = (0..63)
            .map(|i| {
                let x = (i as f64 + 0.5) / 63.;
                Arc::new(crate::geo::parse(&format!("POINT({x} 0.5)"), WKT_LITERAL).unwrap())
            })
            .collect();
        for indexed in [true, false] {
            let mut g = crate::geo::parse(&grid_cell_wkt(0., 0., 1., 1., 13), WKT_LITERAL).unwrap();
            if indexed {
                g.build_approx();
            }
            let state = Arc::new(g);
            for fast in [false, true, true, false] {
                let start = std::time::Instant::now();
                let mut hits = 0;
                let charge = ctx.charge(0).unwrap();
                let mut charged = 0;
                let mut cache = PreparedCache::for_worker(&ctx, 1);
                for i in 1..=1600 {
                    let prep = (!fast).then(|| Prepared::new(black_box(state.clone())));
                    for q in &points {
                        let ok = if let Some(p) = &prep {
                            test.holds_left(p, black_box(q)).0
                        } else {
                            test.holds_cached(
                                &mut cache,
                                &charge,
                                &mut charged,
                                (Id(i), black_box(&state)),
                                (Id::UNDEF, black_box(q)),
                            )
                            .0
                        };
                        hits += usize::from(ok);
                    }
                }
                assert_eq!(hits, 1600 * points.len());
                eprintln!(
                    "indexed={indexed} fast={fast} hits={hits} {:?}",
                    start.elapsed()
                );
            }
        }
    }

    #[test]
    fn dual_tree_join_and_prepared_cache_match_naive_across_relations() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());

        // 6×6 = 36 subdivided 40-vertex county cells (> DUAL_TREE_MIN = 16).
        let polys = make_grid_items(6, 6, 10);
        // 36 points: one inside each cell + some on shared borders.
        let mut pts = Vec::new();
        for r in 0..6 {
            for c in 0..6 {
                let wkt = format!("POINT({:.3} {:.3})", c as f64 + 0.5, r as f64 + 0.5);
                let g = crate::geo::parse(&wkt, WKT_LITERAL).unwrap();
                let bbox84 = g.bbox84().unwrap();
                let idx = pts.len() as u32;
                pts.push(JoinItem {
                    row: idx,
                    id: Id::new(crate::id::Tag::Vocab, 1000 + idx as u64),
                    bbox84,
                    geom: Arc::new(g),
                });
            }
        }

        for test in [
            JoinTest::Relation(Relation::SfTouches),
            JoinTest::Relation(Relation::SfIntersects),
            JoinTest::Relation(Relation::SfEquals),
            JoinTest::Relation(Relation::Rcc8Ec),
            JoinTest::Relate(Arc::from("F***T****")),
        ] {
            let mut st = SearchStats::default();
            let mut got = Vec::new();
            pairs(&ctx, &polys, &polys, &test, &mut st, &mut |chunk| {
                got.extend_from_slice(chunk);
                Ok(())
            })
            .unwrap();
            got.sort_unstable();

            let exact = Exact::new(&ctx, &test).unwrap();
            let mut expected = Vec::new();
            for a in &polys {
                for b in &polys {
                    if exact.holds(&a.geom, &b.geom).0 {
                        expected.push((a.row, b.row));
                    }
                }
            }
            expected.sort_unstable();
            assert_eq!(got, expected, "poly×poly mismatch for {test:?}");
            assert!(st.nodes > 0);
        }

        for inclusive in [false, true] {
            let test = JoinTest::Within {
                metres: 62_000.0,
                inclusive,
            };
            for (l, r) in [(&polys, &pts), (&pts, &polys)] {
                let mut got = Vec::new();
                pairs(
                    &ctx,
                    l,
                    r,
                    &test,
                    &mut SearchStats::default(),
                    &mut |chunk| {
                        got.extend_from_slice(chunk);
                        Ok(())
                    },
                )
                .unwrap();
                got.sort_unstable();
                let exact = Exact::new(&ctx, &test).unwrap();
                let mut expected = Vec::new();
                for a in l {
                    for b in r {
                        if exact.holds(&a.geom, &b.geom).0 {
                            expected.push((a.row, b.row));
                        }
                    }
                }
                assert_eq!(got, expected);
            }
        }

        // Poly × Point `sfContains` and Point × Poly `sfWithin` (mismatched shapes).
        for (l, r, rel) in [
            (&polys, &pts, Relation::SfContains),
            (&pts, &polys, Relation::SfWithin),
        ] {
            let test = JoinTest::Relation(rel);
            let mut st = SearchStats::default();
            let mut got = Vec::new();
            pairs(&ctx, l, r, &test, &mut st, &mut |chunk| {
                got.extend_from_slice(chunk);
                Ok(())
            })
            .unwrap();
            got.sort_unstable();
            assert_eq!(got.len(), 36, "{rel:?}");
            for &(a, b) in &got {
                assert_eq!(a, b, "{rel:?}");
            }
        }
    }

    /// End-to-end SPARQL spatial joins (`PlanPlan` dual-tree batch + `IndexIndexDualTree`)
    /// agree identically across indexed/unindexed and eager/cursor execution.
    #[test]
    fn sparql_spatial_joins_dual_tree_agree_eager_and_cursor() {
        let mut ttl = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        // 5×5 = 25 subdivided 32-vertex county cells (> DUAL_TREE_MIN = 16).
        for r in 0..5 {
            for c in 0..5 {
                let id = r * 5 + c;
                let wkt = grid_cell_wkt(c as f64, r as f64, (c + 1) as f64, (r + 1) as f64, 8);
                ttl.push_str(&format!(
                    "ex:c{id} a ex:County ; geo:hasDefaultGeometry ex:g{id} .\n\
                     ex:g{id} geo:asWKT \"{wkt}\"^^geo:wktLiteral .\n"
                ));
            }
        }
        let plain = Store::in_memory(StoreOptions::default());
        plain
            .load(&[RdfSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        let indexed = Store::in_memory(StoreOptions::default());
        indexed
            .load(&[RdfSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        indexed.enable_geo(GeoConfig::default()).unwrap();
        indexed.wait_geo();

        let pfx = "PREFIX ex: <http://example.org/>\n\
                   PREFIX geo: <http://www.opengis.net/ont/geosparql#>\n\
                   PREFIX geof: <http://www.opengis.net/def/function/geosparql/>\n";
        // Q1: Plan×Plan self-join (same shape as `geo-q6-touching-counties`).
        let q_plan_plan = format!(
            "{pfx}SELECT ?a ?b WHERE {{ \
               ?a a ex:County ; geo:hasDefaultGeometry ?ga . ?ga geo:asWKT ?wa . \
               ?b a ex:County ; geo:hasDefaultGeometry ?gb . ?gb geo:asWKT ?wb . \
               FILTER(geof:sfTouches(?wa, ?wb)) \
             }} ORDER BY ?a ?b"
        );
        // Q2: Index×Index direct self-join (hits `IndexIndexDualTree`).
        let q_idx_idx = format!(
            "{pfx}SELECT ?ga ?gb WHERE {{ \
               ?ga geo:asWKT ?wa . ?gb geo:asWKT ?wb . \
               FILTER(geof:sfTouches(?wa, ?wb)) \
             }} ORDER BY ?ga ?gb"
        );

        let run = |store: &Store, q: &str, cursor: bool, sjoin: bool| -> Vec<Vec<Option<Term>>> {
            let mut o = crate::sparql::Optimizations::ALL;
            o.spatial_join = sjoin;
            let opts = QueryOptions {
                optimizations: Some(o),
                no_cache: true,
                ..Default::default()
            };
            if !cursor {
                return query(store.snapshot(), q, &opts)
                    .unwrap()
                    .test_application_rows();
            }
            let mut cur = crate::sparql::select_cursor(
                store.snapshot(),
                q,
                &opts,
                &crate::sparql::CursorOptions {
                    batch_rows: 32,
                    fallback: crate::sparql::FallbackPolicy::RejectMaterialization,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut out = Vec::new();
            while let Some(batch) = cur.next_batch().unwrap() {
                for i in 0..batch.len() {
                    out.push(batch.row(i).unwrap().values().to_vec());
                }
            }
            out
        };

        for q in [&q_plan_plan, &q_idx_idx] {
            let oracle = run(&plain, q, false, false);
            // In a 5×5 grid, 4 interior corner touches + orthogonal edges: non-empty exact count.
            assert!(!oracle.is_empty());
            assert_eq!(run(&indexed, q, false, true), oracle, "eager indexed");
            assert_eq!(run(&indexed, q, true, true), oracle, "cursor indexed");
            assert_eq!(run(&plain, q, true, true), oracle, "cursor unindexed");
        }
    }

    #[test]
    fn mapped_county_join_skips_polygon_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let mut ttl = String::from("@prefix geo: <http://www.opengis.net/ont/geosparql#> .\n");
        for x in 0..5 {
            for y in 0..5 {
                let wkt = grid_cell_wkt(x.into(), y.into(), (x + 1).into(), (y + 1).into(), 2);
                ttl.push_str(&format!(
                    "<urn:{x}:{y}> geo:asWKT \"{wkt}\"^^geo:wktLiteral .\n"
                ));
            }
        }
        {
            let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
            store
                .load_base(&[RdfSource::from_bytes(
                    ttl.into_bytes(),
                    RdfFormat::Turtle,
                    None,
                )])
                .unwrap();
            store.enable_geo(GeoConfig::default()).unwrap();
            store.wait_geo();
        }
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        assert!(store.wait_geo().unwrap().files.unwrap().opened);
        let snap = store.snapshot();
        let base = snap.geo.as_deref().unwrap().usable().unwrap();
        let q = "PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
                 PREFIX geof: <http://www.opengis.net/def/function/geosparql/> \
                 SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb . \
                 FILTER(geof:sfTouches(?wa, ?wb)) }";
        let opts = QueryOptions {
            optimizations: Some(crate::sparql::Optimizations::ALL),
            no_cache: true,
            ..Default::default()
        };
        // 40 adjacent pairs and 32 diagonal pairs, each in both orders.
        assert_eq!(query(snap.clone(), q, &opts).unwrap().len(), 144);
        assert_eq!(base.column.decoded_bytes(), 0);
        let mut cursor = crate::sparql::select_cursor(
            snap.clone(),
            q,
            &opts,
            &crate::sparql::CursorOptions {
                batch_rows: 16,
                fallback: crate::sparql::FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .unwrap();
        let mut rows = 0;
        while let Some(batch) = cursor.next_batch().unwrap() {
            rows += batch.len();
        }
        assert_eq!(rows, 144);
        assert_eq!(base.column.decoded_bytes(), 0);
    }

    #[test]
    fn prepared_cache_eviction_tight_budget_and_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let polys = make_grid_items(5, 5, 8);

        // 1. LRU eviction keeps `cache.bytes() <= budget`.
        let ctx = Ctx::new(store.snapshot());
        let charge = ctx.charge(0).unwrap();
        let mut charged = 0u64;
        let single_est = Prepared::new(polys[0].geom.clone()).mem_size();
        // Leave headroom for `PreparedCache`'s accounted container capacities (`map`, `slots`,
        // `free`, `seen`) alongside 3 retained prepared entries.
        let budget = single_est * 3 + 2048;
        let mut cache = PreparedCache::new_budget(budget);
        for i in 0..10 {
            let (pa, pb) = cache.get_pair_scoped(
                &charge,
                &mut charged,
                polys[i].id,
                &polys[i].geom,
                polys[i + 1].id,
                &polys[i + 1].geom,
            );
            assert!(pa.is_some() && pb.is_some());
            assert!(cache.bytes() <= budget, "{} > {budget}", cache.bytes());
            assert!(cache.len() <= 3);
        }
        cache.clear();
        assert_eq!((cache.len(), cache.bytes()), (0, 0));
        drop(charge);

        // 2. Tight query memory budget: `PreparedCache` refuses admission without failing
        //    the join, returning exact answers and restoring live bytes to baseline.
        let mut tight = Ctx::new(store.snapshot());
        let baseline = tight.live_bytes_for_tests();
        let trees_est = PackedTree::estimate_bytes(polys.len()) * 2;
        tight.mem_limit = baseline + trees_est + 4096;
        let mut st = SearchStats::default();
        let mut got = Vec::new();
        pairs(
            &tight,
            &polys,
            &polys,
            &JoinTest::Relation(Relation::SfTouches),
            &mut st,
            &mut |chunk| {
                got.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
        assert!(!got.is_empty());
        assert_eq!(tight.live_bytes_for_tests(), baseline);

        // 3. Cooperative cancellation stops `dual_tree_pairs` cleanly.
        let cancel_ctx = Ctx::new(store.snapshot());
        cancel_ctx.cancel.store(true, Ordering::Relaxed);
        let mut st2 = SearchStats::default();
        let res = pairs(
            &cancel_ctx,
            &polys,
            &polys,
            &JoinTest::Relation(Relation::SfIntersects),
            &mut st2,
            &mut |_| Ok(()),
        );
        assert!(matches!(res, Err(Error::Cancelled)));
    }

    /// P1.2: Multi-victim eviction drops every evicted `Prepared` immediately, oversized
    /// entries (including `RegionApprox`) are never clamped to hide them, and a refused
    /// `Charge` after eviction shrinks the charge cleanly without retaining graphs.
    #[test]
    fn prepared_cache_multi_victim_eviction_oversized_and_refused_admission() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 1 << 20;

        // Build small 17-vertex polygons (immediate prepare, no RegionApprox since < 32v)
        // and a larger 65-vertex polygon (builds RegionApprox on demand when g.approx is None).
        let small: Vec<GeomRef> = (0..6)
            .map(|i| {
                let wkt = grid_cell_wkt(i as f64, 0.0, i as f64 + 0.5, 0.5, 4); // 17 vertices
                Arc::new(super::super::parse(&wkt, WKT_LITERAL).unwrap())
            })
            .collect();
        let medium = Arc::new(
            super::super::parse(&grid_cell_wkt(0.0, 0.0, 1.0, 1.0, 12), WKT_LITERAL).unwrap(),
        ); // 49 vertices -> builds RegionApprox (~4-8 KiB)
        assert!(medium.approx.is_none());
        let small_actual = Prepared::new(small[0].clone()).mem_size();
        let med_actual = Prepared::new(medium.clone()).mem_size();
        assert!(
            med_actual > small_actual * 2,
            "medium with RegionApprox ({med_actual}) should exceed 2x small ({small_actual})"
        );

        // 1. Multi-victim eviction in one insertion: budget fits 3 small (+ containers) OR 1 medium.
        let budget = med_actual.max(small_actual * 3) + 2048;
        let mut cache = PreparedCache::new_budget(budget);
        let charge = ctx.charge(0).unwrap();
        let mut charged = 0u64;
        for (i, g) in small.iter().take(3).enumerate() {
            let (pa, _) = cache.get_pair_scoped(
                &charge,
                &mut charged,
                Id(10 + i as u64),
                g,
                Id(10 + i as u64),
                g,
            );
            assert!(pa.is_some());
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.live_slot_count(), 3);
        // Inserting `medium` must evict multiple small victims and drop their `Prepared`s.
        let (pm, _) =
            cache.get_pair_scoped(&charge, &mut charged, Id(100), &medium, Id(100), &medium);
        assert!(pm.is_some());
        assert_eq!(cache.live_slot_count(), cache.len());
        assert!(
            cache.len() <= 2,
            "multi-victim eviction expected, len={}",
            cache.len()
        );
        assert!(cache.bytes() <= budget);
        assert_eq!(charged, cache.live_total_bytes());

        // 2. Oversized entry (including RegionApprox) exceeding budget is NOT clamped/cached.
        let tiny_budget = small_actual * 2;
        assert!(med_actual > tiny_budget);
        let mut tiny_cache = PreparedCache::new_budget(tiny_budget);
        let tiny_charge = ctx.charge(0).unwrap();
        let mut tiny_charged = 0u64;
        let (pm2, _) = tiny_cache.get_pair_scoped(
            &tiny_charge,
            &mut tiny_charged,
            Id(100),
            &medium,
            Id(100),
            &medium,
        );
        assert!(
            pm2.is_none(),
            "oversized entry must not be clamped into cache"
        );
        assert_eq!(tiny_cache.len(), 0);
        assert_eq!(tiny_cache.live_slot_count(), 0);
        assert_eq!(tiny_charged, 0);

        // 3. Refused `Charge` admission AFTER evicting victims leaves evicted slots dropped
        //    and shrinks the charge to remaining live bytes without poisoning `ctx`.
        let mut ref_cache = PreparedCache::new_budget(med_actual + small_actual + 4096);
        let ref_charge = ctx.charge(0).unwrap();
        let mut ref_charged = 0u64;
        for (i, g) in small.iter().take(2).enumerate() {
            let (p, _) = ref_cache.get_pair_scoped(
                &ref_charge,
                &mut ref_charged,
                Id(200 + i as u64),
                g,
                Id(200 + i as u64),
                g,
            );
            assert!(p.is_some());
        }
        assert_eq!(ref_cache.len(), 2);
        // Pin almost all remaining query memory so admitting `medium` fails AFTER eviction.
        let rem = ctx.mem_limit.saturating_sub(ctx.live_bytes_for_tests());
        let held = ctx.charge(rem.saturating_sub(64)).unwrap();
        let (p_refused, _) = ref_cache.get_pair_scoped(
            &ref_charge,
            &mut ref_charged,
            Id(300),
            &medium,
            Id(300),
            &medium,
        );
        assert!(p_refused.is_none());
        assert_eq!(
            ref_cache.live_slot_count(),
            ref_cache.len(),
            "evicted victims must be dropped even when subsequent admission is refused"
        );
        assert_eq!(ref_charged, ref_cache.live_total_bytes());
        assert!(ctx.check().is_ok());
        drop(held);

        // P1.1 (r2): `clear()` must actually drop backing allocations (zero spare capacity)
        // so released memory credit cannot outlive retained heap buffers.
        ref_cache.clear();
        assert_eq!(ref_cache.len(), 0);
        assert_eq!(ref_cache.live_total_bytes(), 0);
        assert_eq!(
            ref_cache.backing_capacity(),
            (0, 0, 0, 0),
            "PreparedCache::clear must deallocate all backing storage"
        );
    }

    /// P1.3: `try_dual_tree_index_index` polls cooperative cancellation mid-traversal on
    /// dense overlapping rows that fail `row_ok` (wrong graph/predicate), before any row
    /// qualifies as a candidate or refinement.
    #[test]
    fn dual_tree_cancels_mid_traversal_on_overlapping_non_qualifying_rows() {
        let store = Store::in_memory(StoreOptions::default());
        // Load 60 overlapping polygons in a non-matching named graph (`<urn:other>`),
        // giving 3,600 overlapping leaf pairs that all fail `row_ok` on default-graph join,
        // plus 2 qualifying rows in the default graph so the index scan is non-empty.
        let mut nq = String::new();
        for i in 0..60usize {
            let eps = i as f64 * 1e-4;
            let wkt = grid_cell_wkt(eps, eps, 1.0 + eps, 1.0 + eps, 2);
            nq.push_str(&format!(
                "<urn:other:{i}> <http://www.opengis.net/ont/geosparql#asWKT> \"{wkt}\"^^<{WKT_LITERAL}> <urn:other-graph> .\n"
            ));
        }
        for i in 0..2usize {
            let wkt = grid_cell_wkt(10.0 + i as f64, 10.0, 11.0 + i as f64, 11.0, 2);
            nq.push_str(&format!(
                "<urn:def:{i}> <http://www.opengis.net/ont/geosparql#asWKT> \"{wkt}\"^^<{WKT_LITERAL}> .\n"
            ));
        }
        store
            .load_base(&[RdfSource::from_bytes(
                nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        store.enable_geo(GeoConfig::default()).unwrap();
        store.wait_geo();

        let snap = store.snapshot();
        let pred = snap.lookup_iri(super::super::vocab::AS_WKT).unwrap();
        let ctx = Ctx::new(snap);
        let test = JoinTest::Relation(Relation::SfIntersects);
        let exact = Exact::new(&ctx, &test).unwrap();
        let scan = ScanSpec {
            perm: crate::index::Perm::Pso,
            prefix: vec![pred.0],
            cols: vec![(1, 0), (2, 1)],
            eqs: Vec::new(),
            graph: crate::sparql::plan::GraphFilter::Default,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let side_l = IndexSide {
            scan: &scan,
            pred,
            subj: None,
            graph: crate::sparql::plan::GraphFilter::Default,
            vars: vec![0, 1],
            cols: vec![0, 1],
        };
        let side_r = IndexSide {
            scan: &scan,
            pred,
            subj: None,
            graph: crate::sparql::plan::GraphFilter::Default,
            vars: vec![2, 3],
            cols: vec![0, 1],
        };
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let mut st = SearchStats::default();
        let res = try_dual_tree_index_index_inner(
            &ctx,
            &exact,
            &side_l,
            &side_r,
            &[0, 1, 2, 3],
            &mut st,
            usize::MAX,
            &|| {
                // Allow initial polls so we are strictly mid-traversal, then cancel.
                if polls.fetch_add(1, Ordering::Relaxed) >= 2 {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
        );
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "expected mid-traversal Cancelled, got {res:?}"
        );
        assert!(polls.load(Ordering::Relaxed) >= 3);
    }

    #[test]
    fn single_tree_probe_streams_dense_hits_in_bounded_batches() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let test = JoinTest::Relation(Relation::SfTouches);
        let bbox = [0.0, 0.0, 1.0, 1.0];
        let tree = PackedTree::pack(std::iter::repeat_n(round_out(bbox), 8193)).unwrap();
        let mut expected_nodes = 0;
        let expected = tree.search(&[bbox], &mut expected_nodes);
        let mut nodes = 0;
        let mut at = 0;
        let peak = crate::test_alloc::record_peak_live(|| {
            probe_batches(&ctx, &tree, &test, bbox, &mut nodes, |items| {
                assert!(items.len() <= 256);
                assert_eq!(items, &expected[at..at + items.len()]);
                at += items.len();
                Ok(())
            })
            .unwrap();
        });
        assert_eq!((at, nodes), (expected.len(), expected_nodes));
        assert_eq!(peak, 0);
        let mut stopped = 0;
        let result = probe_batches(&ctx, &tree, &test, bbox, &mut stopped, |_| {
            Err(Error::Cancelled)
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(stopped < nodes);
    }

    /// P1.4: In eager table join (`pairs`), when `ctx.mem_limit` fits one packed tree plus
    /// outputs but NOT two packed trees, it falls back cleanly to the one-tree probe path
    /// instead of refusing the query.
    #[test]
    fn eager_table_join_falls_back_to_one_tree_between_budgets() {
        let store = Store::in_memory(StoreOptions::default());
        // 512 items per side (~23 KiB per packed tree, ~47 KiB for two trees), shifted so
        // only a band of ~60 pairs touch — leaving plenty of room for outputs between the
        // one-tree and two-tree estimates.
        let left = make_grid_items(32, 16, 2); // 512 items in x=[0..16], y=[0..32]
        let mut right = make_grid_items(32, 16, 2);
        for it in &mut right {
            // Shift right by 15.0 in x so only the boundary column touches/overlaps.
            let r = (it.row / 16) as f64;
            let c = (it.row % 16) as f64 + 15.0;
            let wkt = grid_cell_wkt(c, r, c + 1.0, r + 1.0, 2);
            let g = Arc::new(super::super::parse(&wkt, WKT_LITERAL).unwrap());
            it.bbox84 = [c, r, c + 1.0, r + 1.0];
            it.geom = g;
        }
        let one_est = PackedTree::estimate_bytes(left.len());
        let two_est = one_est.saturating_mul(2);
        assert!(two_est > one_est + 16_384);

        let test = JoinTest::Relation(Relation::SfTouches);
        // Reference answer with unlimited memory (dual-tree path).
        let ctx_full = Ctx::new(store.snapshot());
        let mut st_full = SearchStats::default();
        let mut expected = Vec::new();
        pairs(&ctx_full, &left, &right, &test, &mut st_full, &mut |c| {
            expected.extend_from_slice(c);
            Ok(())
        })
        .unwrap();
        expected.sort_unstable();
        assert!(!expected.is_empty());

        // Tight budget strictly between one-tree estimate (plus worker output) and two-tree
        // estimate: dual-tree admission fails and `pairs` must fall back to one-tree cleanly.
        let mut ctx_tight = Ctx::new(store.snapshot());
        let base_live = ctx_tight.live_bytes_for_tests();
        let tight_room = one_est + (two_est - one_est) * 3 / 4;
        ctx_tight.mem_limit = base_live + tight_room;
        assert!(ctx_tight.mem_limit < base_live + two_est);
        let mut st_tight = SearchStats::default();
        let mut got = Vec::new();
        pairs(&ctx_tight, &left, &right, &test, &mut st_tight, &mut |c| {
            got.extend_from_slice(c);
            Ok(())
        })
        .expect("one-tree fallback should succeed between one-tree and two-tree budgets");
        got.sort_unstable();
        assert_eq!(got, expected);
    }

    /// P1.2 (r2): 16-copy `sfTouches` reproducer at 1,123 B and 1,124 B memory caps.
    /// `PackedTree::estimate_bytes(16) == 562`, so `two_est == 1,124`: settling `tree_charge`
    /// to retained `tree_l.bytes() + tree_r.bytes()` after packing and falling back cleanly to
    /// one-tree probe on any pre-emission traversal refusal must allow BOTH 1,123 B and 1,124 B
    /// headroom caps to succeed with exact results.
    #[test]
    fn eager_table_join_16_copy_sftouches_at_1123_and_1124_byte_caps() {
        let store = Store::in_memory(StoreOptions::default());
        let sq = Arc::new(
            super::super::parse("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))", WKT_LITERAL).unwrap(),
        );
        // Case 1: 16 identical copies of one polygon joined against itself under `sfTouches`.
        // All 256 leaf pairs overlap in the R-trees, while `sfTouches(A, A) == false` (0 outputs).
        let copies: Vec<JoinItem> = (0..16u32)
            .map(|i| JoinItem {
                row: i,
                id: Id(1),
                geom: sq.clone(),
                bbox84: [0.0, 0.0, 1.0, 1.0],
            })
            .collect();
        assert_eq!(PackedTree::estimate_bytes(16), 562);

        // Case 2: 16 disjoint squares per side with 1 touching boundary pair (`(0, 0)`).
        let mut sparse_l = Vec::with_capacity(16);
        let mut sparse_r = Vec::with_capacity(16);
        for i in 0..16u32 {
            let x = (i as f64) * 4.0;
            let wl = format!(
                "POLYGON(({x} 0, {} 0, {} 1, {x} 1, {x} 0))",
                x + 1.0,
                x + 1.0
            );
            let xr = if i == 0 { 1.0 } else { x + 2.0 };
            let wr = format!(
                "POLYGON(({xr} 0, {} 0, {} 1, {xr} 1, {xr} 0))",
                xr + 1.0,
                xr + 1.0
            );
            sparse_l.push(JoinItem {
                row: i,
                id: Id(10 + i as u64),
                geom: Arc::new(super::super::parse(&wl, WKT_LITERAL).unwrap()),
                bbox84: [x, 0.0, x + 1.0, 1.0],
            });
            sparse_r.push(JoinItem {
                row: i,
                id: Id(100 + i as u64),
                geom: Arc::new(super::super::parse(&wr, WKT_LITERAL).unwrap()),
                bbox84: [xr, 0.0, xr + 1.0, 1.0],
            });
        }

        let test = JoinTest::Relation(Relation::SfTouches);
        for (name, left, right, exp_len) in [
            ("16-copy-self", &copies, &copies, 0usize),
            ("16-sparse-touch", &sparse_l, &sparse_r, 1usize),
        ] {
            let ctx_full = Ctx::new(store.snapshot());
            let mut st_full = SearchStats::default();
            let mut expected = Vec::new();
            pairs(&ctx_full, left, right, &test, &mut st_full, &mut |c| {
                expected.extend_from_slice(c);
                Ok(())
            })
            .unwrap();
            expected.sort_unstable();
            assert_eq!(expected.len(), exp_len, "{name} expected len");

            for cap in [1123u64, 1124u64] {
                let mut ctx_tight = Ctx::new(store.snapshot());
                let base_live = ctx_tight.live_bytes_for_tests();
                ctx_tight.mem_limit = base_live + cap;
                let mut st_tight = SearchStats::default();
                let mut got = Vec::new();
                pairs(&ctx_tight, left, right, &test, &mut st_tight, &mut |c| {
                    got.extend_from_slice(c);
                    Ok(())
                })
                .unwrap_or_else(|e| panic!("{name} failed at +{cap} B cap: {e:?}"));
                got.sort_unstable();
                assert_eq!(got, expected, "{name} mismatch at +{cap} B cap");
            }
        }
    }

    /// P1.2 (r2): Worker DFS stack growth in `dual_tree_pairs` must release optional
    /// worker-local `PreparedCache` memory before refusing required DFS stack growth.
    #[test]
    fn dual_tree_worker_dfs_releases_prep_cache_under_tight_budget() {
        let store = Store::in_memory(StoreOptions::default());
        // 256 x 65-vertex county cells (multi-level tree + heavy `Prepared` graphs) so workers
        // populate `PreparedCache` and also grow their DFS stacks.
        let polys = make_grid_items(16, 16, 16);
        let test = JoinTest::Relation(Relation::SfTouches);
        let ctx_full = Ctx::new(store.snapshot());
        let mut st_full = SearchStats::default();
        let mut expected = Vec::new();
        pairs(&ctx_full, &polys, &polys, &test, &mut st_full, &mut |c| {
            expected.extend_from_slice(c);
            Ok(())
        })
        .unwrap();
        expected.sort_unstable();
        assert!(!expected.is_empty());

        // Fit both packed trees plus a small margin for BFS queue, DFS stacks, and worker chunks,
        // leaving far less room than a full `PreparedCache` across workers.
        let two_est = PackedTree::estimate_bytes(polys.len()).saturating_mul(2);
        let mut ctx_tight = Ctx::new(store.snapshot());
        let base_live = ctx_tight.live_bytes_for_tests();
        ctx_tight.mem_limit = base_live + two_est + 64 * 1024;
        let mut st_tight = SearchStats::default();
        let mut got = Vec::new();
        pairs(&ctx_tight, &polys, &polys, &test, &mut st_tight, &mut |c| {
            got.extend_from_slice(c);
            Ok(())
        })
        .expect("tight dual-tree join must release optional PreparedCache before failing");
        got.sort_unstable();
        assert_eq!(got, expected);

        // Deterministic verification that `SubtreeEvent::StackBytes` releases a populated
        // `PreparedCache` before refusing required worker DFS stack growth.
        let mut ctx_dfs = Ctx::new(store.snapshot());
        let prep_budget = Prepared::estimate_mem_size(&polys[0].geom) * 2;
        let base_dfs = ctx_dfs.live_bytes_for_tests();
        ctx_dfs.mem_limit = base_dfs + (prep_budget as u64) + 256;
        let prep_charge = ctx_dfs.charge(0).unwrap();
        let stack_charge = ctx_dfs.charge(0).unwrap();
        let mut prep_charged = 0u64;
        let mut cache = PreparedCache::new_budget(prep_budget);
        let (p0, _) = cache.get_pair_scoped(
            &prep_charge,
            &mut prep_charged,
            polys[0].id,
            &polys[0].geom,
            polys[0].id,
            &polys[0].geom,
        );
        assert!(p0.is_some());
        assert!(prep_charged > 0);
        // Pin remaining query headroom so a 1,024-byte DFS stack growth MUST evict `cache`.
        let rem = ctx_dfs
            .mem_limit
            .saturating_sub(ctx_dfs.live_bytes_for_tests());
        let held = ctx_dfs.charge(rem.saturating_sub(64)).unwrap();
        let before_releases = PREP_CACHE_RELEASES.load(Ordering::Relaxed);
        resize_charge_releasing_prep(
            &stack_charge,
            &mut cache,
            &prep_charge,
            &mut prep_charged,
            1024,
        )
        .expect("DFS stack growth must succeed after releasing optional PreparedCache");
        assert!(
            PREP_CACHE_RELEASES.load(Ordering::Relaxed) > before_releases,
            "must have exercised PreparedCache release path"
        );
        assert_eq!(prep_charged, 0);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.backing_capacity(), (0, 0, 0, 0));
        drop(held);
    }

    /// P1.2 (r3): Eager table `pairs()` must enforce one cumulative candidate budget across
    /// placed dual-tree/one-tree pairs and subsequent unplaced pairs, while allowing an
    /// abandoned pre-emission dual attempt to discard its provisional count.
    /// Exact reproducer: 16 placed + 1 unplaced per side (`sfTouches`, `max_rows = 256`) at
    /// both 1,123 bytes (one-tree fallback) and 1 MiB (dual-tree).
    #[test]
    fn eager_table_join_placed_and_unplaced_share_candidate_limit() {
        let store = Store::in_memory(StoreOptions::default());
        let geom = Arc::new(
            super::super::parse("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))", WKT_LITERAL).unwrap(),
        );
        let placed_only: Vec<JoinItem> = (0..16u32)
            .map(|row| JoinItem {
                row,
                id: Id::new(crate::id::Tag::Vocab, 1),
                bbox84: [0.0, 0.0, 1.0, 1.0],
                geom: geom.clone(),
            })
            .collect();
        let mut with_unplaced = placed_only.clone();
        with_unplaced.push(JoinItem {
            row: 16,
            id: Id::new(crate::id::Tag::Vocab, 1),
            bbox84: [f64::NAN; 4],
            geom: geom.clone(),
        });

        let test = JoinTest::Relation(Relation::SfTouches);
        for memory in [1123u64, 1 << 20] {
            // Placed-only (256 candidates <= limit 256): must succeed at both budgets.
            let mut ctx = Ctx::new(store.snapshot());
            let base = ctx.live_bytes_for_tests();
            ctx.max_rows = 256;
            ctx.mem_limit = base + memory;
            let mut st = SearchStats::default();
            let mut matches = 0usize;
            pairs(&ctx, &placed_only, &placed_only, &test, &mut st, &mut |b| {
                matches += b.len();
                Ok(())
            })
            .unwrap_or_else(|e| panic!("placed-only failed at +{memory} B: {e:?}"));
            assert_eq!(st.candidates, 256);
            assert_eq!(matches, 0);

            // Placed (256) + unplaced (1) = 257 candidates > limit 256: must reject at BOTH
            // 1,123 B (one-tree) and 1 MiB (dual-tree)!
            let mut ctx = Ctx::new(store.snapshot());
            let base = ctx.live_bytes_for_tests();
            ctx.max_rows = 256;
            ctx.mem_limit = base + memory;
            let mut st = SearchStats::default();
            let err = pairs(
                &ctx,
                &with_unplaced,
                &with_unplaced,
                &test,
                &mut st,
                &mut |_| Ok(()),
            )
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    Error::BudgetExceeded(Budget {
                        kind: BudgetKind::Rows,
                        limit: 256,
                        requested: 257,
                    })
                ),
                "expected Rows(limit=256, requested=257) at +{memory} B, got {err:?}"
            );
        }
    }

    /// P2.2 (r3): `SharedLitMemo::claim` must admit the full replacement bucket array
    /// (`old + new` coexisting during rehash) before growing a shard, then settle back to
    /// retained bytes after `insert` drops the old table.
    #[test]
    fn shared_lit_memo_admits_rehash_overlap_before_growth() {
        let store = Store::in_memory(StoreOptions::default());
        // Pick keys that all hash to shard 0 so we force deterministic shard growth.
        let mut keys = Vec::new();
        for a in 1u64..10_000 {
            if SharedLitMemo::shard_idx((a, 1)) == 0 {
                keys.push((a, 1));
                if keys.len() == 8 {
                    break;
                }
            }
        }
        assert_eq!(keys.len(), 8);

        // Find the exact retained charge right before the 4th key triggers capacity 3 -> 7
        // (4 -> 8 buckets) growth on shard 0.
        let cell_overhead = (size_of::<OnceLock<bool>>() + 24) as u64;
        let old_tb = table_bytes_for::<((u64, u64), Arc<OnceLock<bool>>)>(3) as u64;
        let new_tb = table_bytes_for::<((u64, u64), Arc<OnceLock<bool>>)>(7) as u64;
        assert!(new_tb > old_tb);

        // Case A: Headroom fits `retained_after` (`new_tb + 4 * cell_overhead`) but NOT the
        // simultaneous rehash overlap (`old_tb + new_tb + 4 * cell_overhead`) -> must return
        // `Claim::Fallback` cleanly instead of growing past credit.
        let mut ctx_short = Ctx::new(store.snapshot());
        let base_s = ctx_short.live_bytes_for_tests();
        let retained_4 = new_tb + 4 * cell_overhead;
        let overlap_4 = old_tb + new_tb + 4 * cell_overhead;
        ctx_short.mem_limit = base_s + overlap_4 - 1;
        assert!(ctx_short.mem_limit >= base_s + retained_4);
        let memo_s = SharedLitMemo::new(&ctx_short, usize::MAX).unwrap();
        let budget_s = Candidates {
            ctx: &ctx_short,
            total: AtomicU64::new(0),
        };
        let mut cache_s = PreparedCache::disabled();
        let prep_c = ctx_short.charge(0).unwrap();
        let mut prep_b = 0u64;
        for &k in &keys[..3] {
            let Claim::Evaluate(cell) = memo_s
                .claim(k, &budget_s, &mut cache_s, &prep_c, &mut prep_b)
                .unwrap()
            else {
                panic!("first 3 keys must succeed");
            };
            let _ = cell.set(false);
        }
        let fourth = memo_s
            .claim(keys[3], &budget_s, &mut cache_s, &prep_c, &mut prep_b)
            .unwrap();
        assert!(
            matches!(fourth, Claim::Fallback),
            "rehash without old+new overlap headroom must fall back cleanly"
        );

        // Case B: Headroom fits exact `overlap_4` -> 4th key succeeds AND charge settles
        // back down from `overlap_4` to `retained_4` after `map.insert` drops old buckets!
        let mut ctx_ok = Ctx::new(store.snapshot());
        let base_ok = ctx_ok.live_bytes_for_tests();
        ctx_ok.mem_limit = base_ok + overlap_4;
        let memo_ok = SharedLitMemo::new(&ctx_ok, usize::MAX).unwrap();
        let budget_ok = Candidates {
            ctx: &ctx_ok,
            total: AtomicU64::new(0),
        };
        let mut cache_ok = PreparedCache::disabled();
        let prep_c_ok = ctx_ok.charge(0).unwrap();
        let mut prep_b_ok = 0u64;
        for &k in &keys[..4] {
            let Claim::Evaluate(cell) = memo_ok
                .claim(k, &budget_ok, &mut cache_ok, &prep_c_ok, &mut prep_b_ok)
                .unwrap()
            else {
                panic!("key {k:?} must succeed when overlap headroom fits");
            };
            let _ = cell.set(false);
        }
        let settled = memo_ok.charge.lock().1;
        assert_eq!(
            settled, retained_4,
            "charge must settle from overlap peak ({overlap_4}) back to retained ({retained_4})"
        );
    }

    /// P2.1 (r2): 129 distinct non-intersecting overlapping-bbox lexical forms per side × 2
    /// subjects each = 16,641 distinct literal pairs (66,564 row pairs) under `max_rows = 16,641`.
    /// Both eager and streaming `IndexIndexDualTree` paths must succeed with 0 rows (never
    /// capping memoization at 16,384 and overcounting to 16,642) and still refuse at 16,640.
    #[test]
    fn index_index_dual_tree_129x129_literal_pairs_no_overcount() {
        use crate::sparql::{CursorOptions, FallbackPolicy, select_cursor};

        let mut ttl = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..129usize {
            // Side A: thin L-shapes hugging x=0 and y=0 with slightly distinct outer tips so
            // each lexical form is distinct while its bbox covers [0..10+eps, 0..10+eps].
            let eps = i as f64 * 1e-4;
            let pa = format!(
                "POLYGON((0 0, {:.4} 0, {:.4} 0.5, 0.5 0.5, 0.5 {:.4}, 0 {:.4}, 0 0))",
                10.0 + eps,
                10.0 + eps,
                10.0 + eps,
                10.0 + eps
            );
            // Side B: squares strictly inside [2..9+eps, 2..9+eps], disjoint from every L-shape
            // on side A yet intersecting every side-A bbox.
            let pb = format!(
                "POLYGON((2 2, {:.4} 2, {:.4} {:.4}, 2 {:.4}, 2 2))",
                9.0 + eps,
                9.0 + eps,
                9.0 + eps,
                9.0 + eps
            );
            for s in 0..2usize {
                ttl.push_str(&format!(
                    "ex:a{i}_{s} ex:gA \"{pa}\"^^geo:wktLiteral .\n\
                     ex:b{i}_{s} ex:gB \"{pb}\"^^geo:wktLiteral .\n"
                ));
            }
        }
        let ds = Store::in_memory(StoreOptions::default());
        ds.load(&[RdfSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let cfg = GeoConfig {
            predicates: vec![
                "http://example.org/gA".into(),
                "http://example.org/gB".into(),
            ],
            ..GeoConfig::default()
        };
        ds.enable_geo(cfg).unwrap();
        ds.wait_geo();

        let q = "PREFIX ex: <http://example.org/>\n\
                 PREFIX geof: <http://www.opengis.net/def/function/geosparql/>\n\
                 SELECT ?a ?b WHERE {\n\
                   ?a ex:gA ?wa .\n\
                   ?b ex:gB ?wb .\n\
                   FILTER(geof:sfIntersects(?wa, ?wb))\n\
                 }";

        let run_both = |max_rows: usize| {
            let opts = QueryOptions {
                max_rows: Some(max_rows),
                no_cache: true,
                ..QueryOptions::default()
            };
            let eager = query(ds.snapshot(), q, &opts).map(|r| r.test_application_rows());
            let cursor = select_cursor(
                ds.snapshot(),
                q,
                &opts,
                &CursorOptions {
                    batch_rows: 32,
                    fallback: FallbackPolicy::RejectMaterialization,
                    ..Default::default()
                },
            )
            .and_then(|mut cur| {
                let mut rows = Vec::new();
                while let Some(batch) = cur.next_batch()? {
                    for i in 0..batch.len() {
                        rows.push(batch.row(i).unwrap().values().to_vec());
                    }
                }
                Ok(rows)
            });
            (eager, cursor)
        };

        // Exactly 129 * 129 = 16,641 distinct literal pairs: must succeed with 0 rows.
        let (eager_ok, cursor_ok) = run_both(16_641);
        assert_eq!(
            eager_ok
                .expect("eager 129x129 must not overcount past 16,641")
                .len(),
            0
        );
        assert_eq!(
            cursor_ok
                .expect("cursor 129x129 must not overcount past 16,641")
                .len(),
            0
        );

        // One below distinct literal-pair count: both must still enforce the row budget.
        let (eager_err, cursor_err) = run_both(16_640);
        assert!(matches!(
            eager_err,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows
        ));
        assert!(matches!(
            cursor_err,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows
        ));
    }

    /// P2.1 (r2):
    /// 1) Forced memo-cap saturation in `try_dual_tree_index_index_inner` returns `Ok(None)`
    ///    so `spatial_join` falls back cleanly to the grouped-by-literal probe path without
    ///    overcounting candidates.
    /// 2) Concurrent same-key misses across multiple Rayon chunks count the shared literal pair
    ///    `(A, B)` exactly once (`st.candidates == 1`) under `max_rows = 1`.
    #[test]
    fn index_index_dual_tree_memo_saturation_fallback_and_concurrent_same_key_dedup() {
        // Part 1: Concurrent same-key miss dedup — 64 subjects share poly A and 64 share poly B
        // (4,096 overlapping row pairs across multiple Rayon chunks, 1 distinct literal pair).
        let poly_a = "POLYGON((0 0, 10 0, 10 1, 1 1, 1 10, 0 10, 0 0))";
        let poly_b = "POLYGON((2 2, 10 2, 10 10, 2 10, 2 2))";
        let mut ttl_same = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..64usize {
            ttl_same.push_str(&format!(
                "ex:a{i} ex:gA \"{poly_a}\"^^geo:wktLiteral .\n\
                 ex:b{i} ex:gB \"{poly_b}\"^^geo:wktLiteral .\n"
            ));
        }
        let ds_same = Store::in_memory(StoreOptions::default());
        ds_same
            .load_base(&[RdfSource::from_bytes(
                ttl_same.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cfg = GeoConfig {
            predicates: vec![
                "http://example.org/gA".into(),
                "http://example.org/gB".into(),
            ],
            ..GeoConfig::default()
        };
        ds_same.enable_geo(cfg.clone()).unwrap();
        ds_same.wait_geo();

        let snap = ds_same.snapshot();
        let pa = snap.lookup_iri("http://example.org/gA").unwrap();
        let pb = snap.lookup_iri("http://example.org/gB").unwrap();
        let make_scan = |pred: Id| ScanSpec {
            perm: crate::index::Perm::Pso,
            prefix: vec![pred.0],
            cols: vec![(1, 0), (2, 1)],
            eqs: Vec::new(),
            graph: crate::sparql::plan::GraphFilter::Default,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let scan_a = make_scan(pa);
        let scan_b = make_scan(pb);
        let side_l = IndexSide {
            scan: &scan_a,
            pred: pa,
            subj: None,
            graph: crate::sparql::plan::GraphFilter::Default,
            vars: vec![0, 1],
            cols: vec![0, 1],
        };
        let side_r = IndexSide {
            scan: &scan_b,
            pred: pb,
            subj: None,
            graph: crate::sparql::plan::GraphFilter::Default,
            vars: vec![2, 3],
            cols: vec![0, 1],
        };
        let test = JoinTest::Relation(Relation::SfIntersects);
        for iter in 0..10usize {
            let mut ctx = Ctx::new(snap.clone());
            ctx.max_rows = 1;
            let exact = Exact::new(&ctx, &test).unwrap();
            let mut st = SearchStats::default();
            let res =
                try_dual_tree_index_index(&ctx, &exact, &side_l, &side_r, &[0, 1, 2, 3], &mut st)
                    .unwrap_or_else(|e| {
                        panic!("iter {iter}: concurrent same-key miss overcounted: {e:?}")
                    });
            let (tbl, npairs) = res.expect("must stay on dual-tree path");
            assert_eq!(npairs, 0);
            assert!(tbl.is_empty());
            assert_eq!(
                st.candidates, 1,
                "iter {iter}: concurrent workers must charge shared literal pair exactly once"
            );
        }

        // Part 2: Forced memo-cap saturation returns `Ok(None)` so caller falls back cleanly.
        let mut ttl_sat = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..6usize {
            let eps = i as f64 * 1e-3;
            let wa = format!(
                "POLYGON((0 0, {:.4} 0, {:.4} 0.5, 0.5 0.5, 0.5 {:.4}, 0 {:.4}, 0 0))",
                10.0 + eps,
                10.0 + eps,
                10.0 + eps,
                10.0 + eps
            );
            let wb = format!(
                "POLYGON((2 2, {:.4} 2, {:.4} {:.4}, 2 {:.4}, 2 2))",
                9.0 + eps,
                9.0 + eps,
                9.0 + eps,
                9.0 + eps
            );
            ttl_sat.push_str(&format!(
                "ex:a{i}_0 ex:gA \"{wa}\"^^geo:wktLiteral .\n\
                 ex:a{i}_1 ex:gA \"{wa}\"^^geo:wktLiteral .\n\
                 ex:b{i}_0 ex:gB \"{wb}\"^^geo:wktLiteral .\n\
                 ex:b{i}_1 ex:gB \"{wb}\"^^geo:wktLiteral .\n"
            ));
        }
        let ds_sat = Store::in_memory(StoreOptions::default());
        ds_sat
            .load_base(&[RdfSource::from_bytes(
                ttl_sat.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        ds_sat.enable_geo(cfg).unwrap();
        ds_sat.wait_geo();
        let snap_sat = ds_sat.snapshot();
        let pa_s = snap_sat.lookup_iri("http://example.org/gA").unwrap();
        let pb_s = snap_sat.lookup_iri("http://example.org/gB").unwrap();
        let scan_as = make_scan(pa_s);
        let scan_bs = make_scan(pb_s);
        let side_ls = IndexSide {
            scan: &scan_as,
            pred: pa_s,
            subj: None,
            graph: crate::sparql::plan::GraphFilter::Default,
            vars: vec![0, 1],
            cols: vec![0, 1],
        };
        let side_rs = IndexSide {
            scan: &scan_bs,
            pred: pb_s,
            subj: None,
            graph: crate::sparql::plan::GraphFilter::Default,
            vars: vec![2, 3],
            cols: vec![0, 1],
        };
        let mut ctx_sat = Ctx::new(snap_sat);
        ctx_sat.max_rows = 36;
        let exact_sat = Exact::new(&ctx_sat, &test).unwrap();
        let mut st_sat = SearchStats::default();
        let res_sat = try_dual_tree_index_index_inner(
            &ctx_sat,
            &exact_sat,
            &side_ls,
            &side_rs,
            &[0, 1, 2, 3],
            &mut st_sat,
            8, // cap below 36 distinct literal pairs -> triggers clean fallback
            &|| ctx_sat.check(),
        )
        .expect("forced memo cap must not return BudgetExceeded(Rows)");
        assert!(
            res_sat.is_none(),
            "forced memo cap saturation must return Ok(None) to fall back to probe path"
        );
    }

    /// P2.1: Direct index self-join must not charge literal-pair memo hits for repeated
    /// serializations as distinct refinement candidates (matching the probe path), while
    /// preserving bag multiplicity and enforcing `max_rows` on output rows separately.
    #[test]
    fn index_index_dual_tree_repeated_serializations_candidate_and_output_budgets() {
        use crate::sparql::{CursorOptions, FallbackPolicy, select_cursor};

        let run_both = |store: &Store, sparql: &str, max_rows: Option<usize>| {
            let opts = QueryOptions {
                max_rows,
                no_cache: true,
                ..QueryOptions::default()
            };
            let eager = query(store.snapshot(), sparql, &opts).map(|r| r.test_application_rows());
            let cursor = select_cursor(
                store.snapshot(),
                sparql,
                &opts,
                &CursorOptions {
                    batch_rows: 32,
                    fallback: FallbackPolicy::RejectMaterialization,
                    ..Default::default()
                },
            )
            .and_then(|mut cur| {
                let mut rows = Vec::new();
                while let Some(batch) = cur.next_batch()? {
                    for i in 0..batch.len() {
                        rows.push(batch.row(i).unwrap().values().to_vec());
                    }
                }
                Ok(rows)
            });
            (eager, cursor)
        };

        // Case A: Zero matches with repeated serializations.
        // Two L-shaped polygons whose bounding boxes overlap completely, but interiors and
        // boundaries are disjoint (`sfIntersects` == false). 40 subjects share poly A and
        // 40 share poly B -> 1,600 overlapping row pairs for just 1 distinct (A, B) literal pair.
        let poly_a = "POLYGON((0 0, 10 0, 10 1, 1 1, 1 10, 0 10, 0 0))";
        let poly_b = "POLYGON((2 2, 10 2, 10 10, 2 10, 2 2))";
        let mut ttl_zero = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..40usize {
            ttl_zero.push_str(&format!(
                "ex:a{i} ex:gA \"{poly_a}\"^^geo:wktLiteral .\n\
                 ex:b{i} ex:gB \"{poly_b}\"^^geo:wktLiteral .\n"
            ));
        }
        let ds_zero = Store::in_memory(StoreOptions::default());
        ds_zero
            .load_base(&[RdfSource::from_bytes(
                ttl_zero.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cfg = GeoConfig {
            predicates: vec![
                "http://example.org/gA".into(),
                "http://example.org/gB".into(),
            ],
            ..GeoConfig::default()
        };
        ds_zero.enable_geo(cfg.clone()).unwrap();
        ds_zero.wait_geo();

        let q = "PREFIX ex: <http://example.org/>\n\
                 PREFIX geof: <http://www.opengis.net/def/function/geosparql/>\n\
                 SELECT ?a ?b WHERE {\n\
                   ?a ex:gA ?wa .\n\
                   ?b ex:gB ?wb .\n\
                   FILTER(geof:sfIntersects(?wa, ?wb))\n\
                 }";
        // `max_rows = 20` is far below 1,600 row pairs, but well above the 1 distinct literal pair.
        let (eager, cursor) = run_both(&ds_zero, q, Some(20));
        assert_eq!(eager.expect("eager zero-match should succeed").len(), 0);
        assert_eq!(cursor.expect("cursor zero-match should succeed").len(), 0);

        // Case B: Positive matches with repeated serializations.
        // 10 subjects share poly C and 10 share poly D (intersecting) -> 100 matching rows
        // for 1 distinct literal pair.
        let poly_c = "POLYGON((0 0, 5 0, 5 5, 0 5, 0 0))";
        let poly_d = "POLYGON((3 3, 8 3, 8 8, 3 8, 3 3))";
        let mut ttl_pos = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..10usize {
            ttl_pos.push_str(&format!(
                "ex:c{i} ex:gA \"{poly_c}\"^^geo:wktLiteral .\n\
                 ex:d{i} ex:gB \"{poly_d}\"^^geo:wktLiteral .\n"
            ));
        }
        let ds_pos = Store::in_memory(StoreOptions::default());
        ds_pos
            .load_base(&[RdfSource::from_bytes(
                ttl_pos.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        ds_pos.enable_geo(cfg).unwrap();
        ds_pos.wait_geo();

        // Full bag multiplicity preserved when within `max_rows`.
        let (eager_ok, cursor_ok) = run_both(&ds_pos, q, Some(200));
        assert_eq!(eager_ok.expect("eager 100 rows").len(), 100);
        assert_eq!(cursor_ok.expect("cursor 100 rows").len(), 100);

        // Output-row budget enforced separately when `max_rows < 100` (even though distinct
        // literal-pair candidates == 1).
        let (eager_err, cursor_err) = run_both(&ds_pos, q, Some(50));
        assert!(
            matches!(eager_err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "eager must enforce output row limit: {eager_err:?}"
        );
        assert!(
            matches!(cursor_err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "cursor must enforce output row limit: {cursor_err:?}"
        );
    }

    /// Local microbenchmark measuring:
    /// 1) Precomputed `column.spkg` v3 `geof:metricArea` vs live unindexed Karney geodesic area
    /// 2) Dual-Tree R-Tree Join + `PreparedCache` vs naive unprepared nested probes on
    ///    county-shaped multi-vertex polygons (`sfTouches` self-join).
    #[test]
    #[ignore = "local microbenchmark; run with -- --ignored --nocapture"]
    fn local_microbench_metrics_and_spatial_join() {
        use std::time::Instant;

        // 1. Precomputed `column.spkg` v3 metrics vs live Karney `geof:metricArea`.
        let n_polys = 1_000usize;
        let mut ttl = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..n_polys {
            let r = (i / 40) as f64 * 0.5;
            let c = (i % 40) as f64 * 0.5;
            let wkt = grid_cell_wkt(c, r, c + 0.4, r + 0.4, 16); // 65 vertices each
            ttl.push_str(&format!("ex:p{i} geo:asWKT \"{wkt}\"^^geo:wktLiteral .\n"));
        }
        let plain = Store::in_memory(StoreOptions::default());
        plain
            .load(&[RdfSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
            ds.load(&[RdfSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
            ds.enable_geo(GeoConfig::default()).unwrap();
            ds.wait_geo();
        }
        let indexed = Store::open(dir.path(), StoreOptions::default()).unwrap();
        indexed.wait_geo();

        let q_area = "PREFIX geo: <http://www.opengis.net/ont/geosparql#>\n\
                      PREFIX geof: <http://www.opengis.net/def/function/geosparql/>\n\
                      SELECT (SUM(geof:metricArea(?w)) AS ?total) WHERE { ?g geo:asWKT ?w }";
        let t0 = Instant::now();
        let r_plain = query(plain.snapshot(), q_area, &QueryOptions::default())
            .unwrap()
            .test_application_rows();
        let dt_plain = t0.elapsed();

        let t1 = Instant::now();
        let r_idx = query(indexed.snapshot(), q_area, &QueryOptions::default())
            .unwrap()
            .test_application_rows();
        let dt_idx = t1.elapsed();

        let a_plain: f64 = match &r_plain[0][0] {
            Some(Term::Literal(l)) => l.value().parse().unwrap(),
            other => panic!("{other:?}"),
        };
        let a_idx: f64 = match &r_idx[0][0] {
            Some(Term::Literal(l)) => l.value().parse().unwrap(),
            other => panic!("{other:?}"),
        };
        assert!((a_plain - a_idx).abs() / a_plain < 1e-9);
        let metric_speedup = dt_plain.as_secs_f64() / dt_idx.as_secs_f64().max(1e-9);
        eprintln!(
            "[bench] metricArea ({n_polys} x 65v polys): unindexed={:.2}ms indexed_v3={:.2}ms speedup={:.1}x",
            dt_plain.as_secs_f64() * 1e3,
            dt_idx.as_secs_f64() * 1e3,
            metric_speedup
        );

        // 2. Dual-Tree R-Tree Join + PreparedCache vs naive unprepared single-tree probe.
        let polys = make_grid_items(16, 16, 16); // 256 x 65-vertex county cells
        let ctx = Ctx::new(plain.snapshot());
        let test = JoinTest::Relation(Relation::SfTouches);

        // Baseline: single packed tree + unprepared `relate::relation` (what `PREPARE_ABOVE=8`
        // did on planar county graphs where degree <= 8).
        let tree_naive = PackedTree::pack(polys.iter().map(|it| round_out(it.bbox84))).unwrap();
        let t2 = Instant::now();
        let mut naive_pairs = Vec::new();
        let mut naive_nodes = 0u64;
        for a in &polys {
            let found = tree_naive.search(&[a.bbox84], &mut naive_nodes);
            for c in found {
                let b = &polys[c as usize];
                if relate::relation(&a.geom, &b.geom, Relation::SfTouches).unwrap_or(false) {
                    naive_pairs.push((a.row, b.row));
                }
            }
        }
        let dt_naive = t2.elapsed();
        naive_pairs.sort_unstable();

        // Optimized: Dual-Tree R-Tree Join + worker-local bounded PreparedCache.
        let t3 = Instant::now();
        let mut st = SearchStats::default();
        let mut fast_pairs = Vec::new();
        pairs(&ctx, &polys, &polys, &test, &mut st, &mut |chunk| {
            fast_pairs.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        let dt_fast = t3.elapsed();
        fast_pairs.sort_unstable();

        assert_eq!(fast_pairs, naive_pairs);
        let join_speedup = dt_naive.as_secs_f64() / dt_fast.as_secs_f64().max(1e-9);
        eprintln!(
            "[bench] sfTouches self-join (256 x 65v counties, {} pairs): naive={:.2}ms (nodes={}) dual_tree+prep={:.2}ms (nodes={}) speedup={:.1}x",
            fast_pairs.len(),
            dt_naive.as_secs_f64() * 1e3,
            naive_nodes,
            dt_fast.as_secs_f64() * 1e3,
            st.nodes,
            join_speedup
        );
    }
}
