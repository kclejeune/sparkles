//! Topological relations: the 24 GeoSPARQL relations and DE-9IM pattern matching.
//!
//! The matrix comes from `geo`'s `Relate`, planar in the coordinates of the first
//! geometry's CRS (longitude/latitude for geographic CRSs). Each relation is a set of
//! DE-9IM patterns, with these readings of the standard's tables:
//!
//! * `sfEquals` and `ehEquals` are topological equality (`T*F**FFF*`), so two equal
//!   points are equal (the printed `TFFFTFFFT` would need a boundary a point lacks);
//! * `sfDisjoint`/`ehDisjoint` is `FF*FF****`, and `sfIntersects` its negation;
//! * `sfTouches`/`ehMeet` is false for two points or multipoints;
//! * `sfOverlaps` holds between geometries of the same dimension only (`1*T***T**` for
//!   two curves), `sfCrosses` between a lower-dimension and a higher-dimension
//!   geometry (`T*T***T**`) or two curves (`0********`), and is false otherwise;
//! * RCC8 relations hold between regions only: false when either side is not areal;
//! * an empty geometry is disjoint from everything (`sfDisjoint`, `ehDisjoint`) and in no
//!   other relation (`rcc8dc` included, since it is not a region).

use super::cells::{RegionApprox, Side};
use super::edges::Edges;
use super::{OpError, guarded, in_crs, type_error};
use crate::geom::Geom;
use crate::{GeomRef, Relation};
use georust::dimensions::Dimensions;
use georust::relate::IntersectionMatrix;
use georust::{BoundingRect, Geometry, HasDimensions, Intersects, PreparedGeometry, Rect, Relate};
use std::sync::{Arc, OnceLock};

/// Pre-parsed static DE-9IM matrices for fast-path cell/interior hits (zero heap
/// allocation per test).
fn cached_matrix(
    cell: &'static OnceLock<IntersectionMatrix>,
    s: &'static str,
) -> IntersectionMatrix {
    cell.get_or_init(|| s.parse().expect("valid static DE-9IM matrix"))
        .clone()
}

fn static_inside_matrix(dim: i8, areal: bool, transposed: bool) -> Option<IntersectionMatrix> {
    static PT_IN: OnceLock<IntersectionMatrix> = OnceLock::new();
    static AREA_IN: OnceLock<IntersectionMatrix> = OnceLock::new();
    static PT_IN_T: OnceLock<IntersectionMatrix> = OnceLock::new();
    static AREA_IN_T: OnceLock<IntersectionMatrix> = OnceLock::new();
    match (dim, areal, transposed) {
        (0, _, false) => Some(cached_matrix(&PT_IN, "0F2FF1FF2")),
        (2, true, false) => Some(cached_matrix(&AREA_IN, "212FF1FF2")),
        (0, _, true) => Some(cached_matrix(&PT_IN_T, "0FFFFF212")),
        (2, true, true) => Some(cached_matrix(&AREA_IN_T, "2FF1FF212")),
        _ => None,
    }
}

fn static_outside_matrix(dim: i8, areal: bool) -> Option<IntersectionMatrix> {
    static PT_OUT: OnceLock<IntersectionMatrix> = OnceLock::new();
    static AREA_OUT: OnceLock<IntersectionMatrix> = OnceLock::new();
    match (dim, areal) {
        (0, _) => Some(cached_matrix(&PT_OUT, "FF2FF10F2")),
        (2, true) => Some(cached_matrix(&AREA_OUT, "FF2FF1212")),
        _ => None,
    }
}

/// Whether `a` and `b` share internal coordinates (same CRS, or both WGS 84 lon/lat).
#[inline]
fn same_frame(a: &Geom, b: &Geom) -> bool {
    a.crs == b.crs
        || matches!(
            (a.crs.known(), b.crs.known()),
            (Some(x), Some(y)) if x.is_wgs84() && y.is_wgs84()
        )
}

/// Whether `r(a, b)` holds (`b` is transformed into `a`'s CRS).
pub fn relation(a: &Geom, b: &Geom, r: Relation) -> Result<bool, OpError> {
    relation_tracked(a, b, r).map(|(ok, _)| ok)
}

