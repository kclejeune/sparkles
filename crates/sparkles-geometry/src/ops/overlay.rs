//! Overlay: intersection, union, difference and symmetric difference.
//!
//! Each geometry is split into its points, curves and areas. Areas combine by `geo`'s
//! boolean operations, curves against areas by clipping, curves against curves by
//! segment intersection, points by point location. The parts are then assembled
//! without overlaps between dimensions (curves outside the areas, points outside both),
//! as the simplest geometry that holds them. An empty result has the OGC result
//! dimension: the lower one for an intersection, the first geometry's for a
//! difference, the higher one otherwise.

use super::measure::polygons;
use super::{OpError, guarded, in_crs, made};
use crate::geom::{Geom, GeomType};
use geo_index::indices::MutableIndices;
use geo_index::rtree::sort::{HilbertSort, Sort, SortParams};
use geo_index::rtree::{RTree, RTreeBuilder, RTreeIndex};
use georust::line_intersection::{LineIntersection, line_intersection};
use georust::{
    BooleanOps, BoundingRect, Coord, Geometry, GeometryCollection, Intersects, Line, LineString,
    MultiLineString, MultiPoint, MultiPolygon, Point, Polygon, unary_union,
};
use rustc_hash::FxHashSet;

/// Minimum indexed item count before building an R-tree or hash set.
const INDEX_MIN_ITEMS: usize = 16;
/// Minimum query count before building a one-shot R-tree.
const INDEX_MIN_QUERIES: usize = 8;
/// Minimum `(items * queries)` product before building a one-shot R-tree.
const INDEX_MIN_PAIRS: usize = 256;
/// Maximum unindexed tail size in `DynamicLineIndex` before compacting into a tier.
const DYNAMIC_TAIL_LIMIT: usize = 64;
/// Leaf block size in `SnapRangeTree` and fast linear scan cutoff in `snap_to_inputs`.
const SNAP_LEAF_SIZE: usize = 32;
/// Minimum deduplicated input vertex count before considering `SnapRangeTree`.
const SNAP_LINEAR_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlay {
    Intersection,
    Union,
    Difference,
    SymDifference,
}

impl Overlay {
    pub fn name(self) -> &'static str {
        match self {
            Overlay::Intersection => "intersection",
            Overlay::Union => "union",
            Overlay::Difference => "difference",
            Overlay::SymDifference => "symDifference",
        }
    }
}

/// `op(a, b)`, in `a`'s CRS (`b` is transformed into it).
pub fn overlay(a: &Geom, b: &Geom, op: Overlay) -> Result<Geom, OpError> {
    let b = in_crs(b, &a.crs)?;
    let (pa, pb) = (Parts::of(&a.g), Parts::of(&b.g));
    let out = guarded(op.name(), || match op {
        Overlay::Intersection => pa.intersection(&pb),
        Overlay::Union => pa.union(pb.clone()),
        Overlay::Difference => pa.difference(&pb),
        Overlay::SymDifference => pa.difference(&pb).union(pb.difference(&pa)),
    })?;
    let (da, db) = (a.dim().max(0), b.dim().max(0));
    let empty_dim = match op {
        Overlay::Intersection => da.min(db),
        Overlay::Difference => da,
        Overlay::Union | Overlay::SymDifference => da.max(db),
    };
    Ok(match out.assemble() {
        Some(mut g) => {
            snap_to_inputs(&mut g, &a.g, &b.g);
            made(a, g)
        }
        None => Geom::empty(
            a.crs.clone(),
            match empty_dim {
                0 => GeomType::Point,
                1 => GeomType::LineString,
                _ => GeomType::Polygon,
            },
        ),
    })
}

/// The union of every geometry of `gs`, in the CRS of the first (the others are
/// transformed into it), for `geof:aggUnion`: all areas unioned in one pass, curves
/// added without the stretches already present, points without repeats. `None`
/// when `gs` is empty.
pub fn union_many(gs: &[&Geom]) -> Result<Option<Geom>, OpError> {
    let Some(first) = gs.first() else {
        return Ok(None);
    };
    let mut acc = Parts::default();
    let mut polys = Vec::new();
    let mut inputs = Vec::with_capacity(gs.len());
    let mut line_index = DynamicLineIndex::default();
    let mut stack = Vec::new();
    let mut hits = Vec::new();
    for (idx, g) in gs.iter().enumerate() {
        let g = in_crs(g, &first.crs)?;
        let mut p = Parts::default();
        p.add(&g.g, &mut polys);
        if !p.lines.is_empty() {
            let remaining = gs.len() - idx - 1;
            let more =
                line_index.subtract_from(&p.lines, &acc.lines, remaining, &mut stack, &mut hits);
            let old_len = acc.lines.len();
            acc.lines.extend(more);
            line_index.record_added(&acc.lines[old_len..]);
        }
        acc.points.extend(p.points);
        inputs.push(g.into_owned().g);
    }
    acc.areas = guarded("union", || union_all(polys))?;
    let dim = gs.iter().map(|g| g.dim()).max().unwrap_or(-1);
    Ok(Some(match guarded("union", || acc.assemble())? {
        Some(mut g) => {
            let inputs = Geometry::GeometryCollection(GeometryCollection(inputs));
            snap_to_inputs(
                &mut g,
                &inputs,
                &Geometry::GeometryCollection(GeometryCollection(vec![])),
            );
            made(first, g)
        }
        None => Geom::empty(
            first.crs.clone(),
            match dim {
                -1 => GeomType::GeometryCollection,
                0 => GeomType::Point,
                1 => GeomType::LineString,
                _ => GeomType::Polygon,
            },
        ),
    }))
}

#[inline]
fn canon_f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0f64.to_bits()
    } else {
        v.to_bits()
    }
}

#[inline]
fn coord_key(c: Coord<f64>) -> (u64, u64) {
    (canon_f64_bits(c.x), canon_f64_bits(c.y))
}

#[inline]
fn snap_tol(v: f64) -> f64 {
    1e-9 * v.abs().max(1.0)
}

#[inline]
fn snap_coord_linear(c: Coord<f64>, inputs: &[Coord<f64>]) -> Coord<f64> {
    let t = snap_tol(c.x).max(snap_tol(c.y));
    let from = inputs.partition_point(|p| p.x < c.x - t);
    inputs[from..]
        .iter()
        .take_while(|p| p.x <= c.x + t)
        .find(|p| (p.y - c.y).abs() <= t)
        .copied()
        .unwrap_or(c)
}

fn snap_to_inputs_linear(out: &mut Geometry<f64>, inputs: &[Coord<f64>]) {
    use georust::MapCoordsInPlace;
    out.map_coords_in_place(|c| snap_coord_linear(c, inputs));
}

/// Remove exact duplicate `(x, y)` coordinates from a finite, stably `x`-sorted slice,
/// keeping the earliest occurrence (and its exact bit representation, including `-0.0`).
fn dedup_sorted_inputs(inputs: &mut Vec<Coord<f64>>) {
    let mut write = 0usize;
    let mut read = 0usize;
    let mut seen_y: FxHashSet<u64> = FxHashSet::default();
    while read < inputs.len() {
        let run_x = inputs[read].x;
        let mut run_end = read + 1;
        while run_end < inputs.len() && inputs[run_end].x == run_x {
            run_end += 1;
        }
        let run_len = run_end - read;
        if run_len == 1 {
            inputs[write] = inputs[read];
            write += 1;
        } else if run_len <= 8 {
            let start_write = write;
            for i in read..run_end {
                let p = inputs[i];
                if !inputs[start_write..write].iter().any(|q| q.y == p.y) {
                    inputs[write] = p;
                    write += 1;
                }
            }
        } else {
            seen_y.clear();
            for i in read..run_end {
                let p = inputs[i];
                if seen_y.insert(canon_f64_bits(p.y)) {
                    inputs[write] = p;
                    write += 1;
                }
            }
        }
        read = run_end;
    }
    inputs.truncate(write);
}

/// No-op `RTreeBuilder` sort for items already ordered by rank-Hilbert key.
struct PreSorted;

impl Sort<f64> for PreSorted {
    fn sort(_params: &mut SortParams<f64>, _boxes: &mut [f64], _indices: &mut MutableIndices) {}
}

/// 16-bit Hilbert curve index for `(x, y)` in `0..=0xFFFF`.
#[inline]
fn hilbert16(x: u32, y: u32) -> u32 {
    let mut a = x ^ y;
    let mut b = 0xFFFF ^ a;
    let mut c = 0xFFFF ^ (x | y);
    let mut d = x & (y ^ 0xFFFF);

    let mut a2 = a | (b >> 1);
    let mut b2 = (a >> 1) ^ a;
    let mut c2 = ((c >> 1) ^ (b & (d >> 1))) ^ c;
    let mut d2 = ((a & (c >> 1)) ^ (d >> 1)) ^ d;

    a = a2;
    b = b2;
    c = c2;
    d = d2;
    a2 = (a & (a >> 2)) ^ (b & (b >> 2));
    b2 = (a & (b >> 2)) ^ (b & ((a ^ b) >> 2));
    c2 ^= (a & (c >> 2)) ^ (b & (d >> 2));
    d2 ^= (b & (c >> 2)) ^ ((a ^ b) & (d >> 2));

    a = a2;
    b = b2;
    c = c2;
    d = d2;
    a2 = (a & (a >> 4)) ^ (b & (b >> 4));
    b2 = (a & (b >> 4)) ^ (b & ((a ^ b) >> 4));
    c2 ^= (a & (c >> 4)) ^ (b & (d >> 4));
    d2 ^= (b & (c >> 4)) ^ ((a ^ b) & (d >> 4));

    a = a2;
    b = b2;
    c = c2;
    d = d2;
    c2 ^= (a & (c >> 8)) ^ (b & (d >> 8));
    d2 ^= (b & (c >> 8)) ^ ((a ^ b) & (d >> 8));

    a = c2 ^ (c2 >> 1);
    b = d2 ^ (d2 >> 1);

    let mut i0 = x ^ y;
    let mut i1 = b | (0xFFFF ^ (i0 | a));

    i0 = (i0 | (i0 << 8)) & 0x00FF_00FF;
    i0 = (i0 | (i0 << 4)) & 0x0F0F_0F0F;
    i0 = (i0 | (i0 << 2)) & 0x3333_3333;
    i0 = (i0 | (i0 << 1)) & 0x5555_5555;

    i1 = (i1 | (i1 << 8)) & 0x00FF_00FF;
    i1 = (i1 | (i1 << 4)) & 0x0F0F_0F0F;
    i1 = (i1 | (i1 << 2)) & 0x3333_3333;
    i1 = (i1 | (i1 << 1)) & 0x5555_5555;

    (i1 << 1) | i0
}

/// Rank-normalized Hilbert-packed 2D R-tree over `inputs` (stably sorted by `x`).
///
/// Using coordinate ranks rather than raw extents keeps 16-bit Hilbert locality intact
/// on aligned vertical/horizontal strips, regular grids, and clusters with extreme
/// outliers. Leaf index `k` maps via `order[k]` to the exact original index in `inputs`,
/// so range queries recover the minimum index matching the exact snapping predicate.
struct SnapRTree {
    tree: RTree<f64>,
    order: Vec<u32>,
    stack: std::cell::RefCell<Vec<usize>>,
}

