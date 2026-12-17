//! Area, length and perimeter: geodesic on geographic CRSs (or on the haversine sphere
//! under that distance model), planar otherwise.

use super::aeqd::{MEAN_RADIUS, wgs84};
use super::distance::{geodesic, haversine};
use super::{OpError, guarded, is_geographic, type_error};
use crate::DistanceModel;
use crate::geom::Geom;
use crate::units::{Unit, UnitKind};
use geographiclib_rs::{PolygonArea, Winding};
use georust::{Area, Coord, Geometry, LineString, MultiPolygon, Polygon, unary_union};

/// Precomputed SI metrics for a geometry (area in `m²`, length and perimeter in `m`),
/// along with topological dimension and whether the measurements are planar (independent
/// of [`DistanceModel`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub area_m2: f64,
    pub length_m: f64,
    pub perimeter_m: f64,
    pub dim: i8,
    pub planar: bool,
}

/// How a geometry's coordinates are measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metric {
    Planar,
    Geodesic,
    Sphere,
}

fn metric(g: &Geom, m: DistanceModel, what: &str) -> Result<Metric, OpError> {
    match is_geographic(&g.crs) {
        None => Err(type_error(format!("{what}: the CRS has no known unit"))),
        Some(false) => Ok(Metric::Planar),
        Some(true) => Ok(match m {
            DistanceModel::Geodesic => Metric::Geodesic,
            DistanceModel::Haversine => Metric::Sphere,
        }),
    }
}

fn wgs84_if_needed<'a>(g: &'a Geom, what: &str) -> Result<std::borrow::Cow<'a, Geom>, OpError> {
    match g.crs.known() {
        Some(id) if id.is_geographic() && !id.is_wgs84() => g
            .transformed(crate::crs::CRS84)
            .map(std::borrow::Cow::Owned)
            .ok_or_else(|| type_error(format!("{what}: cannot shift CRS to WGS 84"))),
        _ => Ok(std::borrow::Cow::Borrowed(g)),
    }
}

/// Area in square metres: the union of the areal parts (overlapping members count once);
/// 0 for points and curves. Projected CRSs scale by their linear unit squared.
pub fn area_m2(g: &Geom, m: DistanceModel) -> Result<f64, OpError> {
    let metric = metric(g, m, "area")?;
    let g = wgs84_if_needed(g, "area")?;
    match &g.g {
        Geometry::Point(_)
        | Geometry::MultiPoint(_)
        | Geometry::Line(_)
        | Geometry::LineString(_)
        | Geometry::MultiLineString(_) => return Ok(0.0),
        Geometry::Polygon(p) => return Ok(polygon_area(p, &g, metric)),
        _ => {}
    }
    let polys = areal_union(&g.g)?;
    Ok(match metric {
        Metric::Planar => {
            let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
            polys.unsigned_area() * u * u
        }
        Metric::Geodesic => rings_area(&polys, geodesic_ring_area),
        Metric::Sphere => rings_area(&polys, sphere_ring_area),
    })
}

/// Length in metres: curves, the rings of areal parts, the sum over members; 0 for
/// points. Projected CRSs scale by their linear unit.
pub fn length_m(g: &Geom, m: DistanceModel) -> Result<f64, OpError> {
    let metric = metric(g, m, "length")?;
    let g = wgs84_if_needed(g, "length")?;
    if matches!(g.g, Geometry::Point(_) | Geometry::MultiPoint(_)) {
        return Ok(0.0);
    }
    let mut total = 0.0;
    lines(&g.g, &mut |l| total += line_length(l, metric));
    if metric == Metric::Planar {
        let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
        total *= u;
    }
    Ok(total)
}