/// [`relation`], also reporting whether the exact DE-9IM computation was skipped by
/// envelopes or [`RegionApprox`] approximations.
pub fn relation_tracked(a: &Geom, b: &Geom, r: Relation) -> Result<(bool, bool), OpError> {
    let b = in_crs(b, &a.crs)?;
    let (fa, fb) = (Facts::of(a), Facts::of(&b));
    if let Some(v) = decided(&fa, &fb, r) {
        return Ok((v, true));
    }
    if let Some(v) = decide_by_approx(a, &fa, a.approx.as_deref(), &b, &fb, b.approx.as_deref(), r)
    {
        return Ok((v, true));
    }
    let im = guarded(r.local(), || a.g.relate(&b.g))?;
    Ok((holds(&im, r, fa.dim, fb.dim), false))
}

/// Whether the DE-9IM matrix of `(a, b)` matches `pattern` (9 characters of `TF*012`,
/// case-insensitive; anything else is a type error).
pub fn relate(a: &Geom, b: &Geom, pattern: &str) -> Result<bool, OpError> {
    check_pattern(pattern)?;
    let b = in_crs(b, &a.crs)?;
    let im = guarded("relate", || a.g.relate(&b.g))?;
    matches(&im, pattern)
}

/// Whether every match of `pattern` needs the geometries to intersect (one of the
/// II, IB, BI, BB entries is `T`, `0`, `1` or `2`), so the index can find candidates.
pub fn pattern_needs_intersection(pattern: &str) -> Result<bool, OpError> {
    check_pattern(pattern)?;
    Ok([0, 1, 3, 4]
        .into_iter()
        .any(|i| !matches!(pattern.as_bytes()[i], b'*' | b'F' | b'f')))
}

/// A geometry prepared for many tests against other geometries (an edge index built
/// once). It is not `Send`: build one per thread or per pull.
pub struct Prepared {
    g: GeomRef,
    edges: Option<Edges>,
    /// `None` for an empty geometry, or when preparing failed (tests then use the
    /// plain geometry)
    prep: Option<PreparedGeometry<'static, Geometry<f64>>>,
    facts: Facts,
    /// a region's spatial approximation (cell grid, simplified outer ring, interior
    /// rectangles), reused from `g.approx` when indexed or built on demand for regions of
    /// [`MIN_VERTICES`](super::cells::MIN_VERTICES) vertices or more
    approx: Option<Arc<RegionApprox>>,
}

impl Prepared {
    pub fn new(g: GeomRef) -> Prepared {
        let prep = if g.empty {
            None
        } else {
            guarded("prepare", || PreparedGeometry::from(g.g.clone())).ok()
        };
        let facts = Facts::of(&g);
        let approx = if g.empty {
            None
        } else if let Some(a) = &g.approx {
            Some(a.clone())
        } else {
            guarded("prepare", || RegionApprox::build(&g.g, g.vertices))
                .ok()
                .flatten()
                .map(Arc::new)
        };
        let edges = if approx.is_some() {
            guarded("edge directory", || Edges::build(&g.g))
                .ok()
                .flatten()
        } else {
            None
        };
        Prepared {
            edges,
            g,
            prep,
            facts,
            approx,
        }
    }

    fn part_and_ring_counts(g: &Geometry<f64>) -> (usize, usize) {
        match g {
            Geometry::Point(_) | Geometry::Line(_) | Geometry::Rect(_) | Geometry::Triangle(_) => {
                (1, 1)
            }
            Geometry::LineString(_) => (1, 1),
            Geometry::Polygon(p) => (1, 1 + p.interiors().len()),
            Geometry::MultiPoint(mp) => (mp.0.len().max(1), mp.0.len().max(1)),
            Geometry::MultiLineString(ml) => (ml.0.len().max(1), ml.0.len().max(1)),
            Geometry::MultiPolygon(mp) => {
                let rings: usize = mp.0.iter().map(|p| 1 + p.interiors().len()).sum();
                (mp.0.len().max(1), rings.max(1))
            }
            Geometry::GeometryCollection(gc) => {
                let mut parts = 1usize;
                let mut rings = 0usize;
                for item in &gc.0 {
                    let (p, r) = Self::part_and_ring_counts(item);
                    parts = parts.saturating_add(p);
                    rings = rings.saturating_add(r);
                }
                (parts, rings.max(1))
            }
        }
    }

