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
use super::column::round_out;
use super::config::DistanceModel;
use super::exec::{Counters, config, radius_windows, state, transpose};
use super::geom::Geom;
use super::ops::distance;
use super::ops::relate::{self, Prepared};
use super::search::{self, Hit, SearchStats};
use super::tree::PackedTree;
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::id::Id;
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::geojoin::{JoinSide, JoinTest, SpatialJoinSpec};
use crate::sparql::geopf::ScanShape;
use crate::sparql::plan::{PathEnd, ScanSpec};
use crate::sparql::table::{Table, VarId};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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
/// Minimum vertices for a geometry to benefit from `Prepared` caching (points and 2-vertex
/// segments have trivial topology graphs).
const PREPARE_MIN_VERTICES: u32 = 4;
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
    prep: Prepared,
    bytes: usize,
    prev: usize,
    next: usize,
}

/// Bounded LRU cache of [`Prepared`] geometries for spatial joins (single-owner per Rayon
/// worker or per pull of a resumable cursor).
///
/// Memory admission is optional: if a new prepared structure cannot fit within the
/// query's remaining memory budget, caching is skipped and the caller falls back cleanly
/// to unprepared evaluation without failing the query.
pub(crate) struct PreparedCache {
    map: FxHashMap<PrepKey, usize>,
    slots: Vec<PrepSlot>,
    free: Vec<usize>,
    head: usize,
    tail: usize,
    bytes: usize,
    budget: usize,
    /// Sightings of small geometries (`4..16` vertices) so single-hit tiny polygons are
    /// not prepared needlessly.
    seen: FxHashMap<PrepKey, u8>,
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
        Self {
            map: FxHashMap::default(),
            slots: Vec::new(),
            free: Vec::new(),
            head: PREP_NIL,
            tail: PREP_NIL,
            bytes: 0,
            budget,
            seen: FxHashMap::default(),
        }
    }

    /// A cache for one worker (or one cursor pull), sharing at most an eighth of the
    /// query's memory budget across workers.
    pub(crate) fn for_worker(ctx: &Ctx, workers: usize) -> Self {
        let workers = workers.max(1);
        let limit_cap = (ctx.mem_limit / 8).min(PREPARED_CACHE_BYTES as u64) as usize;
        let budget = if limit_cap == 0 {
            0
        } else {
            (limit_cap / workers).max(64 * 1024).min(limit_cap)
        };
        Self::new_budget(budget)
    }

    /// Drop all cached prepared geometries.
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.slots.clear();
        self.free.clear();
        self.seen.clear();
        self.head = PREP_NIL;
        self.tail = PREP_NIL;
        self.bytes = 0;
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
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

    fn should_prepare(&mut self, key: PrepKey, geom: &GeomRef) -> bool {
        if self.budget == 0 || geom.empty || geom.vertices < PREPARE_MIN_VERTICES {
            return false;
        }
        if self.map.contains_key(&key) {
            return true;
        }
        if geom.vertices >= PREPARE_IMMEDIATE_VERTICES {
            return true;
        }
        // Keep `seen` bounded so tiny unique polygons do not grow it unboundedly.
        if self.seen.len() >= 16_384 && !self.seen.contains_key(&key) {
            self.seen.clear();
        }
        let count = self.seen.entry(key).or_insert(0);
        *count = count.saturating_add(1);
        *count >= PREPARE_ABOVE as u8
    }

    /// Evict least-recently-used entries (never evicting `pin`) until `self.bytes + need <= self.budget`.
    fn evict_for(&mut self, need: usize, pin: Option<usize>) -> bool {
        while self.bytes.saturating_add(need) > self.budget {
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
            self.bytes = self.bytes.saturating_sub(self.slots[victim].bytes);
            // Replace with an empty placeholder so the old `PreparedGeometry` drops now.
            self.slots[victim].bytes = 0;
            self.free.push(victim);
        }
        true
    }

    fn ensure(
        &mut self,
        key: PrepKey,
        geom: &GeomRef,
        pin: Option<usize>,
        admit: &mut dyn FnMut(u64) -> bool,
    ) -> Option<usize> {
        if let Some(&i) = self.map.get(&key) {
            self.touch(i);
            return Some(i);
        }
        if !self.should_prepare(key, geom) {
            return None;
        }
        let est = geom.mem_size().saturating_mul(4).saturating_add(512);
        if est > self.budget {
            return None;
        }
        if !self.evict_for(est, pin) {
            return None;
        }
        let target_bytes = self.bytes.saturating_add(est) as u64;
        if !admit(target_bytes) {
            return None;
        }
        let prep = Prepared::new(geom.clone());
        let actual = prep.mem_size().min(self.budget);
        let slot = PrepSlot {
            key,
            prep,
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
        Some(i)
    }

    /// Fetch or prepare both geometries for a candidate pair, admitting growth against
    /// a scoped [`Charge`].
    pub(crate) fn get_pair_scoped(
        &mut self,
        charge: &Charge<'_>,
        charged: &mut u64,
        id_a: Id,
        geom_a: &GeomRef,
        id_b: Id,
        geom_b: &GeomRef,
    ) -> (Option<&Prepared>, Option<&Prepared>) {
        if self.budget == 0 {
            return (None, None);
        }
        let ka = PrepKey::of(id_a, geom_a);
        let kb = PrepKey::of(id_b, geom_b);
        let mut admit = |target: u64| {
            if target <= *charged {
                return true;
            }
            if charge.add(target - *charged).is_ok() {
                *charged = target;
                true
            } else {
                false
            }
        };
        let ia = self.ensure(ka, geom_a, None, &mut admit);
        let ib = if ka == kb {
            ia
        } else {
            self.ensure(kb, geom_b, ia, &mut admit)
        };
        (
            ia.map(|i| &self.slots[i].prep),
            ib.map(|i| &self.slots[i].prep),
        )
    }
}