/// Perimeter in metres: the boundary length of the areal parts (of their union); 0 for
/// points and curves. Projected CRSs scale by their linear unit.
pub fn perimeter_m(g: &Geom, m: DistanceModel) -> Result<f64, OpError> {
    let metric = metric(g, m, "perimeter")?;
    let g = wgs84_if_needed(g, "perimeter")?;
    match &g.g {
        Geometry::Point(_)
        | Geometry::MultiPoint(_)
        | Geometry::Line(_)
        | Geometry::LineString(_)
        | Geometry::MultiLineString(_) => return Ok(0.0),
        Geometry::Polygon(p) => return Ok(polygon_perimeter(p, &g, metric)),
        _ => {}
    }
    let polys = areal_union(&g.g)?;
    let mut total = 0.0;
    for r in polys
        .0
        .iter()
        .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors()))
    {
        total += line_length(r, metric);
    }
    if metric == Metric::Planar {
        let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
        total *= u;
    }
    Ok(total)
}

/// Compute area, length, and perimeter in SI units in a single pass, avoiding duplicate
/// `unary_union` passes while preserving the exact summation and scaling order of
/// [`area_m2`], [`length_m`], and [`perimeter_m`] so stored metrics are bit-identical
/// to live computation.
pub fn compute_metrics(g: &Geom, m: DistanceModel) -> Result<Metrics, OpError> {
    let metric = metric(g, m, "metrics")?;
    let planar = metric == Metric::Planar;
    let dim = g.dim();
    let g = wgs84_if_needed(g, "metrics")?;
    if g.empty {
        return Ok(Metrics {
            area_m2: 0.0,
            length_m: 0.0,
            perimeter_m: 0.0,
            dim,
            planar,
        });
    }
    match &g.g {
        Geometry::Point(_) | Geometry::MultiPoint(_) => Ok(Metrics {
            area_m2: 0.0,
            length_m: 0.0,
            perimeter_m: 0.0,
            dim,
            planar,
        }),
        Geometry::Line(_) | Geometry::LineString(_) | Geometry::MultiLineString(_) => {
            let mut total = 0.0;
            lines(&g.g, &mut |l| total += line_length(l, metric));
            if metric == Metric::Planar {
                let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
                total *= u;
            }
            Ok(Metrics {
                area_m2: 0.0,
                length_m: total,
                perimeter_m: 0.0,
                dim,
                planar,
            })
        }
        Geometry::Polygon(p) => {
            let area = polygon_area(p, &g, metric);
            let perim = polygon_perimeter(p, &g, metric);
            Ok(Metrics {
                area_m2: area,
                length_m: perim,
                perimeter_m: perim,
                dim,
                planar,
            })
        }
        _ => {
            let polys = areal_union(&g.g)?;
            let area = match metric {
                Metric::Planar => {
                    let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
                    polys.unsigned_area() * u * u
                }
                Metric::Geodesic => rings_area(&polys, geodesic_ring_area),
                Metric::Sphere => rings_area(&polys, sphere_ring_area),
            };
            let mut perimeter = 0.0;
            for r in polys
                .0
                .iter()
                .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors()))
            {
                perimeter += line_length(r, metric);
            }
            if metric == Metric::Planar {
                let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
                perimeter *= u;
            }
            let length = match &g.g {
                // Single-polygon MultiPolygon without overlaps has identical rings and
                // summation order to `lines(&g.g)`.
                Geometry::MultiPolygon(mp) if mp.0.len() <= 1 => perimeter,
                _ => {
                    let mut total = 0.0;
                    lines(&g.g, &mut |l| total += line_length(l, metric));
                    if metric == Metric::Planar {
                        let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
                        total *= u;
                    }
                    total
                }
            };
            Ok(Metrics {
                area_m2: area,
                length_m: length,
                perimeter_m: perimeter,
                dim,
                planar,
            })
        }
    }
}