    /// Total line-segment count across a geometry's linear and polygonal boundaries.
    fn total_segments(g: &Geometry<f64>) -> usize {
        match g {
            Geometry::Point(_) | Geometry::MultiPoint(_) => 0,
            Geometry::Line(_) => 1,
            Geometry::Rect(_) => 4,
            Geometry::Triangle(_) => 3,
            Geometry::LineString(ls) => ls.0.len().saturating_sub(1),
            Geometry::MultiLineString(mls) => mls
                .0
                .iter()
                .map(|ls| ls.0.len().saturating_sub(1))
                .fold(0usize, usize::saturating_add),
            Geometry::Polygon(p) => {
                let ext = p.exterior().0.len().saturating_sub(1);
                let holes: usize = p
                    .interiors()
                    .iter()
                    .map(|r| r.0.len().saturating_sub(1))
                    .fold(0usize, usize::saturating_add);
                ext.saturating_add(holes)
            }
            Geometry::MultiPolygon(mp) => {
                mp.0.iter()
                    .map(|p| {
                        let ext = p.exterior().0.len().saturating_sub(1);
                        let holes: usize = p
                            .interiors()
                            .iter()
                            .map(|r| r.0.len().saturating_sub(1))
                            .fold(0usize, usize::saturating_add);
                        ext.saturating_add(holes)
                    })
                    .fold(0usize, usize::saturating_add)
            }
            Geometry::GeometryCollection(gc) => {
                gc.0.iter()
                    .map(Self::total_segments)
                    .fold(0usize, usize::saturating_add)
            }
        }
    }

