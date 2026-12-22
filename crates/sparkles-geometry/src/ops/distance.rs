//! Distances: geodesic (WGS 84), haversine, or Euclidean in projected CRSs, and the
//! search windows of a radius.
//!
//! On geographic CRSs the geometries' edges are straight in longitude/latitude (the
//! standard's computation model, as for the relations). The geodesic model measures
//! point to point with Karney's inverse solution; other pairs are 0 when they
//! intersect, else their closest points are found in an azimuthal equidistant
//! projection centred on the gap between their envelopes, refined along the edge, and
//! measured with the geodesic. The result is always the geodesic length between two
//! points of the geometries, so it never underestimates. The haversine model finds the
//! closest points planarly in degrees and measures them on a sphere of the mean Earth
//! radius (Jena's model).

use super::aeqd::{Aeqd, MEAN_RADIUS, wgs84};
use super::{OpError, guarded, in_crs, is_geographic, type_error};
use crate::DistanceModel;
use crate::geom::Geom;
use crate::units::{Unit, UnitKind};
use geo_index::rtree::sort::HilbertSort;
use geo_index::rtree::{NeighborsOptions, RTreeBuilder, RTreeIndex};
use geographiclib_rs::InverseGeodesic;
use georust::{BoundingRect, Coord, Geometry, Intersects, Relate};

/// The radius of the sphere on which great-circle distances never exceed WGS 84
/// geodesic distances between the same coordinates: `a(1 − e²)`, the smallest
/// meridional radius of curvature (at the equator).
pub const LOWER_BOUND_RADIUS: f64 = 6_335_439.0;

/// Shortest distance in metres between `a` and `b` (0 when they intersect).
pub fn distance_m(a: &Geom, b: &Geom, m: DistanceModel) -> Result<f64, OpError> {
    match is_geographic(&a.crs) {
        None => Err(unknown_crs()),
        Some(false) => {
            let b = pair(a, b)?;
            let u = a.crs.known().and_then(|c| c.linear_unit_m()).unwrap_or(1.0);
            Ok(euclidean(a, &b)? * u)
        }
        Some(true) => {
            // Geographic CRSs on datums other than WGS 84 shift to WGS 84 for geodesic
            // and spherical measures.
            let (a84, b84) = pair_wgs84(a, b)?;
            Ok(match closest(&a84, &b84, m)? {
                None => 0.0,
                Some(c) => c.metres,
            })
        }
    }
}

/// Shortest distance between `a` and `b` in unit `u` (an angle unit gives the central
/// angle on geographic CRSs).
pub fn distance(a: &Geom, b: &Geom, u: &Unit, m: DistanceModel) -> Result<f64, OpError> {
    match u.kind {
        UnitKind::Length => Ok(distance_m(a, b, m)? / u.factor),
        UnitKind::Angle => {
            match is_geographic(&a.crs) {
                Some(true) => {}
                Some(false) => {
                    return Err(type_error("distance: an angle unit needs a geographic CRS"));
                }
                None => return Err(unknown_crs()),
            }
            let (a84, b84) = pair_wgs84(a, b)?;
            Ok(match closest(&a84, &b84, m)? {
                None => 0.0,
                Some(c) => central_angle(c.p, c.q) / u.factor,
            })
        }
        UnitKind::Area => Err(type_error("distance: an area unit is not a length")),
    }
}

/// A lower bound in metres of the distance between the CRS84 point `p` and anything in
/// the CRS84 box `bbox`, valid for every distance model: the great-circle distance on
/// the sphere of [`LOWER_BOUND_RADIUS`] to the nearest point of the box.
pub fn lower_bound_m(p: [f64; 2], bbox: [f64; 4]) -> f64 {
    let [lon, lat] = p;
    let [x0, y0, x1, y1] = bbox;
    let (y0, y1) = (y0.max(-90.0), y1.min(90.0));
    if !(x0 <= x1 && y0 <= y1) {
        return 0.0;
    }
    let lat = lat.clamp(-90.0, 90.0);
    // At either pole all longitudes coincide, so distance is strictly meridional.
    // Likewise when the box spans the point's longitude (in any 360° representation),
    // the shortest path runs along the meridian.
    if lat.abs() >= 90.0
        || x1 - x0 >= 360.0
        || [lon, lon - 360.0, lon + 360.0]
            .iter()
            .any(|&l| x0 <= l && l <= x1)
    {
        return (lat - lat.clamp(y0, y1)).abs().to_radians() * LOWER_BOUND_RADIUS;
    }
    // else the nearest point lies on one of the two bounding meridians: the foot of the
    // perpendicular when it falls within the edge, else an end (handling ±90° poles
    // explicitly so floating-point cos(±π/2) > 0 never adds a spurious positive residual).
    let edge = |x: f64| -> f64 {
        let dl = (x - lon).to_radians();
        let (sp, cp) = lat.to_radians().sin_cos();
        let foot = sp.atan2(cp * dl.cos()).to_degrees();
        [foot.clamp(y0, y1), y0, y1]
            .into_iter()
            .map(|y| {
                if y >= 90.0 {
                    (90.0 - lat).to_radians()
                } else if y <= -90.0 {
                    (lat + 90.0).to_radians()
                } else {
                    central_angle(Coord { x: lon, y: lat }, Coord { x, y })
                }
            })
            .fold(f64::INFINITY, f64::min)
    };
    edge(x0).min(edge(x1)) * LOWER_BOUND_RADIUS
}

