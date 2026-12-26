use super::*;
use crate::crs::EPSG_4326;
use crate::parse::parse;
use crate::vocab::{GML_LITERAL, KML_LITERAL, WKT_LITERAL};

fn gml(s: &str) -> Geom {
    parse(s, GML_LITERAL).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn kml(s: &str) -> Geom {
    parse(s, KML_LITERAL).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn wkt(g: &Geom) -> String {
    crate::write::to_wkt(g)
}

/// The Annex B example of the GeoSPARQL 1.1 specification in its four serializations.
pub(crate) const SPEC_WKT_POLYGON: &str = "<http://www.opengis.net/def/crs/EPSG/0/4326>
        POLYGON ((
            153.3610112 -27.0621757,
            153.3658177 -27.1990606,
            153.421436 -27.3406573,
            153.4269292 -27.3607835,
            153.4434087 -27.3315078,
            153.4183848 -27.2913403,
            153.4189391 -27.2039578,
            153.4673476 -27.0267166,
            153.3610112 -27.0621757
        ))";
pub(crate) const SPEC_GML_POLYGON: &str = r#"<gml:Polygon
            srsName="http://www.opengis.net/def/crs/EPSG/0/4326">
            <gml:exterior>
                <gml:LinearRing>
                    <gml:posList>
                        -27.0621757 153.3610112
                        -27.1990606 153.3658177
                        -27.3406573 153.421436
                        -27.3607835 153.4269292
                        -27.3315078 153.4434087
                        -27.2913403 153.4183848
                        -27.2039578 153.4189391
                        -27.0267166 153.4673476
                        -27.0621757 153.3610112
                    </gml:posList>
                </gml:LinearRing>
            </gml:exterior>
        </gml:Polygon>"#;
pub(crate) const SPEC_KML_POLYGON: &str = "<Polygon>
            <outerBoundaryIs>
                <LinearRing>
                    <coordinates>
                    153.3610112,-27.0621757
                    153.3658177,-27.1990606
                    153.421436,-27.3406573
                    153.4269292,-27.3607835
                    153.4434087,-27.3315078
                    153.4183848,-27.2913403
                    153.4189391,-27.2039578
                    153.4673476,-27.0267166
                    153.3610112,-27.0621757
                    </coordinates>
                </LinearRing>
            </outerBoundaryIs>
        </Polygon>";
pub(crate) const SPEC_GEOJSON_POLYGON: &str = r#"{
            "type": "Polygon",
            "coordinates": [[
                [153.3610112, -27.0621757],
                [153.3658177, -27.1990606],
                [153.421436, -27.3406573],
                [153.4269292, -27.3607835],
                [153.4434087, -27.3315078],
                [153.4183848, -27.2913403],
                [153.4189391, -27.2039578],
                [153.4673476, -27.0267166],
                [153.3610112, -27.0621757]
            ]]
        }"#;

/// The GML and KML examples of the GeoSPARQL 1.1 specification (OGC 22-047r1,
/// §10.8.2.1 and §10.8.4.1, and the Annex B geometry with one literal of each
/// serialization), as written there.
#[test]
fn specification_examples() {
    let g = gml(r#"<gml:Point
    srsName="http://www.opengis.net/def/crs/OGC/1.3/CRS84"
    xmlns:gml="http://www.opengis.net/gml/3.2">
<gml:pos>-83.38 33.95</gml:pos>
</gml:Point>"#);
    assert_eq!(wkt(&g), "POINT(-83.38 33.95)");
    let k = kml(r#"<Point xmlns="http://www.opengis.net/kml/2.2">
<coordinates>-83.38,33.95</coordinates>
</Point>"#);
    assert_eq!(wkt(&k), "POINT(-83.38 33.95)");
    // Annex B: EPSG:4326 in GML is latitude first, KML is longitude first
    let g = gml(SPEC_GML_POLYGON);
    assert_eq!(g.crs, CrsRef::Known(EPSG_4326));
    assert_eq!(g.declared, GeomType::Polygon);
    assert_eq!(g.vertices, 9);
    assert_eq!(g.bbox84().unwrap()[0], 153.3610112);
    let k = kml(SPEC_KML_POLYGON);
    let j = parse(SPEC_GEOJSON_POLYGON, crate::vocab::GEOJSON_LITERAL).unwrap();
    for other in [&k, &j] {
        assert_eq!(other.g, g.g);
    }
    // The example's WKT names EPSG:4326 but writes longitude first, against the
    // standard's own axis-order requirement, so it reads as latitude 153: the
    // same coordinates swapped.
    let w = parse(SPEC_WKT_POLYGON, WKT_LITERAL).unwrap();
    assert_eq!(
        w.g,
        georust::MapCoords::map_coords(&g.g, |c| Coord { x: c.y, y: c.x })
    );
}

/// Points and polygons in GML 3.2 and KML 2.2.
#[test]
fn more_examples() {
    // a point in WGS 84 latitude, longitude order
    let g = gml(r#"<gml:Point xmlns:gml="http://www.opengis.net/gml/3.2"
             srsName="http://www.opengis.net/def/crs/EPSG/0/4326">
             <gml:pos>33.95 -83.38</gml:pos>
           </gml:Point>"#);
    assert_eq!(g.crs, CrsRef::Known(EPSG_4326));
    assert_eq!(
        wkt(&g),
        "<http://www.opengis.net/def/crs/EPSG/0/4326> POINT(33.95 -83.38)"
    );
    // internal order is longitude, latitude
    assert_eq!(g.bbox84().unwrap()[0], -83.38);
    // a polygon with a posList
    let g = gml(r#"<gml:Polygon xmlns:gml="http://www.opengis.net/gml/3.2"
             srsName="http://www.opengis.net/def/crs/OGC/1.3/CRS84">
             <gml:exterior><gml:LinearRing>
               <gml:posList srsDimension="2">-83.6 34.1 -83.2 34.1 -83.2 34.5 -83.6 34.5 -83.6 34.1</gml:posList>
             </gml:LinearRing></gml:exterior>
           </gml:Polygon>"#);
    assert_eq!(
        wkt(&g),
        "POLYGON((-83.6 34.1, -83.2 34.1, -83.2 34.5, -83.6 34.5, -83.6 34.1))"
    );
    assert_eq!(g.declared, GeomType::Polygon);
    // KML: longitude, latitude, altitude
    let g = kml(
        r#"<Point xmlns="http://www.opengis.net/kml/2.2"><coordinates>-83.38,33.95,0</coordinates></Point>"#,
    );
    assert_eq!(wkt(&g), "POINT(-83.38 33.95)");
    assert!(g.layout.has_z());
    let g = kml(
        "<Polygon xmlns=\"http://www.opengis.net/kml/2.2\"><outerBoundaryIs><LinearRing>\
         <coordinates>-83.6,34.1 -83.2,34.1 -83.2,34.5 -83.6,34.5 -83.6,34.1</coordinates>\
         </LinearRing></outerBoundaryIs></Polygon>",
    );
    assert_eq!(
        wkt(&g),
        "POLYGON((-83.6 34.1, -83.2 34.1, -83.2 34.5, -83.6 34.5, -83.6 34.1))"
    );
}

#[test]
fn gml_forms() {
    let cases = [
        (
            "<gml:LineString><gml:pos>0 0</gml:pos><gml:pos>1 1</gml:pos></gml:LineString>",
            "LINESTRING(0 0, 1 1)",
        ),
        (
            "<LineString xmlns=\"http://www.opengis.net/gml\"><coordinates>0,0 1,1</coordinates></LineString>",
            "LINESTRING(0 0, 1 1)",
        ),
        (
            "<gml:Curve><gml:segments><gml:LineStringSegment><gml:posList>0 0 1 1</gml:posList></gml:LineStringSegment>\
             <gml:LineStringSegment><gml:posList>1 1 2 0</gml:posList></gml:LineStringSegment></gml:segments></gml:Curve>",
            "LINESTRING(0 0, 1 1, 2 0)",
        ),
        (
            "<gml:Polygon><gml:outerBoundaryIs><gml:LinearRing><gml:coordinates>0,0 4,0 4,4 0,0</gml:coordinates>\
             </gml:LinearRing></gml:outerBoundaryIs><gml:innerBoundaryIs><gml:LinearRing>\
             <gml:coordinates>1,1 2,1 2,2 1,1</gml:coordinates></gml:LinearRing></gml:innerBoundaryIs></gml:Polygon>",
            "POLYGON((0 0, 4 0, 4 4, 0 0), (1 1, 2 1, 2 2, 1 1))",
        ),
        (
            "<gml:Surface><gml:patches><gml:PolygonPatch><gml:exterior><gml:LinearRing>\
             <gml:posList>0 0 1 0 1 1 0 0</gml:posList></gml:LinearRing></gml:exterior></gml:PolygonPatch>\
             </gml:patches></gml:Surface>",
            "POLYGON((0 0, 1 0, 1 1, 0 0))",
        ),
        (
            "<gml:MultiPoint><gml:pointMember><gml:Point><gml:pos>1 2</gml:pos></gml:Point></gml:pointMember>\
             <gml:pointMembers><gml:Point><gml:pos>3 4</gml:pos></gml:Point><gml:Point><gml:pos>5 6</gml:pos></gml:Point>\
             </gml:pointMembers></gml:MultiPoint>",
            "MULTIPOINT((1 2), (3 4), (5 6))",
        ),
        (
            "<gml:MultiCurve><gml:curveMember><gml:LineString><gml:posList>0 0 1 1</gml:posList></gml:LineString>\
             </gml:curveMember></gml:MultiCurve>",
            "MULTILINESTRING((0 0, 1 1))",
        ),
        (
            "<gml:MultiSurface><gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing>\
             <gml:posList>0 0 1 0 1 1 0 0</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon>\
             </gml:surfaceMember></gml:MultiSurface>",
            "MULTIPOLYGON(((0 0, 1 0, 1 1, 0 0)))",
        ),
        (
            "<gml:MultiGeometry><gml:geometryMember><gml:Point><gml:pos>1 2</gml:pos></gml:Point></gml:geometryMember>\
             <gml:geometryMember><gml:LineString><gml:posList>0 0 1 1</gml:posList></gml:LineString>\
             </gml:geometryMember></gml:MultiGeometry>",
            "GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0, 1 1))",
        ),
        (
            "<gml:Envelope><gml:lowerCorner>0 1</gml:lowerCorner><gml:upperCorner>2 3</gml:upperCorner></gml:Envelope>",
            "POLYGON((0 1, 2 1, 2 3, 0 3, 0 1))",
        ),
        (
            "<gml:Point srsDimension=\"3\"><gml:pos>1 2 3</gml:pos></gml:Point>",
            "POINT(1 2)",
        ),
        (
            "<gml:LineString><gml:posList srsDimension=\"3\">0 0 5 1 1 6</gml:posList></gml:LineString>",
            "LINESTRING(0 0, 1 1)",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(wkt(&gml(src)), want, "{src}");
    }
    // empty geometries, as the Compliance Benchmark writes them
    for (src, ty) in [
        (
            "\n  <LineString xmlns=\"https://www.opengis.net/gml\"><posList></posList></LineString>\n",
            GeomType::LineString,
        ),
        (
            "<Point xmlns=\"https://www.opengis.net/gml\"><posList></posList></Point>",
            GeomType::Point,
        ),
        ("<gml:Polygon/>", GeomType::Polygon),
        ("", GeomType::GeometryCollection),
    ] {
        let g = gml(src);
        assert!(g.empty, "{src}");
        assert_eq!(g.declared, ty, "{src}");
    }
}

#[test]
fn gml_errors() {
    for (src, msg) in [
        ("<gml:Point><gml:pos>1</gml:pos></gml:Point>", "ordinates"),
        (
            "<gml:LineString><gml:posList>0 0 1</gml:posList></gml:LineString>",
            "multiple of 2",
        ),
        (
            "<gml:LineString><gml:posList>0 0</gml:posList></gml:LineString>",
            "1 point",
        ),
        (
            "<gml:LinearRing><gml:posList>0 0 1 0 1 1 0 1</gml:posList></gml:LinearRing>",
            "not closed",
        ),
        ("<gml:Circle/>", "not a supported GML geometry"),
        (
            "<gml:Point><gml:pos>a b</gml:pos></gml:Point>",
            "not a number",
        ),
        ("<gml:Point>", "unclosed"),
        ("<gml:Point></gml:Pointy>", "invalid XML"),
        ("<a/><b/>", "more than one root"),
        ("POINT(1 2)", "root element"),
        (
            "<gml:Curve><gml:segments><gml:BSpline><gml:posList>0 0 1 1 2 0</gml:posList></gml:BSpline></gml:segments></gml:Curve>",
            "not supported",
        ),
        (
            "<gml:Curve><gml:segments><gml:Arc><gml:posList>0 0 1 1</gml:posList></gml:Arc></gml:segments></gml:Curve>",
            "needs 3 positions",
        ),
        (
            "<gml:Curve><gml:segments><gml:ArcString><gml:posList>0 0 1 1 2 0 3 1</gml:posList></gml:ArcString></gml:segments></gml:Curve>",
            "2n+1",
        ),
        (
            "<gml:Curve><gml:segments><gml:Circle><gml:posList>0 0 1 0 2 0</gml:posList></gml:Circle></gml:segments></gml:Curve>",
            "non-collinear",
        ),
        (
            "<gml:Point srsDimension=\"7\"><gml:pos>1 2</gml:pos></gml:Point>",
            "srsDimension",
        ),
    ] {
        let e = parse(src, GML_LITERAL).unwrap_err();
        assert!(e.msg.contains(msg), "{src}: {e}");
    }
    let e = parse("<gml:Point><gml:pos>1 2</gml:pos></gml:Point", GML_LITERAL).unwrap_err();
    assert!(e.offset.is_some(), "{e}");
    assert!(parse_limited_vertices(
        "<gml:LineString><gml:posList>0 0 1 1 2 2</gml:posList></gml:LineString>",
        2
    ));
}

fn parse_limited_vertices(src: &str, max: u32) -> bool {
    crate::parse::parse_limited(src, GML_LITERAL, max).is_err()
}

#[test]
fn kml_forms() {
    let g = kml(
        "<MultiGeometry><Point><coordinates>1,2</coordinates></Point>\
         <LineString><coordinates>0,0 1,1</coordinates></LineString></MultiGeometry>",
    );
    assert_eq!(
        wkt(&g),
        "GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0, 1 1))"
    );
    assert_eq!(g.declared, GeomType::GeometryCollection);
    let g = kml("<LinearRing><coordinates>0,0 1,0 1,1 0,0</coordinates></LinearRing>");
    assert_eq!(wkt(&g), "LINEARRING(0 0, 1 0, 1 1, 0 0)");
    assert!(kml("<Point/>").empty);
    assert!(parse("<Model/>", KML_LITERAL).is_err());
    assert!(parse("<Point><coordinates>1;2</coordinates></Point>", KML_LITERAL).is_err());
}

#[test]
fn writers_round_trip() {
    for s in [
        "POINT(1 2)",
        "<http://www.opengis.net/def/crs/EPSG/0/4326> POINT(33.95 -83.38)",
        "LINESTRING(0 0, 1 1, 2 0)",
        "LINEARRING(0 0, 1 0, 1 1, 0 0)",
        "POLYGON((0 0, 4 0, 4 4, 0 0), (1 1, 2 1, 2 2, 1 1))",
        "MULTIPOINT((1 2), (3 4))",
        "MULTILINESTRING((0 0, 1 1), (2 2, 3 3))",
        "MULTIPOLYGON(((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5)))",
        "GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0, 1 1))",
        "TIN(((0 0, 1 0, 0 1, 0 0)))",
        "POLYHEDRALSURFACE(((0 0, 1 0, 1 1, 0 0)))",
        "POINT EMPTY",
        "LINESTRING EMPTY",
        "POLYGON EMPTY",
        "MULTIPOLYGON EMPTY",
        "GEOMETRYCOLLECTION EMPTY",
    ] {
        let g = parse(s, WKT_LITERAL).unwrap();
        let back = gml(&to_gml(&g));
        assert_eq!(wkt(&back), wkt(&g), "GML of {s}: {}", to_gml(&g));
        assert_eq!(back.declared, g.declared, "GML of {s}");
        assert_eq!(back.crs, g.crs);
    }
    assert_eq!(
        to_gml(&parse("POINT(1 2)", WKT_LITERAL).unwrap()),
        "<gml:Point xmlns:gml=\"http://www.opengis.net/gml/3.2\" \
         srsName=\"http://www.opengis.net/def/crs/OGC/1.3/CRS84\"><gml:pos>1 2</gml:pos></gml:Point>"
    );
    for s in [
        "POINT(1 2)",
        "LINESTRING(0 0, 1 1)",
        "POLYGON((0 0, 4 0, 4 4, 0 0), (1 1, 2 1, 2 2, 1 1))",
        "GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0, 1 1))",
    ] {
        let g = parse(s, WKT_LITERAL).unwrap();
        assert_eq!(wkt(&kml(&to_kml(&g))), s, "KML of {s}");
    }
    assert_eq!(
        to_kml(&parse("POINT(1 2)", WKT_LITERAL).unwrap()),
        "<Point xmlns=\"http://www.opengis.net/kml/2.2\"><coordinates>1,2</coordinates></Point>"
    );
    // KML is longitude, latitude whatever the CRS
    let g = parse(
        "<http://www.opengis.net/def/crs/EPSG/0/4326> POINT(33.95 -83.38)",
        WKT_LITERAL,
    )
    .unwrap();
    assert!(to_kml(&g).contains("<coordinates>-83.38,33.95</coordinates>"));
    let m = parse("MULTIPOINT((1 2), (3 4))", WKT_LITERAL).unwrap();
    assert_eq!(
        wkt(&kml(&to_kml(&m))),
        "GEOMETRYCOLLECTION(POINT(1 2), POINT(3 4))"
    );
    assert!(kml(&to_kml(&parse("POINT EMPTY", WKT_LITERAL).unwrap())).empty);
}

#[test]
fn gml_curved_segments_densify_within_tolerance() {
    // Semicircle in projected CRS (Web Mercator, metres): radius 1000 m, center (0, 0)
    // from (-1000, 0) through (0, 1000) to (1000, 0) -> clockwise sweep of pi.
    let arc = gml(r#"<gml:Curve xmlns:gml="http://www.opengis.net/gml/3.2"
              srsName="http://www.opengis.net/def/crs/EPSG/0/3857">
            <gml:segments>
              <gml:Arc><gml:posList>-1000 0 0 1000 1000 0</gml:posList></gml:Arc>
            </gml:segments>
           </gml:Curve>"#);
    assert!(arc.linearized);
    let Geometry::LineString(ls) = &arc.g else {
        panic!("expected LineString");
    };
    assert!(ls.0.len() > 100, "densified to {}", ls.0.len());
    assert_eq!(ls.0[0], Coord { x: -1000.0, y: 0.0 });
    assert_eq!(*ls.0.last().unwrap(), Coord { x: 1000.0, y: 0.0 });
    // Every vertex lies on the circle of radius 1000 m, and every chord midpoint is
    // within DEFAULT_ARC_TOLERANCE_M (0.1 m) of the circle.
    for c in &ls.0 {
        let r = c.x.hypot(c.y);
        assert!((r - 1000.0).abs() < 1e-9, "vertex off circle: {c:?} r={r}");
        assert!(c.y >= -1e-9, "wrong arc orientation: {c:?}");
    }
    for w in ls.0.windows(2) {
        let mx = 0.5 * (w[0].x + w[1].x);
        let my = 0.5 * (w[0].y + w[1].y);
        let sagitta = 1000.0 - mx.hypot(my);
        assert!(
            sagitta <= DEFAULT_ARC_TOLERANCE_M + 1e-9,
            "sagitta {sagitta} exceeds tolerance"
        );
    }

    // ArcString with two consecutive quarter-arcs forming a semicircle
    let s = std::f64::consts::FRAC_1_SQRT_2 * 1000.0;
    let arc_str = gml(&format!(
        r#"<gml:Curve xmlns:gml="http://www.opengis.net/gml/3.2"
              srsName="http://www.opengis.net/def/crs/EPSG/0/3857">
            <gml:segments>
              <gml:ArcString><gml:posList>-1000 0 -{s} {s} 0 1000 {s} {s} 1000 0</gml:posList></gml:ArcString>
            </gml:segments>
           </gml:Curve>"#
    ));
    assert!(arc_str.linearized);
    let Geometry::LineString(ls2) = &arc_str.g else {
        panic!("expected LineString");
    };
    assert_eq!(ls2.0[0], Coord { x: -1000.0, y: 0.0 });
    assert_eq!(*ls2.0.last().unwrap(), Coord { x: 1000.0, y: 0.0 });
    assert!(ls2.0.iter().all(|c| (c.x.hypot(c.y) - 1000.0).abs() < 1e-6));

    // Circle as the exterior Ring of a Polygon in an unknown CRS (relative tolerance 1e-6)
    let poly = gml(r#"<gml:Polygon xmlns:gml="http://www.opengis.net/gml/3.2"
              srsName="http://example.org/crs/local">
            <gml:exterior><gml:Ring><gml:curveMember>
              <gml:Curve><gml:segments>
                <gml:Circle><gml:posList>10 0 0 10 -10 0</gml:posList></gml:Circle>
              </gml:segments></gml:Curve>
            </gml:curveMember></gml:Ring></gml:exterior>
           </gml:Polygon>"#);
    assert!(poly.linearized);
    let Geometry::Polygon(p) = &poly.g else {
        panic!("expected Polygon");
    };
    assert_eq!(p.exterior().0.first(), p.exterior().0.last());
    let area = georust::Area::unsigned_area(p);
    let exact_area = std::f64::consts::PI * 100.0;
    assert!(
        (area - exact_area).abs() / exact_area < 1e-4,
        "circle area {area} vs {exact_area}"
    );

    // Collinear gml:Arc degrades cleanly to straight segments without flagging linearized
    let straight = gml(
        r#"<gml:Curve><gml:segments><gml:Arc><gml:posList>0 0 1 0 2 0</gml:posList></gml:Arc></gml:segments></gml:Curve>"#,
    );
    assert!(!straight.linearized);
    assert_eq!(wkt(&straight), "LINESTRING(0 0, 1 0, 2 0)");

    // Vertex budget enforced before allocation
    assert!(parse_limited_vertices(
        r#"<gml:Curve srsName="http://www.opengis.net/def/crs/EPSG/0/3857">
            <gml:segments><gml:Circle><gml:posList>10000 0 0 10000 -10000 0</gml:posList></gml:Circle></gml:segments>
           </gml:Curve>"#,
        50
    ));
}

#[cfg(feature = "proj4")]
#[test]
fn gml_curved_arc_tolerance_respects_projected_linear_units() {
    // Review #9: a projected CRS in kilometres (+units=km) must convert the 0.1 m
    // chord tolerance into 0.0001 km, keeping maximum sagitta <= 0.1 m.
    crate::crs::register(
        "urn:review:kilometres",
        "+proj=merc +datum=WGS84 +units=km +no_defs",
        false,
    )
    .unwrap();
    let curve = gml(
        r#"<gml:Curve xmlns:gml="http://www.opengis.net/gml/3.2" srsName="urn:review:kilometres">
             <gml:segments>
               <gml:Arc><gml:posList>1 0 0 1 -1 0</gml:posList></gml:Arc>
             </gml:segments>
           </gml:Curve>"#,
    );
    assert!(curve.linearized);
    let Geometry::LineString(ls) = &curve.g else {
        panic!("expected LineString");
    };
    // Exact arc has radius 1 km (= 1000 m) centred at (0, 0).
    // Compute max sagitta across every chord in metres: (1 - midpoint_dist) * 1000.
    let mut max_sagitta_m = 0.0f64;
    for w in ls.0.windows(2) {
        let mx = 0.5 * (w[0].x + w[1].x);
        let my = 0.5 * (w[0].y + w[1].y);
        let sag_m = (1.0 - mx.hypot(my)) * 1000.0;
        max_sagitta_m = max_sagitta_m.max(sag_m);
    }
    assert!(
        max_sagitta_m <= 0.1001,
        "expected max sagitta <= 0.1 m for +units=km arc, got {max_sagitta_m} m ({} pts)",
        ls.0.len()
    );
}

#[test]
fn references_and_comments_in_coordinates() {
    // a reference is part of the text around it, and the text keeps its inner spaces
    let plain = gml("<gml:Point><gml:pos>10 20</gml:pos></gml:Point>");
    for pos in [
        "&#49;0 20",
        "10&#32;20",
        "1&#x30; 2&#x30;",
        "\n 10 &#50;0 \n",
        "10 <!-- c -->20",
        "10<!-- c --> 20",
        "10<![CDATA[ ]]>20",
        " <!-- c --> 10 <![CDATA[20]]> <?p?> ",
        "1<!-- c -->0 20",
    ] {
        let g = gml(&format!("<gml:Point><gml:pos>{pos}</gml:pos></gml:Point>"));
        assert_eq!(wkt(&g), wkt(&plain), "{pos:?}");
    }
    let bad = |s: &str| parse(s, GML_LITERAL).unwrap_err().to_string();
    assert!(bad("<gml:Point><gml:pos>1&x; 2</gml:pos></gml:Point>").contains("invalid XML text"));
    assert!(
        bad("<gml:Point><gml:pos>1 2</gml:pos></gml:Point>&#120;")
            .contains("text outside the root element")
    );
}