    /// Sum of `s_i * s_j` across distinct rings `(i < j)` whose bounding boxes intersect
    /// without allocating on the heap (uses a fixed 256-entry stack array, falling back to
    /// the O(N) closed-form upper bound when there are more than 256 rings).
    fn cross_ring_pairs<'a>(rings: impl Iterator<Item = &'a georust::LineString<f64>>) -> usize {
        const STACK_CAP: usize = 256;
        let mut rects = [([0.0f64; 4], 0usize); STACK_CAP];
        let mut count = 0usize;
        let mut sum = 0usize;
        let mut sum_sq = 0usize;
        let mut overflow = false;
        for r in rings {
            let s = r.0.len().saturating_sub(1);
            if s == 0 {
                continue;
            }
            sum = sum.saturating_add(s);
            sum_sq = sum_sq.saturating_add(s.saturating_mul(s));
            if !overflow {
                if count >= STACK_CAP {
                    overflow = true;
                } else if let Some(rect) = r.bounding_rect() {
                    let (min, max) = (rect.min(), rect.max());
                    rects[count] = ([min.x, min.y, max.x, max.y], s);
                    count += 1;
                }
            }
        }
        if count <= 1 && !overflow {
            return 0;
        }
        if overflow {
            return sum.saturating_mul(sum).saturating_sub(sum_sq) / 2;
        }
        let mut pairs = 0usize;
        for i in 0..count {
            let (ra, sa) = rects[i];
            for &(rb, sb) in &rects[i + 1..count] {
                if ra[0] <= rb[2] && rb[0] <= ra[2] && ra[1] <= rb[3] && rb[1] <= ra[3] {
                    pairs = pairs.saturating_add(sa.saturating_mul(sb));
                }
            }
        }
        pairs
    }

    /// Upper bound on self-intersection pairs that `geo` 0.33.1's `GeometryGraph::compute_self_nodes`
    /// (`RStarEdgeSetIntersector::compute_intersections_within_set`) can record while preparing `g`.
    ///
    /// Runs completely without heap allocation so sizing passes never allocate before memory
    /// admission. Single-ring polygons, closed single linestrings, and disjoint multipolygons
    /// have 0 pairs.
    fn max_self_crossings(g: &Geometry<f64>) -> usize {
        match g {
            Geometry::Point(_)
            | Geometry::MultiPoint(_)
            | Geometry::Line(_)
            | Geometry::Rect(_)
            | Geometry::Triangle(_) => 0,
            Geometry::LineString(ls) => {
                if ls.is_closed() {
                    0
                } else {
                    let s = ls.0.len().saturating_sub(1);
                    s.saturating_mul(s.saturating_sub(1)) / 2
                }
            }
            Geometry::Polygon(p) => {
                if p.interiors().is_empty() {
                    0
                } else {
                    Self::cross_ring_pairs(
                        std::iter::once(p.exterior()).chain(p.interiors().iter()),
                    )
                }
            }
            Geometry::MultiPolygon(mp) => Self::cross_ring_pairs(
                mp.0.iter()
                    .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors().iter())),
            ),
            Geometry::MultiLineString(mls) => {
                if mls.is_closed() {
                    Self::cross_ring_pairs(mls.0.iter())
                } else {
                    let s = Self::total_segments(g);
                    s.saturating_mul(s.saturating_sub(1)) / 2
                }
            }
            Geometry::GeometryCollection(_) => {
                let s = Self::total_segments(g);
                s.saturating_mul(s.saturating_sub(1)) / 2
            }
        }
    }

    /// Upper bound on physical heap bytes retained by `PreparedGeometry::from(g.g.clone())`:
    /// two cloned `Geometry<f64>` coordinate arrays (`2 * 16 B/v`), `GeometryGraph` edge
    /// coordinates (`16 B/v`), `rstar::RTree<Segment<f64>>` leaf + parent nodes (`~90-112 B/v`),
    /// per-part `Edge`/`NodeMap` overhead, plus worst-case self-intersection `BTreeSet`/`NodeMap`
    /// records for open linework and overlapping multi-ring geometries (`320 B/crossing`).
    fn retained_prep_bytes(g: &Geom) -> usize {
        let v = g.vertices as usize;
        let (parts, rings) = Self::part_and_ring_counts(&g.g);
        let crossings = Self::max_self_crossings(&g.g);
        v.saturating_mul(160)
            .saturating_add(parts.saturating_add(rings).saturating_mul(512))
            .saturating_add(crossings.saturating_mul(320))
            .saturating_add(2048)
    }

    fn edge_bytes(g: &Geom) -> usize {
        if matches!(&g.g, Geometry::Polygon(p) if p.interiors().is_empty())
            && g.vertices >= super::cells::MIN_VERTICES
        {
            // Include packed metadata and builder scratch.
            (crate::tree::PackedTree::estimate_bytes(g.vertices as usize) as usize)
                .saturating_add(1024)
        } else {
            0
        }
    }

    /// Guaranteed upper bound on retained [`Prepared::mem_size`] for `g` (without
    /// transient construction scratch), used to size retained cache eviction budgets.
    pub fn estimate_retained_mem_size(g: &Geom) -> usize {
        if g.empty {
            return std::mem::size_of::<Prepared>();
        }
        let approx_retained = if g.approx.is_none() {
            RegionApprox::estimate_mem_size(&g.g, g.vertices)
        } else {
            0
        };
        std::mem::size_of::<Prepared>()
            .saturating_add(Self::retained_prep_bytes(g))
            .saturating_add(approx_retained)
            .saturating_add(Self::edge_bytes(g))
    }

    /// Guaranteed upper bound on peak heap allocation during [`Prepared::new`] (and on
    /// [`Prepared::mem_size`]) for pre-construction memory admission. Covers both
    /// `PreparedGeometry` construction scratch (`segments` doubling, `rstar::bulk_load`,
    /// and self-intersection `BTreeSet`/`BTreeMap` growth) and any on-demand
    /// [`RegionApprox::build`] peak scratch.
    pub fn estimate_mem_size(g: &Geom) -> usize {
        if g.empty {
            return std::mem::size_of::<Prepared>();
        }
        let v = g.vertices as usize;
        let (parts, rings) = Self::part_and_ring_counts(&g.g);
        let crossings = Self::max_self_crossings(&g.g);
        let retained_prep = Self::retained_prep_bytes(g);
        let prep_scratch = v
            .saturating_mul(144)
            .saturating_add(parts.saturating_add(rings).saturating_mul(256))
            .saturating_add(crossings.saturating_mul(64))
            .saturating_add(4096);
        let approx_peak = if g.approx.is_none() {
            RegionApprox::estimate_peak_mem_size(&g.g, g.vertices)
        } else {
            0
        };
        let approx_retained = if g.approx.is_none() {
            RegionApprox::estimate_mem_size(&g.g, g.vertices)
        } else {
            0
        };
        let peak_extra = prep_scratch.max(approx_peak).max(approx_retained);
        std::mem::size_of::<Prepared>()
            .saturating_add(retained_prep)
            .saturating_add(peak_extra)
            .saturating_add(Self::edge_bytes(g))
    }

    /// Upper bound on physical heap bytes retained by this prepared acceleration structure
    /// (excluding the shared [`GeomRef`] already held by the caller or index column).
    pub fn mem_size(&self) -> usize {
        let prep_bytes = if self.prep.is_some() {
            Self::retained_prep_bytes(&self.g)
        } else {
            0
        };
        let owned_approx = if self.g.approx.is_none() {
            self.approx.as_ref().map_or(0, |a| a.mem_size())
        } else {
            0
        };
        std::mem::size_of::<Prepared>()
            .saturating_add(prep_bytes)
            .saturating_add(owned_approx)
            .saturating_add(self.edges.as_ref().map_or(0, |e| e.bytes() + 1024))
    }

    /// The matrix of `(self, b)`, with `b`'s facts `fb`, when the approximation decides
    /// where `b` lies: `b` in the region's interior, or disjoint from it. Only for points
    /// and regions, whose boundaries' dimensions are known without computing them.
    fn matrix_by_cells(
        &self,
        fb: &Facts,
        b_approx: Option<&RegionApprox>,
    ) -> Option<IntersectionMatrix> {
        let approx = self.approx.as_deref()?;
        let rb = fb.rect?;
        if fb.dim != 0 && !(fb.dim == 2 && fb.areal) {
            return None;
        }
        let box_b = rect_arr(rb);
        let side = match approx.grid.side(box_b) {
            Some(s) => Some(s),
            None if approx.interior_contains_box(box_b) => Some(Side::Inside),
            None if !approx.outer_intersects_box(box_b) => Some(Side::Outside),
            None if b_approx.is_some_and(|ba| !approx.outers_intersect(ba)) => Some(Side::Outside),
            None => self.edges.as_ref()?.side(&self.g.g, rb),
        }?;
        match side {
            Side::Inside => static_inside_matrix(fb.dim, fb.areal, false),
            Side::Outside => static_outside_matrix(fb.dim, fb.areal),
        }
    }

    fn edge_matrix(&self, other: &Facts) -> Option<IntersectionMatrix> {
        if other.dim != 0 && !(other.dim == 2 && other.areal) {
            return None;
        }
        match self.edges.as_ref()?.side(&self.g.g, other.rect?)? {
            Side::Inside => static_inside_matrix(other.dim, other.areal, false),
            Side::Outside => static_outside_matrix(other.dim, other.areal),
        }
    }

    pub fn geom(&self) -> &GeomRef {
        &self.g
    }

    fn matrix(&self, b: &Geom, what: &str) -> Result<IntersectionMatrix, OpError> {
        match &self.prep {
            Some(p) => guarded(what, || p.relate(&b.g)),
            None => guarded(what, || self.g.g.relate(&b.g)),
        }
    }

    fn matrix_prepared(&self, other: &Prepared, what: &str) -> Result<IntersectionMatrix, OpError> {
        match (&self.prep, &other.prep) {
            (Some(pa), Some(pb)) => guarded(what, || pa.relate(pb)),
            (Some(pa), None) => guarded(what, || pa.relate(&other.g.g)),
            (None, Some(pb)) => guarded(what, || self.g.g.relate(pb)),
            (None, None) => guarded(what, || self.g.g.relate(&other.g.g)),
        }
    }

    /// `r(self, b)`.
    pub fn relation(&self, b: &Geom, r: Relation) -> Result<bool, OpError> {
        self.relation_tracked(b, r).map(|(ok, _)| ok)
    }

    /// `r(self, b)`, also reporting whether the exact DE-9IM computation was skipped.
    pub fn relation_tracked(&self, b: &Geom, r: Relation) -> Result<(bool, bool), OpError> {
        let b = in_crs(b, &self.g.crs)?;
        let fb = Facts::of(&b);
        if let Some(v) = decided(&self.facts, &fb, r) {
            return Ok((v, true));
        }
        if let Some(v) = decide_by_approx(
            &self.g,
            &self.facts,
            self.approx.as_deref(),
            &b,
            &fb,
            b.approx.as_deref(),
            r,
        ) {
            return Ok((v, true));
        }
        if let Some(im) = self.edge_matrix(&fb) {
            return Ok((holds(&im, r, self.facts.dim, fb.dim), true));
        }
        let im = self.matrix(&b, r.local())?;
        Ok((holds(&im, r, self.facts.dim, fb.dim), false))
    }

    /// `r(self, other)` reusing both prepared geometry graphs when they share a frame.
    pub fn relation_prepared(&self, other: &Prepared, r: Relation) -> Result<bool, OpError> {
        self.relation_prepared_tracked(other, r).map(|(ok, _)| ok)
    }

    /// `r(self, other)` reusing both prepared geometry graphs when they share a frame,
    /// also reporting whether exact DE-9IM computation was skipped.
    pub fn relation_prepared_tracked(
        &self,
        other: &Prepared,
        r: Relation,
    ) -> Result<(bool, bool), OpError> {
        if !same_frame(&self.g, &other.g) {
            return self.relation_tracked(&other.g, r);
        }
        if let Some(v) = decided(&self.facts, &other.facts, r) {
            return Ok((v, true));
        }
        if let Some(v) = decide_by_approx(
            &self.g,
            &self.facts,
            self.approx.as_deref(),
            &other.g,
            &other.facts,
            other.approx.as_deref(),
            r,
        ) {
            return Ok((v, true));
        }
        if let Some(im) = self.edge_matrix(&other.facts) {
            return Ok((holds(&im, r, self.facts.dim, other.facts.dim), true));
        }
        let im = self.matrix_prepared(other, r.local())?;
        Ok((holds(&im, r, self.facts.dim, other.facts.dim), false))
    }

    /// The DE-9IM matrix of `(self, b)` against `pattern`.
    pub fn relate(&self, b: &Geom, pattern: &str) -> Result<bool, OpError> {
        self.relate_tracked(b, pattern).map(|(ok, _)| ok)
    }

    /// [`Prepared::relate`], also reporting whether the exact DE-9IM computation was skipped.
    pub fn relate_tracked(&self, b: &Geom, pattern: &str) -> Result<(bool, bool), OpError> {
        check_pattern(pattern)?;
        let b = in_crs(b, &self.g.crs)?;
        let fb = Facts::of(&b);
        match (fb.empty, self.matrix_by_cells(&fb, b.approx.as_deref())) {
            (false, Some(im)) => Ok((matches(&im, pattern)?, true)),
            _ => Ok((matches(&self.matrix(&b, "relate")?, pattern)?, false)),
        }
    }

    /// [`Prepared::relate_tracked`] reusing both prepared geometry graphs when they share
    /// a frame.
    pub fn relate_prepared_tracked(
        &self,
        other: &Prepared,
        pattern: &str,
    ) -> Result<(bool, bool), OpError> {
        if !same_frame(&self.g, &other.g) {
            return self.relate_tracked(&other.g, pattern);
        }
        check_pattern(pattern)?;
        match (
            other.facts.empty,
            self.matrix_by_cells(&other.facts, other.approx.as_deref()),
        ) {
            (false, Some(im)) => Ok((matches(&im, pattern)?, true)),
            _ => Ok((
                matches(&self.matrix_prepared(other, "relate")?, pattern)?,
                false,
            )),
        }
    }
}

