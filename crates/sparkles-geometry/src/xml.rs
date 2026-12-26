//! `geo:gmlLiteral` and `geo:kmlLiteral`: reading GML and KML geometries into the
//! geometry model, and writing them back.
//!
//! GML covers levels 0 and 1 of the GML 3.2 Simple Features profile (`Point`,
//! `LineString`, `LinearRing`, `Polygon`, `MultiPoint`, `MultiCurve`, `MultiSurface`,
//! `MultiGeometry`), with `Curve`, `Surface`, `Ring`, `PolyhedralSurface`, `Tin` and
//! `Envelope` when their segments and patches are linear, and the GML 2 forms
//! (`coordinates`, `outerBoundaryIs`, `MultiLineString`, `MultiPolygon`). The root
//! element's `srsName` names the CRS (CRS84 when it has none), and coordinates are in that
//! CRS's axis order, as in WKT. `srsDimension` on the root or on a `posList` gives the
//! ordinates per position (2 by default, 3 for a 3D CRS).
//!
//! KML covers the KML 2.2 geometries `Point`, `LineString`, `LinearRing`, `Polygon` and
//! `MultiGeometry`. KML is always longitude, latitude and an optional altitude on WGS 84
//! (CRS84).
//!
//! Elements are matched by their local names, whatever their namespace, so GML written
//! with an outdated or missing namespace still reads.

use super::crs::{CRS84, CrsKind, CrsRef};
use super::geom::{Geom, GeomError, GeomType};
use super::parse::{Acc, MAX_DEPTH, check_ring};
use super::write::number;
use georust::{
    Coord, Geometry, GeometryCollection, LineString, MultiLineString, MultiPoint, MultiPolygon,
    Point, Polygon,
};
use quick_xml::escape::unescape;
use quick_xml::events::{BytesStart, Event};

/// The GML 3.2 namespace, written on GML output.
pub const GML_NS: &str = "http://www.opengis.net/gml/3.2";
/// The KML 2.2 namespace, written on KML output.
pub const KML_NS: &str = "http://www.opengis.net/kml/2.2";
/// Default chord error bound (metres) when linearizing curved GML segments in CRSs with
/// known length/geographic units.
pub const DEFAULT_ARC_TOLERANCE_M: f64 = 0.1;
/// Default relative chord error bound (fraction of diameter) when linearizing curved GML
/// segments in CRSs without known units.
pub const DEFAULT_ARC_TOLERANCE_REL: f64 = 1e-6;
/// Metres per degree of latitude on WGS 84 (used to convert [`DEFAULT_ARC_TOLERANCE_M`]
/// into a conservative degree bound for geographic CRSs).
const METRES_PER_DEGREE: f64 = 111_319.490_793_273_57;

/// Deepest element nesting read.
const MAX_ELEMENT_DEPTH: usize = 4 * MAX_DEPTH;

// ---------------------------------------------------------------------------------------
// A small element tree

/// An element: its local name, attributes (local names), text and children.
struct El {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<El>,
}

impl El {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, name: &str) -> Option<&El> {
        self.children.iter().find(|c| c.name == name)
    }

    fn children_named<'a>(&'a self, names: &'a [&str]) -> impl Iterator<Item = &'a El> + 'a {
        self.children
            .iter()
            .filter(move |c| names.contains(&c.name.as_str()))
    }
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

fn element(e: &BytesStart<'_>, at: usize) -> Result<El, GeomError> {
    let mut attrs = Vec::new();
    for a in e.attributes() {
        let a = a.map_err(|err| GeomError::at(at, format!("invalid XML attribute: {err}")))?;
        let key = a.key.as_ref();
        if key.starts_with("xmlns") {
            continue;
        }
        let v = unescape(&a.value)
            .map_err(|err| GeomError::at(at, format!("invalid XML attribute: {err}")))?;
        attrs.push((local(key), v.into_owned()));
    }
    Ok(El {
        name: local(e.name().as_ref()),
        attrs,
        text: String::new(),
        children: Vec::new(),
    })
}

/// Forgets the white space that the open element has before a child element.
fn drop_indentation(stack: &mut [El]) {
    if let Some(el) = stack.last_mut()
        && el.text.trim_ascii_start().is_empty()
    {
        el.text.clear();
    }
}