impl SnapRTree {
    fn build(inputs: &[Coord<f64>]) -> Option<Self> {
        let n = u32::try_from(inputs.len()).ok()?;
        let n_usize = n as usize;
        if n_usize == 0 {
            return None;
        }
        // `inputs` is already sorted by `x`: assign dense x-ranks in one linear pass.
        let mut x_rank = vec![0u32; n_usize];
        let mut rx = 0u32;
        for i in 1..n_usize {
            if inputs[i].x != inputs[i - 1].x {
                rx += 1;
            }
            x_rank[i] = rx;
        }
        // Assign dense y-ranks so aligned columns still pack tightly along y regardless
        // of coordinate scale or outliers.
        let mut y_order: Vec<u32> = (0..n).collect();
        y_order.sort_unstable_by(|&a, &b| inputs[a as usize].y.total_cmp(&inputs[b as usize].y));
        let mut y_rank = vec![0u32; n_usize];
        let mut ry = 0u32;
        y_rank[y_order[0] as usize] = 0;
        for w in y_order.windows(2) {
            if inputs[w[1] as usize].y != inputs[w[0] as usize].y {
                ry += 1;
            }
            y_rank[w[1] as usize] = ry;
        }

        let scale = |r: u32, max_r: u32| -> u32 {
            if max_r == 0 {
                0
            } else {
                ((u64::from(r) * 65_535) / u64::from(max_r)) as u32
            }
        };
        let mut keyed: Vec<(u32, u32)> = (0..n_usize)
            .map(|i| {
                (
                    hilbert16(scale(x_rank[i], rx), scale(y_rank[i], ry)),
                    i as u32,
                )
            })
            .collect();
        keyed.sort_unstable_by_key(|&(h, _)| h);

        let mut builder = RTreeBuilder::<f64>::new(n);
        let mut order = Vec::with_capacity(n_usize);
        for (_, orig_idx) in keyed {
            let p = inputs[orig_idx as usize];
            builder.add(p.x, p.y, p.x, p.y);
            order.push(orig_idx);
        }
        let tree = builder.finish::<PreSorted>();
        Some(Self {
            tree,
            order,
            stack: std::cell::RefCell::new(Vec::new()),
        })
    }

    fn find_first(
        &self,
        inputs: &[Coord<f64>],
        bounds: [f64; 4],
        cy: f64,
        t: f64,
    ) -> Option<Coord<f64>> {
        let [x_lo, y_lo, x_hi, y_hi] = bounds;
        let mut best_idx = usize::MAX;
        let mut stack = self.stack.borrow_mut();
        rtree_visit_box(&self.tree, x_lo, y_lo, x_hi, y_hi, &mut stack, |k| {
            let orig_idx = self.order[k] as usize;
            if orig_idx < best_idx {
                let p = inputs[orig_idx];
                if p.x >= x_lo && p.x <= x_hi && (p.y - cy).abs() <= t {
                    best_idx = orig_idx;
                }
            }
            std::ops::ControlFlow::Continue(())
        });
        (best_idx != usize::MAX).then(|| inputs[best_idx])
    }
}

fn snap_coord_indexed(
    c: Coord<f64>,
    inputs: &[Coord<f64>],
    tree: &std::cell::OnceCell<Option<SnapRTree>>,
    linear_work: &std::cell::Cell<usize>,
    build_threshold: usize,
) -> Coord<f64> {
    if !c.x.is_finite() || !c.y.is_finite() {
        return snap_coord_linear(c, inputs);
    }
    let t = snap_tol(c.x).max(snap_tol(c.y));
    let x_lo = c.x - t;
    let x_hi = c.x + t;
    let query_rtree = |rt: &SnapRTree| {
        // Widen the y query slightly past rounding error of `c.y ± t` so no candidate
        // satisfying `(p.y - c.y).abs() <= t` can be pruned; leaves check the exact test.
        let pad = t * (1.0 + 1e-9);
        let y_lo = (c.y - pad).next_down();
        let y_hi = (c.y + pad).next_up();
        rt.find_first(inputs, [x_lo, y_lo, x_hi, y_hi], c.y, t)
            .unwrap_or(c)
    };
    if let Some(Some(rt)) = tree.get() {
        return query_rtree(rt);
    }
    let lo = inputs.partition_point(|p| p.x < x_lo);
    let hi = lo + inputs[lo..].partition_point(|p| p.x <= x_hi);
    if lo == hi {
        return c;
    }
    if hi - lo <= SNAP_LEAF_SIZE {
        return inputs[lo..hi]
            .iter()
            .find(|p| (p.y - c.y).abs() <= t)
            .copied()
            .unwrap_or(c);
    }
    let work = linear_work.get();
    if work + (hi - lo) <= build_threshold {
        for (idx, p) in inputs[lo..hi].iter().enumerate() {
            if (p.y - c.y).abs() <= t {
                linear_work.set(work + idx + 1);
                return *p;
            }
        }
        linear_work.set(work + (hi - lo));
        return c;
    }
    match tree.get_or_init(|| SnapRTree::build(inputs)) {
        Some(rt) => query_rtree(rt),
        None => inputs[lo..hi]
            .iter()
            .find(|p| (p.y - c.y).abs() <= t)
            .copied()
            .unwrap_or(c),
    }
}

/// Put output vertices that are input vertices up to rounding back on them exactly:
/// `geo`'s boolean operations compute on a fixed-point grid, so `-83.6` can come back as
/// `-83.60000000018627`. Vertices within a billionth (relative) of an input vertex take
/// its coordinates; new vertices (crossings) are left as computed.
fn snap_to_inputs(out: &mut Geometry<f64>, a: &Geometry<f64>, b: &Geometry<f64>) {
    use georust::{CoordsIter, MapCoordsInPlace};
    let mut inputs: Vec<Coord<f64>> = a.coords_iter().chain(b.coords_iter()).collect();
    if inputs.is_empty() {
        return;
    }
    inputs.sort_by(|p, q| p.x.total_cmp(&q.x));
    let all_finite = inputs.iter().all(|p| p.x.is_finite() && p.y.is_finite());
    if !all_finite || inputs.len() <= SNAP_LINEAR_LIMIT {
        snap_to_inputs_linear(out, &inputs);
        return;
    }
    dedup_sorted_inputs(&mut inputs);
    if inputs.len() <= SNAP_LINEAR_LIMIT {
        snap_to_inputs_linear(out, &inputs);
        return;
    }
    let tree: std::cell::OnceCell<Option<SnapRTree>> = std::cell::OnceCell::new();
    let linear_work = std::cell::Cell::new(0usize);
    let build_threshold = inputs.len().max(256);
    out.map_coords_in_place(|c| {
        snap_coord_indexed(c, &inputs, &tree, &linear_work, build_threshold)
    });
}

#[inline]
fn line_is_finite(l: &Line<f64>) -> bool {
    l.start.x.is_finite() && l.start.y.is_finite() && l.end.x.is_finite() && l.end.y.is_finite()
}

#[inline]
fn line_bbox(l: &Line<f64>) -> (f64, f64, f64, f64) {
    (
        l.start.x.min(l.end.x),
        l.start.y.min(l.end.y),
        l.start.x.max(l.end.x),
        l.start.y.max(l.end.y),
    )
}

#[inline]
fn bboxes_intersect(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    !(a.2 < b.0 || a.3 < b.1 || a.0 > b.2 || a.1 > b.3)
}

fn build_line_rtree(lines: &[Line<f64>]) -> Option<RTree<f64>> {
    let n = u32::try_from(lines.len()).ok()?;
    if n == 0 {
        return None;
    }
    let mut builder = RTreeBuilder::<f64>::new(n);
    for l in lines {
        let (min_x, min_y, max_x, max_y) = line_bbox(l);
        builder.add(min_x, min_y, max_x, max_y);
    }
    Some(builder.finish::<HilbertSort>())
}

/// Allocation-free DFS box traversal over a flatbush `RTree<f64>`.
/// Returns `true` if `on_item` broke early with `ControlFlow::Break(())`.
fn rtree_visit_box(
    tree: &RTree<f64>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    stack: &mut Vec<usize>,
    mut on_item: impl FnMut(usize) -> std::ops::ControlFlow<()>,
) -> bool {
    let boxes = tree.boxes();
    if boxes.is_empty() {
        return false;
    }
    let indices = tree.indices();
    let num_items_pos = tree.num_items() as usize * 4;
    let node_span = tree.node_size() as usize * 4;
    let level_bounds = tree.level_bounds();

    stack.clear();
    stack.push(boxes.len() - 4);

    while let Some(node_index) = stack.pop() {
        let level_end = level_bounds
            .iter()
            .copied()
            .find(|&b| b > node_index)
            .unwrap_or(boxes.len());
        let end = (node_index + node_span).min(level_end);

        for pos in (node_index..end).step_by(4) {
            let node_min_x = boxes[pos];
            let node_min_y = boxes[pos + 1];
            let node_max_x = boxes[pos + 2];
            let node_max_y = boxes[pos + 3];
            if max_x < node_min_x || max_y < node_min_y || min_x > node_max_x || min_y > node_max_y
            {
                continue;
            }
            let index = indices.get(pos >> 2);
            if node_index >= num_items_pos {
                stack.push(index);
            } else if on_item(index).is_break() {
                return true;
            }
        }
    }
    false
}

/// Allocation-free DFS box query over a flatbush `RTree<f64>`, appending matching
/// original insertion indices to `out`.
fn rtree_search_into(
    tree: &RTree<f64>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    stack: &mut Vec<usize>,
    out: &mut Vec<u32>,
) {
    rtree_visit_box(tree, min_x, min_y, max_x, max_y, stack, |index| {
        out.push(index as u32);
        std::ops::ControlFlow::Continue(())
    });
}