#[inline]
fn rect_arr(r: Rect<f64>) -> [f64; 4] {
    [r.min().x, r.min().y, r.max().x, r.max().y]
}

/// Exact relation answer when `a` and/or `b`'s [`RegionApprox`] decides it without running
/// the full DE-9IM computation.
///
/// Precondition: `a` and `b` are in the same CRS, non-empty, and [`decided`] returned
/// `None` (so RCC8 areal checks and dimension exclusions already passed).
fn decide_by_approx(
    a_geom: &Geom,
    fa: &Facts,
    aa: Option<&RegionApprox>,
    b_geom: &Geom,
    fb: &Facts,
    ab: Option<&RegionApprox>,
    r: Relation,
) -> Option<bool> {
    use Relation::*;
    use georust::CoordsIter;
    if aa.is_none() && ab.is_none() {
        return None;
    }
    let (ra, rb) = (fa.rect?, fb.rect?);
    let (ba, bb) = (rect_arr(ra), rect_arr(rb));
    let disjoint_val = matches!(r, SfDisjoint | EhDisjoint | Rcc8Dc);

    // 1. Disjointness via cell grid or conservative outer polygons (`g ⊆ outer`).
    let side_a = aa.and_then(|a| a.grid.side(bb));
    if side_a == Some(Side::Outside) {
        return Some(disjoint_val);
    }
    let side_b = ab.and_then(|b| b.grid.side(ba));
    if side_b == Some(Side::Outside) {
        return Some(disjoint_val);
    }
    if let (Some(a), Some(b)) = (aa, ab) {
        if !a.outers_intersect(b) {
            return Some(disjoint_val);
        }
    } else if let Some(a) = aa {
        if !a.outer_intersects_box(bb) {
            return Some(disjoint_val);
        }
    } else if let Some(b) = ab
        && !b.outer_intersects_box(ba)
    {
        return Some(disjoint_val);
    }

    // 2. Strict interior containment: `b ⊆ Int(a)` (via grid or interior rectangles).
    let b_in_a = side_a == Some(Side::Inside) || aa.is_some_and(|a| a.interior_contains_box(bb));
    if b_in_a {
        if let Some(im) = inside_matrix(fb, false) {
            return Some(holds(&im, r, fa.dim, fb.dim));
        }
        return Some(matches!(r, SfIntersects | SfContains | EhContains));
    }

    // 3. Symmetric strict interior containment: `a ⊆ Int(b)`.
    let a_in_b = side_b == Some(Side::Inside) || ab.is_some_and(|b| b.interior_contains_box(ba));
    if a_in_b {
        if let Some(im) = inside_matrix(fa, true) {
            return Some(holds(&im, r, fa.dim, fb.dim));
        }
        return Some(matches!(r, SfIntersects | SfWithin | EhInside));
    }

    // 4. Interior rectangles against each other and against the other's cell grid/outer.
    let mut interiors_meet = match (aa, ab) {
        (Some(a), Some(b)) => a.interiors_intersect(b),
        _ => false,
    };
    let mut a_outside_b = match (aa, ab) {
        (Some(a), Some(b)) => a.has_interior_outside_outer(b),
        (Some(a), None) => a.has_interior_outside_box(bb),
        _ => false,
    };
    let mut b_outside_a = match (aa, ab) {
        (Some(a), Some(b)) => b.has_interior_outside_outer(a),
        (None, Some(b)) => b.has_interior_outside_box(ba),
        _ => false,
    };
    if let (Some(a), Some(b)) = (aa, ab) {
        for &rect in &b.interior_rects {
            match a.grid.side(rect) {
                Some(Side::Inside) => interiors_meet = true,
                Some(Side::Outside) => b_outside_a = true,
                None => {}
            }
        }
        for &rect in &a.interior_rects {
            match b.grid.side(rect) {
                Some(Side::Inside) => interiors_meet = true,
                Some(Side::Outside) => a_outside_b = true,
                None => {}
            }
        }
    }

    // 5. Cheap vertex probes into the other's cell grid (O(1) per sample, up to 32
    //    vertices): any vertex of `b` in an `INSIDE` cell of `a` proves `b ∩ Int(a) ≠ ∅`,
    //    and any vertex of `b` in an `OUTSIDE` cell of `a` proves `b ∩ Ext(a) ≠ ∅`.
    let mut b_hits_a_interior = interiors_meet;
    if let Some(a) = aa
        && (!b_hits_a_interior || !b_outside_a)
    {
        let step = (b_geom.vertices as usize / 32).max(1);
        for c in b_geom.g.coords_iter().step_by(step) {
            match a.grid.side([c.x, c.y, c.x, c.y]) {
                Some(Side::Inside) => b_hits_a_interior = true,
                Some(Side::Outside) => b_outside_a = true,
                None => {}
            }
            if b_hits_a_interior && b_outside_a {
                break;
            }
        }
    }
    let mut a_hits_b_interior = interiors_meet;
    if let Some(b) = ab
        && (!a_hits_b_interior || !a_outside_b)
    {
        let step = (a_geom.vertices as usize / 32).max(1);
        for c in a_geom.g.coords_iter().step_by(step) {
            match b.grid.side([c.x, c.y, c.x, c.y]) {
                Some(Side::Inside) => a_hits_b_interior = true,
                Some(Side::Outside) => a_outside_b = true,
                None => {}
            }
            if a_hits_b_interior && a_outside_b {
                break;
            }
        }
    }

    if b_hits_a_interior || a_hits_b_interior {
        match r {
            SfIntersects => return Some(true),
            SfDisjoint | EhDisjoint | Rcc8Dc => return Some(false),
            _ => {}
        }
    }
    if interiors_meet {
        match r {
            SfTouches | EhMeet | Rcc8Ec => return Some(false),
            SfOverlaps | EhOverlap if fa.areal && fb.areal && a_outside_b && b_outside_a => {
                return Some(true);
            }
            _ => {}
        }
    }
    if a_outside_b
        && matches!(
            r,
            SfWithin | SfEquals | EhEquals | EhCoveredBy | EhInside | Rcc8Eq | Rcc8Tpp | Rcc8Ntpp
        )
    {
        return Some(false);
    }
    if b_outside_a
        && matches!(
            r,
            SfContains
                | SfEquals
                | EhEquals
                | EhCovers
                | EhContains
                | Rcc8Eq
                | Rcc8Tppi
                | Rcc8Ntppi
        )
    {
        return Some(false);
    }
    None
}