/// CRS84 boxes covering everything within `r_m` metres of the box `bbox84` (on the
/// sphere of [`LOWER_BOUND_RADIUS`], so every distance model's matches are inside):
/// wider in longitude at high latitudes, the full longitude range when a pole is
/// within reach, and split at the antimeridian.
pub fn radius_windows(bbox84: [f64; 4], r_m: f64) -> Vec<[f64; 4]> {
    let [x0, y0, x1, y1] = bbox84;
    let d = (r_m.max(0.0) / LOWER_BOUND_RADIUS).to_degrees();
    if !d.is_finite() {
        return vec![[-180.0, -90.0, 180.0, 90.0]];
    }
    let (lat0, lat1) = (y0 - d, y1 + d);
    if lat0 <= -90.0 || lat1 >= 90.0 {
        return vec![[
            x0.min(-180.0),
            lat0.max(-90.0),
            x1.max(180.0),
            lat1.min(90.0),
        ]];
    }
    // the widest longitude reach of a cap of radius d around a point of the box: at
    // the box's latitude farthest from the equator
    let far = y0.abs().max(y1.abs()).to_radians();
    let (sd, cf) = (d.to_radians().sin(), far.cos());
    if sd >= cf {
        return vec![[x0.min(-180.0), lat0, x1.max(180.0), lat1]];
    }
    let dl = (sd / cf).asin().to_degrees();
    let (lon0, lon1) = (x0 - dl, x1 + dl);
    if lon1 - lon0 >= 360.0 {
        return vec![[x0.min(-180.0), lat0, x1.max(180.0), lat1]];
    }
    // the part beyond ±180 is clipped (unless the box itself extends there) and also
    // searched where it wraps to
    let mut out = vec![[
        lon0.max(x0.min(-180.0)),
        lat0,
        lon1.min(x1.max(180.0)),
        lat1,
    ]];
    if lon0 < -180.0 {
        out.push([lon0 + 360.0, lat0, 180.0, lat1]);
    }
    if lon1 > 180.0 {
        out.push([-180.0, lat0, lon1 - 360.0, lat1]);
    }
    out
}

fn unknown_crs() -> OpError {
    type_error("distance: the CRS has no known unit")
}

/// `b` in `a`'s CRS, both not empty.
fn pair<'a>(a: &Geom, b: &'a Geom) -> Result<std::borrow::Cow<'a, Geom>, OpError> {
    if a.empty || b.empty {
        return Err(type_error(
            "distance: an empty geometry has no closest point",
        ));
    }
    in_crs(b, &a.crs)
}

/// Both geometries on WGS 84 (CRS84), shifting any non-WGS84 geographic or projected CRS.
fn pair_wgs84<'a>(
    a: &'a Geom,
    b: &'a Geom,
) -> Result<(std::borrow::Cow<'a, Geom>, std::borrow::Cow<'a, Geom>), OpError> {
    if a.empty || b.empty {
        return Err(type_error(
            "distance: an empty geometry has no closest point",
        ));
    }
    let wgs84 = crate::crs::CrsRef::Known(crate::crs::CRS84);
    Ok((in_crs(a, &wgs84)?, in_crs(b, &wgs84)?))
}

/// Two closest points (longitude/latitude) of disjoint geometries, and their distance.
#[derive(Clone, Copy, Debug)]
struct Closest {
    p: Coord<f64>,
    q: Coord<f64>,
    metres: f64,
}