/// The root element of an XML fragment (offsets in errors are into `lex`).
fn read(lex: &str) -> Result<El, GeomError> {
    let mut r = quick_xml::Reader::from_str(lex);
    // the raw text read since the last markup and where it starts: quick-xml gives each
    // reference as an event of its own. A comment or a CDATA section also splits the text of
    // an element, so its ends are trimmed only when the element closes
    let mut run = String::new();
    let mut run_at = 0;
    let mut stack: Vec<El> = Vec::new();
    let mut root: Option<El> = None;
    let attach = |el: El, stack: &mut Vec<El>, root: &mut Option<El>, at: usize| {
        match stack.last_mut() {
            Some(parent) => parent.children.push(el),
            None if root.is_none() => *root = Some(el),
            None => return Err(GeomError::at(at, "more than one root element")),
        }
        Ok(())
    };
    loop {
        let at = usize::try_from(r.buffer_position()).unwrap_or(0);
        let ev = r.read_event().map_err(|e| {
            GeomError::at(
                usize::try_from(r.error_position()).unwrap_or(at),
                format!("invalid XML: {e}"),
            )
        })?;
        match &ev {
            Event::Text(t) => {
                if run.is_empty() {
                    run_at = at;
                }
                run.push_str(t);
                continue;
            }
            Event::GeneralRef(name) => {
                if run.is_empty() {
                    run_at = at;
                }
                run.push('&');
                run.push_str(name);
                run.push(';');
                continue;
            }
            _ => {}
        }
        if !run.is_empty() {
            let s = unescape(&run)
                .map_err(|e| GeomError::at(run_at, format!("invalid XML text: {e}")))?;
            match stack.last_mut() {
                Some(el) => el.text.push_str(&s),
                None if s.trim().is_empty() => {}
                None => return Err(GeomError::at(run_at, "text outside the root element")),
            }
        }
        run.clear();
        match ev {
            Event::Start(e) => {
                if stack.len() >= MAX_ELEMENT_DEPTH {
                    return Err(GeomError::at(
                        at,
                        format!("elements nested deeper than {MAX_ELEMENT_DEPTH} levels"),
                    ));
                }
                if root.is_some() {
                    return Err(GeomError::at(at, "more than one root element"));
                }
                drop_indentation(&mut stack);
                stack.push(element(&e, at)?);
            }
            Event::Empty(e) => {
                let el = element(&e, at)?;
                drop_indentation(&mut stack);
                attach(el, &mut stack, &mut root, at)?;
            }
            Event::End(_) => {
                let mut el = stack
                    .pop()
                    .ok_or_else(|| GeomError::at(at, "unbalanced end tag"))?;
                let text = el.text.trim_ascii();
                if text.len() < el.text.len() {
                    el.text = text.to_owned();
                }
                attach(el, &mut stack, &mut root, at)?;
            }
            Event::CData(t) => {
                if let Some(el) = stack.last_mut() {
                    el.text.push_str(&t);
                }
            }
            Event::Text(_) | Event::GeneralRef(_) => unreachable!("read into the run above"),
            Event::Eof => break,
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) | Event::DocType(_) => {}
        }
    }
    if !stack.is_empty() {
        return Err(GeomError::at(lex.len(), "unclosed element"));
    }
    root.ok_or_else(|| GeomError::at(0, "no root element"))
}