/// DE-9IM matrix when `inner` (point or areal) lies strictly in the interior of an areal
/// geometry (`transposed == false`: `inner` is `b`, `transposed == true`: `inner` is `a`).
fn inside_matrix(inner: &Facts, transposed: bool) -> Option<IntersectionMatrix> {
    static_inside_matrix(inner.dim, inner.areal, transposed)
}

fn check_pattern(p: &str) -> Result<(), OpError> {
    if p.len() == 9
        && p.bytes()
            .all(|c| matches!(c, b'T' | b't' | b'F' | b'f' | b'*' | b'0' | b'1' | b'2'))
    {
        Ok(())
    } else {
        Err(type_error(format!(
            "relate: {p:?} is not a DE-9IM pattern (9 characters of T, F, *, 0, 1, 2)"
        )))
    }
}

fn matches(im: &IntersectionMatrix, pattern: &str) -> Result<bool, OpError> {
    im.matches(pattern).map_err(|e| type_error(e.to_string()))
}

/// Topological dimension (the highest of a collection's members); -1 when empty.
fn dim(g: &Geometry<f64>) -> i8 {
    match g.dimensions() {
        Dimensions::Empty => -1,
        Dimensions::ZeroDimensional => 0,
        Dimensions::OneDimensional => 1,
        Dimensions::TwoDimensional => 2,
    }
}