/// The closest points of `a` and `b` under the model; `None` when they intersect.
fn closest(a: &Geom, b: &Geom, m: DistanceModel) -> Result<Option<Closest>, OpError> {
    if let (Geometry::Point(p), Geometry::Point(q)) = (&a.g, &b.g) {
        let (p, q) = (p.0, q.0);
        return Ok(Some(Closest {
            p,
            q,
            metres: measure(m, p, q),
        }));
    }
    if intersects(a, b)? {
        return Ok(None);
    }
    let (sa, sb) = (Shape::of(&a.g), Shape::of(&b.g));
    let (Some(ra), Some(rb)) = (a.g.bounding_rect(), b.g.bounding_rect()) else {
        return Ok(None);
    };
    // b in the 360° representation nearest to a
    let shift = {
        let (ca, cb) = (ra.center().x, rb.center().x);
        if cb - ca > 180.0 {
            -360.0
        } else if ca - cb > 180.0 {
            360.0
        } else {
            0.0
        }
    };
    match m {
        DistanceModel::Haversine => {
            let pb: Vec<Coord<f64>> = sb
                .pts
                .iter()
                .map(|c| Coord {
                    x: c.x + shift,
                    y: c.y,
                })
                .collect();
            let best = nearest_pairs(&sa, &sa.pts, &sb, &pb, 1);
            Ok(best.first().map(|c| {
                let (p, q) = c.points(&sa, &sb, c.t);
                Closest {
                    p,
                    q,
                    metres: haversine(p, q),
                }
            }))
        }
        DistanceModel::Geodesic => {
            // centre of the gap between the envelopes (the middle of their overlap
            // on an axis where they overlap)
            let mid = |a0: f64, a1: f64, b0: f64, b1: f64| {
                let (lo, hi) = (a0.max(b0), a1.min(b1));
                (lo + hi) / 2.0
            };
            let lon0 = mid(
                ra.min().x,
                ra.max().x,
                rb.min().x + shift,
                rb.max().x + shift,
            );
            let lat0 = mid(ra.min().y, ra.max().y, rb.min().y, rb.max().y).clamp(-90.0, 90.0);
            let proj = Aeqd::sphere(lon0, lat0);
            let fwd = |s: &Shape| -> Vec<Coord<f64>> {
                s.pts
                    .iter()
                    .map(|c| {
                        let (x, y) = proj.forward(c.x, c.y);
                        Coord { x, y }
                    })
                    .collect()
            };
            let (pa, pb) = (fwd(&sa), fwd(&sb));
            let mut best: Option<Closest> = None;
            for c in nearest_pairs(&sa, &pa, &sb, &pb, 3) {
                let found = c.refine(&sa, &sb);
                if best.is_none_or(|b| found.metres < b.metres) {
                    best = Some(found);
                }
            }
            Ok(best)
        }
    }
}

/// Euclidean distance in CRS units (metres for the projected CRSs).
fn euclidean(a: &Geom, b: &Geom) -> Result<f64, OpError> {
    if intersects(a, b)? {
        return Ok(0.0);
    }
    let (sa, sb) = (Shape::of(&a.g), Shape::of(&b.g));
    Ok(nearest_pairs(&sa, &sa.pts, &sb, &sb.pts, 1)
        .first()
        .map_or(0.0, |c| c.d2.sqrt()))
}

fn intersects(a: &Geom, b: &Geom) -> Result<bool, OpError> {
    // the relate graph is O((n + m) log(n + m)); the direct test can be O(n·m)
    if u64::from(a.vertices) * u64::from(b.vertices) > 1 << 20 {
        guarded("distance", || a.g.relate(&b.g).is_intersects())
    } else {
        guarded("distance", || a.g.intersects(&b.g))
    }
}

fn measure(m: DistanceModel, p: Coord<f64>, q: Coord<f64>) -> f64 {
    match m {
        DistanceModel::Geodesic => geodesic(p, q),
        DistanceModel::Haversine => haversine(p, q),
    }
}

/// WGS 84 geodesic distance in metres between two (longitude, latitude) points.
#[doc(hidden)]
pub fn geodesic(p: Coord<f64>, q: Coord<f64>) -> f64 {
    wgs84().inverse(p.y, p.x, q.y, q.x)
}

/// Great-circle distance on the sphere of the mean Earth radius.
#[doc(hidden)]
pub fn haversine(p: Coord<f64>, q: Coord<f64>) -> f64 {
    central_angle(p, q) * MEAN_RADIUS
}

/// The central angle in radians between two (longitude, latitude) points (haversine
/// formula).
#[doc(hidden)]
pub fn central_angle(p: Coord<f64>, q: Coord<f64>) -> f64 {
    let (lat1, lat2) = (p.y.to_radians(), q.y.to_radians());
    let h = ((lat2 - lat1) / 2.0).sin().powi(2)
        + lat1.cos() * lat2.cos() * ((q.x - p.x).to_radians() / 2.0).sin().powi(2);
    2.0 * h.clamp(0.0, 1.0).sqrt().asin()
}