/// Numbers separated by whitespace.
fn numbers(text: &str) -> Result<Vec<f64>, String> {
    text.split_ascii_whitespace()
        .map(|t| {
            t.parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("{t:?} is not a number"))
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// GML

#[derive(Clone, Copy, Debug)]
enum ArcTolerance {
    /// Fixed chord error bound in internal CRS units (metres for projected, degrees for geographic).
    Fixed(f64),
    /// Relative chord error bound (fraction of the arc circle's diameter) for unknown CRSs.
    Relative(f64),
}

impl ArcTolerance {
    fn for_crs(crs: &CrsRef) -> ArcTolerance {
        match crs.known() {
            Some(id) if id.is_geographic() => {
                let deg = DEFAULT_ARC_TOLERANCE_M / METRES_PER_DEGREE;
                let tol = deg.to_radians() / id.angular_unit_rad();
                ArcTolerance::Fixed(tol)
            }
            Some(id) => {
                let unit_m = id.linear_unit_m().unwrap_or(1.0);
                ArcTolerance::Fixed(DEFAULT_ARC_TOLERANCE_M / unit_m)
            }
            None => ArcTolerance::Relative(DEFAULT_ARC_TOLERANCE_REL),
        }
    }

    fn for_radius(self, radius: f64) -> f64 {
        match self {
            ArcTolerance::Fixed(t) => t,
            ArcTolerance::Relative(rel) => (2.0 * radius * rel).max(1e-12),
        }
    }
}

struct Gml {
    acc: Acc,
    /// ordinates per `posList` position, unless the element says
    dim: usize,
    arc_tol: ArcTolerance,
}

/// Parse a `geo:gmlLiteral`.
pub(super) fn parse_gml(lex: &str, max_vertices: u32) -> Result<Geom, GeomError> {
    if lex.trim().is_empty() {
        return Ok(Geom::empty(
            CrsRef::Known(CRS84),
            GeomType::GeometryCollection,
        ));
    }
    let root = read(lex)?;
    let crs = match root.attr("srsName").map(str::trim) {
        Some(s) if !s.is_empty() => CrsRef::from_iri(Some(s)),
        _ => CrsRef::Known(CRS84),
    };
    let crs_dim = match crs.known().map(|c| c.kind()) {
        Some(CrsKind::Geographic3D) => 3,
        _ => 2,
    };
    let dim = match root.attr("srsDimension") {
        Some(d) => dimension(d).map_err(GeomError::new)?,
        None => crs_dim,
    };
    let mut acc = Acc::new(max_vertices);
    acc.swap = crs.known().is_some_and(|id| id.lat_first());
    let arc_tol = ArcTolerance::for_crs(&crs);
    let mut p = Gml { acc, dim, arc_tol };
    let (declared, g) = p.geometry(&root, 0).map_err(GeomError::new)?;
    Ok(p.acc.finish(crs, declared, g))
}

fn dimension(d: &str) -> Result<usize, String> {
    match d.trim().parse::<usize>() {
        Ok(n @ 2..=4) => Ok(n),
        _ => Err(format!("srsDimension {d:?} is not 2, 3 or 4")),
    }
}

impl Gml {
    fn geometry(&mut self, el: &El, depth: usize) -> Result<(GeomType, Geometry<f64>), String> {
        if depth > MAX_DEPTH {
            return Err(format!("geometries nested deeper than {MAX_DEPTH} levels"));
        }
        Ok(match el.name.as_str() {
            "Point" => {
                let cs = self.positions(el)?;
                match cs.as_slice() {
                    [] => (GeomType::Point, MultiPoint::new(vec![]).into()),
                    [c] => (GeomType::Point, Point(*c).into()),
                    _ => return Err("a gml:Point has more than one position".into()),
                }
            }
            "LineString" => (GeomType::LineString, self.line(el)?.into()),
            "LinearRing" => (GeomType::LinearRing, self.ring(el)?.into()),
            "Ring" => (GeomType::LinearRing, self.ring(el)?.into()),
            "Curve" | "OrientableCurve" | "CompositeCurve" => {
                (GeomType::LineString, self.curve(el, depth)?.into())
            }
            "Polygon" | "PolygonPatch" | "Triangle" => {
                (GeomType::Polygon, self.polygon(el, depth)?.into())
            }
            "Envelope" => (GeomType::Polygon, self.envelope(el)?.into()),
            "Surface" | "OrientableSurface" | "CompositeSurface" => {
                let ps = self.patches(el, depth)?;
                if ps.len() == 1 {
                    let p = ps.into_iter().next().expect("one patch");
                    (GeomType::Polygon, p.into())
                } else {
                    (GeomType::MultiPolygon, MultiPolygon::new(ps).into())
                }
            }
            "PolyhedralSurface" => (
                GeomType::PolyhedralSurface,
                MultiPolygon::new(self.patches(el, depth)?).into(),
            ),
            "Tin" | "TriangulatedSurface" => (
                GeomType::Tin,
                MultiPolygon::new(self.patches(el, depth)?).into(),
            ),
            "MultiPoint" => {
                let mut ps = Vec::new();
                for m in self.members(el, &["pointMember", "pointMembers"]) {
                    match self.geometry(m, depth + 1)? {
                        (_, Geometry::Point(p)) => ps.push(p),
                        (_, Geometry::MultiPoint(e)) if e.0.is_empty() => {}
                        _ => return Err("a gml:MultiPoint member is not a point".into()),
                    }
                }
                (GeomType::MultiPoint, MultiPoint::new(ps).into())
            }
            "MultiCurve" | "MultiLineString" => {
                let mut ls = Vec::new();
                for m in self.members(el, &["curveMember", "curveMembers", "lineStringMember"]) {
                    match self.geometry(m, depth + 1)? {
                        (_, Geometry::LineString(l)) => ls.push(l),
                        _ => return Err("a gml:MultiCurve member is not a curve".into()),
                    }
                }
                (GeomType::MultiLineString, MultiLineString::new(ls).into())
            }
            "MultiSurface" | "MultiPolygon" => {
                let mut ps = Vec::new();
                for m in self.members(el, &["surfaceMember", "surfaceMembers", "polygonMember"]) {
                    match self.geometry(m, depth + 1)? {
                        (_, Geometry::Polygon(p)) => ps.push(p),
                        (_, Geometry::MultiPolygon(mp)) => ps.extend(mp.0),
                        _ => return Err("a gml:MultiSurface member is not a surface".into()),
                    }
                }
                (GeomType::MultiPolygon, MultiPolygon::new(ps).into())
            }
            "MultiGeometry" => {
                let mut gs = Vec::new();
                for m in self.members(el, &["geometryMember", "geometryMembers"]) {
                    gs.push(self.geometry(m, depth + 1)?.1);
                }
                (
                    GeomType::GeometryCollection,
                    Geometry::GeometryCollection(GeometryCollection::new_from(gs)),
                )
            }
            other => return Err(format!("gml:{other} is not a supported GML geometry")),
        })
    }

    /// The geometries of the member properties `names` of a multi-geometry: one per
    /// `…Member`, any number per `…Members`.
    fn members<'a>(&self, el: &'a El, names: &'a [&str]) -> Vec<&'a El> {
        el.children_named(names)
            .flat_map(|m| m.children.iter())
            .collect()
    }

    /// The positions of an element: a `posList`, `pos` elements, GML 2 `coordinates`,
    /// or `pointProperty`/`pointRep` points.
    fn positions(&mut self, el: &El) -> Result<Vec<Coord<f64>>, String> {
        let mut out = Vec::new();
        for c in &el.children {
            match c.name.as_str() {
                "posList" => {
                    let dim = match c.attr("srsDimension") {
                        Some(d) => dimension(d)?,
                        None => self.dim,
                    };
                    let ns = numbers(&c.text)?;
                    if ns.len() % dim != 0 {
                        return Err(format!(
                            "a gml:posList has {} numbers, not a multiple of {dim}",
                            ns.len()
                        ));
                    }
                    for p in ns.chunks(dim) {
                        out.push(self.acc.coord(p)?);
                    }
                }
                "pos" => {
                    let ns = numbers(&c.text)?;
                    if !ns.is_empty() {
                        out.push(self.acc.coord(&ns)?);
                    }
                }
                "coordinates" => {
                    let cs = c.attr("cs").unwrap_or(",");
                    let decimal = c.attr("decimal").unwrap_or(".");
                    let tuples: Vec<&str> = match c.attr("ts") {
                        Some(ts) if !ts.trim().is_empty() => c.text.split(ts).collect(),
                        _ => c.text.split_ascii_whitespace().collect(),
                    };
                    for t in tuples.into_iter().map(str::trim).filter(|t| !t.is_empty()) {
                        let ords = t
                            .split(cs)
                            .map(|o| {
                                let o = o.trim().replace(decimal, ".");
                                o.parse::<f64>()
                                    .ok()
                                    .filter(|v| v.is_finite())
                                    .ok_or_else(|| format!("{o:?} is not a number"))
                            })
                            .collect::<Result<Vec<f64>, String>>()?;
                        out.push(self.acc.coord(&ords)?);
                    }
                }
                "pointProperty" | "pointRep" => {
                    for p in &c.children {
                        out.extend(self.positions(p)?);
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn line(&mut self, el: &El) -> Result<LineString<f64>, String> {
        let cs = self.positions(el)?;
        if cs.len() == 1 {
            return Err("a line has 1 point, at least 2 needed".into());
        }
        Ok(LineString::new(cs))
    }

    /// A `LinearRing`, or a `Ring` of curve members.
    fn ring(&mut self, el: &El) -> Result<LineString<f64>, String> {
        let cs = if el.name == "Ring" {
            let mut cs: Vec<Coord<f64>> = Vec::new();
            for m in self.members(el, &["curveMember"]) {
                let part = self.curve_or_line(m, 1)?;
                join(&mut cs, part.0);
            }
            cs
        } else {
            self.positions(el)?
        };
        if !cs.is_empty() {
            check_ring(&cs)?;
        }
        Ok(LineString::new(cs))
    }

    fn curve_or_line(&mut self, el: &El, depth: usize) -> Result<LineString<f64>, String> {
        match self.geometry(el, depth)? {
            (_, Geometry::LineString(l)) => Ok(l),
            _ => Err(format!("gml:{} is not a curve", el.name)),
        }
    }

    /// A `Curve` of linear or circular-arc segments (`LineStringSegment`, `Arc`,
    /// `ArcString`, `Circle`), or the curve members of an orientable or composite curve,
    /// joined end to end.
    fn curve(&mut self, el: &El, depth: usize) -> Result<LineString<f64>, String> {
        let mut cs: Vec<Coord<f64>> = Vec::new();
        if let Some(segs) = el.child("segments") {
            for s in &segs.children {
                match s.name.as_str() {
                    "LineStringSegment" => {
                        let part = self.positions(s)?;
                        join(&mut cs, part);
                    }
                    "Arc" => {
                        let pts = self.positions(s)?;
                        if pts.len() != 3 {
                            return Err(format!("a gml:Arc needs 3 positions, got {}", pts.len()));
                        }
                        let part = self.densify_arc(pts[0], pts[1], pts[2], false)?;
                        join(&mut cs, part);
                    }
                    "ArcString" => {
                        let pts = self.positions(s)?;
                        if pts.len() < 3 || pts.len() % 2 == 0 {
                            return Err(format!(
                                "a gml:ArcString needs 2n+1 (>= 3) positions, got {}",
                                pts.len()
                            ));
                        }
                        for i in (0..pts.len() - 2).step_by(2) {
                            let part = self.densify_arc(pts[i], pts[i + 1], pts[i + 2], false)?;
                            join(&mut cs, part);
                        }
                    }
                    "Circle" => {
                        let pts = self.positions(s)?;
                        if pts.len() != 3 {
                            return Err(format!(
                                "a gml:Circle needs 3 positions, got {}",
                                pts.len()
                            ));
                        }
                        let part = self.densify_arc(pts[0], pts[1], pts[2], true)?;
                        join(&mut cs, part);
                    }
                    other => {
                        return Err(format!(
                            "gml:{other} segments are not supported (only gml:LineStringSegment, \
                             gml:Arc, gml:ArcString and gml:Circle)"
                        ));
                    }
                }
            }
        } else {
            for m in self.members(el, &["baseCurve", "curveMember"]) {
                let part = self.curve_or_line(m, depth + 1)?;
                join(&mut cs, part.0);
            }
        }
        if cs.len() == 1 {
            return Err("a curve has 1 point, at least 2 needed".into());
        }
        Ok(LineString::new(cs))
    }

    /// Densify a circular arc passing through `(p0, p1, p2)` (or a full circle when
    /// `full_circle` is true) into line segments whose chord error (sagitta) does not
    /// exceed `self.arc_tol`.
    fn densify_arc(
        &mut self,
        p0: Coord<f64>,
        p1: Coord<f64>,
        p2: Coord<f64>,
        full_circle: bool,
    ) -> Result<Vec<Coord<f64>>, String> {
        let bx = p1.x - p0.x;
        let by = p1.y - p0.y;
        let cx = p2.x - p0.x;
        let cy = p2.y - p0.y;
        let d = 2.0 * (bx * cy - by * cx);
        let scale = bx
            .hypot(by)
            .max(cx.hypot(cy))
            .max((p2.x - p1.x).hypot(p2.y - p1.y));
        if scale == 0.0 || !d.is_finite() || d.abs() <= 1e-12 * scale * scale {
            if full_circle {
                return Err("a gml:Circle requires 3 non-collinear positions".into());
            }
            return Ok(vec![p0, p1, p2]);
        }
        let b2 = bx * bx + by * by;
        let c2 = cx * cx + cy * cy;
        let ux = (cy * b2 - by * c2) / d;
        let uy = (bx * c2 - cx * b2) / d;
        let radius = ux.hypot(uy);
        if !(radius > 0.0 && radius.is_finite()) {
            if full_circle {
                return Err("a gml:Circle requires 3 non-collinear positions".into());
            }
            return Ok(vec![p0, p1, p2]);
        }
        let ox = p0.x + ux;
        let oy = p0.y + uy;
        let a0 = (p0.y - oy).atan2(p0.x - ox);
        let a2 = (p2.y - oy).atan2(p2.x - ox);
        let tau = std::f64::consts::TAU;
        let sweep = if full_circle {
            if d > 0.0 { tau } else { -tau }
        } else if d > 0.0 {
            let s = (a2 - a0).rem_euclid(tau);
            if s == 0.0 { tau } else { s }
        } else {
            let s = (a0 - a2).rem_euclid(tau);
            if s == 0.0 { -tau } else { -s }
        };
        let tol = self.arc_tol.for_radius(radius);
        // sagitta s = R (1 - cos(alpha/2)) = 2 R sin^2(alpha/4) <= tol
        let ratio = (tol / (2.0 * radius)).clamp(0.0, 1.0);
        let max_step = if ratio >= 1.0 {
            tau
        } else {
            4.0 * ratio.sqrt().asin()
        };
        let min_segs = if full_circle { 8usize } else { 2usize };
        let segs_f = if max_step > 0.0 {
            (sweep.abs() / max_step).ceil()
        } else {
            f64::INFINITY
        };
        let segs = if !segs_f.is_finite() || segs_f > u32::MAX as f64 {
            usize::MAX
        } else {
            (segs_f as usize).max(min_segs)
        };
        // 3 control points were already accounted for by `positions`
        self.acc.add_vertices(segs.saturating_sub(2))?;
        self.acc.linearized = true;
        let mut pts = Vec::with_capacity(segs + 1);
        pts.push(p0);
        for i in 1..segs {
            let theta = a0 + sweep * (i as f64 / segs as f64);
            let (st, ct) = theta.sin_cos();
            pts.push(Coord {
                x: ox + radius * ct,
                y: oy + radius * st,
            });
        }
        pts.push(if full_circle { p0 } else { p2 });
        Ok(pts)
    }

    /// A `Polygon` or polygon patch: its exterior and interior rings (GML 3) or outer and
    /// inner boundaries (GML 2).
    fn polygon(&mut self, el: &El, _depth: usize) -> Result<Polygon<f64>, String> {
        let mut exterior = LineString::new(vec![]);
        let mut interiors = Vec::new();
        for c in &el.children {
            let outer = match c.name.as_str() {
                "exterior" | "outerBoundaryIs" => true,
                "interior" | "innerBoundaryIs" => false,
                _ => continue,
            };
            for r in &c.children {
                let ring = self.ring(r)?;
                if outer {
                    exterior = ring;
                } else if !ring.0.is_empty() {
                    interiors.push(ring);
                }
            }
        }
        if exterior.0.is_empty() && !interiors.is_empty() {
            return Err("a gml:Polygon has interior rings but no exterior".into());
        }
        Ok(Polygon::new(exterior, interiors))
    }

    /// The polygon patches of a surface (`patches`, `polygonPatches`, `trianglePatches`),
    /// or the surface members of an orientable or composite surface.
    fn patches(&mut self, el: &El, depth: usize) -> Result<Vec<Polygon<f64>>, String> {
        let mut out = Vec::new();
        for c in el.children_named(&["patches", "polygonPatches", "trianglePatches"]) {
            for p in &c.children {
                if !matches!(p.name.as_str(), "PolygonPatch" | "Triangle" | "Rectangle") {
                    return Err(format!("gml:{} patches are not supported", p.name));
                }
                let poly = self.polygon(p, depth + 1)?;
                if !poly.exterior().0.is_empty() {
                    out.push(poly);
                }
            }
        }
        for m in self.members(el, &["baseSurface", "surfaceMember"]) {
            match self.geometry(m, depth + 1)? {
                (_, Geometry::Polygon(p)) => out.push(p),
                (_, Geometry::MultiPolygon(mp)) => out.extend(mp.0),
                _ => return Err(format!("a gml:{} member is not a surface", el.name)),
            }
        }
        Ok(out)
    }

    /// An `Envelope` as the rectangle of its corners.
    fn envelope(&mut self, el: &El) -> Result<Polygon<f64>, String> {
        let corner = |name: &str| -> Result<Vec<f64>, String> {
            numbers(
                &el.child(name)
                    .ok_or(format!("a gml:Envelope needs gml:{name}"))?
                    .text,
            )
        };
        let (lo, hi) = (corner("lowerCorner")?, corner("upperCorner")?);
        if lo.len() != hi.len() || lo.len() < 2 {
            return Err("the corners of a gml:Envelope do not match".into());
        }
        let a = self.acc.coord(&lo)?;
        let b = self.acc.coord(&hi)?;
        let (lo, hi) = (
            Coord {
                x: a.x.min(b.x),
                y: a.y.min(b.y),
            },
            Coord {
                x: a.x.max(b.x),
                y: a.y.max(b.y),
            },
        );
        let ring = vec![
            lo,
            Coord { x: hi.x, y: lo.y },
            hi,
            Coord { x: lo.x, y: hi.y },
            lo,
        ];
        Ok(Polygon::new(LineString::new(ring), vec![]))
    }
}

/// Append a curve part, dropping its first position when it repeats the last one.
fn join(cs: &mut Vec<Coord<f64>>, part: Vec<Coord<f64>>) {
    let skip = usize::from(!cs.is_empty() && cs.last() == part.first());
    cs.extend(part.into_iter().skip(skip));
}

// ---------------------------------------------------------------------------------------
// KML

/// Parse a `geo:kmlLiteral`.
pub(super) fn parse_kml(lex: &str, max_vertices: u32) -> Result<Geom, GeomError> {
    let crs = CrsRef::Known(CRS84);
    if lex.trim().is_empty() {
        return Ok(Geom::empty(crs, GeomType::GeometryCollection));
    }
    let root = read(lex)?;
    let mut acc = Acc::new(max_vertices);
    let (declared, g) = kml_geometry(&root, 0, &mut acc).map_err(GeomError::new)?;
    Ok(acc.finish(crs, declared, g))
}

fn kml_coordinates(el: &El, acc: &mut Acc) -> Result<Vec<Coord<f64>>, String> {
    let Some(c) = el.child("coordinates") else {
        return Ok(Vec::new());
    };
    c.text
        .split_ascii_whitespace()
        .map(|t| {
            let ords = t
                .split(',')
                .map(|o| {
                    o.parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| format!("{o:?} is not a number"))
                })
                .collect::<Result<Vec<f64>, String>>()?;
            acc.coord(&ords)
        })
        .collect()
}

fn kml_ring(el: &El, acc: &mut Acc) -> Result<LineString<f64>, String> {
    let cs = kml_coordinates(el, acc)?;
    if !cs.is_empty() {
        check_ring(&cs)?;
    }
    Ok(LineString::new(cs))
}

fn kml_geometry(el: &El, depth: usize, acc: &mut Acc) -> Result<(GeomType, Geometry<f64>), String> {
    if depth > MAX_DEPTH {
        return Err(format!("geometries nested deeper than {MAX_DEPTH} levels"));
    }
    Ok(match el.name.as_str() {
        "Point" => {
            let cs = kml_coordinates(el, acc)?;
            match cs.as_slice() {
                [] => (GeomType::Point, MultiPoint::new(vec![]).into()),
                [c] => (GeomType::Point, Point(*c).into()),
                _ => return Err("a KML Point has more than one position".into()),
            }
        }
        "LineString" => {
            let cs = kml_coordinates(el, acc)?;
            if cs.len() == 1 {
                return Err("a line has 1 point, at least 2 needed".into());
            }
            (GeomType::LineString, LineString::new(cs).into())
        }
        "LinearRing" => (GeomType::LinearRing, kml_ring(el, acc)?.into()),
        "Polygon" => {
            let mut exterior = LineString::new(vec![]);
            let mut interiors = Vec::new();
            for c in &el.children {
                let outer = match c.name.as_str() {
                    "outerBoundaryIs" => true,
                    "innerBoundaryIs" => false,
                    _ => continue,
                };
                for r in c.children.iter().filter(|r| r.name == "LinearRing") {
                    let ring = kml_ring(r, acc)?;
                    if outer {
                        exterior = ring;
                    } else if !ring.0.is_empty() {
                        interiors.push(ring);
                    }
                }
            }
            if exterior.0.is_empty() && !interiors.is_empty() {
                return Err("a KML Polygon has inner boundaries but no outer one".into());
            }
            (GeomType::Polygon, Polygon::new(exterior, interiors).into())
        }
        "MultiGeometry" => {
            let mut gs = Vec::new();
            for c in &el.children {
                gs.push(kml_geometry(c, depth + 1, acc)?.1);
            }
            (
                GeomType::GeometryCollection,
                Geometry::GeometryCollection(GeometryCollection::new_from(gs)),
            )
        }
        other => return Err(format!("{other} is not a supported KML geometry")),
    })
}

// ---------------------------------------------------------------------------------------
// Writing

/// GML 3.2 in the geometry's CRS and axis order, with `srsName` on the root element
/// (the Simple Features profile's elements; `MultiLineString` and `MultiPolygon` as
/// `MultiCurve` and `MultiSurface`). Coordinates are 2D.
pub fn to_gml(g: &Geom) -> String {
    let swap = g.crs.known().is_some_and(|id| id.lat_first());
    let mut w = GmlWriter {
        out: String::new(),
        swap,
        root: Some(g.crs.iri().to_string()),
    };
    if g.empty {
        let name = match g.declared {
            GeomType::Point => "Point",
            GeomType::LineString => "LineString",
            GeomType::LinearRing => "LinearRing",
            GeomType::Polygon | GeomType::Triangle => "Polygon",
            GeomType::MultiPoint => "MultiPoint",
            GeomType::MultiLineString => "MultiCurve",
            GeomType::MultiPolygon => "MultiSurface",
            GeomType::PolyhedralSurface => "PolyhedralSurface",
            GeomType::Tin => "Tin",
            GeomType::GeometryCollection => "MultiGeometry",
        };
        w.open(name);
        match name {
            "Point" => w.out.push_str("<gml:pos/>"),
            "LineString" | "LinearRing" => w.out.push_str("<gml:posList/>"),
            _ => {}
        }
        w.close(name);
    } else {
        w.write(&g.g, Some(g.declared));
    }
    w.out
}

struct GmlWriter {
    out: String,
    swap: bool,
    /// the root's `srsName`, until the root is written
    root: Option<String>,
}

impl GmlWriter {
    fn open(&mut self, name: &str) {
        self.out.push_str("<gml:");
        self.out.push_str(name);
        if let Some(srs) = self.root.take() {
            self.out.push_str(" xmlns:gml=\"");
            self.out.push_str(GML_NS);
            self.out.push_str("\" srsName=\"");
            escape_into(&mut self.out, &srs);
            self.out.push('"');
        }
        self.out.push('>');
    }

    fn close(&mut self, name: &str) {
        self.out.push_str("</gml:");
        self.out.push_str(name);
        self.out.push('>');
    }

    fn coord(&mut self, c: Coord<f64>) {
        let (a, b) = if self.swap { (c.y, c.x) } else { (c.x, c.y) };
        number(&mut self.out, a);
        self.out.push(' ');
        number(&mut self.out, b);
    }

    fn pos_list(&mut self, cs: &[Coord<f64>]) {
        self.out.push_str("<gml:posList>");
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                self.out.push(' ');
            }
            self.coord(*c);
        }
        self.out.push_str("</gml:posList>");
    }

    fn ring(&mut self, r: &LineString<f64>) {
        self.open("LinearRing");
        self.pos_list(&r.0);
        self.close("LinearRing");
    }

    fn polygon_body(&mut self, p: &Polygon<f64>) {
        if p.exterior().0.is_empty() {
            return;
        }
        self.out.push_str("<gml:exterior>");
        self.ring(p.exterior());
        self.out.push_str("</gml:exterior>");
        for r in p.interiors() {
            self.out.push_str("<gml:interior>");
            self.ring(r);
            self.out.push_str("</gml:interior>");
        }
    }

    fn polygon(&mut self, name: &str, p: &Polygon<f64>) {
        self.open(name);
        self.polygon_body(p);
        self.close(name);
    }

    fn write(&mut self, g: &Geometry<f64>, declared: Option<GeomType>) {
        use Geometry as G;
        match g {
            G::Point(p) => {
                self.open("Point");
                self.out.push_str("<gml:pos>");
                self.coord(p.0);
                self.out.push_str("</gml:pos>");
                self.close("Point");
            }
            G::Line(l) => self.write(&LineString::new(vec![l.start, l.end]).into(), None),
            G::LineString(l) => {
                let name = if declared == Some(GeomType::LinearRing) {
                    "LinearRing"
                } else {
                    "LineString"
                };
                self.open(name);
                self.pos_list(&l.0);
                self.close(name);
            }
            G::Polygon(p) => self.polygon("Polygon", p),
            G::Rect(r) => self.polygon("Polygon", &r.to_polygon()),
            G::Triangle(t) => self.polygon("Polygon", &t.to_polygon()),
            G::MultiPoint(m) => {
                self.open("MultiPoint");
                for p in &m.0 {
                    self.out.push_str("<gml:pointMember>");
                    self.write(&(*p).into(), None);
                    self.out.push_str("</gml:pointMember>");
                }
                self.close("MultiPoint");
            }
            G::MultiLineString(m) => {
                self.open("MultiCurve");
                for l in &m.0 {
                    self.out.push_str("<gml:curveMember>");
                    self.write(&l.clone().into(), None);
                    self.out.push_str("</gml:curveMember>");
                }
                self.close("MultiCurve");
            }
            G::MultiPolygon(m) => {
                let (name, patch) = match declared {
                    Some(GeomType::PolyhedralSurface) => ("PolyhedralSurface", "PolygonPatch"),
                    Some(GeomType::Tin) => ("Tin", "Triangle"),
                    _ => ("MultiSurface", ""),
                };
                self.open(name);
                if patch.is_empty() {
                    for p in &m.0 {
                        self.out.push_str("<gml:surfaceMember>");
                        self.polygon("Polygon", p);
                        self.out.push_str("</gml:surfaceMember>");
                    }
                } else {
                    self.out.push_str("<gml:patches>");
                    for p in &m.0 {
                        self.out.push_str("<gml:");
                        self.out.push_str(patch);
                        self.out.push('>');
                        self.polygon_body(p);
                        self.close(patch);
                    }
                    self.out.push_str("</gml:patches>");
                }
                self.close(name);
            }
            G::GeometryCollection(c) => {
                self.open("MultiGeometry");
                for m in &c.0 {
                    self.out.push_str("<gml:geometryMember>");
                    self.write(m, None);
                    self.out.push_str("</gml:geometryMember>");
                }
                self.close("MultiGeometry");
            }
        }
    }
}

fn escape_into(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// KML 2.2 (longitude, latitude on WGS 84: a projected geometry is transformed; callers
/// check that the CRS is known). Multi-geometries are `MultiGeometry`, and an empty
/// geometry is an empty `MultiGeometry`.
pub fn to_kml(g: &Geom) -> String {
    let to84 = match g.crs.known() {
        Some(id) if !id.is_wgs84() => Some(id),
        _ => None,
    };
    let mut w = KmlWriter {
        out: String::new(),
        to84,
        root: true,
    };
    if g.empty {
        w.open("MultiGeometry");
        w.close("MultiGeometry");
    } else {
        w.write(&g.g, Some(g.declared));
    }
    w.out
}

struct KmlWriter {
    out: String,
    to84: Option<super::crs::CrsId>,
    root: bool,
}

impl KmlWriter {
    fn open(&mut self, name: &str) {
        self.out.push('<');
        self.out.push_str(name);
        if std::mem::take(&mut self.root) {
            self.out.push_str(" xmlns=\"");
            self.out.push_str(KML_NS);
            self.out.push('"');
        }
        self.out.push('>');
    }

    fn close(&mut self, name: &str) {
        self.out.push_str("</");
        self.out.push_str(name);
        self.out.push('>');
    }

    fn coordinates(&mut self, cs: &[Coord<f64>]) {
        self.out.push_str("<coordinates>");
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                self.out.push(' ');
            }
            let (x, y) = match self.to84 {
                Some(id) => super::crs::to_lonlat(id, c.x, c.y).unwrap_or((c.x, c.y)),
                None => (c.x, c.y),
            };
            number(&mut self.out, x);
            self.out.push(',');
            number(&mut self.out, y);
        }
        self.out.push_str("</coordinates>");
    }

    fn ring(&mut self, r: &LineString<f64>) {
        self.open("LinearRing");
        self.coordinates(&r.0);
        self.close("LinearRing");
    }

    fn polygon(&mut self, p: &Polygon<f64>) {
        self.open("Polygon");
        if !p.exterior().0.is_empty() {
            self.out.push_str("<outerBoundaryIs>");
            self.ring(p.exterior());
            self.out.push_str("</outerBoundaryIs>");
            for r in p.interiors() {
                self.out.push_str("<innerBoundaryIs>");
                self.ring(r);
                self.out.push_str("</innerBoundaryIs>");
            }
        }
        self.close("Polygon");
    }

    fn write(&mut self, g: &Geometry<f64>, declared: Option<GeomType>) {
        use Geometry as G;
        match g {
            G::Point(p) => {
                self.open("Point");
                self.coordinates(&[p.0]);
                self.close("Point");
            }
            G::Line(l) => self.write(&LineString::new(vec![l.start, l.end]).into(), None),
            G::LineString(l) if declared == Some(GeomType::LinearRing) => self.ring(l),
            G::LineString(l) => {
                self.open("LineString");
                self.coordinates(&l.0);
                self.close("LineString");
            }
            G::Polygon(p) => self.polygon(p),
            G::Rect(r) => self.polygon(&r.to_polygon()),
            G::Triangle(t) => self.polygon(&t.to_polygon()),
            G::MultiPoint(m) => {
                self.open("MultiGeometry");
                for p in &m.0 {
                    self.write(&(*p).into(), None);
                }
                self.close("MultiGeometry");
            }
            G::MultiLineString(m) => {
                self.open("MultiGeometry");
                for l in &m.0 {
                    self.write(&l.clone().into(), None);
                }
                self.close("MultiGeometry");
            }
            G::MultiPolygon(m) => {
                self.open("MultiGeometry");
                for p in &m.0 {
                    self.polygon(p);
                }
                self.close("MultiGeometry");
            }
            G::GeometryCollection(c) => {
                self.open("MultiGeometry");
                for m in &c.0 {
                    self.write(m, None);
                }
                self.close("MultiGeometry");
            }
        }
    }
}

#[cfg(test)]
#[path = "xml_tests.rs"]
mod tests;
