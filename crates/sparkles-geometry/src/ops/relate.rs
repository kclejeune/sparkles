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
use super::{OpError, guarded, in_crs, type_error};
use crate::geom::Geom;
use crate::{GeomRef, Relation};
use georust::dimensions::Dimensions;
use georust::relate::IntersectionMatrix;
use georust::{BoundingRect, Geometry, HasDimensions, Intersects, PreparedGeometry, Rect, Relate};
use std::sync::Arc;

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
/// once). It is not `Send`: build one per thread.
pub struct Prepared {
    g: GeomRef,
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
        Prepared {
            g,
            prep,
            facts,
            approx,
        }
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
        // b's interior and boundary dimensions
        let (ib, bb) = match fb.dim {
            0 => ('0', 'F'),
            2 if fb.areal => ('2', '1'),
            _ => return None,
        };
        let box_b = rect_arr(rb);
        let side = match approx.grid.side(box_b) {
            Some(s) => Some(s),
            None if approx.interior_contains_box(box_b) => Some(Side::Inside),
            None if !approx.outer_intersects_box(box_b) => Some(Side::Outside),
            None if b_approx.is_some_and(|ba| !approx.outers_intersect(ba)) => Some(Side::Outside),
            None => None,
        }?;
        let m = match side {
            Side::Inside => format!("{ib}{bb}2FF1FF2"),
            Side::Outside => format!("FF2FF1{ib}{bb}2"),
        };
        m.parse().ok()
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
        let im = self.matrix(&b, r.local())?;
        Ok((holds(&im, r, self.facts.dim, fb.dim), false))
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
    let (ii, ib) = match inner.dim {
        0 => ('0', 'F'),
        2 if inner.areal => ('2', '1'),
        _ => return None,
    };
    let s = if transposed {
        format!("{ii}FF{ib}FF212")
    } else {
        format!("{ii}{ib}2FF1FF2")
    };
    s.parse().ok()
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