/// A geometry as vertices and segments between them (a point is a segment from a
/// vertex to itself; polygon rings are their edges).
struct Shape {
    pts: Vec<Coord<f64>>,
    segs: Vec<[u32; 2]>,
}

impl Shape {
    fn of(g: &Geometry<f64>) -> Shape {
        let mut s = Shape {
            pts: Vec::new(),
            segs: Vec::new(),
        };
        s.add(g);
        s
    }

    fn add(&mut self, g: &Geometry<f64>) {
        use Geometry as G;
        match g {
            G::Point(p) => self.path(std::iter::once(p.0)),
            G::Line(l) => self.path([l.start, l.end].into_iter()),
            G::LineString(l) => self.path(l.0.iter().copied()),
            G::Polygon(p) => {
                self.path(p.exterior().0.iter().copied());
                for r in p.interiors() {
                    self.path(r.0.iter().copied());
                }
            }
            G::MultiPoint(m) => m.0.iter().for_each(|p| self.path(std::iter::once(p.0))),
            G::MultiLineString(m) => m.0.iter().for_each(|l| self.path(l.0.iter().copied())),
            G::MultiPolygon(m) => m.0.iter().for_each(|p| self.add(&G::Polygon(p.clone()))),
            G::GeometryCollection(c) => c.0.iter().for_each(|m| self.add(m)),
            G::Rect(r) => self.add(&G::Polygon(r.to_polygon())),
            G::Triangle(t) => self.add(&G::Polygon(t.to_polygon())),
        }
    }

    /// A polyline (a single vertex: a point).
    fn path(&mut self, cs: impl Iterator<Item = Coord<f64>>) {
        let first = self.pts.len() as u32;
        self.pts.extend(cs);
        let n = self.pts.len() as u32 - first;
        match n {
            0 => {}
            1 => self.segs.push([first, first]),
            _ => self.segs.extend((first..first + n - 1).map(|i| [i, i + 1])),
        }
    }
}

/// A vertex of one geometry and the nearest point of a segment of the other, in the
/// plane the search ran in.
#[derive(Clone, Copy, Debug)]
struct Cand {
    d2: f64,
    /// the vertex belongs to the first geometry
    a_vertex: bool,
    v: u32,
    seg: u32,
    t: f64,
}

impl Cand {
    /// The two points in the geometries' own coordinates: the vertex and the point at
    /// `t` along the segment, first geometry first.
    fn points(&self, a: &Shape, b: &Shape, t: f64) -> (Coord<f64>, Coord<f64>) {
        let (vs, ss) = if self.a_vertex { (a, b) } else { (b, a) };
        let v = vs.pts[self.v as usize];
        let [i, j] = ss.segs[self.seg as usize];
        let (s0, s1) = (ss.pts[i as usize], ss.pts[j as usize]);
        let on = Coord {
            x: s0.x + (s1.x - s0.x) * t,
            y: s0.y + (s1.y - s0.y) * t,
        };
        if self.a_vertex { (v, on) } else { (on, v) }
    }

    /// The geodesic distance from the vertex to the segment near `t`: a golden-section
    /// search of the parameter in a bracket around the projection's answer.
    fn refine(&self, a: &Shape, b: &Shape) -> Closest {
        let f = |t: f64| {
            let (p, q) = self.points(a, b, t);
            (geodesic(p, q), p, q)
        };
        let mut best = f(self.t);
        let [i, j] = if self.a_vertex { b } else { a }.segs[self.seg as usize];
        if i != j {
            const PHI: f64 = 0.618_033_988_749_894_8;
            let (mut lo, mut hi) = ((self.t - 0.05).max(0.0), (self.t + 0.05).min(1.0));
            let mut x1 = hi - PHI * (hi - lo);
            let mut x2 = lo + PHI * (hi - lo);
            let (mut f1, mut f2) = (f(x1), f(x2));
            for _ in 0..30 {
                if f1.0 <= f2.0 {
                    hi = x2;
                    (x2, f2) = (x1, f1);
                    x1 = hi - PHI * (hi - lo);
                    f1 = f(x1);
                } else {
                    lo = x1;
                    (x1, f1) = (x2, f2);
                    x2 = lo + PHI * (hi - lo);
                    f2 = f(x2);
                }
                if hi - lo < 1e-9 {
                    break;
                }
            }
            for c in [f1, f2] {
                if c.0 < best.0 {
                    best = c;
                }
            }
        }
        Closest {
            p: best.1,
            q: best.2,
            metres: best.0,
        }
    }
}