/// A region: polygons, or a collection of nothing but polygons.
fn areal(g: &Geometry<f64>) -> bool {
    match g {
        Geometry::Polygon(_) | Geometry::MultiPolygon(_) | Geometry::Rect(_) => true,
        Geometry::Triangle(_) => true,
        Geometry::GeometryCollection(c) => c.0.iter().all(|m| m.is_empty() || areal(m)),
        _ => false,
    }
}

/// What the relations need to know of a geometry besides its matrix.
#[derive(Clone, Copy, Debug)]
struct Facts {
    empty: bool,
    areal: bool,
    dim: i8,
    rect: Option<Rect<f64>>,
}

impl Facts {
    fn of(g: &Geom) -> Facts {
        Facts {
            empty: g.empty,
            areal: areal(&g.g),
            dim: dim(&g.g),
            rect: g.g.bounding_rect(),
        }
    }
}

/// The answer when it does not need the matrix: empty geometries, RCC8 relations of
/// non-regions, dimension pairs a relation excludes, disjoint envelopes.
fn decided(a: &Facts, b: &Facts, r: Relation) -> Option<bool> {
    use Relation::*;
    let disjoint = matches!(r, SfDisjoint | EhDisjoint | Rcc8Dc);
    if a.empty || b.empty {
        return Some(matches!(r, SfDisjoint | EhDisjoint));
    }
    if r.areal_only() && !(a.areal && b.areal) {
        return Some(false);
    }
    let (da, db) = (a.dim, b.dim);
    let excluded = match r {
        SfTouches | EhMeet => da == 0 && db == 0,
        SfOverlaps => da != db || da == -1,
        SfCrosses => !(da < db || (da == 1 && db == 1)),
        _ => false,
    };
    if excluded {
        return Some(false);
    }
    match (a.rect, b.rect) {
        (Some(ra), Some(rb)) if !ra.intersects(&rb) => Some(disjoint),
        _ => None,
    }
}