fn polygon_area(p: &Polygon<f64>, g: &Geom, metric: Metric) -> f64 {
    match metric {
        Metric::Planar => {
            let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
            p.unsigned_area() * u * u
        }
        Metric::Geodesic => {
            let holes = p
                .interiors()
                .iter()
                .fold(0.0, |acc, r| acc + geodesic_ring_area(r));
            (geodesic_ring_area(p.exterior()) - holes).max(0.0)
        }
        Metric::Sphere => {
            let holes = p
                .interiors()
                .iter()
                .fold(0.0, |acc, r| acc + sphere_ring_area(r));
            (sphere_ring_area(p.exterior()) - holes).max(0.0)
        }
    }
}

fn polygon_perimeter(p: &Polygon<f64>, g: &Geom, metric: Metric) -> f64 {
    let mut total = 0.0;
    for r in std::iter::once(p.exterior()).chain(p.interiors()) {
        total += line_length(r, metric);
    }
    if metric == Metric::Planar {
        let u = g.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
        total *= u;
    }
    total
}

/// [`area_m2`] in an area unit.
pub fn area(g: &Geom, u: &Unit, m: DistanceModel) -> Result<f64, OpError> {
    if u.kind != UnitKind::Area {
        return Err(type_error("area: the unit is not an area unit"));
    }
    Ok(area_m2(g, m)? / u.factor)
}

/// [`length_m`] in a length unit.
pub fn length(g: &Geom, u: &Unit, m: DistanceModel) -> Result<f64, OpError> {
    if u.kind != UnitKind::Length {
        return Err(type_error("length: the unit is not a length unit"));
    }
    Ok(length_m(g, m)? / u.factor)
}

/// [`perimeter_m`] in a length unit.
pub fn perimeter(g: &Geom, u: &Unit, m: DistanceModel) -> Result<f64, OpError> {
    if u.kind != UnitKind::Length {
        return Err(type_error("perimeter: the unit is not a length unit"));
    }
    Ok(perimeter_m(g, m)? / u.factor)
}

/// GeoSPARQL 1.1 `geo:hasMetricSize`: metric area for 2D geometries, metric length for
/// 1D geometries, and 0 for 0D or empty geometries.
pub fn metric_size(g: &Geom, m: DistanceModel) -> Result<f64, OpError> {
    if g.empty {
        let _ = metric(g, m, "size")?;
        return Ok(0.0);
    }
    match g.dim() {
        2 => area_m2(g, m),
        1 => length_m(g, m),
        _ => {
            let _ = metric(g, m, "size")?;
            Ok(0.0)
        }
    }
}

/// Evaluate one of the GeoSPARQL 1.1 metric properties in SI metric units (`m²` or `m`).
pub fn metric_property(
    prop: crate::vocab::MetricProperty,
    g: &Geom,
    m: DistanceModel,
) -> Result<f64, OpError> {
    match prop {
        crate::vocab::MetricProperty::HasMetricArea => area_m2(g, m),
        crate::vocab::MetricProperty::HasMetricLength => length_m(g, m),
        crate::vocab::MetricProperty::HasMetricPerimeterLength => perimeter_m(g, m),
        crate::vocab::MetricProperty::HasMetricSize => metric_size(g, m),
    }
}

/// The polygons of a geometry, unioned when there are several (so overlaps count once).
#[doc(hidden)]
pub fn areal_union(g: &Geometry<f64>) -> Result<MultiPolygon<f64>, OpError> {
    let mut polys = Vec::new();
    polygons(g, &mut polys);
    if polys.len() <= 1 {
        return Ok(MultiPolygon(polys));
    }
    guarded("area", || unary_union(&polys))
}

/// Every polygon of a geometry (collections flattened).
#[doc(hidden)]
pub fn polygons(g: &Geometry<f64>, out: &mut Vec<Polygon<f64>>) {
    match g {
        Geometry::Polygon(p) => out.push(p.clone()),
        Geometry::MultiPolygon(m) => out.extend(m.0.iter().cloned()),
        Geometry::Rect(r) => out.push(r.to_polygon()),
        Geometry::Triangle(t) => out.push(t.to_polygon()),
        Geometry::GeometryCollection(c) => c.0.iter().for_each(|m| polygons(m, out)),
        _ => {}
    }
}