/// The exact test of a pair, `test(a, b)` with `a` from the left input, as the `geof:`
/// function computes it: over the operation limit, or on an error, it fails, as the
/// function's error fails a FILTER.
struct Exact<'a> {
    test: &'a JoinTest,
    /// the `relate` pattern of the converse, for a prepared right geometry
    transposed: Option<String>,
    model: DistanceModel,
    op_vertices: u64,
}

/// Whether `a` and `b` have the same internal coordinates: the same CRS, or both
/// longitude/latitude (a transform changes nothing).
fn same_frame(a: &Geom, b: &Geom) -> bool {
    a.crs == b.crs
        || matches!((a.crs.known(), b.crs.known()),
            (Some(x), Some(y)) if x.is_wgs84() && y.is_wgs84())
}

impl<'a> Exact<'a> {
    fn new(ctx: &Ctx, test: &'a JoinTest) -> Exact<'a> {
        Exact {
            test,
            transposed: match test {
                JoinTest::Relate(p) => Some(transpose(p)),
                _ => None,
            },
            model: config(ctx).distance,
            op_vertices: ctx.geo.op_vertices(),
        }
    }

    fn sized(&self, a: &Geom, b: &Geom) -> bool {
        u64::from(a.vertices) + u64::from(b.vertices) <= self.op_vertices
    }

    /// Returns `(holds, skipped_exact)`.
    fn holds(&self, a: &Geom, b: &Geom) -> (bool, bool) {
        if !self.sized(a, b) {
            return (false, true);
        }
        match self.test {
            JoinTest::Relation(r) => relate::relation_tracked(a, b, *r).unwrap_or((false, false)),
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
        match self.test {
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
        match (self.test, &self.transposed) {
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
        match self.test {
            JoinTest::Relation(r) => a.relation_prepared_tracked(b, *r).unwrap_or((false, false)),
            JoinTest::Relate(p) => a.relate_prepared_tracked(b, p).unwrap_or((false, false)),
            JoinTest::Within { .. } => self.holds(a.geom(), b.geom()),
        }
    }

    /// Evaluate `(a, b)` using the worker's bounded [`PreparedCache`] for both sides.
    fn holds_cached(
        &self,
        cache: &mut PreparedCache,
        charge: &Charge<'_>,
        charged: &mut u64,
        (id_a, a): (Id, &GeomRef),
        (id_b, b): (Id, &GeomRef),
    ) -> (bool, bool) {
        if !self.sized(a, b) {
            return (false, true);
        }
        if !self.prepares() {
            return self.holds(a, b);
        }
        match cache.get_pair_scoped(charge, charged, id_a, a, id_b, b) {
            (Some(pa), Some(pb)) => self.holds_both(pa, pb),
            (Some(pa), None) => self.holds_left(pa, b),
            (None, Some(pb)) => self.holds_right(a, pb),
            (None, None) => self.holds(a, b),
        }
    }

    /// Whether preparing an outer geometry helps its tests.
    fn prepares(&self) -> bool {
        !matches!(self.test, JoinTest::Within { .. })
    }
}

/// The windows holding every geometry that can pass `test` with one whose box is `b`.
fn windows(test: &JoinTest, b: [f64; 4]) -> Vec<[f64; 4]> {
    match test {
        JoinTest::Within { metres, .. } => radius_windows(b, *metres),
        _ => vec![b],
    }
}

fn placed(b: &[f64; 4]) -> bool {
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

/// Synchronous dual-tree R-tree join over two placed item subsets (`lb` of `left`, `rb`
/// of `right`), expanding top levels and refining subtree pairs in parallel with per-worker
/// bounded [`PreparedCache`]s.
#[allow(clippy::too_many_arguments)]
fn dual_tree_pairs(
    ctx: &Ctx,
    exact: &Exact<'_>,
    budget: &Candidates<'_>,
    left: &[JoinItem],
    right: &[JoinItem],
    lb: &[usize],
    rb: &[usize],
    st: &mut SearchStats,
    sink: &mut dyn FnMut(&[Pair]) -> Result<()>,
) -> Result<()> {
    ctx.check()?;
    let tree_est = PackedTree::estimate_bytes(lb.len())
        .saturating_add(PackedTree::estimate_bytes(rb.len()));
    let _tree_charge = ctx.charge(tree_est)?;
    let (Some(tree_l), Some(tree_r)) = (
        PackedTree::pack(lb.iter().map(|&i| round_out(left[i].bbox84))),
        PackedTree::pack(rb.iter().map(|&i| round_out(right[i].bbox84))),
    ) else {
        return Ok(());
    };
    let workers = rayon::current_num_threads().max(1);
    let min_tasks = (workers * 8).clamp(8, 256);
    let mut top_pairs: Vec<(u32, u32)> = Vec::new();
    let tasks = tree_l.dual_tree_expand(&tree_r, min_tasks, &mut st.nodes, &mut |ia, ib| {
        top_pairs.push((ia, ib));
        Ok::<(), Error>(())
    })?;

    if !top_pairs.is_empty() {
        let prep_charge = ctx.charge(0)?;
        let mut prep_charged = 0u64;
        let mut cache = PreparedCache::for_worker(ctx, 1);
        let mut out = Vec::new();
        for &(ia, ib) in &top_pairs {
            st.candidates += 1;
            budget.add(1)?;
            st.refined += 1;
            if st.refined.is_multiple_of(CHECK_TESTS) {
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
            st.approx_skipped += u64::from(skipped);
            if ok {
                st.matched += 1;
                out.push((a.row, b.row));
            }
        }
        drop(cache);
        drop(prep_charge);
        if !out.is_empty() {
            sink(&out)?;
        }
    }

    if !tasks.is_empty() {
        let chunk_size = (tasks.len() / (workers * 2)).clamp(1, 16);
        let parts: Vec<(Vec<Pair>, SearchStats)> = tasks
            .par_chunks(chunk_size)
            .map(|chunk| {
                ctx.check()?;
                let mut wst = SearchStats::default();
                let mut out = Vec::new();
                let prep_charge = ctx.charge(0)?;
                let mut prep_charged = 0u64;
                let mut cache = PreparedCache::for_worker(ctx, workers);
                for &(na, nb) in chunk {
                    tree_l.dual_tree_subtree(&tree_r, na, nb, &mut wst.nodes, &mut |ia, ib| {
                        wst.candidates += 1;
                        budget.add(1)?;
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
                            out.push((a.row, b.row));
                        }
                        Ok::<(), Error>(())
                    })?;
                }
                wst.matched = out.len() as u64;
                drop(cache);
                drop(prep_charge);
                Ok((out, wst))
            })
            .collect::<Result<_>>()?;
        for (out, s) in parts {
            add_stats(st, &s);
            if !out.is_empty() {
                sink(&out)?;
            }
        }
    }
    Ok(())
}

/// The pairs `(left.row, right.row)` whose geometries pass `test` (left first), in
/// chunks; `ctx`'s budgets bound the candidates.
///
/// When both inputs have enough placed geometries for a topological relation, both are
/// packed into Hilbert R-trees and joined via synchronous dual-tree traversal with
/// per-worker bounded [`PreparedCache`]s. Otherwise the larger input is packed and probed
/// by the smaller one. Geometries without a place on the globe (a NaN box) are tested
/// against those of the other input in the same CRS.
pub fn pairs(
    ctx: &Ctx,
    left: &[JoinItem],
    right: &[JoinItem],
    test: &JoinTest,
    st: &mut SearchStats,
    sink: &mut dyn FnMut(&[Pair]) -> Result<()>,
) -> Result<()> {
    let exact = Exact::new(ctx, test);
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
    if lb.len() >= DUAL_TREE_MIN
        && rb.len() >= DUAL_TREE_MIN
        && !matches!(test, JoinTest::Within { .. })
    {
        dual_tree_pairs(ctx, &exact, &budget, left, right, &lb, &rb, st, sink)?;
    } else {
        let left_outer = lb.len() <= rb.len();
        let (outer, inner, ob, ib) = if left_outer {
            (left, right, lb, rb)
        } else {
            (right, left, rb, lb)
        };
        let _tree_charge = ctx.charge(PackedTree::estimate_bytes(ib.len()))?;
        if let Some(tree) = PackedTree::pack(ib.iter().map(|&i| round_out(inner[i].bbox84))) {
            let workers = rayon::current_num_threads().max(1);
            let size = (ob.len() / (workers * 4)).clamp(1, 256);
            for wave in ob.chunks(WAVE) {
                let parts: Vec<(Vec<Pair>, SearchStats)> = wave
                    .par_chunks(size)
                    .map(|chunk| {
                        let mut st = SearchStats::default();
                        let mut out = Vec::new();
                        let prep_charge = ctx.charge(0)?;
                        let mut prep_charged = 0u64;
                        let mut cache = PreparedCache::for_worker(ctx, workers);
                        for &o in chunk {
                            let it = &outer[o];
                            let found = tree.search(&windows(test, it.bbox84), &mut st.nodes);
                            if found.is_empty() {
                                continue;
                            }
                            st.candidates += found.len() as u64;
                            budget.add(found.len() as u64)?;
                            let outer_prep = (exact.prepares()
                                && found.len() >= PREPARE_ABOVE
                                && it.geom.vertices >= PREPARE_MIN_VERTICES)
                                .then(|| Prepared::new(it.geom.clone()));
                            for c in found {
                                let other = &inner[ib[c as usize]];
                                st.refined += 1;
                                if st.refined.is_multiple_of(CHECK_TESTS) {
                                    ctx.check()?;
                                }
                                let (ok, skipped) = match (&outer_prep, left_outer) {
                                    (Some(p), true) => exact.holds_left(p, &other.geom),
                                    (Some(p), false) => exact.holds_right(&other.geom, p),
                                    (None, true) => exact.holds_cached(
                                        &mut cache,
                                        &prep_charge,
                                        &mut prep_charged,
                                        (it.id, &it.geom),
                                        (other.id, &other.geom),
                                    ),
                                    (None, false) => exact.holds_cached(
                                        &mut cache,
                                        &prep_charge,
                                        &mut prep_charged,
                                        (other.id, &other.geom),
                                        (it.id, &it.geom),
                                    ),
                                };
                                st.approx_skipped += u64::from(skipped);
                                if ok {
                                    out.push(if left_outer {
                                        (it.row, other.row)
                                    } else {
                                        (other.row, it.row)
                                    });
                                }
                            }
                        }
                        st.matched = out.len() as u64;
                        drop(cache);
                        drop(prep_charge);
                        Ok((out, st))
                    })
                    .collect::<Result<_>>()?;
                for (out, s) in parts {
                    add_stats(st, &s);
                    if !out.is_empty() {
                        sink(&out)?;
                    }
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
fn item_box(g: &Geom) -> Option<[f64; 4]> {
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
    exact: &Exact<'_>,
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
                    let prep = std::cell::OnceCell::new();
                    let mut cands = 0usize;
                    let mut groups: Vec<Vec<Hit>> = Vec::new();
                    ix.search(ctx, &windows(test, it.bbox84), &mut st, &mut |g| {
                        cands += 1;
                        groups.push(g.to_vec());
                        Ok(())
                    })?;
                    budget.add(cands as u64)?;
                    let prepared = exact.prepares()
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
                        let (ok, skipped) = match (prepared, outer_is_left) {
                            (true, true) => exact.holds_left(
                                prep.get_or_init(|| Prepared::new(it.geom.clone())),
                                &geom,
                            ),
                            (true, false) => exact.holds_right(
                                &geom,
                                prep.get_or_init(|| Prepared::new(it.geom.clone())),
                            ),
                            (false, true) => exact.holds_cached(
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                (it.id, &it.geom),
                                (g[0].o, &geom),
                            ),
                            (false, false) => exact.holds_cached(
                                &mut cache,
                                &prep_charge,
                                &mut prep_charged,
                                (g[0].o, &geom),
                                (it.id, &it.geom),
                            ),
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
    let exact = Exact::new(ctx, &spec.test);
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
    exact: &Exact<'_>,
    l: &IndexSide<'_>,
    r: &IndexSide<'_>,
    vars: &[VarId],
    st: &mut SearchStats,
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
    let workers = rayon::current_num_threads().max(1);
    let min_tasks = (workers * 8).clamp(8, 256);
    let mut top_pairs: Vec<(u32, u32)> = Vec::new();
    let tasks = tree.dual_tree_expand(tree, min_tasks, &mut st.nodes, &mut |ia, ib| {
        top_pairs.push((ia, ib));
        Ok::<(), Error>(())
    })?;
    let refine_one = |ia: u32,
                      ib: u32,
                      wst: &mut SearchStats,
                      cache: &mut PreparedCache,
                      prep_charge: &Charge<'_>,
                      prep_charged: &mut u64,
                      pair_memo: &mut FxHashMap<(u64, u64), bool>,
                      out: &mut Vec<(u32, u32)>|
     -> Result<()> {
        let ra = &base.rows[ia as usize];
        if !row_ok(l, ra) {
            return Ok(());
        }
        let rb = &base.rows[ib as usize];
        if !row_ok(r, rb) {
            return Ok(());
        }
        wst.candidates += 1;
        budget.add(1)?;
        let ok = if let Some(&cached) = pair_memo.get(&(ra.o, rb.o)) {
            cached
        } else {
            wst.refined += 1;
            if wst.refined.is_multiple_of(CHECK_TESTS) {
                ctx.check()?;
            }
            let (Some(ea), Some(eb)) = (base.column.base_entry(ra.o), base.column.base_entry(rb.o))
            else {
                return Ok(());
            };
            let (Ok(ga), Ok(gb)) = (
                super::memo::noted(ctx, ea.geom(&ctx.snap)),
                super::memo::noted(ctx, eb.geom(&ctx.snap)),
            ) else {
                return Ok(());
            };
            let (ok, skipped) = exact.holds_cached(
                cache,
                prep_charge,
                prep_charged,
                (Id(ra.o), &ga),
                (Id(rb.o), &gb),
            );
            wst.approx_skipped += u64::from(skipped);
            if pair_memo.len() < 16_384 {
                pair_memo.insert((ra.o, rb.o), ok);
            }
            ok
        };
        if ok {
            out.push((ia, ib));
        }
        Ok(())
    };

    let mut matched: Vec<(u32, u32)> = Vec::new();
    if !top_pairs.is_empty() {
        let prep_charge = ctx.charge(0)?;
        let mut prep_charged = 0u64;
        let mut cache = PreparedCache::for_worker(ctx, 1);
        let mut pair_memo = FxHashMap::default();
        for &(ia, ib) in &top_pairs {
            refine_one(
                ia,
                ib,
                st,
                &mut cache,
                &prep_charge,
                &mut prep_charged,
                &mut pair_memo,
                &mut matched,
            )?;
        }
    }
    if !tasks.is_empty() {
        let chunk_size = (tasks.len() / (workers * 2)).clamp(1, 16);
        let parts: Vec<(Vec<(u32, u32)>, SearchStats)> = tasks
            .par_chunks(chunk_size)
            .map(|chunk| {
                let mut wst = SearchStats::default();
                let mut out = Vec::new();
                let prep_charge = ctx.charge(0)?;
                let mut prep_charged = 0u64;
                let mut cache = PreparedCache::for_worker(ctx, workers);
                let mut pair_memo = FxHashMap::default();
                let mut nodes = 0u64;
                for &(na, nb) in chunk {
                    tree.dual_tree_subtree(tree, na, nb, &mut nodes, &mut |ia, ib| {
                        refine_one(
                            ia,
                            ib,
                            &mut wst,
                            &mut cache,
                            &prep_charge,
                            &mut prep_charged,
                            &mut pair_memo,
                            &mut out,
                        )
                    })?;
                }
                wst.nodes += nodes;
                wst.matched = out.len() as u64;
                Ok((out, wst))
            })
            .collect::<Result<_>>()?;
        for (out, s) in parts {
            add_stats(st, &s);
            matched.extend(out);
        }
    }

    ctx.check_output(matched.len(), vars.len())?;
    let cols: Vec<(bool, Option<u8>)> = vars
        .iter()
        .map(|v| match l.vars.iter().position(|x| x == v) {
            Some(c) => (true, Some(l.cols[c])),
            None => (
                false,
                r.vars.iter().position(|x| x == v).map(|c| r.cols[c]),
            ),
        })
        .collect();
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
        for (x, &(is_left, c)) in t.cols.iter_mut().zip(&cols) {
            x.push(match (is_left, c) {
                (true, Some(c)) => val_of(ra, c),
                (false, Some(c)) => val_of(rb, c),
                _ => Id::UNDEF,
            });
        }
        t.len += 1;
    }
    let npairs = matched.len();
    Ok(Some((t, npairs)))
}

/// A table joined with an index side: probed per geometry of the table when the table is
/// small next to the scan (and the index can serve it), else the scan's rows near the
/// table read once and joined as a table. Returns the index side's rows and the pairs.
fn with_index<'c>(
    ctx: &'c Ctx,
    exact: &Exact<'_>,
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
    let total: usize = found
        .iter()
        .map(|&(a, b)| l.rows[a as usize].len() * r.rows[b as usize].len())
        .sum();
    ctx.check_output(total, vars.len())?;
    let cols: Vec<(bool, Option<usize>)> = vars
        .iter()
        .map(|v| match l.table.col_of(*v) {
            Some(c) => (true, Some(c)),
            None => (false, r.table.col_of(*v)),
        })
        .collect();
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
                for (x, &(left, c)) in t.cols.iter_mut().zip(&cols) {
                    x.push(match (left, c) {
                        (true, Some(c)) => l.table.cols[c][lr as usize],
                        (false, Some(c)) => r.table.cols[c][rr as usize],
                        _ => Id::UNDEF,
                    });
                }
                t.len += 1;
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
                    id: Id::vocab(idx as u64 + 1),
                    bbox84,
                    geom: Arc::new(g),
                });
            }
        }
        items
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
                    id: Id::vocab(1000 + idx as u64),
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

            let exact = Exact::new(&ctx, &test);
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
    fn prepared_cache_eviction_tight_budget_and_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let polys = make_grid_items(5, 5, 8);

        // 1. LRU eviction keeps `cache.bytes() <= budget`.
        let ctx = Ctx::new(store.snapshot());
        let charge = ctx.charge(0).unwrap();
        let mut charged = 0u64;
        let single_est = Prepared::new(polys[0].geom.clone()).mem_size();
        let budget = single_est * 3;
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
            ttl.push_str(&format!(
                "ex:p{i} geo:asWKT \"{wkt}\"^^geo:wktLiteral .\n"
            ));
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
        let tree_naive =
            PackedTree::pack(polys.iter().map(|it| round_out(it.bbox84))).unwrap();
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