/// Squared distance from `p` to the segment `s0 s1`, and the parameter of the nearest
/// point.
fn point_segment(p: Coord<f64>, s0: Coord<f64>, s1: Coord<f64>) -> (f64, f64) {
    let (dx, dy) = (s1.x - s0.x, s1.y - s0.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.x - s0.x) * dx + (p.y - s0.y) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (ex, ey) = (s0.x + dx * t - p.x, s0.y + dy * t - p.y);
    (ex * ex + ey * ey, t)
}

/// The `keep` closest (vertex, segment) pairs between two shapes whose vertices are at
/// `pa` and `pb` in a plane. Two disjoint segments are closest at a vertex of one of
/// them, so the vertices of each against the segments of the other cover every pair.
fn nearest_pairs(
    a: &Shape,
    pa: &[Coord<f64>],
    b: &Shape,
    pb: &[Coord<f64>],
    keep: usize,
) -> Vec<Cand> {
    // At most three candidates survive. Insert after all earlier ties, including
    // those from the opposite direction, just as a stable sort of the stream would.
    let mut out = Vec::with_capacity(keep);
    let mut admit = |c: Cand| {
        let i = out.partition_point(|x: &Cand| x.d2.total_cmp(&c.d2).is_le());
        if i < keep {
            if out.len() == keep {
                out.pop();
            }
            out.insert(i, c);
        }
    };
    nearest_to(pa, b, pb, true, &mut admit);
    nearest_to(pb, a, pa, false, &mut admit);
    out
}

/// For each vertex at `vs`, the nearest segment of `s` (vertices at `ps`).
fn nearest_to(
    vs: &[Coord<f64>],
    s: &Shape,
    ps: &[Coord<f64>],
    a_vertex: bool,
    mut admit: impl FnMut(Cand),
) {
    let seg = |k: usize| {
        let [i, j] = s.segs[k];
        (ps[i as usize], ps[j as usize])
    };
    if s.segs.is_empty() {
        return;
    }
    if vs.len().saturating_mul(s.segs.len()) <= 4096 || s.segs.len() < 16 {
        for (v, &p) in vs.iter().enumerate() {
            let mut best = (f64::INFINITY, 0, 0.0);
            for k in 0..s.segs.len() {
                let (s0, s1) = seg(k);
                // For a point probe, bound the very same projected
                // interpolation used by point_segment. Its rounded endpoint
                // can differ from s1. Monotonicity for t in [0,1] gives a
                // lower bound even when that subtraction loses precision.
                if vs.len() == 1 && best.0.is_finite() {
                    let lower = |a: f64, b: f64, x: f64| {
                        let end = a + (b - a);
                        let d = (a.min(end) - x).max(x - a.max(end)).max(0.0);
                        d * d
                    };
                    if lower(s0.x, s1.x, p.x) + lower(s0.y, s1.y, p.y) >= best.0 {
                        continue;
                    }
                }
                let (d2, t) = point_segment(p, s0, s1);
                if d2 < best.0 {
                    best = (d2, k, t);
                }
            }
            admit(Cand {
                d2: best.0,
                a_vertex,
                v: v as u32,
                seg: best.1 as u32,
                t: best.2,
            });
        }
        return;
    }
    let mut builder = RTreeBuilder::<f64>::new(s.segs.len() as u32);
    for k in 0..s.segs.len() {
        let (s0, s1) = seg(k);
        builder.add(
            s0.x.min(s1.x),
            s0.y.min(s1.y),
            s0.x.max(s1.x),
            s0.y.max(s1.y),
        );
    }
    let tree = builder.finish::<HilbertSort>();
    for (v, &p) in vs.iter().enumerate() {
        let box_d2 = |[x0, y0, x1, y1]: [f64; 4]| {
            let dx = (x0 - p.x).max(0.0).max(p.x - x1);
            let dy = (y0 - p.y).max(0.0).max(p.y - y1);
            dx * dx + dy * dy
        };
        let found = tree.neighbors_with_callbacks(NeighborsOptions::new(), box_d2, |k, _| {
            let (s0, s1) = seg(k as usize);
            Some(point_segment(p, s0, s1).0)
        });
        if let Some(&(k, d2)) = found.first() {
            let (s0, s1) = seg(k as usize);
            let (_, t) = point_segment(p, s0, s1);
            admit(Cand {
                d2,
                a_vertex,
                v: v as u32,
                seg: k,
                t,
            });
        }
    }
}

#[cfg(test)]
#[path = "distance_tests.rs"]
mod tests;