/// Every curve of a geometry: line strings, and the rings of polygons.
fn lines(g: &Geometry<f64>, f: &mut impl FnMut(&LineString<f64>)) {
    match g {
        Geometry::Line(l) => f(&LineString(vec![l.start, l.end])),
        Geometry::LineString(l) => f(l),
        Geometry::MultiLineString(m) => m.0.iter().for_each(f),
        Geometry::Polygon(p) => {
            f(p.exterior());
            p.interiors().iter().for_each(&mut *f);
        }
        Geometry::MultiPolygon(mp) => {
            for p in &mp.0 {
                f(p.exterior());
                p.interiors().iter().for_each(&mut *f);
            }
        }
        Geometry::Rect(r) => {
            let p = r.to_polygon();
            f(p.exterior());
        }
        Geometry::Triangle(t) => {
            let p = t.to_polygon();
            f(p.exterior());
        }
        Geometry::GeometryCollection(c) => c.0.iter().for_each(|m| lines(m, f)),
        Geometry::Point(_) | Geometry::MultiPoint(_) => {}
    }
}

fn line_length(l: &LineString<f64>, m: Metric) -> f64 {
    let mut sum = 0.0;
    for w in l.0.windows(2) {
        sum += segment(w[0], w[1], m);
    }
    sum
}

fn segment(p: Coord<f64>, q: Coord<f64>, m: Metric) -> f64 {
    match m {
        Metric::Planar => (q.x - p.x).hypot(q.y - p.y),
        Metric::Geodesic => geodesic(p, q),
        Metric::Sphere => haversine(p, q),
    }
}

/// The area of polygons from the areas of their rings (each ring taken as the smaller
/// region it bounds, whatever its orientation), holes subtracted.
fn rings_area(polys: &MultiPolygon<f64>, ring: fn(&LineString<f64>) -> f64) -> f64 {
    let mut total = 0.0;
    for p in &polys.0 {
        let holes = p.interiors().iter().fold(0.0, |acc, r| acc + ring(r));
        total += (ring(p.exterior()) - holes).max(0.0);
    }
    total
}

/// Area of a ring on the WGS 84 ellipsoid (Karney) in a single zero-allocation pass,
/// oriented counter-clockwise first (a clockwise ring would bound the rest of the Earth).
fn geodesic_ring_area(r: &LineString<f64>) -> f64 {
    if r.0.len() < 2 {
        return 0.0;
    }
    let twice: f64 =
        r.0.windows(2)
            .map(|w| w[0].x * w[1].y - w[1].x * w[0].y)
            .sum();
    let mut pa = PolygonArea::new(wgs84(), Winding::CounterClockwise);
    if twice < 0.0 {
        for c in r.0.iter().rev() {
            pa.add_point(c.y, c.x);
        }
    } else {
        for c in &r.0 {
            pa.add_point(c.y, c.x);
        }
    }
    pa.compute(false).1
}