/// Whether the matrix satisfies relation `r` between geometries of dimensions `da`,
/// `db` (after [`decided`] found no answer).
fn holds(im: &IntersectionMatrix, r: Relation, da: i8, db: i8) -> bool {
    use Relation::*;
    let m = |p: &str| im.matches(p).unwrap_or(false);
    match r {
        SfEquals | EhEquals => m("T*F**FFF*"),
        SfDisjoint | EhDisjoint => m("FF*FF****"),
        SfIntersects => !m("FF*FF****"),
        SfTouches | EhMeet => m("FT*******") || m("F**T*****") || m("F***T****"),
        SfWithin => m("T*F**F***"),
        SfContains => m("T*****FF*"),
        SfOverlaps if da == 1 && db == 1 => m("1*T***T**"),
        SfOverlaps | EhOverlap => m("T*T***T**"),
        SfCrosses if da == 1 && db == 1 => m("0********"),
        SfCrosses => m("T*T***T**"),
        EhCovers => m("T*TFT*FF*"),
        EhCoveredBy => m("TFF*TFT**"),
        EhInside => m("TFF*FFT**"),
        EhContains => m("T*TFF*FF*"),
        Rcc8Eq => m("TFFFTFFFT"),
        Rcc8Dc => m("FFTFFTTTT"),
        Rcc8Ec => m("FFTFTTTTT"),
        Rcc8Po => m("TTTTTTTTT"),
        Rcc8Tppi => m("TTTFTTFFT"),
        Rcc8Tpp => m("TFFTTFTTT"),
        Rcc8Ntpp => m("TFFTFFTTT"),
        Rcc8Ntppi => m("TTTFFTFFT"),
    }
}

#[cfg(test)]
#[path = "relate_tests.rs"]
mod tests;
