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

use super::cells::{CellGrid, Side};
use super::{OpError, guarded, in_crs, type_error};
use crate::geom::Geom;
use crate::{GeomRef, Relation};
use georust::dimensions::Dimensions;
use georust::relate::IntersectionMatrix;
use georust::{BoundingRect, Geometry, HasDimensions, Intersects, PreparedGeometry, Rect, Relate};

/// Whether `r(a, b)` holds (`b` is transformed into `a`'s CRS).
pub fn relation(a: &Geom, b: &Geom, r: Relation) -> Result<bool, OpError> {
    let b = in_crs(b, &a.crs)?;
    let (fa, fb) = (Facts::of(a), Facts::of(&b));
    if let Some(v) = decided(&fa, &fb, r) {
        return Ok(v);
    }
    let im = guarded(r.local(), || a.g.relate(&b.g))?;
    Ok(holds(&im, r, fa.dim, fb.dim))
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
    /// a region's cell grid, which decides points and regions well inside or outside
    /// it (regions of [`MIN_VERTICES`](super::cells::MIN_VERTICES) vertices or more)
    cells: Option<CellGrid>,
}

impl Prepared {
    pub fn new(g: GeomRef) -> Prepared {
        let prep = if g.empty {
            None
        } else {
            guarded("prepare", || PreparedGeometry::from(g.g.clone())).ok()
        };
        let facts = Facts::of(&g);
        let cells = if g.empty {
            None
        } else {
            guarded("prepare", || CellGrid::build(&g.g, g.vertices))
                .ok()
                .flatten()
        };
        Prepared {
            g,
            prep,
            facts,
            cells,
        }
    }

    /// The matrix of `(self, b)`, with `b`'s facts `fb`, when the cell grid decides where `b` lies: `b` in the
    /// region's interior, or disjoint from it. Only for points and regions, whose
    /// boundaries' dimensions are known without computing them.
    fn matrix_by_cells(&self, fb: &Facts) -> Option<IntersectionMatrix> {
        let grid = self.cells.as_ref()?;
        let rb = fb.rect?;
        // b's interior and boundary dimensions
        let (ib, bb) = match fb.dim {
            0 => ('0', 'F'),
            2 if fb.areal => ('2', '1'),
            _ => return None,
        };
        let m = match grid.side([rb.min().x, rb.min().y, rb.max().x, rb.max().y])? {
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
        let b = in_crs(b, &self.g.crs)?;
        let fb = Facts::of(&b);
        if let Some(v) = decided(&self.facts, &fb, r) {
            return Ok(v);
        }
        let im = match self.matrix_by_cells(&fb) {
            Some(im) => im,
            None => self.matrix(&b, r.local())?,
        };
        Ok(holds(&im, r, self.facts.dim, fb.dim))
    }

    /// The DE-9IM matrix of `(self, b)` against `pattern`.
    pub fn relate(&self, b: &Geom, pattern: &str) -> Result<bool, OpError> {
        check_pattern(pattern)?;
        let b = in_crs(b, &self.g.crs)?;
        let fb = Facts::of(&b);
        let im = match (fb.empty, self.matrix_by_cells(&fb)) {
            (false, Some(im)) => im,
            _ => self.matrix(&b, "relate")?,
        };
        matches(&im, pattern)
    }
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