/// Unsigned area of a ring on the sphere of the mean Earth radius (the edges taken as
/// rhumb-like lines: Chamberlain and Duquette's formula).
fn sphere_ring_area(r: &LineString<f64>) -> f64 {
    let mut sum = 0.0;
    for w in r.0.windows(2) {
        let mut dl = (w[1].x - w[0].x).to_radians();
        // the shorter way round
        if dl > std::f64::consts::PI {
            dl -= 2.0 * std::f64::consts::PI;
        } else if dl < -std::f64::consts::PI {
            dl += 2.0 * std::f64::consts::PI;
        }
        sum += dl * (2.0 + w[0].y.to_radians().sin() + w[1].y.to_radians().sin());
    }
    (sum * MEAN_RADIUS * MEAN_RADIUS / 2.0).abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(s: &str) -> Geom {
        crate::ops::wkt(s)
    }

    const GEO: DistanceModel = DistanceModel::Geodesic;
    const SQUARE: &str = "POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))";

    #[test]
    fn reference_values() {
        // GeographicLib's test of a one-degree square at the equator: area
        // 12,308,778,361.469 m², perimeter 443,770.917 m
        let a = area_m2(&g(SQUARE), GEO).unwrap();
        assert!((a - 12_308_778_361.469).abs() / a < 1e-6, "{a}");
        let p = perimeter_m(&g(SQUARE), GEO).unwrap();
        assert!((p - 443_770.917).abs() < 1e-3, "{p}");
        // a polygon's length is its perimeter; a line's, its geodesic length
        assert_eq!(length_m(&g(SQUARE), GEO).unwrap(), p);
        let l = length_m(&g("LINESTRING(0 0, 1 0)"), GEO).unwrap();
        assert!((l - 111_319.490_793_273_57).abs() < 1e-6);
        let km2 = Unit {
            kind: UnitKind::Area,
            factor: 1e6,
        };
        assert!((area(&g(SQUARE), &km2, GEO).unwrap() - 12_308.778).abs() < 1e-3);
    }

    #[test]
    fn non_areal_and_collections() {
        assert_eq!(area_m2(&g("POINT(0 0)"), GEO).unwrap(), 0.0);
        assert_eq!(area_m2(&g("LINESTRING(0 0, 1 1)"), GEO).unwrap(), 0.0);
        assert_eq!(perimeter_m(&g("LINESTRING(0 0, 1 1)"), GEO).unwrap(), 0.0);
        assert_eq!(length_m(&g("MULTIPOINT((0 0),(1 1))"), GEO).unwrap(), 0.0);
        // a hole is subtracted; overlapping members count once
        let one = area_m2(&g(SQUARE), GEO).unwrap();
        let holed = area_m2(
            &g("POLYGON((0 0, 2 0, 2 2, 0 2, 0 0),(0 0, 1 0, 1 1, 0 1, 0 0))"),
            GEO,
        );
        let big = area_m2(&g("POLYGON((0 0, 2 0, 2 2, 0 2, 0 0))"), GEO).unwrap();
        // the orientation of a ring does not matter
        let cw = area_m2(&g("POLYGON((0 0, 0 2, 2 2, 2 0, 0 0))"), GEO).unwrap();
        assert!((cw - big).abs() / big < 1e-12, "{cw} {big}");
        let holed = holed.unwrap();
        assert!(
            (holed - (big - one)).abs() / big < 1e-9,
            "{holed} {big} {one}"
        );
        let twice = area_m2(
            &g("MULTIPOLYGON(((0 0, 1 0, 1 1, 0 1, 0 0)),((0 0, 1 0, 1 1, 0 1, 0 0)))"),
            GEO,
        );
        assert!((twice.unwrap() - one).abs() / one < 1e-9);
        let gc = length_m(
            &g("GEOMETRYCOLLECTION(POINT(5 5), LINESTRING(0 0, 1 0), LINESTRING(0 0, 1 0))"),
            GEO,
        );
        assert!((gc.unwrap() - 2.0 * 111_319.490_793_273_57).abs() < 1e-6);
    }

    #[test]
    fn models_and_units() {
        let s = area_m2(&g(SQUARE), DistanceModel::Haversine).unwrap();
        let e = area_m2(&g(SQUARE), GEO).unwrap();
        assert!((s - e).abs() / e < 0.01, "{s} {e}");
        let l = length_m(&g("LINESTRING(0 0, 1 0)"), DistanceModel::Haversine).unwrap();
        assert!((l - MEAN_RADIUS.to_radians()).abs() < 1e-6);
        let metre = Unit {
            kind: UnitKind::Length,
            factor: 1.0,
        };
        assert!(area(&g(SQUARE), &metre, GEO).is_err());
        let m2 = Unit {
            kind: UnitKind::Area,
            factor: 1.0,
        };
        assert!(length(&g(SQUARE), &m2, GEO).is_err());
        let mars = crate::ops::wkt(&format!("<http://example.org/crs/mars> {}", SQUARE));
        assert!(area_m2(&mars, GEO).is_err());
    }

    #[test]
    fn compute_metrics_matches_individual_functions() {
        let cases: Vec<&str> = vec![
            "POINT(0 0)",
            "MULTIPOINT((0 0), (1 1))",
            "LINESTRING(0 0, 1 0, 1 1)",
            "MULTILINESTRING((0 0, 1 0), (0 1, 1 1))",
            SQUARE,
            "POLYGON((0 0, 0 2, 2 2, 2 0, 0 0))",
            "POLYGON((0 0, 2 0, 2 2, 0 2, 0 0),(0.2 0.2, 1 0.2, 1 1, 0.2 1, 0.2 0.2))",
            "MULTIPOLYGON(((0 0, 1 0, 1 1, 0 1, 0 0)))",
            "MULTIPOLYGON(((0 0, 1 0, 1 1, 0 1, 0 0)),((2 0, 3 0, 3 1, 2 1, 2 0)))",
            "MULTIPOLYGON(((0 0, 1 0, 1 1, 0 1, 0 0)),((0.5 0, 1.5 0, 1.5 1, 0.5 1, 0.5 0)))",
            "GEOMETRYCOLLECTION(POINT(5 5), LINESTRING(0 0, 1 0), POLYGON((0 0, 1 0, 1 1, 0 1, 0 0)))",
            "POLYGON EMPTY",
            "POINT EMPTY",
            "GEOMETRYCOLLECTION EMPTY",
            "<http://www.opengis.net/def/crs/EPSG/0/3857> POLYGON((0 0, 100 0, 100 200, 0 200, 0 0))",
            "<http://www.opengis.net/def/crs/EPSG/0/3857> MULTIPOLYGON(((0 0, 3 0, 3 7, 0 7, 0 0)),((10 0, 14 0, 14 9, 10 9, 10 0)))",
            "<http://www.opengis.net/def/crs/EPSG/0/4326> POLYGON((0 0, 0 1, 1 1, 1 0, 0 0))",
        ];
        #[cfg(feature = "epsg")]
        let cases = {
            let mut cases = cases;
            // US survey feet projected CRS (linear_unit_m != 1.0) tests exact scaling order.
            cases.push(
                "<http://www.opengis.net/def/crs/EPSG/0/2263> POLYGON((980000 190000, 981000 190000, 981000 191500, 980000 191500, 980000 190000))",
            );
            cases.push(
                "<http://www.opengis.net/def/crs/EPSG/0/2263> MULTIPOLYGON(((980000 190000, 981000 190000, 981000 191500, 980000 191500, 980000 190000)),((985000 195000, 986300 195000, 986300 196700, 985000 196700, 985000 195000)))",
            );
            cases
        };
        for wkt in cases {
            let geom = g(wkt);
            for model in [DistanceModel::Geodesic, DistanceModel::Haversine] {
                let m = compute_metrics(&geom, model).unwrap_or_else(|e| panic!("{wkt}: {e}"));
                let a = area_m2(&geom, model).unwrap();
                let l = length_m(&geom, model).unwrap();
                let p = perimeter_m(&geom, model).unwrap();
                assert_eq!(m.dim, geom.dim(), "{wkt}");
                assert_eq!(
                    m.area_m2.to_bits(),
                    a.to_bits(),
                    "{wkt} {model:?} area: {} vs {a}",
                    m.area_m2
                );
                assert_eq!(
                    m.length_m.to_bits(),
                    l.to_bits(),
                    "{wkt} {model:?} len: {} vs {l}",
                    m.length_m
                );
                assert_eq!(
                    m.perimeter_m.to_bits(),
                    p.to_bits(),
                    "{wkt} {model:?} perim: {} vs {p}",
                    m.perimeter_m
                );
            }
        }
    }
}