/// Short-circuiting DFS box query over a flatbush `RTree<f64>`, returning `true` on the
/// first leaf item satisfying `pred`.
fn rtree_any_hit(
    tree: &RTree<f64>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    stack: &mut Vec<usize>,
    mut pred: impl FnMut(usize) -> bool,
) -> bool {
    rtree_visit_box(tree, min_x, min_y, max_x, max_y, stack, |index| {
        if pred(index) {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
}

/// Static R-tree index over a slice of line segments (falls back to brute force for
/// small inputs or non-finite coordinates).
struct LineIndex {
    tree: Option<RTree<f64>>,
}

impl LineIndex {
    fn empty() -> Self {
        Self { tree: None }
    }

    fn build_for_queries(lines: &[Line<f64>], queries: usize) -> Self {
        if lines.len() < INDEX_MIN_ITEMS
            || queries < INDEX_MIN_QUERIES
            || lines.len().saturating_mul(queries) < INDEX_MIN_PAIRS
            || !lines.iter().all(line_is_finite)
        {
            return Self::empty();
        }
        Self {
            tree: build_line_rtree(lines),
        }
    }

    fn any_intersecting_point(
        &self,
        lines: &[Line<f64>],
        p: Coord<f64>,
        stack: &mut Vec<usize>,
    ) -> bool {
        let pt = Point(p);
        if let Some(tree) = &self.tree
            && p.x.is_finite()
            && p.y.is_finite()
        {
            return rtree_any_hit(tree, p.x, p.y, p.x, p.y, stack, |i| {
                lines[i].intersects(&pt)
            });
        }
        lines.iter().any(|l| l.intersects(&pt))
    }
}

struct DynamicTier {
    start: usize,
    count: usize,
    tree: RTree<f64>,
}

/// Logarithmic tiered R-tree index (Bentley-Saxe dynamization) over an append-only
/// `Vec<Line<f64>>`, used by `union_many` (`geof:aggUnion`) to avoid rebuilding per input.
#[derive(Default)]
struct DynamicLineIndex {
    tiers: Vec<DynamicTier>,
    indexed_len: usize,
    has_non_finite: bool,
}

impl DynamicLineIndex {
    fn record_added(&mut self, added: &[Line<f64>]) {
        if !self.has_non_finite && !added.iter().all(line_is_finite) {
            self.has_non_finite = true;
            self.tiers.clear();
        }
    }

    fn maybe_compact(&mut self, acc: &[Line<f64>], query_count: usize, remaining_geoms: usize) {
        if self.has_non_finite {
            return;
        }
        let tail_len = acc.len() - self.indexed_len;
        if tail_len < DYNAMIC_TAIL_LIMIT {
            return;
        }
        if remaining_geoms == 0 && self.tiers.is_empty() && query_count < INDEX_MIN_QUERIES {
            return;
        }
        let mut start = self.indexed_len;
        let mut count = tail_len;
        while let Some(last) = self.tiers.last() {
            if last.count <= count {
                start = last.start;
                count += last.count;
                self.tiers.pop();
            } else {
                break;
            }
        }
        debug_assert_eq!(start + count, acc.len());
        if let Some(tree) = build_line_rtree(&acc[start..start + count]) {
            self.tiers.push(DynamicTier { start, count, tree });
            self.indexed_len = acc.len();
        } else {
            self.has_non_finite = true;
            self.tiers.clear();
        }
    }

    fn subtract_from(
        &mut self,
        a: &[Line<f64>],
        acc: &[Line<f64>],
        remaining_geoms: usize,
        stack: &mut Vec<usize>,
        hits: &mut Vec<u32>,
    ) -> Vec<Line<f64>> {
        if acc.is_empty() {
            return keep_non_degenerate(a);
        }
        self.maybe_compact(acc, a.len(), remaining_geoms);
        if self.has_non_finite || self.tiers.is_empty() {
            return subtract_lines_brute(a, acc);
        }
        let mut out = Vec::new();
        let mut cut: Vec<(f64, f64)> = Vec::new();
        let tail = &acc[self.indexed_len..];
        for s in a {
            let len2 = (s.end.x - s.start.x).powi(2) + (s.end.y - s.start.y).powi(2);
            if len2 == 0.0 {
                continue;
            }
            if !line_is_finite(s) {
                subtract_one_line_brute(*s, len2, acc, &mut cut, &mut out);
                continue;
            }
            let sb = line_bbox(s);
            cut.clear();
            for tier in &self.tiers {
                hits.clear();
                rtree_search_into(&tier.tree, sb.0, sb.1, sb.2, sb.3, stack, hits);
                hits.sort_unstable();
                for &local_j in &*hits {
                    let t = acc[tier.start + local_j as usize];
                    push_collinear_cut(*s, len2, t, &mut cut);
                }
            }
            for t in tail {
                if bboxes_intersect(sb, line_bbox(t)) {
                    push_collinear_cut(*s, len2, *t, &mut cut);
                }
            }
            emit_uncut_pieces(*s, &mut cut, &mut out);
        }
        out
    }
}

/// R-tree index over polygon bounding boxes in a `MultiPolygon`.
struct AreaIndex {
    tree: Option<RTree<f64>>,
    poly_indices: Vec<usize>,
}

impl AreaIndex {
    fn build_for_queries(areas: &MultiPolygon<f64>, queries: usize) -> Self {
        if areas.0.len() < INDEX_MIN_ITEMS
            || queries < INDEX_MIN_QUERIES
            || areas.0.len().saturating_mul(queries) < INDEX_MIN_PAIRS
        {
            return Self {
                tree: None,
                poly_indices: Vec::new(),
            };
        }
        let mut rects: Vec<(usize, [f64; 4])> = Vec::with_capacity(areas.0.len());
        for (i, poly) in areas.0.iter().enumerate() {
            if let Some(r) = poly.bounding_rect() {
                let (min, max) = (r.min(), r.max());
                if !min.x.is_finite()
                    || !min.y.is_finite()
                    || !max.x.is_finite()
                    || !max.y.is_finite()
                {
                    return Self {
                        tree: None,
                        poly_indices: Vec::new(),
                    };
                }
                rects.push((i, [min.x, min.y, max.x, max.y]));
            }
        }
        let Some(n) = u32::try_from(rects.len()).ok() else {
            return Self {
                tree: None,
                poly_indices: Vec::new(),
            };
        };
        if n == 0 {
            return Self {
                tree: None,
                poly_indices: Vec::new(),
            };
        }
        let mut builder = RTreeBuilder::<f64>::new(n);
        let mut poly_indices = Vec::with_capacity(rects.len());
        for (idx, b) in rects {
            builder.add(b[0], b[1], b[2], b[3]);
            poly_indices.push(idx);
        }
        Self {
            tree: Some(builder.finish::<HilbertSort>()),
            poly_indices,
        }
    }

    fn intersects_point(
        &self,
        areas: &MultiPolygon<f64>,
        p: Coord<f64>,
        stack: &mut Vec<usize>,
    ) -> bool {
        if areas.0.is_empty() {
            return false;
        }
        let pt = Point(p);
        if let Some(tree) = &self.tree
            && p.x.is_finite()
            && p.y.is_finite()
        {
            return rtree_any_hit(tree, p.x, p.y, p.x, p.y, stack, |k| {
                areas.0[self.poly_indices[k]].intersects(&pt)
            });
        }
        areas.0.iter().any(|poly| poly.intersects(&pt))
    }
}

/// Spatial index for point-in-`Parts` queries (areas, lines, and points), matching
/// `Parts::geometry().intersects(&Point(p))` without materializing a `GeometryCollection`.
struct PointHitIndex<'a> {
    areas: &'a MultiPolygon<f64>,
    area_index: AreaIndex,
    lines: &'a [Line<f64>],
    owned_line_index: Option<LineIndex>,
    borrowed_line_index: Option<&'a LineIndex>,
    points: &'a [Coord<f64>],
    point_set: Option<FxHashSet<(u64, u64)>>,
}

impl<'a> PointHitIndex<'a> {
    fn new(
        areas: &'a MultiPolygon<f64>,
        lines: &'a [Line<f64>],
        borrowed_line_index: Option<&'a LineIndex>,
        points: &'a [Coord<f64>],
        queries: usize,
    ) -> Self {
        let area_index = AreaIndex::build_for_queries(areas, queries);
        let owned_line_index = if borrowed_line_index.is_some() {
            None
        } else {
            Some(LineIndex::build_for_queries(lines, queries))
        };
        let point_set = if points.len() >= INDEX_MIN_ITEMS && queries >= INDEX_MIN_QUERIES {
            let mut set = FxHashSet::with_capacity_and_hasher(points.len(), Default::default());
            for &q in points {
                if !q.x.is_nan() && !q.y.is_nan() {
                    set.insert(coord_key(q));
                }
            }
            Some(set)
        } else {
            None
        };
        Self {
            areas,
            area_index,
            lines,
            owned_line_index,
            borrowed_line_index,
            points,
            point_set,
        }
    }

    fn intersects_point(&self, p: Coord<f64>, stack: &mut Vec<usize>) -> bool {
        if self.area_index.intersects_point(self.areas, p, stack) {
            return true;
        }
        let line_idx = self.borrowed_line_index.or(self.owned_line_index.as_ref());
        if let Some(idx) = line_idx {
            if idx.any_intersecting_point(self.lines, p, stack) {
                return true;
            }
        } else if self.lines.iter().any(|l| l.intersects(&Point(p))) {
            return true;
        }
        if let Some(set) = &self.point_set {
            !p.x.is_nan() && !p.y.is_nan() && set.contains(&coord_key(p))
        } else {
            let pt = Point(p);
            self.points.iter().any(|q| Point(*q).intersects(&pt))
        }
    }
}

/// A geometry as its points, curves (as segments) and areas.
#[derive(Clone, Debug)]
struct Parts {
    points: Vec<Coord<f64>>,
    lines: Vec<Line<f64>>,
    areas: MultiPolygon<f64>,
}

impl Default for Parts {
    fn default() -> Parts {
        Parts {
            points: Vec::new(),
            lines: Vec::new(),
            areas: MultiPolygon(Vec::new()),
        }
    }
}

impl Parts {
    fn of(g: &Geometry<f64>) -> Parts {
        let mut p = Parts::default();
        let mut polys = Vec::new();
        p.add(g, &mut polys);
        p.areas = union_all(polys);
        p
    }

    fn add(&mut self, g: &Geometry<f64>, polys: &mut Vec<Polygon<f64>>) {
        use Geometry as G;
        match g {
            G::Point(p) => self.points.push(p.0),
            G::MultiPoint(m) => self.points.extend(m.0.iter().map(|p| p.0)),
            G::Line(l) => self.lines.push(*l),
            G::LineString(l) => self.lines.extend(l.lines()),
            G::MultiLineString(m) => m.0.iter().for_each(|l| self.lines.extend(l.lines())),
            G::GeometryCollection(c) => c.0.iter().for_each(|m| self.add(m, polys)),
            G::Polygon(_) | G::MultiPolygon(_) | G::Rect(_) | G::Triangle(_) => polygons(g, polys),
        }
    }

    fn intersection(&self, o: &Parts) -> Parts {
        let mut out = Parts {
            areas: self.areas.intersection(&o.areas),
            ..Parts::default()
        };
        // curves against the other's areas and curves
        out.lines.extend(clip(&self.lines, &o.areas, false));
        out.lines.extend(clip(&o.lines, &self.areas, false));
        let o_line_queries = self.lines.len().saturating_add(self.points.len());
        let o_line_index = LineIndex::build_for_queries(&o.lines, o_line_queries);
        if !self.lines.is_empty() && !o.lines.is_empty() {
            intersect_lines(&self.lines, &o.lines, &o_line_index, &mut out);
        }
        // points on the other geometry
        if !self.points.is_empty() {
            let o_pt_index = PointHitIndex::new(
                &o.areas,
                &o.lines,
                Some(&o_line_index),
                &o.points,
                self.points.len(),
            );
            let mut stack = Vec::new();
            out.points.extend(
                self.points
                    .iter()
                    .copied()
                    .filter(|&p| o_pt_index.intersects_point(p, &mut stack)),
            );
        }
        if !o.points.is_empty() {
            let s_pt_index =
                PointHitIndex::new(&self.areas, &self.lines, None, &self.points, o.points.len());
            let mut stack = Vec::new();
            out.points.extend(
                o.points
                    .iter()
                    .copied()
                    .filter(|&p| s_pt_index.intersects_point(p, &mut stack)),
            );
        }
        out
    }

    fn union(mut self, o: Parts) -> Parts {
        self.areas = union_all(self.areas.0.into_iter().chain(o.areas.0).collect());
        // shared stretches once
        let more = subtract_lines(&o.lines, &self.lines);
        self.lines.extend(more);
        self.points.extend(o.points);
        self
    }

    /// `self` minus `o`: removing a lower-dimension part changes nothing (the result is
    /// closed), so only parts of the same or a higher dimension subtract.
    fn difference(&self, o: &Parts) -> Parts {
        let areas = if o.areas.0.is_empty() {
            self.areas.clone()
        } else {
            self.areas.difference(&o.areas)
        };
        let clipped = clip(&self.lines, &o.areas, true);
        let o_line_queries = clipped.len().saturating_add(self.points.len());
        let o_line_index = LineIndex::build_for_queries(&o.lines, o_line_queries);
        let lines = subtract_lines_with_index(&clipped, &o.lines, &o_line_index);
        let points = if self.points.is_empty() {
            Vec::new()
        } else {
            let o_pt_index = PointHitIndex::new(
                &o.areas,
                &o.lines,
                Some(&o_line_index),
                &o.points,
                self.points.len(),
            );
            let mut stack = Vec::new();
            self.points
                .iter()
                .copied()
                .filter(|&p| !o_pt_index.intersects_point(p, &mut stack))
                .collect()
        };
        Parts {
            points,
            lines,
            areas,
        }
    }

    /// The simplest geometry of the parts: curves outside the areas, points outside
    /// both, no repeated points (`None`: nothing).
    fn assemble(self) -> Option<Geometry<f64>> {
        let areas = self.areas;
        let lines = merge(clip(&self.lines, &areas, true));
        let points: Vec<Coord<f64>> = if self.points.is_empty() {
            Vec::new()
        } else {
            let line_segs: Vec<Line<f64>> = lines.iter().flat_map(|l| l.lines()).collect();
            let hit_index = PointHitIndex::new(&areas, &line_segs, None, &[], self.points.len());
            let mut stack = Vec::new();
            let mut out_points: Vec<Coord<f64>> = Vec::new();
            if self.points.len() >= INDEX_MIN_ITEMS {
                let mut seen: FxHashSet<(u64, u64)> =
                    FxHashSet::with_capacity_and_hasher(self.points.len(), Default::default());
                for p in self.points {
                    if !p.x.is_nan() && !p.y.is_nan() && !seen.insert(coord_key(p)) {
                        continue;
                    }
                    if !hit_index.intersects_point(p, &mut stack) {
                        out_points.push(p);
                    }
                }
            } else {
                for p in self.points {
                    if !out_points.contains(&p) && !hit_index.intersects_point(p, &mut stack) {
                        out_points.push(p);
                    }
                }
            }
            out_points
        };
        let mut members: Vec<Geometry<f64>> = Vec::new();
        match areas.0.len() {
            0 => {}
            1 => members.push(Geometry::Polygon(areas.0[0].clone())),
            _ => members.push(Geometry::MultiPolygon(areas)),
        }
        match lines.len() {
            0 => {}
            1 => members.push(Geometry::LineString(lines[0].clone())),
            _ => members.push(Geometry::MultiLineString(MultiLineString(lines))),
        }
        match points.len() {
            0 => {}
            1 => members.push(Geometry::Point(Point(points[0]))),
            _ => members.push(Geometry::MultiPoint(MultiPoint(
                points.into_iter().map(Point).collect(),
            ))),
        }
        match members.len() {
            0 => None,
            1 => members.pop(),
            _ => Some(Geometry::GeometryCollection(GeometryCollection(members))),
        }
    }
}

fn intersect_lines(a: &[Line<f64>], b: &[Line<f64>], b_index: &LineIndex, out: &mut Parts) {
    let mut record = |s: Line<f64>, t: Line<f64>| match line_intersection(s, t) {
        Some(LineIntersection::SinglePoint { intersection, .. }) => out.points.push(intersection),
        Some(LineIntersection::Collinear { intersection }) => out.lines.push(intersection),
        None => {}
    };
    if let Some(tree) = &b_index.tree {
        let mut stack = Vec::new();
        let mut hits = Vec::new();
        for s in a {
            if !line_is_finite(s) {
                let sb = s.bounding_rect();
                for t in b {
                    if sb.intersects(&t.bounding_rect()) {
                        record(*s, *t);
                    }
                }
                continue;
            }
            let sb = line_bbox(s);
            hits.clear();
            rtree_search_into(tree, sb.0, sb.1, sb.2, sb.3, &mut stack, &mut hits);
            hits.sort_unstable();
            for &j in &hits {
                record(*s, b[j as usize]);
            }
        }
        return;
    }
    for s in a {
        let sb = s.bounding_rect();
        for t in b {
            if sb.intersects(&t.bounding_rect()) {
                record(*s, *t);
            }
        }
    }
}

fn union_all(polys: Vec<Polygon<f64>>) -> MultiPolygon<f64> {
    match polys.len() {
        0 => MultiPolygon(vec![]),
        1 => MultiPolygon(polys),
        _ => unary_union(&polys),
    }
}

/// The parts of the segments inside (`invert`: outside) the areas.
fn clip(lines: &[Line<f64>], areas: &MultiPolygon<f64>, invert: bool) -> Vec<Line<f64>> {
    if lines.is_empty() {
        return Vec::new();
    }
    if areas.0.is_empty() {
        return if invert { lines.to_vec() } else { Vec::new() };
    }
    let ls = MultiLineString(
        lines
            .iter()
            .map(|l| LineString(vec![l.start, l.end]))
            .collect(),
    );
    areas
        .clip(&ls, invert)
        .0
        .iter()
        .flat_map(|l| l.lines())
        .collect()
}

fn keep_non_degenerate(a: &[Line<f64>]) -> Vec<Line<f64>> {
    a.iter()
        .copied()
        .filter(|s| {
            let len2 = (s.end.x - s.start.x).powi(2) + (s.end.y - s.start.y).powi(2);
            len2 != 0.0
        })
        .collect()
}

#[inline]
fn push_collinear_cut(s: Line<f64>, len2: f64, t: Line<f64>, cut: &mut Vec<(f64, f64)>) {
    if let Some(LineIntersection::Collinear { intersection }) = line_intersection(s, t) {
        let at = |c: Coord<f64>| {
            ((c.x - s.start.x) * (s.end.x - s.start.x) + (c.y - s.start.y) * (s.end.y - s.start.y))
                / len2
        };
        let (u, v) = (at(intersection.start), at(intersection.end));
        cut.push((u.min(v).clamp(0.0, 1.0), u.max(v).clamp(0.0, 1.0)));
    }
}

fn emit_uncut_pieces(s: Line<f64>, cut: &mut [(f64, f64)], out: &mut Vec<Line<f64>>) {
    cut.sort_by(|x, y| x.0.total_cmp(&y.0));
    let point = |t: f64| Coord {
        x: s.start.x + (s.end.x - s.start.x) * t,
        y: s.start.y + (s.end.y - s.start.y) * t,
    };
    let mut from = 0.0;
    for &(u, v) in cut.iter() {
        if u > from {
            out.push(Line::new(point(from), point(u)));
        }
        from = from.max(v);
    }
    if from < 1.0 {
        out.push(Line::new(
            if from == 0.0 { s.start } else { point(from) },
            s.end,
        ));
    }
}

fn subtract_one_line_brute(
    s: Line<f64>,
    len2: f64,
    b: &[Line<f64>],
    cut: &mut Vec<(f64, f64)>,
    out: &mut Vec<Line<f64>>,
) {
    let sb = s.bounding_rect();
    cut.clear();
    for t in b {
        if sb.intersects(&t.bounding_rect()) {
            push_collinear_cut(s, len2, *t, cut);
        }
    }
    emit_uncut_pieces(s, cut, out);
}

fn subtract_lines_brute(a: &[Line<f64>], b: &[Line<f64>]) -> Vec<Line<f64>> {
    let mut out = Vec::new();
    let mut cut: Vec<(f64, f64)> = Vec::new();
    for s in a {
        let len2 = (s.end.x - s.start.x).powi(2) + (s.end.y - s.start.y).powi(2);
        if len2 == 0.0 {
            continue;
        }
        subtract_one_line_brute(*s, len2, b, &mut cut, &mut out);
    }
    out
}

fn subtract_lines_with_index(
    a: &[Line<f64>],
    b: &[Line<f64>],
    b_index: &LineIndex,
) -> Vec<Line<f64>> {
    if a.is_empty() {
        return Vec::new();
    }
    if b.is_empty() {
        return keep_non_degenerate(a);
    }
    let Some(tree) = &b_index.tree else {
        return subtract_lines_brute(a, b);
    };
    let mut out = Vec::new();
    let mut cut: Vec<(f64, f64)> = Vec::new();
    let mut stack = Vec::new();
    let mut hits = Vec::new();
    for s in a {
        let len2 = (s.end.x - s.start.x).powi(2) + (s.end.y - s.start.y).powi(2);
        if len2 == 0.0 {
            continue;
        }
        if !line_is_finite(s) {
            subtract_one_line_brute(*s, len2, b, &mut cut, &mut out);
            continue;
        }
        let sb = line_bbox(s);
        hits.clear();
        rtree_search_into(tree, sb.0, sb.1, sb.2, sb.3, &mut stack, &mut hits);
        hits.sort_unstable();
        cut.clear();
        for &j in &hits {
            push_collinear_cut(*s, len2, b[j as usize], &mut cut);
        }
        emit_uncut_pieces(*s, &mut cut, &mut out);
    }
    out
}

/// The segments `a` minus the parts they share with segments `b` (collinear overlaps;
/// crossings remove single points, which changes nothing).
fn subtract_lines(a: &[Line<f64>], b: &[Line<f64>]) -> Vec<Line<f64>> {
    if a.is_empty() {
        return Vec::new();
    }
    if b.is_empty() {
        return keep_non_degenerate(a);
    }
    let b_index = LineIndex::build_for_queries(b, a.len());
    subtract_lines_with_index(a, b, &b_index)
}

/// Segments joined into line strings where one ends where the next starts.
fn merge(segs: Vec<Line<f64>>) -> Vec<LineString<f64>> {
    let mut out: Vec<LineString<f64>> = Vec::new();
    for s in segs {
        if s.start == s.end {
            continue;
        }
        match out.last_mut() {
            Some(l) if l.0.last() == Some(&s.start) => l.0.push(s.end),
            _ => out.push(LineString(vec![s.start, s.end])),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Relation;
    use crate::ops::relate::relation;

    fn g(s: &str) -> Geom {
        crate::ops::wkt(s)
    }

    fn check(a: &str, b: &str, op: Overlay, want: &str) {
        let r = overlay(&g(a), &g(b), op).unwrap();
        if want.ends_with("EMPTY") {
            assert!(r.empty, "{op:?}({a}, {b}) = {:?}", r.g);
            let t = match want {
                "POINT EMPTY" => GeomType::Point,
                "LINESTRING EMPTY" => GeomType::LineString,
                _ => GeomType::Polygon,
            };
            assert_eq!(r.declared, t, "{op:?}({a}, {b})");
            return;
        }
        assert!(
            relation(&r, &g(want), Relation::SfEquals).unwrap(),
            "{op:?}({a}, {b}) = {:?}, want {want}",
            r.g
        );
    }

    const GA: &str = "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))";
    const GB: &str = "POLYGON((5 5, 15 5, 15 15, 5 15, 5 5))";
    const GC: &str = "POLYGON((10 0, 20 0, 20 10, 10 10, 10 0))";
    use Overlay::*;

    #[test]
    fn areas() {
        check(GA, GB, Intersection, "POLYGON((5 5,10 5,10 10,5 10,5 5))");
        check(GA, GC, Union, "POLYGON((0 0,20 0,20 10,0 10,0 0))");
        check(
            GA,
            GB,
            Difference,
            "POLYGON((0 0,10 0,10 5,5 5,5 10,0 10,0 0))",
        );
        check(
            GA,
            GB,
            SymDifference,
            "MULTIPOLYGON(((0 0,10 0,10 5,5 5,5 10,0 10,0 0)),((10 5,15 5,15 15,5 15,5 10,10 10,10 5)))",
        );
        check(
            GA,
            "POLYGON((30 30, 31 30, 31 31, 30 30))",
            Intersection,
            "POLYGON EMPTY",
        );
        check(GA, GA, Difference, "POLYGON EMPTY");
    }

    #[test]
    fn input_vertices_come_back_exactly() {
        let a = "POLYGON((-83.6 34.1, -83.2 34.1, -83.2 34.5, -83.6 34.5, -83.6 34.1))";
        let b = "POLYGON((-83.6 34.1, -83.4 34.1, -83.4 34.3, -83.6 34.3, -83.6 34.1))";
        for op in [Union, Intersection, Difference] {
            let r = overlay(&g(a), &g(b), op).unwrap();
            for c in georust::CoordsIter::coords_iter(&r.g) {
                for v in [c.x, c.y] {
                    assert_eq!((v * 10.0).round() / 10.0, v, "{op:?}: {:?}", r.g);
                }
            }
        }
    }

    #[test]
    fn mixed_dimensions() {
        check(GA, "POINT(2 2)", Intersection, "POINT(2 2)");
        check(GA, "POINT(20 20)", Intersection, "POINT EMPTY");
        check("POINT(2 2)", GA, Difference, "POINT EMPTY");
        check(GA, "POINT(2 2)", Difference, GA);
        check(
            GA,
            "POINT(20 20)",
            Union,
            &format!("GEOMETRYCOLLECTION({GA}, POINT(20 20))"),
        );
        check(GA, "POINT(2 2)", Union, GA);
        check(
            GA,
            "LINESTRING(-5 5, 5 5)",
            Intersection,
            "LINESTRING(0 5, 5 5)",
        );
        check(
            "LINESTRING(-5 5, 5 5)",
            GA,
            Difference,
            "LINESTRING(-5 5, 0 5)",
        );
        check(
            GA,
            "LINESTRING(-5 5, 5 5)",
            SymDifference,
            &format!("GEOMETRYCOLLECTION({GA}, LINESTRING(-5 5, 0 5))"),
        );
        check(
            "LINESTRING(20 20, 30 30)",
            GA,
            Intersection,
            "LINESTRING EMPTY",
        );
    }

    #[test]
    fn curves() {
        let (x1, x2) = ("LINESTRING(0 0, 2 2)", "LINESTRING(0 2, 2 0)");
        check(x1, x2, Intersection, "POINT(1 1)");
        check(x1, x2, Union, "MULTILINESTRING((0 0, 2 2),(0 2, 2 0))");
        check(x1, x2, Difference, x1);
        let (s1, s2) = ("LINESTRING(0 0, 2 0)", "LINESTRING(1 0, 3 0)");
        check(s1, s2, Intersection, "LINESTRING(1 0, 2 0)");
        check(s1, s2, Difference, "LINESTRING(0 0, 1 0)");
        check(
            s1,
            s2,
            SymDifference,
            "MULTILINESTRING((0 0, 1 0),(2 0, 3 0))",
        );
        check(s1, s2, Union, "LINESTRING(0 0, 3 0)");
        check(s1, s1, Difference, "LINESTRING EMPTY");
    }

    #[test]
    fn points() {
        let (m1, m2) = ("MULTIPOINT((1 1),(2 2))", "MULTIPOINT((2 2),(3 3))");
        check(m1, m2, Intersection, "POINT(2 2)");
        check(m1, m2, Union, "MULTIPOINT((1 1),(2 2),(3 3))");
        check(m1, m2, Difference, "POINT(1 1)");
        check(m1, m2, SymDifference, "MULTIPOINT((1 1),(3 3))");
        check(
            "POINT(1 0)",
            "LINESTRING(0 0, 2 0)",
            Intersection,
            "POINT(1 0)",
        );
    }

    #[test]
    fn crs_and_empties() {
        let mars = crate::ops::wkt(&format!("<http://example.org/crs/mars> {}", GA));
        assert!(overlay(&mars, &g(GB), Intersection).is_err());
        assert!(overlay(&mars, &mars, Intersection).is_ok());
        check(GA, "POLYGON EMPTY", Union, GA);
        check(GA, "POLYGON EMPTY", Intersection, "POLYGON EMPTY");
        check("POLYGON EMPTY", GA, Difference, "POLYGON EMPTY");
    }

    // ---- Brute-force reference oracles (exact pre-indexing semantics) ----

    fn oracle_parts_geometry(p: &Parts) -> Geometry<f64> {
        let mut gs: Vec<Geometry<f64>> = Vec::new();
        if !p.areas.0.is_empty() {
            gs.push(Geometry::MultiPolygon(p.areas.clone()));
        }
        gs.extend(p.lines.iter().map(|l| Geometry::Line(*l)));
        gs.extend(p.points.iter().map(|pt| Geometry::Point(Point(*pt))));
        Geometry::GeometryCollection(GeometryCollection(gs))
    }

    fn oracle_parts_intersection(a: &Parts, b: &Parts) -> Parts {
        let mut out = Parts {
            areas: a.areas.intersection(&b.areas),
            ..Parts::default()
        };
        out.lines.extend(clip(&a.lines, &b.areas, false));
        out.lines.extend(clip(&b.lines, &a.areas, false));
        for s in &a.lines {
            let sb = s.bounding_rect();
            for t in &b.lines {
                if sb.intersects(&t.bounding_rect()) {
                    match line_intersection(*s, *t) {
                        Some(LineIntersection::SinglePoint { intersection, .. }) => {
                            out.points.push(intersection);
                        }
                        Some(LineIntersection::Collinear { intersection }) => {
                            out.lines.push(intersection);
                        }
                        None => {}
                    }
                }
            }
        }
        let (ga, gb) = (oracle_parts_geometry(a), oracle_parts_geometry(b));
        out.points
            .extend(a.points.iter().filter(|p| gb.intersects(&Point(**p))));
        out.points
            .extend(b.points.iter().filter(|p| ga.intersects(&Point(**p))));
        out
    }

    fn oracle_parts_union(mut a: Parts, b: Parts) -> Parts {
        a.areas = union_all(a.areas.0.into_iter().chain(b.areas.0).collect());
        let more = subtract_lines_brute(&b.lines, &a.lines);
        a.lines.extend(more);
        a.points.extend(b.points);
        a
    }

    fn oracle_parts_difference(a: &Parts, b: &Parts) -> Parts {
        let areas = if b.areas.0.is_empty() {
            a.areas.clone()
        } else {
            a.areas.difference(&b.areas)
        };
        let lines = subtract_lines_brute(&clip(&a.lines, &b.areas, true), &b.lines);
        let gb = oracle_parts_geometry(b);
        Parts {
            points: a
                .points
                .iter()
                .copied()
                .filter(|p| !gb.intersects(&Point(*p)))
                .collect(),
            lines,
            areas,
        }
    }

    fn oracle_parts_assemble(p: Parts) -> Option<Geometry<f64>> {
        let areas = p.areas;
        let lines = merge(clip(&p.lines, &areas, true));
        let kept = Parts {
            areas: areas.clone(),
            lines: lines.iter().flat_map(|l| l.lines()).collect(),
            ..Parts::default()
        };
        let g = oracle_parts_geometry(&kept);
        let mut points: Vec<Coord<f64>> = Vec::new();
        for pt in p.points {
            if !points.contains(&pt) && !g.intersects(&Point(pt)) {
                points.push(pt);
            }
        }
        let mut members: Vec<Geometry<f64>> = Vec::new();
        match areas.0.len() {
            0 => {}
            1 => members.push(Geometry::Polygon(areas.0[0].clone())),
            _ => members.push(Geometry::MultiPolygon(areas)),
        }
        match lines.len() {
            0 => {}
            1 => members.push(Geometry::LineString(lines[0].clone())),
            _ => members.push(Geometry::MultiLineString(MultiLineString(lines))),
        }
        match points.len() {
            0 => {}
            1 => members.push(Geometry::Point(Point(points[0]))),
            _ => members.push(Geometry::MultiPoint(MultiPoint(
                points.into_iter().map(Point).collect(),
            ))),
        }
        match members.len() {
            0 => None,
            1 => members.pop(),
            _ => Some(Geometry::GeometryCollection(GeometryCollection(members))),
        }
    }

    fn oracle_snap_to_inputs(out: &mut Geometry<f64>, a: &Geometry<f64>, b: &Geometry<f64>) {
        use georust::{CoordsIter, MapCoordsInPlace};
        let mut inputs: Vec<Coord<f64>> = a.coords_iter().chain(b.coords_iter()).collect();
        inputs.sort_by(|p, q| p.x.total_cmp(&q.x));
        let tol = |v: f64| 1e-9 * v.abs().max(1.0);
        out.map_coords_in_place(|c| {
            let t = tol(c.x).max(tol(c.y));
            let from = inputs.partition_point(|p| p.x < c.x - t);
            inputs[from..]
                .iter()
                .take_while(|p| p.x <= c.x + t)
                .find(|p| (p.y - c.y).abs() <= t)
                .copied()
                .unwrap_or(c)
        });
    }

    fn oracle_overlay(a: &Geom, b: &Geom, op: Overlay) -> Result<Geom, OpError> {
        let b = in_crs(b, &a.crs)?;
        let (pa, pb) = (Parts::of(&a.g), Parts::of(&b.g));
        let out = guarded(op.name(), || match op {
            Overlay::Intersection => oracle_parts_intersection(&pa, &pb),
            Overlay::Union => oracle_parts_union(pa, pb.clone()),
            Overlay::Difference => oracle_parts_difference(&pa, &pb),
            Overlay::SymDifference => oracle_parts_union(
                oracle_parts_difference(&pa, &pb),
                oracle_parts_difference(&pb, &pa),
            ),
        })?;
        let (da, db) = (a.dim().max(0), b.dim().max(0));
        let empty_dim = match op {
            Overlay::Intersection => da.min(db),
            Overlay::Difference => da,
            Overlay::Union | Overlay::SymDifference => da.max(db),
        };
        Ok(match oracle_parts_assemble(out) {
            Some(mut geom) => {
                oracle_snap_to_inputs(&mut geom, &a.g, &b.g);
                made(a, geom)
            }
            None => Geom::empty(
                a.crs.clone(),
                match empty_dim {
                    0 => GeomType::Point,
                    1 => GeomType::LineString,
                    _ => GeomType::Polygon,
                },
            ),
        })
    }

    fn oracle_union_many(gs: &[&Geom]) -> Result<Option<Geom>, OpError> {
        let Some(first) = gs.first() else {
            return Ok(None);
        };
        let mut acc = Parts::default();
        let mut polys = Vec::new();
        let mut inputs = Vec::with_capacity(gs.len());
        for g in gs {
            let g = in_crs(g, &first.crs)?;
            let mut p = Parts::default();
            p.add(&g.g, &mut polys);
            let more = subtract_lines_brute(&p.lines, &acc.lines);
            acc.lines.extend(more);
            acc.points.extend(p.points);
            inputs.push(g.into_owned().g);
        }
        acc.areas = guarded("union", || union_all(polys))?;
        let dim = gs.iter().map(|g| g.dim()).max().unwrap_or(-1);
        Ok(Some(
            match guarded("union", || oracle_parts_assemble(acc))? {
                Some(mut geom) => {
                    let inputs = Geometry::GeometryCollection(GeometryCollection(inputs));
                    oracle_snap_to_inputs(
                        &mut geom,
                        &inputs,
                        &Geometry::GeometryCollection(GeometryCollection(vec![])),
                    );
                    made(first, geom)
                }
                None => Geom::empty(
                    first.crs.clone(),
                    match dim {
                        -1 => GeomType::GeometryCollection,
                        0 => GeomType::Point,
                        1 => GeomType::LineString,
                        _ => GeomType::Polygon,
                    },
                ),
            },
        ))
    }

    fn assert_coord_bits_eq(got: Coord<f64>, want: Coord<f64>, ctx: &str) {
        assert_eq!(
            (got.x.to_bits(), got.y.to_bits()),
            (want.x.to_bits(), want.y.to_bits()),
            "{ctx}: coord mismatch got=({:?}, {:?}) want=({:?}, {:?})",
            got.x,
            got.y,
            want.x,
            want.y
        );
    }

    fn assert_geom_bits_eq(got: &Geometry<f64>, want: &Geometry<f64>, ctx: &str) {
        use georust::CoordsIter;
        assert_eq!(
            std::mem::discriminant(got),
            std::mem::discriminant(want),
            "{ctx}: geometry kind mismatch got={got:?} want={want:?}"
        );
        match (got, want) {
            (Geometry::GeometryCollection(a), Geometry::GeometryCollection(b)) => {
                assert_eq!(a.0.len(), b.0.len(), "{ctx}: collection len mismatch");
                for (i, (ga, gb)) in a.0.iter().zip(&b.0).enumerate() {
                    assert_geom_bits_eq(ga, gb, &format!("{ctx}[{i}]"));
                }
            }
            (Geometry::MultiLineString(a), Geometry::MultiLineString(b)) => {
                assert_eq!(a.0.len(), b.0.len(), "{ctx}: multilinestring len mismatch");
                for (i, (la, lb)) in a.0.iter().zip(&b.0).enumerate() {
                    assert_eq!(
                        la.0.len(),
                        lb.0.len(),
                        "{ctx}: linestring[{i}] len mismatch"
                    );
                    for (j, (&ca, &cb)) in la.0.iter().zip(&lb.0).enumerate() {
                        assert_coord_bits_eq(ca, cb, &format!("{ctx}[{i}][{j}]"));
                    }
                }
            }
            (Geometry::MultiPoint(a), Geometry::MultiPoint(b)) => {
                assert_eq!(a.0.len(), b.0.len(), "{ctx}: multipoint len mismatch");
                for (i, (pa, pb)) in a.0.iter().zip(&b.0).enumerate() {
                    assert_coord_bits_eq(pa.0, pb.0, &format!("{ctx}[{i}]"));
                }
            }
            _ => {
                let a: Vec<_> = got.coords_iter().collect();
                let b: Vec<_> = want.coords_iter().collect();
                assert_eq!(a.len(), b.len(), "{ctx}: coord count mismatch");
                for (i, (&ca, &cb)) in a.iter().zip(&b).enumerate() {
                    assert_coord_bits_eq(ca, cb, &format!("{ctx}[{i}]"));
                }
            }
        }
    }

    fn geom_from(g: Geometry<f64>) -> Geom {
        Geom::from_geometry(crate::crs::CrsRef::Known(crate::crs::CRS84), g)
    }

    fn assert_overlay_parity(a: &Geom, b: &Geom, ctx: &str) {
        for op in [Intersection, Union, Difference, SymDifference] {
            let got = overlay(a, b, op).unwrap();
            let want = oracle_overlay(a, b, op).unwrap();
            assert_eq!(got.empty, want.empty, "{ctx} {op:?}: empty mismatch");
            assert_eq!(
                got.declared, want.declared,
                "{ctx} {op:?}: declared mismatch"
            );
            assert_eq!(got.crs, want.crs, "{ctx} {op:?}: crs mismatch");
            assert_geom_bits_eq(&got.g, &want.g, &format!("{ctx} {op:?}"));
        }
    }

    fn rect_poly(x0: f64, y0: f64, x1: f64, y1: f64) -> Polygon<f64> {
        Polygon::new(
            LineString(vec![
                Coord { x: x0, y: y0 },
                Coord { x: x1, y: y0 },
                Coord { x: x1, y: y1 },
                Coord { x: x0, y: y1 },
                Coord { x: x0, y: y0 },
            ]),
            vec![],
        )
    }

    // ---- EXT-11 differential parity & edge-case tests ----

    #[test]
    fn ext11_line_overlay_parity_order_touching_collinear_degenerate() {
        // Construct >100 segments on each side (well above INDEX_MIN_ITEMS) exercising:
        // - exact original segment order (non-Hilbert interleaved indices)
        // - touching endpoints (both collinear and angled)
        // - partial, full, reversed, and multi-piece collinear overlaps
        // - vertical & horizontal collinear stacks (zero-width / zero-height bboxes)
        // - degenerate zero-length segments on both sides
        let mut ls_a = Vec::new();
        let mut ls_b = Vec::new();

        // Interleaved horizontal roads with overlaps, touches, and reversals
        for i in 0..40 {
            let y = f64::from(i) * 3.0;
            let base = f64::from((i * 17) % 40) * 10.0;
            ls_a.push(LineString(vec![
                Coord { x: base, y },
                Coord { x: base + 10.0, y },
            ]));
            // partial overlap + touching segment + reversed overlap
            ls_b.push(LineString(vec![
                Coord { x: base + 2.0, y },
                Coord { x: base + 5.0, y },
            ]));
            ls_b.push(LineString(vec![
                Coord { x: base + 10.0, y },
                Coord { x: base + 14.0, y },
            ]));
            if i % 3 == 0 {
                ls_b.push(LineString(vec![
                    Coord { x: base + 9.0, y },
                    Coord { x: base + 7.0, y },
                ]));
            }
        }
        // Vertical collinear stack all sharing x = 50.0
        for i in 0..30 {
            let y0 = f64::from(i) * 4.0;
            ls_a.push(LineString(vec![
                Coord { x: 50.0, y: y0 },
                Coord {
                    x: 50.0,
                    y: y0 + 3.0,
                },
            ]));
            ls_b.push(LineString(vec![
                Coord {
                    x: 50.0,
                    y: y0 + 1.0,
                },
                Coord {
                    x: 50.0,
                    y: y0 + 4.0,
                },
            ]));
        }
        // Diagonal crossings + T-junctions
        for i in 0..30 {
            let x = f64::from(i) * 5.0;
            ls_a.push(LineString(vec![
                Coord { x, y: -20.0 },
                Coord {
                    x: x + 4.0,
                    y: 120.0,
                },
            ]));
            ls_b.push(LineString(vec![
                Coord {
                    x: x + 2.0,
                    y: -10.0,
                },
                Coord {
                    x: x + 2.0,
                    y: 130.0,
                },
            ]));
        }
        // Degenerate zero-length segments on both sides (touching interior and endpoints)
        for i in 0..10 {
            let y = f64::from(i) * 3.0;
            let base = f64::from((i * 17) % 40) * 10.0;
            ls_a.push(LineString(vec![
                Coord { x: base + 4.0, y },
                Coord { x: base + 4.0, y },
            ]));
            ls_b.push(LineString(vec![
                Coord { x: base + 6.0, y },
                Coord { x: base + 6.0, y },
            ]));
        }

        let a = geom_from(Geometry::MultiLineString(MultiLineString(ls_a)));
        let b = geom_from(Geometry::MultiLineString(MultiLineString(ls_b)));
        assert_overlay_parity(&a, &b, "ext11_lines");
    }

    #[test]
    fn ext11_mixed_points_lines_areas_parity() {
        let mut polys_a = Vec::new();
        let mut polys_b = Vec::new();
        let mut lines_a = Vec::new();
        let mut lines_b = Vec::new();
        let mut pts_a = Vec::new();
        let mut pts_b = Vec::new();

        for i in 0..24 {
            let x = f64::from(i) * 4.0;
            polys_a.push(rect_poly(x, 0.0, x + 2.0, 2.0));
            polys_b.push(rect_poly(x + 1.0, 1.0, x + 3.0, 3.0));
            lines_a.push(LineString(vec![
                Coord { x, y: 5.0 },
                Coord { x: x + 3.0, y: 8.0 },
            ]));
            lines_b.push(LineString(vec![
                Coord { x: x + 1.0, y: 8.0 },
                Coord { x: x + 2.0, y: 5.0 },
            ]));
            // Points inside areas, on area boundaries, on lines, shared, and disjoint
            pts_a.push(Point::new(x + 1.5, 1.5));
            pts_a.push(Point::new(x + 1.0, 1.0));
            pts_a.push(Point::new(x + 1.5, 6.5));
            pts_a.push(Point::new(x + 0.25, 12.0));
            pts_a.push(Point::new(x + 0.25, 12.0)); // duplicate
            pts_b.push(Point::new(x + 0.5, 0.5));
            pts_b.push(Point::new(x + 0.25, 12.0));
            pts_b.push(Point::new(x + 3.5, 15.0));
        }
        // Signed-zero points
        pts_a.push(Point::new(-0.0, 20.0));
        pts_a.push(Point::new(0.0, 20.0));
        pts_b.push(Point::new(0.0, 20.0));

        let a = geom_from(Geometry::GeometryCollection(GeometryCollection(vec![
            Geometry::MultiPolygon(MultiPolygon(polys_a)),
            Geometry::MultiLineString(MultiLineString(lines_a)),
            Geometry::MultiPoint(MultiPoint(pts_a)),
        ])));
        let b = geom_from(Geometry::GeometryCollection(GeometryCollection(vec![
            Geometry::MultiPolygon(MultiPolygon(polys_b)),
            Geometry::MultiLineString(MultiLineString(lines_b)),
            Geometry::MultiPoint(MultiPoint(pts_b)),
        ])));
        assert_overlay_parity(&a, &b, "ext11_mixed");
    }

    #[test]
    fn ext11_union_many_dynamic_index_parity_and_crs() {
        // 300 individual single-segment LineStrings (forces multiple Bentley-Saxe tier
        // compactions: 64 -> 128 -> 256 + tail) plus overlaps, touches, degenerates,
        // points, and polygons.
        let mut geoms: Vec<Geom> = Vec::new();
        for i in 0..300usize {
            let lane = (i % 15) as f64;
            let x0 = ((i * 7) % 30) as f64;
            let x1 = x0 + 3.0;
            let ls = if i % 29 == 0 {
                // degenerate zero-length segment
                LineString(vec![Coord { x: x0, y: lane }, Coord { x: x0, y: lane }])
            } else if i % 5 == 0 {
                // reversed collinear segment
                LineString(vec![Coord { x: x1, y: lane }, Coord { x: x0, y: lane }])
            } else {
                LineString(vec![Coord { x: x0, y: lane }, Coord { x: x1, y: lane }])
            };
            geoms.push(geom_from(Geometry::LineString(ls)));
        }
        // Also mix in multi-segment batches, points, and polygons
        let batch: Vec<LineString<f64>> = (0..80)
            .map(|i| {
                let x = f64::from(i) * 0.5;
                LineString(vec![
                    Coord { x, y: 0.0 },
                    Coord {
                        x: x + 0.5,
                        y: 14.0,
                    },
                ])
            })
            .collect();
        geoms.push(geom_from(Geometry::MultiLineString(MultiLineString(batch))));
        geoms.push(geom_from(Geometry::Point(Point::new(1.0, 0.0))));
        geoms.push(geom_from(Geometry::Point(Point::new(100.0, 100.0))));
        geoms.push(geom_from(Geometry::Polygon(rect_poly(0.0, 0.0, 5.0, 5.0))));

        let refs: Vec<&Geom> = geoms.iter().collect();
        let got = union_many(&refs).unwrap().unwrap();
        let want = oracle_union_many(&refs).unwrap().unwrap();
        assert_eq!(got.empty, want.empty);
        assert_eq!(got.declared, want.declared);
        assert_eq!(got.crs, want.crs);
        assert_geom_bits_eq(&got.g, &want.g, "union_many_300");

        // CRS conversion in union_many: EPSG:4326 + WebMercator + CRS84
        let g4326 = crate::ops::wkt(
            "<http://www.opengis.net/def/crs/EPSG/0/4326> LINESTRING(10 20, 10 21)",
        );
        let gm =
            crate::ops::transform(&g4326, &crate::crs::CrsRef::Known(crate::crs::WEB_MERCATOR))
                .unwrap();
        let g84 = g("LINESTRING(20 10, 22 10)");
        let crs_refs = [&g4326, &gm, &g84];
        let got_crs = union_many(&crs_refs).unwrap().unwrap();
        let want_crs = oracle_union_many(&crs_refs).unwrap().unwrap();
        assert_eq!(got_crs.crs, want_crs.crs);
        assert_geom_bits_eq(&got_crs.g, &want_crs.g, "union_many_crs");

        // Unknown CRS error propagation
        let mars = crate::ops::wkt("<http://example.org/crs/mars> LINESTRING(0 0, 1 1)");
        assert!(union_many(&[&g84, &mars]).is_err());
    }

    #[test]
    fn ext11_randomized_differential_parity() {
        // Deterministic PRNG (xorshift64) so tests are 100% reproducible.
        struct Rng(u64);
        impl Rng {
            fn next_u64(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn coord(&mut self, grid: i32) -> Coord<f64> {
                let x = (self.next_u64() % (grid as u64)) as f64 * 0.5;
                let y = (self.next_u64() % (grid as u64)) as f64 * 0.5;
                Coord { x, y }
            }
        }
        let mut rng = Rng(0x5eed_c0de_1234_5678);
        for round in 0..20 {
            let mut la = Vec::new();
            let mut lb = Vec::new();
            let mut pa = Vec::new();
            let mut pb = Vec::new();
            for _ in 0..48 {
                let c0 = rng.coord(12);
                let c1 = rng.coord(12);
                la.push(LineString(vec![c0, c1]));
                let d0 = rng.coord(12);
                let d1 = rng.coord(12);
                lb.push(LineString(vec![d0, d1]));
            }
            for _ in 0..32 {
                pa.push(Point(rng.coord(12)));
                pb.push(Point(rng.coord(12)));
            }
            let a = geom_from(Geometry::GeometryCollection(GeometryCollection(vec![
                Geometry::MultiLineString(MultiLineString(la)),
                Geometry::MultiPoint(MultiPoint(pa)),
            ])));
            let b = geom_from(Geometry::GeometryCollection(GeometryCollection(vec![
                Geometry::MultiLineString(MultiLineString(lb)),
                Geometry::MultiPoint(MultiPoint(pb)),
            ])));
            assert_overlay_parity(&a, &b, &format!("rand_round_{round}"));
        }
    }

    // ---- Astra P3 vertex restoration differential parity & edge-case tests ----

    #[test]
    fn astra_p3_competing_near_vertices_exact_order_and_bits() {
        // Place >100 vertices on the same x-strip (x = 10.0 and x = 10.0 ± small offsets)
        // with competing near vertices within tolerance `t`, plus signed-zero coordinates,
        // and verify bit-exact parity with the oracle via BOTH `snap_to_inputs` and
        // direct `SnapRangeTree`.
        let mut pts_a = Vec::new();
        let mut pts_b = Vec::new();
        for i in 0..120 {
            let y = f64::from(i) * 1.0;
            pts_a.push(Point::new(10.0, y));
            // Competing vertex slightly larger x (within 1e-8 = 1e-9 * 10)
            pts_b.push(Point::new(10.0 + 4e-9, y + 3e-9));
            // Competing vertex slightly smaller x (within 1e-8)
            pts_b.push(Point::new(10.0 - 4e-9, y - 3e-9));
        }
        // Multiple candidates at identical x = 10.0, within y tolerance, in deliberate order
        let target_y = 50.0;
        let first_near = Coord {
            x: 10.0,
            y: target_y + 2e-9,
        };
        let second_near = Coord {
            x: 10.0,
            y: target_y + 1e-9,
        };
        // Insert first_near before second_near in `a`; stable sort must keep first_near earlier
        pts_a.insert(0, Point(first_near));
        pts_a.push(Point(second_near));

        // Signed-zero exact coordinate bits: (-0.0, 5.0) and (20.0, -0.0)
        pts_a.push(Point::new(-0.0, 5.0));
        pts_b.push(Point::new(0.0, 5.0));
        pts_a.push(Point::new(20.0, -0.0));
        pts_b.push(Point::new(20.0, 0.0));

        // Query points: perturbed near inputs, exact tolerance boundaries, new vertices,
        // and the `c.y == t` (`1e-9`) boundary.
        let mut queries = Vec::new();
        for i in 0..120 {
            let y = f64::from(i) * 1.0;
            queries.push(Point::new(10.0 + 1e-10, y + 1e-10));
            // New intersection vertex halfway between grid rows on the same x = 10.0 column
            queries.push(Point::new(10.0, y + 0.5));
        }
        // Query right on target_y: must pick the earliest in stable x-order (x = 10.0 - 4e-9)
        queries.push(Point::new(10.0, target_y));
        // Query whose x-window excludes 10.0 - 4e-9 so x = 10.0 candidates compete:
        // must pick `first_near` (earlier in stable order), NOT `second_near` (closer in y)!
        let t10 = snap_tol(10.0).max(snap_tol(target_y)); // 5e-8
        queries.push(Point::new(10.0 + t10 - 1e-9, target_y));
        // Signed-zero queries
        queries.push(Point::new(1e-12, 5.0 + 1e-12));
        queries.push(Point::new(20.0 + 1e-12, 1e-12));
        // Tricky `c.y == t` (1e-9) boundary
        pts_a.push(Point::new(0.0, -1e-25));
        queries.push(Point::new(0.0, 1e-9));
        // Relative tolerance at large coordinate scale (1e7 -> t = 1e-2)
        pts_a.push(Point::new(1e7, 2e7));
        queries.push(Point::new(1e7 + 0.015, 2e7 - 0.015)); // within t = 0.02
        queries.push(Point::new(1e7 + 0.025, 2e7)); // outside t = 0.02

        let ga = Geometry::MultiPoint(MultiPoint(pts_a));
        let gb = Geometry::MultiPoint(MultiPoint(pts_b));

        // Compare full `snap_to_inputs` against `oracle_snap_to_inputs`
        let mut got = Geometry::MultiPoint(MultiPoint(queries.clone()));
        let mut want = Geometry::MultiPoint(MultiPoint(queries.clone()));
        snap_to_inputs(&mut got, &ga, &gb);
        oracle_snap_to_inputs(&mut want, &ga, &gb);
        assert_geom_bits_eq(&got, &want, "snap_competing");

        // Also force `SnapRTree` directly (build_threshold = 0) and assert bit-exact parity
        use georust::CoordsIter;
        let mut inputs: Vec<Coord<f64>> = ga.coords_iter().chain(gb.coords_iter()).collect();
        inputs.sort_by(|p, q| p.x.total_cmp(&q.x));
        dedup_sorted_inputs(&mut inputs);
        let forced_tree = std::cell::OnceCell::new();
        forced_tree.set(SnapRTree::build(&inputs)).ok().unwrap();
        let linear_work = std::cell::Cell::new(usize::MAX / 2);
        let want_coords: Vec<Coord<f64>> = want.coords_iter().collect();
        for (idx, (q, want_c)) in queries.iter().zip(want_coords).enumerate() {
            let got_c = snap_coord_indexed(q.0, &inputs, &forced_tree, &linear_work, 0);
            assert_coord_bits_eq(got_c, want_c, &format!("forced_tree[{idx}]"));
        }

        // Verify signed-zero bit preservation explicitly
        let got_coords: Vec<Coord<f64>> = got.coords_iter().collect();
        let sz1 = got_coords[queries.len() - 5];
        assert_eq!(sz1.x.to_bits(), (-0.0f64).to_bits(), "expected -0.0 x");
        let sz2 = got_coords[queries.len() - 4];
        assert_eq!(sz2.y.to_bits(), (-0.0f64).to_bits(), "expected -0.0 y");
    }

    #[test]
    fn astra_p3_shuffled_aligned_polygon_grid_parity() {
        // Build a 4-column x 100-row aligned cadastral grid (all polygons share x = 0,1,2,3,4),
        // shuffle polygon order deterministically, and test both `snap_to_inputs` (perturbed
        // + new intersection vertices) and actual `overlay` / `union_many` parity.
        let mut polys = Vec::new();
        for col in 0..4 {
            for row in 0..100 {
                let x0 = f64::from(col);
                let y0 = f64::from(row) * 1.1;
                polys.push(rect_poly(x0, y0, x0 + 1.0, y0 + 1.1));
            }
        }
        // Deterministic Fisher-Yates shuffle
        let mut state: u64 = 0xdead_beef_cafe_babe;
        for i in (1..polys.len()).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let j = (state >> 33) as usize % (i + 1);
            polys.swap(i, j);
        }

        let (left, right) = polys.split_at(polys.len() / 2);
        let ga = Geometry::MultiPolygon(MultiPolygon(left.to_vec()));
        let gb = Geometry::MultiPolygon(MultiPolygon(right.to_vec()));

        // Perturb every vertex slightly within tolerance and inject new intersection points
        use georust::CoordsIter;
        let mut out_pts: Vec<Point<f64>> = ga
            .coords_iter()
            .chain(gb.coords_iter())
            .enumerate()
            .map(|(i, c)| {
                let dx = if i % 2 == 0 { 3e-10 } else { -3e-10 };
                let dy = if i % 3 == 0 { 2e-10 } else { -2e-10 };
                Point::new(c.x + dx, c.y + dy)
            })
            .collect();
        // Add new vertices sitting on the aligned columns but halfway between rows
        for col in 0..=4 {
            for row in 0..100 {
                out_pts.push(Point::new(f64::from(col), f64::from(row) * 1.1 + 0.55));
            }
        }

        let mut got = Geometry::MultiPoint(MultiPoint(out_pts.clone()));
        let mut want = Geometry::MultiPoint(MultiPoint(out_pts));
        snap_to_inputs(&mut got, &ga, &gb);
        oracle_snap_to_inputs(&mut want, &ga, &gb);
        assert_geom_bits_eq(&got, &want, "shuffled_aligned_grid_snap");

        // Also test full `overlay` parity on a smaller shuffled aligned grid
        let a_small = geom_from(Geometry::MultiPolygon(MultiPolygon(left[..40].to_vec())));
        let b_small = geom_from(Geometry::MultiPolygon(MultiPolygon(right[..40].to_vec())));
        assert_overlay_parity(&a_small, &b_small, "shuffled_aligned_grid_overlay");
    }

    // ---- Scaling / micro-benchmark tests (EXT-11 + Astra P3) ----

    #[test]
    fn perf_ext11_10k_sparse_road_overlay_and_agg_union() {
        // 10,000 disjoint/sparsely-crossing road segments on each side.
        // Without spatial indexing this is 100M segment-bbox checks per overlay (and ~50M
        // per aggUnion); with R-tree + Bentley-Saxe indexing it completes in milliseconds.
        let n = 10_000usize;
        let roads_a: Vec<LineString<f64>> = (0..n)
            .map(|i| {
                let x = (i as f64) * 10.0;
                let y = ((i % 100) as f64) * 10.0;
                LineString(vec![Coord { x, y }, Coord { x: x + 6.0, y }])
            })
            .collect();
        // Every 50th segment crosses a segment of `roads_a`; every 100th overlaps collinearly.
        let roads_b: Vec<LineString<f64>> = (0..n)
            .map(|i| {
                let x = (i as f64) * 10.0;
                let y = ((i % 100) as f64) * 10.0;
                if i % 100 == 0 {
                    LineString(vec![Coord { x: x + 2.0, y }, Coord { x: x + 8.0, y }])
                } else if i % 50 == 0 {
                    LineString(vec![
                        Coord {
                            x: x + 3.0,
                            y: y - 2.0,
                        },
                        Coord {
                            x: x + 3.0,
                            y: y + 2.0,
                        },
                    ])
                } else {
                    LineString(vec![
                        Coord { x, y: y + 5.0 },
                        Coord {
                            x: x + 6.0,
                            y: y + 5.0,
                        },
                    ])
                }
            })
            .collect();

        let ga = geom_from(Geometry::MultiLineString(MultiLineString(roads_a)));
        let gb = geom_from(Geometry::MultiLineString(MultiLineString(roads_b)));

        let t0 = std::time::Instant::now();
        let inter = overlay(&ga, &gb, Intersection).unwrap();
        let inter_ms = t0.elapsed().as_millis();

        let t1 = std::time::Instant::now();
        let diff = overlay(&ga, &gb, Difference).unwrap();
        let diff_ms = t1.elapsed().as_millis();

        let t_u = std::time::Instant::now();
        let uni = overlay(&ga, &gb, Union).unwrap();
        let union_ms = t_u.elapsed().as_millis();

        let t_sd = std::time::Instant::now();
        let sym = overlay(&ga, &gb, SymDifference).unwrap();
        let sym_ms = t_sd.elapsed().as_millis();

        // Expected intersection: 100 collinear overlaps + 100 crossing points
        match &inter.g {
            Geometry::GeometryCollection(gc) => {
                assert_eq!(gc.0.len(), 2);
                match (&gc.0[0], &gc.0[1]) {
                    (Geometry::MultiLineString(mls), Geometry::MultiPoint(mp)) => {
                        assert_eq!(mls.0.len(), 100);
                        assert_eq!(mp.0.len(), 100);
                    }
                    other => panic!("unexpected intersection members: {other:?}"),
                }
            }
            other => panic!("unexpected intersection geom: {other:?}"),
        }
        assert!(!diff.empty);
        assert!(!uni.empty);
        assert!(!sym.empty);

        // Sparse 10k points against 10k road segments (verifies PointHitIndex & dedup)
        let pts: Vec<Point<f64>> = (0..n)
            .map(|i| {
                let x = (i as f64) * 10.0 + 3.0;
                let y = ((i % 100) as f64) * 10.0 + if i % 10 == 0 { 0.0 } else { 2.5 };
                Point::new(x, y)
            })
            .collect();
        let gp = geom_from(Geometry::MultiPoint(MultiPoint(pts)));
        let t_pt = std::time::Instant::now();
        let pt_inter = overlay(&gp, &ga, Intersection).unwrap();
        let pt_ms = t_pt.elapsed().as_millis();
        match &pt_inter.g {
            Geometry::MultiPoint(mp) => assert_eq!(mp.0.len(), n / 10),
            other => panic!("unexpected point-line intersection: {other:?}"),
        }

        // Also test `union_many` across 10,000 individual 1-segment LineStrings
        let single_geoms: Vec<Geom> = (0..n)
            .map(|i| {
                let x = (i as f64) * 10.0;
                let y = ((i % 100) as f64) * 10.0;
                geom_from(Geometry::LineString(LineString(vec![
                    Coord { x, y },
                    Coord { x: x + 6.0, y },
                ])))
            })
            .collect();
        let refs: Vec<&Geom> = single_geoms.iter().collect();
        let t2 = std::time::Instant::now();
        let agg = union_many(&refs).unwrap().unwrap();
        let agg_ms = t2.elapsed().as_millis();

        match &agg.g {
            Geometry::MultiLineString(mls) => assert_eq!(mls.0.len(), n),
            other => panic!("unexpected union_many geom: {other:?}"),
        }

        eprintln!(
            "[perf_ext11_10k] intersection={inter_ms}ms difference={diff_ms}ms union={union_ms}ms symdiff={sym_ms}ms pt_line={pt_ms}ms union_many(10k)={agg_ms}ms"
        );
        // Generous ceiling to avoid CI flakiness while catching any regression back to O(N^2)
        assert!(inter_ms < 5_000, "10k intersection too slow: {inter_ms}ms");
        assert!(diff_ms < 5_000, "10k difference too slow: {diff_ms}ms");
        assert!(union_ms < 5_000, "10k union too slow: {union_ms}ms");
        assert!(sym_ms < 5_000, "10k symdiff too slow: {sym_ms}ms");
        assert!(pt_ms < 5_000, "10k point-line too slow: {pt_ms}ms");
        assert!(agg_ms < 5_000, "10k union_many too slow: {agg_ms}ms");
    }

    #[test]
    fn perf_astra_p3_10k_aligned_cadastral_snap() {
        // 10,000 vertices on 2 aligned vertical cadastral strips (x = 10.0 and x = 11.0),
        // shuffled in y order, plus an extreme outlier at (1e9, 1e9) to verify rank-Hilbert
        // immunity, plus 10,000 perturbed query vertices.
        // Without a 2D range index, each query linearly scans ~5,000 vertices on the same x
        // (~50M comparisons); with `SnapRTree`, it finishes in a few milliseconds.
        let rows = 5_000usize;
        let mut input_pts = Vec::with_capacity(rows * 2 + 1);
        for r in 0..rows {
            let y = (r as f64) * 1.3;
            input_pts.push(Point::new(10.0, y));
            input_pts.push(Point::new(11.0, y));
        }
        input_pts.push(Point::new(1e9, 1e9));
        // Shuffle input points deterministically so y is unsorted within each x column
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for i in (1..input_pts.len()).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let j = (state >> 33) as usize % (i + 1);
            input_pts.swap(i, j);
        }
        let queries: Vec<Point<f64>> = (0..rows)
            .flat_map(|r| {
                let y = (r as f64) * 1.3;
                [
                    Point::new(10.0 + 1e-11, y - 1e-11),
                    Point::new(11.0 - 1e-11, y + 1e-11),
                ]
            })
            .collect();

        let ga = Geometry::MultiPoint(MultiPoint(input_pts));
        let empty = Geometry::GeometryCollection(GeometryCollection(vec![]));
        let mut indexed_out = Geometry::MultiPoint(MultiPoint(queries.clone()));
        let t0 = std::time::Instant::now();
        snap_to_inputs(&mut indexed_out, &ga, &empty);
        let indexed_ms = t0.elapsed().as_millis();

        // Spot-check exact restoration on every vertex
        let Geometry::MultiPoint(mp) = &indexed_out else {
            panic!("expected MultiPoint");
        };
        for r in 0..rows {
            let y = (r as f64) * 1.3;
            assert_coord_bits_eq(mp.0[2 * r].0, Coord { x: 10.0, y }, "strip_col0");
            assert_coord_bits_eq(mp.0[2 * r + 1].0, Coord { x: 11.0, y }, "strip_col1");
        }

        // Compare timing against the brute-force oracle on the same 10k input
        let mut oracle_out = Geometry::MultiPoint(MultiPoint(queries));
        let t1 = std::time::Instant::now();
        oracle_snap_to_inputs(&mut oracle_out, &ga, &empty);
        let oracle_ms = t1.elapsed().as_millis();
        assert_geom_bits_eq(&indexed_out, &oracle_out, "10k_aligned_snap_parity");

        // Also test a 100x100 aligned grid (10,000 unique grid corners, shuffled)
        let mut grid_pts = Vec::with_capacity(10_000);
        for c in 0..100 {
            for r in 0..100 {
                grid_pts.push(Point::new(f64::from(c) * 2.5, f64::from(r) * 2.5));
            }
        }
        for i in (1..grid_pts.len()).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let j = (state >> 33) as usize % (i + 1);
            grid_pts.swap(i, j);
        }
        let grid_queries: Vec<Point<f64>> = grid_pts
            .iter()
            .map(|p| Point::new(p.x() + 1e-11, p.y() - 1e-11))
            .collect();
        let gg = Geometry::MultiPoint(MultiPoint(grid_pts));
        let mut grid_got = Geometry::MultiPoint(MultiPoint(grid_queries.clone()));
        let mut grid_want = Geometry::MultiPoint(MultiPoint(grid_queries));
        let t2 = std::time::Instant::now();
        snap_to_inputs(&mut grid_got, &gg, &empty);
        let grid_ms = t2.elapsed().as_millis();
        oracle_snap_to_inputs(&mut grid_want, &gg, &empty);
        assert_geom_bits_eq(&grid_got, &grid_want, "100x100_grid_snap_parity");

        eprintln!(
            "[perf_astra_p3_10k] strip_indexed={indexed_ms}ms strip_oracle={oracle_ms}ms grid_100x100={grid_ms}ms"
        );
        assert!(
            indexed_ms < 2_000,
            "10k aligned snap too slow: {indexed_ms}ms"
        );
        assert!(grid_ms < 2_000, "100x100 grid snap too slow: {grid_ms}ms");
    }
}
