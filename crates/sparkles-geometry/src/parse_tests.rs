use super::*;
use crate::crs::{CrsId, EPSG_4326};
use georust::CoordsIter;

fn wkt(s: &str) -> Geom {
    parse(s, WKT_LITERAL).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn wkt_err(s: &str) -> GeomError {
    match parse(s, WKT_LITERAL) {
        Ok(g) => panic!("{s} parsed as {:?}", g.g),
        Err(e) => e,
    }
}

fn json(s: &str) -> Geom {
    parse(s, GEOJSON_LITERAL).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn json_err(s: &str) -> GeomError {
    match parse(s, GEOJSON_LITERAL) {
        Ok(g) => panic!("{s} parsed as {:?}", g.g),
        Err(e) => e,
    }
}

#[test]
fn every_wkt_type() {
    let cases = [
        ("POINT(1 2)", GeomType::Point, 1, 0),
        ("point (1 2)", GeomType::Point, 1, 0),
        ("LineString(0 0, 1 1, 2 0)", GeomType::LineString, 3, 1),
        ("POLYGON((0 0, 1 0, 1 1, 0 0))", GeomType::Polygon, 4, 2),
        (
            "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0), (1 1, 2 1, 2 2, 1 1))",
            GeomType::Polygon,
            9,
            2,
        ),
        ("MULTIPOINT((1 1), (2 2))", GeomType::MultiPoint, 2, 0),
        ("MULTIPOINT(1 1, 2 2)", GeomType::MultiPoint, 2, 0),
        ("MULTIPOINT((1 1), 2 2)", GeomType::MultiPoint, 2, 0),
        (
            "MULTILINESTRING((0 0, 1 1), (2 2, 3 3))",
            GeomType::MultiLineString,
            4,
            1,
        ),
        (
            "MULTIPOLYGON(((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5)))",
            GeomType::MultiPolygon,
            8,
            2,
        ),
        (
            "GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0, 1 1))",
            GeomType::GeometryCollection,
            3,
            1,
        ),
        ("LINEARRING(0 0, 1 0, 1 1, 0 0)", GeomType::LinearRing, 4, 1),
        ("TRIANGLE((0 0, 1 0, 0 1, 0 0))", GeomType::Triangle, 4, 2),
        (
            "TIN(((0 0, 1 0, 0 1, 0 0)), ((1 0, 1 1, 0 1, 1 0)))",
            GeomType::Tin,
            8,
            2,
        ),
        (
            "POLYHEDRALSURFACE(((0 0, 1 0, 1 1, 0 1, 0 0)))",
            GeomType::PolyhedralSurface,
            5,
            2,
        ),
    ];
    for (s, ty, n, dim) in cases {
        let g = wkt(s);
        assert_eq!(g.declared, ty, "{s}");
        assert_eq!(g.vertices, n, "{s}");
        assert_eq!(g.g.coords_count(), n as usize, "{s}");
        assert_eq!(g.dim(), dim, "{s}");
        assert!(!g.empty && g.layout == Layout::Xy && g.z.is_none(), "{s}");
        assert_eq!(g.crs, CrsRef::Known(CRS84));
    }
    assert!(matches!(
        wkt("TIN(((0 0, 1 0, 0 1, 0 0)))").g,
        Geometry::MultiPolygon(_)
    ));
    assert!(matches!(
        wkt("TRIANGLE((0 0, 1 0, 0 1, 0 0))").g,
        Geometry::Polygon(_)
    ));
    assert!(matches!(
        wkt("LINEARRING(0 0, 1 0, 1 1, 0 0)").g,
        Geometry::LineString(_)
    ));
}

#[test]
fn dimensions() {
    let g = wkt("POINT Z (1 2 3)");
    assert_eq!((g.layout, g.z), (Layout::Xyz, Some((3.0, 3.0))));
    assert_eq!(g.g, Geometry::Point(Point::new(1.0, 2.0)));
    let g = wkt("LINESTRINGZ(1 2 3, 4 5 -6)");
    assert_eq!((g.layout, g.z), (Layout::Xyz, Some((-6.0, 3.0))));
    let g = wkt("POINT M (1 2 3)");
    assert_eq!((g.layout, g.z), (Layout::Xym, None));
    let g = wkt("POINT ZM (1 2 3 4)");
    assert_eq!((g.layout, g.z), (Layout::Xyzm, Some((3.0, 3.0))));
    // untagged 3D and 4D coordinates
    assert_eq!(wkt("POINT(1 2 3)").layout, Layout::Xyz);
    assert_eq!(wkt("POINT(1 2 3 4)").layout, Layout::Xyzm);
    let g = wkt("GEOMETRYCOLLECTION Z (POINT(1 2 3), POINT Z(4 5 6))");
    assert_eq!((g.layout, g.z), (Layout::Xyz, Some((3.0, 6.0))));
    // mixed Z
    for s in [
        "LINESTRING(0 0, 1 1 1)",
        "LINESTRING(0 0 0, 1 1)",
        "POINT Z (1 2)",
        "POINT M (1 2 3 4)",
        "GEOMETRYCOLLECTION(POINT Z(1 2 3), POINT(1 2))",
        "GEOMETRYCOLLECTION(POINT Z(1 2 3), POINT M(1 2 3))",
        "POINT Z M (1 2 3 4)",
    ] {
        wkt_err(s);
    }
    assert!(wkt_err("LINESTRING(0 0, 1 1 1)").msg.contains("mixed"));
    wkt_err("POINT(1)");
    wkt_err("POINT(1 2 3 4 5)");
}

#[test]
fn empty_geometries() {
    for (s, ty, dim) in [
        ("", GeomType::GeometryCollection, -1),
        ("  \n\t", GeomType::GeometryCollection, -1),
        ("POINT EMPTY", GeomType::Point, 0),
        ("point empty", GeomType::Point, 0),
        ("LINESTRING EMPTY", GeomType::LineString, 1),
        ("POLYGON EMPTY", GeomType::Polygon, 2),
        ("MULTIPOINT EMPTY", GeomType::MultiPoint, 0),
        ("MULTIPOLYGON EMPTY", GeomType::MultiPolygon, 2),
        ("GEOMETRYCOLLECTION EMPTY", GeomType::GeometryCollection, -1),
        ("TIN EMPTY", GeomType::Tin, 2),
    ] {
        let g = wkt(s);
        assert!(g.empty, "{s}");
        assert_eq!((g.declared, g.dim(), g.vertices), (ty, dim, 0), "{s}");
    }
    let g = wkt("POINT Z EMPTY");
    assert!(g.empty && g.layout == Layout::Xyz && g.z.is_none());
    let g = wkt("<http://www.opengis.net/def/crs/EPSG/0/4326> POINT EMPTY");
    assert_eq!(
        (g.declared, g.crs),
        (GeomType::Point, CrsRef::Known(EPSG_4326))
    );
    let g = wkt("<http://www.opengis.net/def/crs/EPSG/0/4326>");
    assert!(g.empty && g.crs == CrsRef::Known(EPSG_4326));
    // a collection of empty members is empty
    assert!(wkt("GEOMETRYCOLLECTION(POINT EMPTY)").empty);
    assert!(!wkt("MULTILINESTRING(EMPTY, (0 0, 1 1))").empty);
}

#[test]
fn crs_prefix() {
    let g = wkt("<http://www.opengis.net/def/crs/EPSG/0/4326> POINT(48.8606 2.3376)");
    assert_eq!(g.crs, CrsRef::Known(EPSG_4326));
    // swapped into (lon, lat)
    assert_eq!(g.g, Geometry::Point(Point::new(2.3376, 48.8606)));
    for s in [
        "\t<http://www.opengis.net/def/crs/EPSG/0/4326>\n\n  POINT(48.8606 2.3376)  ",
        "<http://www.opengis.net/def/crs/EPSG/0/4326>POINT(48.8606 2.3376)",
        "<urn:ogc:def:crs:EPSG::4326> POINT(48.8606 2.3376)",
    ] {
        let h = wkt(s);
        assert_eq!(
            (h.crs.clone(), h.g),
            (CrsRef::Known(EPSG_4326), g.g.clone()),
            "{s}"
        );
    }
    let g = wkt("<http://www.opengis.net/def/crs/OGC/1.3/CRS84> POINT(1 2)");
    assert_eq!(g.crs, CrsRef::Known(CRS84));
    assert_eq!(g.g, Geometry::Point(Point::new(1.0, 2.0)));
    // Jena's legacy alias is longitude first
    let g = wkt("<http://www.opengis.net/def/crs/EPSG/4326> POINT(1 2)");
    assert_eq!(g.g, Geometry::Point(Point::new(1.0, 2.0)));
    assert_eq!(g.crs.iri(), "http://www.opengis.net/def/crs/EPSG/4326");
    let g = wkt("<http://example.org/crs/mars> POINT(1 1)");
    assert_eq!(g.crs, CrsRef::Unknown("http://example.org/crs/mars".into()));
    let g = wkt("<http://www.opengis.net/def/crs/EPSG/0/4979> POINT Z(1 2 3)");
    assert_eq!(g.crs, CrsRef::Known(CrsId(3)));
    assert_eq!(g.g, Geometry::Point(Point::new(2.0, 1.0)));
    assert_eq!(wkt_err("<relative> POINT(1 2)").offset, Some(1));
    assert_eq!(wkt_err("<http://x.org/crs POINT(1 2)").offset, Some(0));
}

#[test]
fn whitespace_and_numbers() {
    let g = wkt("  POINT\t(\n1.5e3   -2.25E-1 )  ");
    assert_eq!(g.g, Geometry::Point(Point::new(1500.0, -0.225)));
    let g = wkt("LINESTRING(+1 .5,2. -0)");
    assert_eq!(g.vertices, 2);
    for s in [
        "POINT(NaN 1)",
        "POINT(1 nan)",
        "POINT(inf 1)",
        "POINT(Infinity 1)",
        "POINT(0x1F 2)",
        "POINT(1e999 2)",
        "POINT(1 2e)",
        "POINT(1-2)",
        "POINT(1,2)",
        "POINT(- 2)",
        "POINT(1 2",
        "POINT 1 2",
        "POINT(1 2) x",
        "POINT(1 2))",
        "(1 2)",
        "PONT(1 2)",
    ] {
        wkt_err(s);
    }
}

#[test]
fn structure_errors() {
    // a missing member, and unbalanced parentheses
    let e = wkt_err("MULTIPOINT((1 2),)");
    assert_eq!(e.offset, Some(17));
    wkt_err("MULTIPOINT((1 2)");
    wkt_err("MULTIPOINT(1 2,)");
    wkt_err("MULTIPOINT(EMPTY)");
    wkt_err("MULTILINESTRING((0 0, 1 1),)");
    wkt_err("GEOMETRYCOLLECTION(POINT(1 2),)");
    // point counts and closure
    wkt_err("LINESTRING(0 0)");
    wkt_err("POLYGON((0 0, 1 0, 0 0))");
    let e = wkt_err("POLYGON((0 0, 1 0, 1 1, 0 1))");
    assert!(e.msg.contains("not closed"), "{e}");
    wkt_err("POLYGON((0 0, 10 0, 10 10, 0 0), (1 1, 2 1, 2 2))");
    wkt_err("LINEARRING(0 0, 1 0, 1 1)");
    wkt_err("TRIANGLE((0 0, 1 0, 1 1, 0 1, 0 0))");
    wkt_err("TRIANGLE((0 0, 1 0, 0 1, 0 0), (0 0, 1 0, 0 1, 0 0))");
    wkt_err("POLYGON(EMPTY)");
    // curved and unknown types
    let e = wkt_err("CIRCULARSTRING(0 0, 1 1, 2 0)");
    assert_eq!(e.msg, "unsupported geometry type CIRCULARSTRING");
    wkt_err("COMPOUNDCURVE((0 0, 1 1))");
    wkt_err("CURVEPOLYGON((0 0, 1 0, 1 1, 0 0))");
    wkt_err("BLOB(1 2)");
}

#[test]
fn error_offsets() {
    // an unterminated polygon in a query constant: the offset is the end
    let s = "POLYGON((0 0, 1 1";
    assert_eq!(wkt_err(s).offset, Some(s.len()));
    assert_eq!(wkt_err("POINT(1 x)").offset, Some(8));
    assert_eq!(wkt_err("  BLOB(1 2)").offset, Some(2));
    let e = wkt_err("POINT(1 x)");
    assert_eq!(e.to_string(), "at offset 8: expected a number");
}

#[test]
fn nesting_depth() {
    let nest = |n: usize| {
        format!(
            "{}POINT(1 2){}",
            "GEOMETRYCOLLECTION(".repeat(n),
            ")".repeat(n)
        )
    };
    assert_eq!(wkt(&nest(32)).vertices, 1);
    assert!(wkt_err(&nest(33)).msg.contains("nested"));
    let json_nest = |n: usize| {
        format!(
            "{}{{\"type\":\"Point\",\"coordinates\":[1,2]}}{}",
            "{\"type\":\"GeometryCollection\",\"geometries\":[".repeat(n),
            "]}".repeat(n)
        )
    };
    assert_eq!(json(&json_nest(32)).vertices, 1);
    assert!(json_err(&json_nest(33)).msg.contains("nested"));
}

#[test]
fn vertex_limit() {
    let s = "LINESTRING(0 0, 1 1, 2 2)";
    assert!(parse_limited(s, WKT_LITERAL, 3).is_ok());
    let e = parse_limited(s, WKT_LITERAL, 2).unwrap_err();
    assert!(e.msg.contains("too complex"), "{e}");
    let j = r#"{"type":"MultiPoint","coordinates":[[0,0],[1,1]]}"#;
    assert!(parse_limited(j, GEOJSON_LITERAL, 1).is_err());
    assert!(parse_limited(j, GEOJSON_LITERAL, 2).is_ok());
}

#[test]
fn geojson() {
    let g = json(r#"{"type":"Point","coordinates":[30,30]}"#);
    assert_eq!(
        (g.declared, g.crs.clone()),
        (GeomType::Point, CrsRef::Known(CRS84))
    );
    assert_eq!(g.g, Geometry::Point(Point::new(30.0, 30.0)));
    let g = json(r#"{"type":"LineString","coordinates":[[2.25,48.84],[2.30,48.86],[2.36,48.85]]}"#);
    assert_eq!((g.declared, g.vertices), (GeomType::LineString, 3));
    let g =
        json(r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]],"bbox":[0,0,1,1]}"#);
    assert_eq!(g.declared, GeomType::Polygon);
    let g = json(r#"{"type":"MultiPoint","coordinates":[[1,1],[2,2]]}"#);
    assert_eq!(g.vertices, 2);
    json(r#"{"type":"MultiLineString","coordinates":[[[0,0],[1,1]],[[2,2],[3,3]]]}"#);
    let g = json(r#"{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]]]]}"#);
    assert_eq!(g.dim(), 2);
    let g = json(
        r#"{"type":"GeometryCollection","geometries":[{"type":"Point","coordinates":[1,2]}]}"#,
    );
    assert_eq!(g.declared, GeomType::GeometryCollection);
    let g = json(r#"{"type":"Point","coordinates":[1,2,3]}"#);
    assert_eq!((g.layout, g.z), (Layout::Xyz, Some((3.0, 3.0))));
    // empties
    for s in ["", " ", "null", " null "] {
        let g = json(s);
        assert!(g.empty && g.dim() == -1, "{s:?}");
    }
    let g = json(r#"{"type":"Point","coordinates":[]}"#);
    assert!(g.empty && g.declared == GeomType::Point);
    assert!(json(r#"{"type":"GeometryCollection","geometries":[]}"#).empty);
    // ill-typed
    for s in [
        r#"{"type":"Point","coordinates":[1,2],"crs":{"type":"name","properties":{"name":"EPSG:4326"}}}"#,
        r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{}}"#,
        r#"{"type":"FeatureCollection","features":[]}"#,
        r#"{"type":"Point","coordinates":[1,2,3,4]}"#,
        r#"{"type":"Point","coordinates":[1]}"#,
        r#"{"type":"Point","coordinates":["1",2]}"#,
        r#"{"type":"LineString","coordinates":[[1,2],[3,4,5]]}"#,
        r#"{"type":"LineString","coordinates":[[1,2]]}"#,
        r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,1]]]}"#,
        r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[0,0]]]}"#,
        r#"{"type":"Circle","coordinates":[1,2]}"#,
        r#"{"type":"Point"}"#,
        r#"{"coordinates":[1,2]}"#,
        r#"[1,2]"#,
        r#"{"type":"Point","coordinates":[1,2]"#,
    ] {
        json_err(s);
    }
    assert!(
        json_err(r#"{"type":"Feature","geometry":null}"#)
            .msg
            .contains("Feature")
    );
    assert!(
        json_err(r#"{"type":"Point","coordinates":[1,2],"crs":null}"#)
            .msg
            .contains("crs")
    );
    let e = json_err("{\"type\":\"Point\",\n\"coordinates\":[1,2]");
    assert!(e.offset.is_some());
}

#[test]
fn geojson_synthetic_arbitrary_precision_number_and_literal_keys() {
    use serde::de::{DeserializeSeed, IntoDeserializer};

    // Mirrors serde_json::number::NumberFieldDeserializer under arbitrary_precision:
    // every deserialize_* method forwards to deserialize_any -> visit_borrowed_str(TOKEN).
    struct SyntheticNumberFieldDeserializer;

    impl<'de> Deserializer<'de> for SyntheticNumberFieldDeserializer {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_borrowed_str("$serde_json::private::Number")
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }

    struct SyntheticNumberMapAccess {
        number: Option<String>,
    }

    impl<'de> MapAccess<'de> for SyntheticNumberMapAccess {
        type Error = serde::de::value::Error;

        fn next_key_seed<K: DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>, Self::Error> {
            if self.number.is_none() {
                return Ok(None);
            }
            seed.deserialize(SyntheticNumberFieldDeserializer).map(Some)
        }

        fn next_value_seed<V: DeserializeSeed<'de>>(
            &mut self,
            seed: V,
        ) -> Result<V::Value, Self::Error> {
            seed.deserialize(self.number.take().unwrap().into_deserializer())
        }
    }

    for (raw, expected) in [
        ("2.25", Some(2.25)),
        ("48.84", Some(48.84)),
        ("-0", Some(-0.0)),
        ("1e+2", Some(100.0)),
        ("-2.5e-1", Some(-0.25)),
        ("1e+999", None),
    ] {
        let value = GeoJsonVisitor
            .visit_map(SyntheticNumberMapAccess {
                number: Some(raw.to_owned()),
            })
            .unwrap_or_else(|e| panic!("synthetic number {raw} failed: {e}"));
        assert_eq!(value.as_f64(), expected, "synthetic number {raw}");
        assert!(
            value.as_object().is_none(),
            "synthetic number {raw} must not become an object"
        );
    }

    // Ordinary fractional, negative-zero and exponent Points must parse cleanly,
    // including when serde_json/arbitrary_precision is unified by an embedder.
    let p = json(r#"{"type":"Point","coordinates":[2.25,48.84]}"#);
    assert_eq!(p.g, Geometry::Point(Point::new(2.25, 48.84)));
    let p3 = json(r#"{"type":"Point","coordinates":[-0,1.5e-2,3.75]}"#);
    assert_eq!(p3.g, Geometry::Point(Point::new(-0.0, 0.015)));
    assert_eq!((p3.layout, p3.z), (Layout::Xyz, Some((3.75, 3.75))));

    // Overflowing coordinates must still be rejected, and a bare fractional
    // number must fail as a non-object rather than a missing type.
    json_err(r#"{"type":"Point","coordinates":[1e999,48.84]}"#);
    assert!(json_err("2.25").msg.contains("must be an object"));

    // User-supplied objects whose first key is serde_json's synthetic number
    // token (literal or escaped) must stay literal objects, never numbers.
    for bad in [
        r#"{"type":"Point","coordinates":[{"$serde_json::private::Number":"2.25"},48.84]}"#,
        r#"{"type":"Point","coordinates":[{"$serde_json::private::\u004eumber":"2.25"},48.84]}"#,
    ] {
        assert!(
            json_err(bad).msg.contains("must hold numbers"),
            "expected non-numeric coordinate error for {bad}"
        );
    }

    // Foreign members with literal reserved keys (including non-numeric
    // values and sibling entries) must parse without interfering with Point.
    let p_foreign = json(
        r#"{"type":"Point","coordinates":[2.25,48.84],"properties":{"$serde_json::private::Number":"not a number","extra":1}}"#,
    );
    assert_eq!(p_foreign.g, Geometry::Point(Point::new(2.25, 48.84)));
    let p_raw = json(
        r#"{"type":"Point","coordinates":[2.25,48.84],"properties":{"$serde_json::private::RawValue":"[1,2,3]"}}"#,
    );
    assert_eq!(p_raw.g, Geometry::Point(Point::new(2.25, 48.84)));
}

#[test]
fn other_datatypes() {
    assert!(parse("POINT(1 2)", GML_LITERAL).is_err());
    assert!(parse("<Point><coordinates>1,2</coordinates></Point>", KML_LITERAL).is_ok());
    assert!(parse("POINT(1 2)", "http://www.w3.org/2001/XMLSchema#string").is_err());
    assert!(is_geometry_datatype(WKT_LITERAL) && is_geometry_datatype(GEOJSON_LITERAL));
}
