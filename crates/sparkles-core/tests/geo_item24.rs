//! End-to-end tests and acceptance checks for Roadmap item 24 (GeoSPARQL completion):
//! - Curved GML arc densification & `geo-gml-linearized` plan warning
//! - Non-WGS 84 geographic CRSs & exact vs approximate Helmert datum shift warnings
//! - Polygon approximations (`RegionApprox`) in versioned index v2 (`approxSkipped >= 50%`)
//! - Per-row nearest-neighbour joins (`LATERAL`) & ≥50× speedup acceptance measurement
//! - QLever `SERVICE spatialSearch:` syntax, FILTER/LATERAL parity, outbound policy bypass,
//!   and `400` errors on unknown options.
#![cfg(feature = "geo")]

mod common;

use common::heap;
use oxrdf::Term;
use sparkles_core::geo::GeoConfig;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{
    CursorOptions, Optimizations, PlanInfo, QueryOptions, QueryResult, query, select_cursor,
};
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::sync::Arc;
use std::time::Instant;

#[global_allocator]
static A: heap::Counting = heap::Counting;

const P: &str = "PREFIX ex: <http://example.org/> \
    PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
    PREFIX geof: <http://www.opengis.net/def/function/geosparql/> \
    PREFIX spatialSearch: <https://qlever.cs.uni-freiburg.de/spatialSearch/> \
    PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/> \
    PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

fn load_trig(s: &Store, data: &str) {
    s.load(&[Source::from_bytes(
        data.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
}

fn load_nt(s: &Store, data: &str) {
    s.load(&[Source::from_bytes(
        data.as_bytes().to_vec(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
}

fn opts(spatial_on: bool) -> QueryOptions {
    let mut o = Optimizations::ALL;
    o.spatial_join = spatial_on;
    o.spatial_knn = spatial_on;
    QueryOptions {
        optimizations: Some(o),
        no_cache: true,
        ..Default::default()
    }
}

fn run(snap: &Arc<Snapshot>, q: &str, o: &QueryOptions) -> QueryResult {
    let full = format!("{P}{q}");
    query(snap.clone(), &full, o).unwrap_or_else(|e| panic!("{full}: {e}"))
}

fn find_op<'a>(p: &'a PlanInfo, op: &str) -> Option<&'a PlanInfo> {
    if p.operator == op {
        return Some(p);
    }
    p.children.iter().find_map(|c| find_op(c, op))
}

fn norm_term(t: Option<Term>) -> String {
    match t {
        None => "UNDEF".into(),
        Some(Term::Literal(l)) => {
            if let Ok(v) = l.value().parse::<f64>() {
                format!("{v:.6}")
            } else {
                l.to_string()
            }
        }
        Some(t) => t
            .to_string()
            .replace("<http://example.org/", "")
            .replace('>', ""),
    }
}

fn sorted_rows(r: &QueryResult) -> Vec<String> {
    let mut out: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .cloned()
                .map(norm_term)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    out.sort();
    out
}

fn cursor_sorted_rows(snap: &Arc<Snapshot>, q: &str, o: &QueryOptions) -> Vec<String> {
    let full = format!("{P}{q}");
    let mut cur = select_cursor(snap.clone(), &full, o, &CursorOptions::default())
        .unwrap_or_else(|e| panic!("cursor {full}: {e}"));
    let mut out = Vec::new();
    while let Some(batch) = cur.next_batch().unwrap() {
        for i in 0..batch.len() {
            let row = batch.row(i).unwrap();
            out.push(
                row.values()
                    .iter()
                    .cloned()
                    .map(norm_term)
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    }
    out.sort();
    out
}

#[test]
fn curved_gml_linearization_emits_plan_warning_and_computes_area() {
    let s = Store::in_memory(StoreOptions::default());
    // Quarter-circle arc and full circle in CRS84.
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:arc geo:asGML "<gml:Arc xmlns:gml=\"http://www.opengis.net/gml/3.2\"><gml:posList>0 0 1 1 2 0</gml:posList></gml:Arc>"^^geo:gmlLiteral .
ex:circle geo:asGML "<gml:Polygon xmlns:gml=\"http://www.opengis.net/gml/3.2\"><gml:exterior><gml:Ring><gml:curveMember><gml:Curve><gml:segments><gml:Circle><gml:posList>0 0 0 2 2 0</gml:posList></gml:Circle></gml:segments></gml:Curve></gml:curveMember></gml:Ring></gml:exterior></gml:Polygon>"^^geo:gmlLiteral .
"#;
    load_trig(&s, data);
    let r = run(
        &s.snapshot(),
        "SELECT ?x (geof:metricLength(?g) AS ?len) (geof:metricArea(?g) AS ?area) { ?x geo:asGML ?g }",
        &opts(true),
    );
    assert!(
        r.plan()
            .warnings
            .iter()
            .any(|w| w.code == "geo-gml-linearized"),
        "expected geo-gml-linearized warning, got {:?}",
        r.plan().warnings
    );
    let rows = r.rows().unwrap();
    assert_eq!(rows.len(), 2);
    // Circle polygon should contain its center (1, 1).
    let contains = run(
        &s.snapshot(),
        r#"SELECT ?x { ?x geo:asGML ?g FILTER(geof:sfContains(?g, "POINT(1 1)"^^geo:wktLiteral)) }"#,
        &opts(true),
    );
    assert_eq!(sorted_rows(&contains), vec!["circle"]);
}

#[cfg(feature = "geo-epsg")]
#[test]
fn geographic_non_wgs84_and_exact_vs_approximate_helmert_warnings() {
    let s = Store::in_memory(StoreOptions::default());
    // EPSG:4258 (ETRS89 geographic, exact) and EPSG:4277 (OSGB36 geographic, Helmert stand-in for OSTN15).
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:etrs geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/4258> POINT(51.4778 0.0)"^^geo:wktLiteral .
ex:osgb geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/4277> POINT(51.4778 0.0)"^^geo:wktLiteral .
ex:wgs  geo:asWKT "POINT(0.0 51.4778)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();

    // ETRS89 geographic (EPSG:4258) transforms without geo-crs-approximate warning.
    let r_etrs = run(
        &snap,
        "SELECT (geof:metricDistance(?a, ?b) AS ?d) { ex:etrs geo:asWKT ?a . ex:wgs geo:asWKT ?b }",
        &opts(true),
    );
    assert!(
        !r_etrs
            .plan()
            .warnings
            .iter()
            .any(|w| w.code == "geo-crs-approximate"),
        "ETRS89 should not warn approximate: {:?}",
        r_etrs.plan().warnings
    );
    let d_etrs: f64 = match r_etrs.rows().unwrap().iter().next().unwrap().values()[0]
        .as_ref()
        .unwrap()
    {
        Term::Literal(l) => l.value().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    assert!(d_etrs < 1.0, "ETRS89 vs WGS 84 distance was {d_etrs} m");

    // OSGB36 geographic (EPSG:4277) shifts ~100 m from WGS 84 and warns geo-crs-approximate.
    let r_osgb = run(
        &snap,
        "SELECT (geof:metricDistance(?a, ?b) AS ?d) { ex:osgb geo:asWKT ?a . ex:wgs geo:asWKT ?b }",
        &opts(true),
    );
    assert!(
        r_osgb
            .plan()
            .warnings
            .iter()
            .any(|w| w.code == "geo-crs-approximate"),
        "OSGB36 should warn approximate when OSTN15 grid is not loaded: {:?}",
        r_osgb.plan().warnings
    );
    let d_osgb: f64 = match r_osgb.rows().unwrap().iter().next().unwrap().values()[0]
        .as_ref()
        .unwrap()
    {
        Term::Literal(l) => l.value().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    assert!(
        (80.0..140.0).contains(&d_osgb),
        "OSGB36 datum shift at Greenwich should be ~111 m, got {d_osgb} m"
    );
}

#[test]
fn per_row_knn_lateral_matches_generic_across_shapes() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
    );
    // 12 stations (including duplicate geometry, malformed, empty) and 40 restaurants (including malformed & ties).
    for i in 0..10 {
        let lon = (i as f64) * 0.1;
        let lat = (i as f64) * 0.05;
        data.push_str(&format!(
            "ex:st{i} a ex:Station ; geo:asWKT \"POINT({lon:.4} {lat:.4})\"^^geo:wktLiteral .\n"
        ));
    }
    data.push_str("ex:stDup a ex:Station ; geo:asWKT \"POINT(0.0000 0.0000)\"^^geo:wktLiteral .\n");
    data.push_str("ex:stBad a ex:Station ; geo:asWKT \"POINT(1)\"^^geo:wktLiteral .\n");
    data.push_str("ex:stEmpty a ex:Station ; geo:asWKT \"POINT EMPTY\"^^geo:wktLiteral .\n");

    let mut seed: u64 = 42;
    let mut next_f = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 11) as f64) / ((1u64 << 53) as f64)
    };
    for j in 0..38 {
        let lon = next_f() * 1.1 - 0.05;
        let lat = next_f() * 0.6 - 0.05;
        data.push_str(&format!(
            "ex:r{j} a ex:Restaurant ; ex:name \"R{j:02}\" ; geo:asWKT \"POINT({lon:.5} {lat:.5})\"^^geo:wktLiteral .\n"
        ));
    }
    // Two restaurants at the exact same location to exercise secondary ORDER BY tie-breaking.
    data.push_str("ex:rTie1 a ex:Restaurant ; ex:name \"Zebra\" ; geo:asWKT \"POINT(0.1000 0.0500)\"^^geo:wktLiteral .\n");
    data.push_str("ex:rTie2 a ex:Restaurant ; ex:name \"Alpha\" ; geo:asWKT \"POINT(0.1000 0.0500)\"^^geo:wktLiteral .\n");
    data.push_str(
        "ex:rBad  a ex:Restaurant ; ex:name \"Bad\"   ; geo:asWKT \"not-wkt\"^^geo:wktLiteral .\n",
    );

    load_trig(&s, &data);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    let queries = [
        // Basic per-row k-NN with BOUND(?d)
        "SELECT ?st ?r ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?d { \
               ?r a ex:Restaurant ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             } ORDER BY ?d ?r LIMIT 5 \
           } \
         }",
        // Reversed argument order + kilometre unit + max distance + OFFSET
        "SELECT ?st ?r ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?d { \
               ?r a ex:Restaurant ; geo:asWKT ?wr . \
               BIND(geof:distance(?wr, ?ws, uom:kilometre) AS ?d) \
               FILTER(?d <= 30.0) \
             } ORDER BY ?d ?r OFFSET 1 LIMIT 3 \
           } \
         }",
        // Secondary descending tie-breaker on name
        "SELECT ?st ?r ?name ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?name ?d { \
               ?r a ex:Restaurant ; ex:name ?name ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             } ORDER BY ?d DESC(?name) LIMIT 4 \
           } \
         }",
        // Without BOUND(?d): error rows sort first in SPARQL
        "SELECT ?st ?r ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?d { \
               ?r a ex:Restaurant ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
             } ORDER BY ?d ?r LIMIT 3 \
           } \
         }",
        // Residual post-filter (?d > 1000)
        "SELECT ?st ?r ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?d { \
               ?r a ex:Restaurant ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
               FILTER(?d > 1000 && ?d <= 40000) \
             } ORDER BY ?d ?r LIMIT 3 \
           } \
         }",
    ];

    for q in queries {
        let fast = run(&snap, q, &opts(true));
        let slow = run(&snap, q, &opts(false));
        assert!(
            find_op(fast.plan(), "SpatialKnn").is_some(),
            "expected SpatialKnn for {q}: {:#?}",
            fast.plan()
        );
        assert!(find_op(slow.plan(), "SpatialKnn").is_none(), "{q}");
        assert_eq!(
            sorted_rows(&fast),
            sorted_rows(&slow),
            "eager mismatch: {q}"
        );
        assert_eq!(
            cursor_sorted_rows(&snap, q, &opts(true)),
            sorted_rows(&slow),
            "cursor mismatch: {q}"
        );
    }
}

#[test]
fn qlever_spatial_search_matches_filter_and_lateral_and_rejects_bad_options() {
    let s = Store::in_memory(StoreOptions::default());
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:st1 a ex:Station ; geo:asWKT "POINT(0.0 0.0)"^^geo:wktLiteral .
ex:st2 a ex:Station ; geo:asWKT "POINT(0.2 0.2)"^^geo:wktLiteral .
ex:r1  a ex:Restaurant ; ex:label "One"   ; geo:asWKT "POINT(0.01 0.01)"^^geo:wktLiteral .
ex:r2  a ex:Restaurant ; ex:label "Two"   ; geo:asWKT "POINT(0.05 0.05)"^^geo:wktLiteral .
ex:r3  a ex:Restaurant ; ex:label "Three" ; geo:asWKT "POINT(0.19 0.21)"^^geo:wktLiteral .
ex:r4  a ex:Restaurant ; ex:label "Four"  ; geo:asWKT "POINT(1.0 1.0)"^^geo:wktLiteral .
ex:zone1 a ex:Zone ; geo:asWKT "POLYGON((-0.1 -0.1, 0.1 -0.1, 0.1 0.1, -0.1 0.1, -0.1 -0.1))"^^geo:wktLiteral .
ex:zone2 a ex:Zone ; geo:asWKT "POLYGON((0.15 0.15, 0.25 0.15, 0.25 0.25, 0.15 0.25, 0.15 0.15))"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    // 1. k-NN with numNearestNeighbors + bindDistance + payload + algorithm (matches LATERAL).
    // Under QLever's `s2` algorithm, `bindDistance` defaults to kilometres.
    let q_svc_knn = "SELECT ?st ?r ?lbl ?dist { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        SERVICE spatialSearch: { \
          _:c spatialSearch:algorithm spatialSearch:s2 ; \
              spatialSearch:left ?ws ; \
              spatialSearch:right ?wr ; \
              spatialSearch:numNearestNeighbors 2 ; \
              spatialSearch:bindDistance ?dist ; \
              spatialSearch:payload ?r, ?lbl . \
          { ?r a ex:Restaurant ; ex:label ?lbl ; geo:asWKT ?wr . } \
        } \
      }";
    let q_lat_knn = "SELECT ?st ?r ?lbl ?dist { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r ?lbl ?dist { \
            ?r a ex:Restaurant ; ex:label ?lbl ; geo:asWKT ?wr . \
            BIND(geof:distance(?ws, ?wr, uom:kilometre) AS ?dist) \
            FILTER(BOUND(?dist)) \
          } ORDER BY ?dist LIMIT 2 \
        } \
      }";
    let r_svc = run(&snap, q_svc_knn, &opts(true));
    let r_lat = run(&snap, q_lat_knn, &opts(false));
    assert!(find_op(r_svc.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&r_svc), sorted_rows(&r_lat));
    assert_eq!(sorted_rows(&r_svc).len(), 4);

    // 2. maxDistance (metres) + bindDistance (defaults to km) + payload spatialSearch:all.
    let q_svc_max = "SELECT ?st ?r ?dist { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        SERVICE spatialSearch: { \
          [] spatialSearch:left ?ws ; \
             spatialSearch:right ?wr ; \
             spatialSearch:maxDistance 10000 ; \
             spatialSearch:bindDistance ?dist ; \
             spatialSearch:payload spatialSearch:all . \
          { ?r a ex:Restaurant ; geo:asWKT ?wr . } \
        } \
      }";
    let q_flt_max = "SELECT ?st ?r ?dist { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        ?r a ex:Restaurant ; geo:asWKT ?wr . \
        FILTER(geof:metricDistance(?ws, ?wr) <= 10000) \
        BIND(geof:distance(?ws, ?wr, uom:kilometre) AS ?dist) \
      }";
    let r_svc_m = run(&snap, q_svc_max, &opts(true));
    let r_flt_m = run(&snap, q_flt_max, &opts(false));
    assert!(find_op(r_svc_m.plan(), "SpatialJoin").is_some());
    assert_eq!(sorted_rows(&r_svc_m), sorted_rows(&r_flt_m));
    assert_eq!(sorted_rows(&r_svc_m).len(), 3);

    // 3. joinType spatialSearch:contains (matches geof:sfContains + SpatialJoin).
    let q_svc_rel = "SELECT ?z ?r { \
        ?z a ex:Zone ; geo:asWKT ?wz . \
        SERVICE spatialSearch: { \
          _:cfg spatialSearch:algorithm spatialSearch:libspatialjoin ; \
                spatialSearch:left ?wz ; \
                spatialSearch:right ?wr ; \
                spatialSearch:joinType spatialSearch:contains . \
          { ?r a ex:Restaurant ; geo:asWKT ?wr . } \
        } \
      }";
    let q_flt_rel = "SELECT ?z ?r { \
        ?z a ex:Zone ; geo:asWKT ?wz . \
        ?r a ex:Restaurant ; geo:asWKT ?wr . \
        FILTER(geof:sfContains(?wz, ?wr)) \
      }";
    let r_svc_rel = run(&snap, q_svc_rel, &opts(true));
    let r_flt_rel = run(&snap, q_flt_rel, &opts(false));
    assert!(find_op(r_svc_rel.plan(), "SpatialJoin").is_some());
    assert_eq!(sorted_rows(&r_svc_rel), sorted_rows(&r_flt_rel));
    assert_eq!(
        sorted_rows(&r_svc_rel),
        vec!["zone1 r1", "zone1 r2", "zone2 r3"]
    );

    // 4. Standalone SERVICE spatialSearch: with a constant geometry literal.
    let q_svc_const = r#"SELECT ?r ?dist {
        SERVICE spatialSearch: {
          _:c spatialSearch:left "POINT(0.0 0.0)"^^geo:wktLiteral ;
              spatialSearch:right ?wr ;
              spatialSearch:numNearestNeighbors 2 ;
              spatialSearch:bindDistance ?dist .
          { ?r a ex:Restaurant ; geo:asWKT ?wr . }
        }
      }"#;
    let r_const = run(&snap, q_svc_const, &opts(true));
    assert_eq!(sorted_rows(&r_const).len(), 2);

    // 5. Outbound SERVICE policy is bypassed (spatialSearch: is recognized before remote SERVICE).
    let mut deny_opts = opts(true);
    deny_opts.allow_service = false;
    deny_opts.forbid_service = true;
    let r_denied_policy_ok = run(&snap, q_svc_knn, &deny_opts);
    assert_eq!(sorted_rows(&r_denied_policy_ok).len(), 4);

    // 6. Unknown / unsupported options return Error::Invalid (400) naming the option.
    for (bad_q, expected_sub) in [
        (
            "SELECT * { ?s geo:asWKT ?ws . SERVICE spatialSearch: { \
               [] spatialSearch:left ?ws ; spatialSearch:right ?wr ; \
                  spatialSearch:maxDistance 1000 ; spatialSearch:bogusOpt 1 . \
               { ?r geo:asWKT ?wr } } }",
            "bogusOpt",
        ),
        (
            "SELECT * { ?s geo:asWKT ?ws . SERVICE spatialSearch: { \
               [] spatialSearch:left ?ws ; spatialSearch:right ?wr ; \
                  spatialSearch:joinType spatialSearch:notARel . \
               { ?r geo:asWKT ?wr } } }",
            "joinType",
        ),
        (
            "SELECT * { ?s geo:asWKT ?ws . SERVICE spatialSearch: { \
               [] spatialSearch:left ?ws ; spatialSearch:right ?wr ; \
                  spatialSearch:algorithm spatialSearch:magic ; spatialSearch:maxDistance 100 . \
               { ?r geo:asWKT ?wr } } }",
            "algorithm",
        ),
        (
            "SELECT * { ?s geo:asWKT ?ws . SERVICE spatialSearch: { \
               [] spatialSearch:left ?ws ; spatialSearch:right ?wr . \
               { ?r geo:asWKT ?wr } } }",
            "numNearestNeighbors",
        ),
    ] {
        let err = match query(snap.clone(), &format!("{P}{bad_q}"), &opts(true)) {
            Ok(_) => panic!("expected error containing {expected_sub:?} for {bad_q}"),
            Err(e) => e,
        };
        assert!(
            matches!(err, sparkles_core::Error::Invalid(ref m) if m.contains(expected_sub)),
            "expected Invalid containing {expected_sub:?}, got {err:?}"
        );
    }
}

/// Generate a star-like / irregular administrative polygon with `n_verts` vertices
/// centred at `(cx, cy)` with radius `r`.
fn irregular_polygon_wkt(cx: f64, cy: f64, r: f64, n_verts: usize, phase: f64) -> String {
    let mut pts = Vec::with_capacity(n_verts + 1);
    for i in 0..n_verts {
        let a = phase + (i as f64 / n_verts as f64) * std::f64::consts::TAU;
        let wobble = 1.0 + 0.15 * (3.0 * a).sin() + 0.08 * (7.0 * a).cos();
        let px = cx + r * wobble * a.cos();
        let py = cy + r * wobble * a.sin();
        pts.push(format!("{px:.6} {py:.6}"));
    }
    pts.push(pts[0].clone());
    format!("POLYGON(({}))", pts.join(", "))
}

/// Roadmap item 24 acceptance test:
/// Join of 10,000 administrative regions (48-vertex polygons) against 10,000 parcels
/// returns exact plan's pairs, persists RegionApprox in v2 index files without reparsing
/// on reopen, and skips >= 50% of exact tests (reported in `approxSkipped`).
#[test]
fn polygon_approximations_skip_half_of_exact_tests_on_10k_regions_x_10k_parcels() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let mut nt = String::with_capacity(18_000_000);
    let mut seed: u64 = 0x24_2026_1203;
    let mut next_f = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 11) as f64) / ((1u64 << 53) as f64)
    };

    // 10,000 administrative regions (48 vertices each, placed across a 100x100 grid in [0..50, 0..50]).
    for i in 0..10_000usize {
        let gx = (i % 100) as f64 * 0.5 + 0.25;
        let gy = (i / 100) as f64 * 0.5 + 0.25;
        let wkt = irregular_polygon_wkt(gx, gy, 0.18, 48, (i % 17) as f64 * 0.1);
        nt.push_str(&format!(
            "<http://example.org/reg{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/Region> .\n\
             <http://example.org/reg{i}> <http://www.opengis.net/ont/geosparql#asWKT> \"{wkt}\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    // 10,000 parcels (48-vertex smaller polygons distributed across the same extent:
    // many strictly inside a region, many near corners/outside within region bbox, some crossing boundaries).
    for j in 0..10_000usize {
        let px = next_f() * 50.0;
        let py = next_f() * 50.0;
        let wkt = irregular_polygon_wkt(px, py, 0.03, 48, (j % 13) as f64 * 0.15);
        nt.push_str(&format!(
            "<http://example.org/par{j}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/Parcel> .\n\
             <http://example.org/par{j}> <http://www.opengis.net/ont/geosparql#asWKT> \"{wkt}\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    load_nt(&s, &nt);
    s.compact().unwrap();
    let st = s.enable_geo(GeoConfig::default()).unwrap();
    assert_eq!(st.state, "ready");
    drop(s);

    // Reopen persistent store and verify v2 files opened cleanly without reparsing.
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let st = s.wait_geo().unwrap();
    assert_eq!(st.state, "ready");
    assert!(
        st.files.as_ref().unwrap().opened,
        "expected v2 geo files to reopen without rebuild"
    );
    let snap = s.snapshot();

    let q = "SELECT ?r ?p { \
        ?r a ex:Region ; geo:asWKT ?rw . \
        ?p a ex:Parcel ; geo:asWKT ?pw . \
        FILTER(geof:sfContains(?rw, ?pw)) \
      }";
    let t0 = Instant::now();
    let res = run(&snap, q, &opts(true));
    let elapsed = t0.elapsed();

    let j = find_op(res.plan(), "SpatialJoin").expect("expected SpatialJoin");
    let c = j.counters.as_ref().unwrap();
    let refined = c["refined"].as_u64().unwrap();
    let skipped = c["approxSkipped"].as_u64().unwrap();
    let matched = c["matched"].as_u64().unwrap();
    let skip_pct = (skipped as f64 / refined.max(1) as f64) * 100.0;
    eprintln!(
        "[item24 10k regions x 10k parcels] elapsed={:.1}ms refined={refined} approxSkipped={skipped} ({skip_pct:.1}%) matched={matched}",
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        refined > 5_000,
        "expected thousands of candidate tests, got {refined}"
    );
    assert!(
        skipped * 2 >= refined,
        "expected >= 50% exact tests skipped, got {skipped}/{refined} ({skip_pct:.1}%)"
    );

    // Verify exact parity against unindexed/generic plan on a 200-region slice (exact same answers).
    let q_slice = "SELECT ?r ?p { \
        ?r a ex:Region ; geo:asWKT ?rw . \
        ?p a ex:Parcel ; geo:asWKT ?pw . \
        FILTER(STRSTARTS(STR(?r), \"http://example.org/reg10\") && geof:sfContains(?rw, ?pw)) \
      }";
    let fast_s = run(&snap, q_slice, &opts(true));
    let slow_s = run(&snap, q_slice, &opts(false));
    assert_eq!(sorted_rows(&fast_s), sorted_rows(&slow_s));
}

/// Roadmap item 24 acceptance test:
/// Five nearest restaurants of every station in 10,000 stations x 100,000 restaurants:
/// equals generic plan's answer and runs at least 50x faster.
#[test]
fn per_row_knn_10k_stations_x_100k_restaurants_50x_faster() {
    let s = Store::in_memory(StoreOptions::default());
    let mut nt = String::with_capacity(14_000_000);
    let mut seed: u64 = 0x24_57A710;
    let mut next_f = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 11) as f64) / ((1u64 << 53) as f64)
    };
    for i in 0..10_000usize {
        let lon = -5.0 + next_f() * 10.0;
        let lat = 45.0 + next_f() * 10.0;
        nt.push_str(&format!(
            "<http://example.org/st{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/Station> .\n\
             <http://example.org/st{i}> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT({lon:.5} {lat:.5})\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    for j in 0..100_000usize {
        let lon = -5.0 + next_f() * 10.0;
        let lat = 45.0 + next_f() * 10.0;
        nt.push_str(&format!(
            "<http://example.org/rest{j}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/Restaurant> .\n\
             <http://example.org/rest{j}> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT({lon:.5} {lat:.5})\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    load_nt(&s, &nt);
    let st = s.enable_geo(GeoConfig::default()).unwrap();
    assert_eq!(st.state, "ready");
    let snap = s.snapshot();

    // 1. Full 10,000 stations x 100,000 restaurants, k = 5 via SpatialKnnJoin.
    let q_full = "SELECT ?st ?r ?d { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r ?d { \
            ?r a ex:Restaurant ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d LIMIT 5 \
        } \
      }";
    let t_fast = Instant::now();
    let res_full = run(&snap, q_full, &opts(true));
    let fast_full_ms = t_fast.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(res_full.rows().unwrap().len(), 50_000);
    let knn_op = find_op(res_full.plan(), "SpatialKnn").expect("expected SpatialKnn");
    let c = knn_op.counters.as_ref().unwrap();
    eprintln!(
        "[item24 10k stations x 100k restaurants, k=5] fast={fast_full_ms:.1}ms rows=50000 counters={c:?}"
    );

    // 2. Head-to-head parity and speedup measurement on 20 stations x 100,000 restaurants
    // (generic LATERAL scans all 100,000 restaurants per station).
    let q_sample = "SELECT ?st ?r ?d { \
        VALUES ?st { \
          ex:st0 ex:st1 ex:st2 ex:st3 ex:st4 ex:st5 ex:st6 ex:st7 ex:st8 ex:st9 \
          ex:st10 ex:st11 ex:st12 ex:st13 ex:st14 ex:st15 ex:st16 ex:st17 ex:st18 ex:st19 \
        } \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r ?d { \
            ?r a ex:Restaurant ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d LIMIT 5 \
        } \
      }";
    let t_sample_fast = Instant::now();
    let sample_fast = run(&snap, q_sample, &opts(true));
    let sample_fast_ms = t_sample_fast.elapsed().as_secs_f64() * 1000.0;

    let t_sample_slow = Instant::now();
    let sample_slow = run(&snap, q_sample, &opts(false));
    let sample_slow_ms = t_sample_slow.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(
        sorted_rows(&sample_fast),
        sorted_rows(&sample_slow),
        "per-row k-NN answer must equal generic LATERAL plan"
    );
    // Generic LATERAL scales linearly in station count (20 -> 10,000 = 500x more stations).
    let est_generic_full_ms = sample_slow_ms * (10_000.0 / 20.0);
    let speedup_10k = est_generic_full_ms / fast_full_ms;
    eprintln!(
        "[item24 20 stations x 100k restaurants] fast={sample_fast_ms:.1}ms generic={sample_slow_ms:.1}ms | \
         10k x 100k fast={fast_full_ms:.1}ms est_generic={est_generic_full_ms:.0}ms speedup={speedup_10k:.1}x"
    );
    assert!(
        speedup_10k >= 50.0,
        "expected >= 50x speedup on 10k x 100k, got {speedup_10k:.1}x (fast={fast_full_ms:.1}ms, est_generic={est_generic_full_ms:.0}ms)"
    );
}

#[test]
fn per_row_knn_cache_key_distinguishes_secondary_order_and_residual_filters() {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:st1 a ex:Station ; geo:asWKT "POINT(0 0)"^^geo:wktLiteral .
ex:a   a ex:Restaurant ; geo:asWKT "POINT(0 0)"^^geo:wktLiteral .
ex:z   a ex:Restaurant ; geo:asWKT "POINT(0 0)"^^geo:wktLiteral .
ex:far a ex:Restaurant ; geo:asWKT "POINT(1 0)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();
    let cached_opts = QueryOptions {
        no_cache: false,
        ..Default::default()
    };

    // Secondary ORDER BY direction (ASC(?r) vs DESC(?r)) must not collide in result cache.
    let q_asc = "SELECT ?st ?r { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r { \
            ?r a ex:Restaurant ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d ASC(?r) LIMIT 1 \
        } \
      }";
    let q_desc = "SELECT ?st ?r { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r { \
            ?r a ex:Restaurant ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d DESC(?r) LIMIT 1 \
        } \
      }";
    let r_asc = run(&snap, q_asc, &cached_opts);
    let r_desc = run(&snap, q_desc, &cached_opts);
    assert!(find_op(r_asc.plan(), "SpatialKnn").is_some());
    assert!(find_op(r_desc.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&r_asc), vec!["st1 a"]);
    assert_eq!(sorted_rows(&r_desc), vec!["st1 z"]);

    // Residual post-filters (?d > 0 vs ?d > 200000) must not collide in result cache.
    let q_gt0 = "SELECT ?st ?r { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r { \
            ?r a ex:Restaurant ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(?d > 0) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let q_gt200k = "SELECT ?st ?r { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r { \
            ?r a ex:Restaurant ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(?d > 200000) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let r_gt0 = run(&snap, q_gt0, &cached_opts);
    let r_gt200k = run(&snap, q_gt200k, &cached_opts);
    assert_eq!(sorted_rows(&r_gt0), vec!["st1 far"]);
    assert!(sorted_rows(&r_gt200k).is_empty());
}

#[cfg(feature = "geo-proj4")]
#[test]
fn per_row_knn_grid_shifted_interior_vertex_not_pruned() {
    // 3x3 .lla shift grid whose perimeter has zero shift while the interior node
    // (0.001, 0.001) shifts east by +0.003 deg (West-positive -10,800,000 micro-arcsec)
    // to (0.004, 0.001).
    let lla = concat!(
        "center spike\n",
        "3 3 1 0.0 0.001 0.0 0.001\n",
        "0: 0 0 0 0 0 0\n",
        "1: 0 0 -10800000 0 10800000 0\n",
        "2: 0 0 0 0 0 0\n",
    );
    sparkles_geometry::grids::register_bytes("item24-review-center.lla", lla.as_bytes()).unwrap();
    sparkles_geometry::crs::register(
        "urn:item24:grid-center",
        "+proj=longlat +datum=WGS84 +nadgrids=item24-review-center.lla +no_defs",
        false,
    )
    .unwrap();

    let s = Store::in_memory(StoreOptions::default());
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:l a ex:L ; geo:asWKT "POINT(0.004 0.001)"^^geo:wktLiteral .
ex:r_hit a ex:R ; geo:asWKT "<urn:item24:grid-center> MULTIPOINT((0 0), (0.002 0), (0 0.002), (0.002 0.002), (0.001 0.001))"^^geo:wktLiteral .
ex:r_decoy a ex:R ; geo:asWKT "POINT(0.003 0.001)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();
    let q = "SELECT ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:R ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let fast = run(&snap, q, &opts(true));
    let slow = run(&snap, q, &opts(false));
    assert!(find_op(fast.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&fast), sorted_rows(&slow));
    assert!(
        sorted_rows(&fast)[0].starts_with("r_hit 0.000000"),
        "expected r_hit at 0 m, got {:?}",
        sorted_rows(&fast)
    );
}

#[test]
fn per_row_knn_enforces_memory_budget_bounded_ties_and_cancellation() {
    use std::sync::atomic::AtomicBool;

    let s = Store::in_memory(StoreOptions::default());
    let mut nt = String::with_capacity(2_500_000);
    // 1 left point + 20,000 tied right points in projected EPSG:3857 (exercises linear fallback
    // and bounded TopNeed on ties).
    nt.push_str(
        "<http://example.org/l0> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/L> .\n\
         <http://example.org/l0> <http://www.opengis.net/ont/geosparql#asWKT> \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n",
    );
    for j in 0..20_000usize {
        nt.push_str(&format!(
            "<http://example.org/r{j}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/R> .\n\
             <http://example.org/r{j}> <http://www.opengis.net/ont/geosparql#asWKT> \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(100 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    load_nt(&s, &nt);
    let snap = s.snapshot();

    let q = "SELECT ?l ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:R ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d ?r LIMIT 1 \
        } \
      }";

    // 1. Tight memory budget fails with BudgetExceeded(Memory) instead of allocating silently.
    let mut tight = opts(true);
    tight.max_memory_bytes = Some(16 << 10);
    let err = query(snap.clone(), &format!("{P}{q}"), &tight)
        .err()
        .expect("expected tight memory budget to fail");
    assert!(
        matches!(
            err,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory), got {err:?}"
    );

    // 2. Bounded tie heap lets 20,000 tied right rows under LIMIT 1 succeed cleanly with secondary ORDER BY.
    let mut roomy = opts(true);
    roomy.max_memory_bytes = Some(16 << 20);
    let ok = run(&snap, q, &roomy);
    assert!(find_op(ok.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&ok), vec!["l0 r0 100.000000"]);

    // 3. Cancellation flag is honored promptly.
    let mut cancelled = opts(true);
    cancelled.cancel = Some(Arc::new(AtomicBool::new(true)));
    let err = query(snap.clone(), &format!("{P}{q}"), &cancelled)
        .err()
        .expect("expected cancelled query to fail");
    assert!(
        matches!(err, sparkles_core::Error::Cancelled),
        "expected Cancelled, got {err:?}"
    );
}

#[cfg(feature = "geo-epsg")]
#[test]
fn metric_property_rewrite_scales_projected_us_survey_feet() {
    let s = Store::in_memory(StoreOptions::default());
    // EPSG:2227 (NAD83 / California zone 3, US survey feet).
    // 1 ft × 1 ft square has area ≈ 0.09290341 m^2 and perimeter ≈ 1.21920244 m.
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:line geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/2227> LINESTRING(6000000 2000000, 6000001 2000000)"^^geo:wktLiteral .
ex:poly geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/2227> POLYGON((6000000 2000000, 6000001 2000000, 6000001 2000001, 6000000 2000001, 6000000 2000000))"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let cfg = GeoConfig {
        query_rewrite: true,
        ..Default::default()
    };
    s.enable_geo(cfg).unwrap();
    let snap = s.snapshot();

    let r_len = run(
        &snap,
        "SELECT ?len { ex:line geo:hasMetricLength ?len }",
        &opts(true),
    );
    let len_m: f64 = match r_len.rows().unwrap().iter().next().unwrap().values()[0]
        .as_ref()
        .unwrap()
    {
        Term::Literal(l) => l.value().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    let ft = 1200.0 / 3937.0;
    assert!(
        (len_m - ft).abs() < 1e-6,
        "EPSG:2227 hasMetricLength = {len_m}, expected {ft}"
    );

    let r_area = run(
        &snap,
        "SELECT ?area { ex:poly geo:hasMetricArea ?area }",
        &opts(true),
    );
    let area_m2: f64 = match r_area.rows().unwrap().iter().next().unwrap().values()[0]
        .as_ref()
        .unwrap()
    {
        Term::Literal(l) => l.value().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    assert!(
        (area_m2 - ft * ft).abs() < 1e-6,
        "EPSG:2227 hasMetricArea = {area_m2}, expected {}",
        ft * ft
    );
}

#[test]
fn qlever_spatial_search_default_units_distance_unit_and_outer_right_var() {
    let s = Store::in_memory(StoreOptions::default());
    // 0.01° east along equator ≈ 1113.195 m ≈ 1.113195 km.
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:a a ex:A ; geo:asWKT "POINT(0.0 0.0)"^^geo:wktLiteral .
ex:b a ex:B ; geo:asWKT "POINT(0.01 0.0)"^^geo:wktLiteral .
ex:c a ex:B ; geo:asWKT "POINT(0.05 0.0)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    let first_f64 = |r: &QueryResult| -> f64 {
        match r.rows().unwrap().iter().next().unwrap().values()[0]
            .as_ref()
            .unwrap()
        {
            Term::Literal(l) => l.value().parse().unwrap(),
            other => panic!("{other:?}"),
        }
    };

    // 1. `s2` defaults `bindDistance` to kilometres while `maxDistance` stays in metres.
    let r_s2 = run(
        &snap,
        "SELECT ?d { \
           ?a a ex:A ; geo:asWKT ?wa . \
           SERVICE spatialSearch: { \
             _:c spatialSearch:algorithm spatialSearch:s2 ; \
                 spatialSearch:left ?wa ; \
                 spatialSearch:right ?wb ; \
                 spatialSearch:numNearestNeighbors 2 ; \
                 spatialSearch:maxDistance 2000 ; \
                 spatialSearch:bindDistance ?d . \
             { ?b a ex:B ; geo:asWKT ?wb . } \
           } \
         }",
        &opts(true),
    );
    assert_eq!(r_s2.rows().unwrap().len(), 1);
    let d_km = first_f64(&r_s2);
    assert!(
        (d_km - 1.113195).abs() < 0.01,
        "s2 default bindDistance should be in km (~1.113), got {d_km}"
    );

    // 2. `spatialSearch:distanceUnit <http://qudt.org/vocab/unit/M>` overrides to metres.
    let r_m = run(
        &snap,
        "SELECT ?d { \
           ?a a ex:A ; geo:asWKT ?wa . \
           SERVICE spatialSearch: { \
             _:c spatialSearch:algorithm spatialSearch:s2 ; \
                 spatialSearch:left ?wa ; \
                 spatialSearch:right ?wb ; \
                 spatialSearch:numNearestNeighbors 2 ; \
                 spatialSearch:maxDistance 2000 ; \
                 spatialSearch:distanceUnit <http://qudt.org/vocab/unit/M> ; \
                 spatialSearch:bindDistance ?d . \
             { ?b a ex:B ; geo:asWKT ?wb . } \
           } \
         }",
        &opts(true),
    );
    assert_eq!(r_m.rows().unwrap().len(), 1);
    let d_m = first_f64(&r_m);
    assert!(
        (d_m - 1113.195).abs() < 5.0,
        "distanceUnit qudt:M should bind metres (~1113.2), got {d_m}"
    );

    // 3. `libspatialjoin` defaults `bindDistance` to metres.
    let r_lsj = run(
        &snap,
        "SELECT ?d { \
           ?a a ex:A ; geo:asWKT ?wa . \
           SERVICE spatialSearch: { \
             _:c spatialSearch:algorithm spatialSearch:libspatialjoin ; \
                 spatialSearch:left ?wa ; \
                 spatialSearch:right ?wb ; \
                 spatialSearch:maxDistance 2000 ; \
                 spatialSearch:bindDistance ?d . \
             { ?b a ex:B ; geo:asWKT ?wb . } \
           } \
         }",
        &opts(true),
    );
    assert_eq!(r_lsj.rows().unwrap().len(), 1);
    let d_lsj = first_f64(&r_lsj);
    assert!(
        (d_lsj - 1113.195).abs() < 5.0,
        "libspatialjoin default bindDistance should be metres (~1113.2), got {d_lsj}"
    );

    // 4. Outer-right-variable range form (no nested `{ ... }` group) with multiple rows per side
    // compiles to SpatialJoin and binds distances in the default unit (km).
    let s2 = Store::in_memory(StoreOptions::default());
    load_trig(
        &s2,
        r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:a1 a ex:A ; geo:asWKT "POINT(0.0 0.0)"^^geo:wktLiteral .
ex:a2 a ex:A ; geo:asWKT "POINT(0.05 0.0)"^^geo:wktLiteral .
ex:b1 a ex:B ; geo:asWKT "POINT(0.01 0.0)"^^geo:wktLiteral .
ex:b2 a ex:B ; geo:asWKT "POINT(0.06 0.0)"^^geo:wktLiteral .
"#,
    );
    s2.enable_geo(GeoConfig::default()).unwrap();
    let snap2 = s2.snapshot();
    let r_outer = run(
        &snap2,
        "SELECT ?d ?a ?b { \
           ?a a ex:A ; geo:asWKT ?wa . \
           ?b a ex:B ; geo:asWKT ?wb . \
           SERVICE spatialSearch: { \
             _:c spatialSearch:left ?wa ; \
                 spatialSearch:right ?wb ; \
                 spatialSearch:maxDistance 2000 ; \
                 spatialSearch:bindDistance ?d . \
           } \
         }",
        &opts(true),
    );
    assert!(
        find_op(r_outer.plan(), "SpatialJoin").is_some(),
        "expected SpatialJoin for outer-right-var form: {:#?}",
        r_outer.plan()
    );
    assert_eq!(r_outer.rows().unwrap().len(), 2);
    assert!((first_f64(&r_outer) - 1.113195).abs() < 0.01);

    // 5. Non-length distanceUnit and numNearestNeighbors without nested group return 400.
    for bad_q in [
        "SELECT * { ?a a ex:A ; geo:asWKT ?wa . SERVICE spatialSearch: { \
           _:c spatialSearch:left ?wa ; spatialSearch:right ?wb ; \
               spatialSearch:maxDistance 2000 ; \
               spatialSearch:distanceUnit <http://qudt.org/vocab/unit/M2> . \
           { ?b a ex:B ; geo:asWKT ?wb . } } }",
        "SELECT * { ?a a ex:A ; geo:asWKT ?wa . ?b a ex:B ; geo:asWKT ?wb . \
           SERVICE spatialSearch: { \
             _:c spatialSearch:left ?wa ; spatialSearch:right ?wb ; \
                 spatialSearch:numNearestNeighbors 1 . } }",
    ] {
        let err = query(snap.clone(), &format!("{P}{bad_q}"), &opts(true))
            .err()
            .unwrap_or_else(|| panic!("expected 400 Invalid for {bad_q}"));
        assert!(
            matches!(err, sparkles_core::Error::Invalid(_)),
            "expected Error::Invalid, got {err:?}"
        );
    }
}

#[test]
fn per_row_knn_cache_key_distinguishes_unary_plus_residual_filter() {
    // Round-2 #1: Expr::display discards unary `+`, while evaluation rejects non-numeric
    // operands. Structural cache keys must distinguish `?label` from `+?label`.
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:st1 a ex:Station ; geo:asWKT "POINT(0 0)"^^geo:wktLiteral .
ex:r1  a ex:Restaurant ; ex:label "ok" ; geo:asWKT "POINT(0.01 0)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();
    let cached = QueryOptions {
        no_cache: false,
        ..Default::default()
    };

    let q_plain = "SELECT ?st ?r { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r { \
            ?r a ex:Restaurant ; ex:label ?label ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(IF(BOUND(?d), ?label = \"ok\", false)) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let q_unary_plus = "SELECT ?st ?r { \
        ?st a ex:Station ; geo:asWKT ?ws . \
        LATERAL { \
          SELECT ?ws ?r { \
            ?r a ex:Restaurant ; ex:label ?label ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
            FILTER(IF(BOUND(?d), +?label = \"ok\", false)) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let r_plain = run(&snap, q_plain, &cached);
    let r_plus = run(&snap, q_unary_plus, &cached);
    assert!(find_op(r_plain.plan(), "SpatialKnn").is_some());
    assert!(find_op(r_plus.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&r_plain), vec!["st1 r1"]);
    assert!(
        sorted_rows(&r_plus).is_empty(),
        "unary plus on string literal must not reuse cached answer: {:?}",
        sorted_rows(&r_plus)
    );
}

#[test]
fn per_row_knn_zero_distance_bound_at_pole() {
    // Round-2 #2: CRS84 POINT(0 90) and POINT(180 90) have exact geodesic distance 0 m;
    // the tree lower bound must not prune them under `FILTER(?d <= 0)`.
    let s = Store::in_memory(StoreOptions::default());
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:ln a ex:L ; geo:asWKT "POINT(0 90)"^^geo:wktLiteral .
ex:rn a ex:R ; geo:asWKT "POINT(180 90)"^^geo:wktLiteral .
ex:ls a ex:L ; geo:asWKT "POINT(0 -90)"^^geo:wktLiteral .
ex:rs a ex:R ; geo:asWKT "POINT(180 -90)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();
    let q = "SELECT ?l ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:R ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(?d <= 0) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let fast = run(&snap, q, &opts(true));
    let slow = run(&snap, q, &opts(false));
    assert!(find_op(fast.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&fast), sorted_rows(&slow));
    assert_eq!(sorted_rows(&fast), vec!["ln rn 0.000000", "ls rs 0.000000"]);
}

#[test]
fn per_row_knn_admits_single_and_accumulated_secondary_sort_keys() {
    // Round-3/4 #1: inputs fit comfortably in the 512 KiB budget while:
    // (A) a single candidate constructing an oversized intermediate string via
    //     ENCODE_FOR_URI(ENCODE_FOR_URI(CONCAT(...))) wrapped in STRLEN (integer final key)
    //     is refused before allocating the oversized intermediate;
    // (B) a single oversized stored secondary-key literal under SpatialKnn is refused
    //     before decoding via `covered_batch_term`;
    // (C) accumulated retained secondary-key literals across TopNeed entries under
    //     SpatialKnn are refused before exceeding the budget.
    let s = Store::in_memory(StoreOptions::default());
    let spaces_4k = " ".repeat(4096);
    // U+0130 ('İ') is 2 UTF-8 bytes and expands to 3 UTF-8 bytes under LCASE ('i' + U+0307).
    let dotted_4k = "İ".repeat(2048);
    let big_16k = "b".repeat(16_384);
    let huge_600k = "h".repeat(600_000);
    let mut nt = String::new();
    nt.push_str(
        "<http://example.org/l0> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/L> .\n\
         <http://example.org/l0> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT(0 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n",
    );
    nt.push_str(&format!(
        "<http://example.org/rhuge> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/RHuge> .\n\
         <http://example.org/rhuge> <http://example.org/huge> \"{huge_600k}\" .\n\
         <http://example.org/rhuge> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT(0 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
    ));
    // Two right-side rows at identical primary distance (0 m) to force secondary-key
    // evaluation on tied primary keys in generic sorting.
    for t in 0..2usize {
        nt.push_str(&format!(
            "<http://example.org/rtie{t}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/RTie> .\n\
             <http://example.org/rtie{t}> <http://example.org/pad> \"{spaces_4k}\" .\n\
             <http://example.org/rtie{t}> <http://example.org/dotted> \"{dotted_4k}\" .\n\
             <http://example.org/rtie{t}> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT(0 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    for j in 0..80usize {
        nt.push_str(&format!(
            "<http://example.org/r{j}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/R> .\n\
             <http://example.org/r{j}> <http://example.org/pad> \"{spaces_4k}\" .\n\
             <http://example.org/r{j}> <http://example.org/big> \"{j:04}{big_16k}\" .\n\
             <http://example.org/r{j}> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT(0 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"
        ));
    }
    load_nt(&s, &nt);
    let snap = s.snapshot();

    // Budget comfortably admits both input tables (80 right rows + 1 left row), so the
    // plain query without large secondary sort keys succeeds in SpatialKnn.
    let budget = 512 << 10;
    let mut budgeted = opts(true);
    budgeted.max_memory_bytes = Some(budget);
    let q_small = "SELECT ?l ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:R ; ex:big ?b ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d LIMIT 80 \
        } \
      }";
    let ok = run(&snap, q_small, &budgeted);
    assert!(find_op(ok.plan(), "SpatialKnn").is_some());
    assert_eq!(ok.rows().unwrap().len(), 80);

    // Part A: nested string-amplifying secondary sort keys wrapped in STRLEN (0-heap
    // integer final key) must admit simultaneous live input + buffer + Arc<str> allocations
    // before allocating. With 16×4 KiB spaces on tied primary keys (`ex:RTie`), intermediate
    // lengths are 64, 192, and 320 KiB: each single buffer is below the 512 KiB budget, while
    // simultaneously live input (192 KiB) + buffer (320 KiB) + Arc copy (320 KiB) would total
    // 832 KiB. Verify both the memory refusal and that actual counted heap peak stays below
    // the 512 KiB budget.
    let repeat_16 = (0..16).map(|_| "?p").collect::<Vec<_>>().join(", ");
    let q_nested_16 = format!(
        "{P}SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:RTie ; ex:pad ?p ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(ENCODE_FOR_URI(ENCODE_FOR_URI(CONCAT({repeat_16})))) LIMIT 1 \
           }} \
         }}"
    );
    let _serial = heap::serial();
    let (res_16, peak_16) = heap::peak(|| query(snap.clone(), &q_nested_16, &budgeted));
    let err_16 = res_16
        .err()
        .expect("expected 16×4 KiB nested ENCODE_FOR_URI under STRLEN to exceed 512 KiB budget");
    assert!(
        matches!(
            err_16,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for 16×4 KiB nested intermediate, got {err_16:?}"
    );
    assert!(
        peak_16 < budget as usize,
        "16×4 KiB nested secondary key allocated {peak_16} bytes (budget {budget}), \
         expected refusal before allocating the 320 KiB buffer"
    );

    // Part A2 (r6 P1 #1): `xsd:string(...)` between the two ENCODE_FOR_URI calls must
    // preserve the 144 KiB input charge across the identity cast. With 12×4 KiB spaces,
    // CONCAT = 48 KiB -> inner ENCODE_FOR_URI = 144 KiB -> outer ENCODE_FOR_URI needs
    // 240 KiB buffer + 240 KiB Arc = 480 KiB alongside the live 144 KiB input (624 KiB > 512 KiB).
    let repeat_12 = (0..12).map(|_| "?p").collect::<Vec<_>>().join(", ");
    let q_cast_12 = format!(
        "{P}SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:RTie ; ex:pad ?p ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(ENCODE_FOR_URI(xsd:string(ENCODE_FOR_URI(CONCAT({repeat_12}))))) LIMIT 1 \
           }} \
         }}"
    );
    let (res_cast_12, peak_cast_12) = heap::peak(|| query(snap.clone(), &q_cast_12, &budgeted));
    let err_cast_12 = res_cast_12.err().expect(
        "expected 12×4 KiB nested ENCODE_FOR_URI across xsd:string cast to exceed 512 KiB budget",
    );
    assert!(
        matches!(
            err_cast_12,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) across xsd:string cast, got {err_cast_12:?}"
    );
    assert!(
        peak_cast_12 < budget as usize,
        "12×4 KiB nested secondary key across xsd:string cast allocated {peak_cast_12} bytes \
         (budget {budget}), expected refusal before allocating the 240 KiB buffer"
    );

    // Part A3 (r6 P1 #2): non-ASCII LCASE expansion on repeated 'İ' (U+0130, 2 -> 3 UTF-8 bytes)
    // must allocate exact capacity without geometric buffer doubling.
    // Measure baseline parse/plan heap on a 1×4 KiB LCASE query so string peak is isolated:
    // - 30×4 KiB (120 KiB input + 180 KiB exact buffer + 180 KiB Arc = 480 KiB): fits 512 KiB
    //   with delta <= 496 KiB (previously `str::to_lowercase` doubled to 240 KiB -> 540 KiB),
    //   and refuses cleanly before allocating under a 480 KiB budget.
    // - 32×4 KiB (128 KiB input + 192 KiB exact buffer + 192 KiB Arc = 512 KiB + headers):
    //   refuses cleanly under the 512 KiB budget with total heap peak < 512 KiB.
    let q_lcase_1 = format!(
        "{P}SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:RTie ; ex:dotted ?u ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(LCASE(?u)) LIMIT 1 \
           }} \
         }}"
    );
    let (res_lcase_1, baseline_lcase_peak) =
        heap::peak(|| query(snap.clone(), &q_lcase_1, &budgeted));
    let _ = res_lcase_1.expect("1×4 KiB LCASE baseline failed");

    let repeat_30 = (0..30).map(|_| "?u").collect::<Vec<_>>().join(", ");
    let q_lcase_30 = format!(
        "{P}SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:RTie ; ex:dotted ?u ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(LCASE(CONCAT({repeat_30}))) LIMIT 1 \
           }} \
         }}"
    );
    let (res_lcase_30, peak_lcase_30) = heap::peak(|| query(snap.clone(), &q_lcase_30, &budgeted));
    let ok_lcase_30 = res_lcase_30.expect("30×4 KiB exact-capacity LCASE should fit 512 KiB");
    assert!(
        ok_lcase_30.mem_peak_bytes <= budget,
        "30×4 KiB LCASE tracked mem_peak_bytes {} exceeded {budget}",
        ok_lcase_30.mem_peak_bytes
    );
    let delta_lcase_30 = peak_lcase_30.saturating_sub(baseline_lcase_peak);
    assert!(
        delta_lcase_30 <= (496 << 10),
        "30×4 KiB non-ASCII LCASE heap delta was {delta_lcase_30} bytes (total {peak_lcase_30}, \
         baseline {baseline_lcase_peak}); expected <= 496 KiB without geometric buffer doubling"
    );

    let mut budgeted_480 = budgeted.clone();
    budgeted_480.max_memory_bytes = Some(480 << 10);
    let (res_lcase_30_tight, peak_lcase_30_tight) =
        heap::peak(|| query(snap.clone(), &q_lcase_30, &budgeted_480));
    let err_lcase_30_tight = res_lcase_30_tight
        .err()
        .expect("expected 30×4 KiB non-ASCII LCASE to exceed 480 KiB budget");
    assert!(
        matches!(
            err_lcase_30_tight,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for 30×4 KiB LCASE under 480 KiB, got {err_lcase_30_tight:?}"
    );
    assert!(
        peak_lcase_30_tight < (480 << 10),
        "30×4 KiB LCASE under 480 KiB allocated {peak_lcase_30_tight} bytes, \
         expected refusal before allocating the 180 KiB buffer"
    );

    let repeat_32_d = (0..32).map(|_| "?u").collect::<Vec<_>>().join(", ");
    let q_lcase_32 = format!(
        "{P}SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:RTie ; ex:dotted ?u ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(LCASE(CONCAT({repeat_32_d}))) LIMIT 1 \
           }} \
         }}"
    );
    let (res_lcase_32, peak_lcase_32) = heap::peak(|| query(snap.clone(), &q_lcase_32, &budgeted));
    let err_lcase_32 = res_lcase_32
        .err()
        .expect("expected 32×4 KiB non-ASCII LCASE under STRLEN to exceed 512 KiB budget");
    assert!(
        matches!(
            err_lcase_32,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for 32×4 KiB non-ASCII LCASE, got {err_lcase_32:?}"
    );
    assert!(
        peak_lcase_32 < budget as usize,
        "32×4 KiB non-ASCII LCASE allocated {peak_lcase_32} bytes (budget {budget}), \
         expected refusal before allocating the 192 KiB buffer"
    );

    // Part A4 (r7 P1 #2): fallback formatter `afn:sprintf("%600000s", "x")` must admit output
    // growth before allocating under the 512 KiB budget.
    let q_sprintf = format!(
        "{P}PREFIX afn: <http://jena.apache.org/ARQ/function#> \
         SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:RTie ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(afn:sprintf(\"%600000s\", \"x\")) LIMIT 1 \
           }} \
         }}"
    );
    let (res_sprintf, peak_sprintf) = heap::peak(|| query(snap.clone(), &q_sprintf, &budgeted));
    let err_sprintf = res_sprintf
        .err()
        .expect("expected afn:sprintf(\"%600000s\", \"x\") to exceed 512 KiB budget");
    assert!(
        matches!(
            err_sprintf,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for oversized afn:sprintf, got {err_sprintf:?}"
    );
    assert!(
        peak_sprintf < budget as usize,
        "afn:sprintf(\"%600000s\", \"x\") allocated {peak_sprintf} bytes (budget {budget}), \
         expected refusal before allocating the 600 KB buffer"
    );

    let repeat_32 = (0..32).map(|_| "?p").collect::<Vec<_>>().join(", ");
    let q_oversized_intermediate = format!(
        "SELECT ?l ?r ?d {{ \
           ?l a ex:L ; geo:asWKT ?wl . \
           LATERAL {{ \
             SELECT ?wl ?r ?d {{ \
               ?r a ex:R ; ex:pad ?p ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
               FILTER(BOUND(?d)) \
             }} ORDER BY ?d STRLEN(ENCODE_FOR_URI(ENCODE_FOR_URI(CONCAT({repeat_32})))) LIMIT 1 \
           }} \
         }}"
    );
    let err_inter = query(
        snap.clone(),
        &format!("{P}{q_oversized_intermediate}"),
        &budgeted,
    )
    .err()
    .expect("expected oversized ENCODE_FOR_URI intermediate under STRLEN to exceed budget");
    assert!(
        matches!(
            err_inter,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for oversized intermediate, got {err_inter:?}"
    );

    // Part B: single 600 KiB stored secondary-key literal under SpatialKnn LIMIT 1 is
    // refused before decoding via `covered_batch_term` (while ordering without `?h` succeeds).
    let q_huge_ok = "SELECT ?l ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:RHuge ; ex:huge ?h ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let ok_huge = run(&snap, q_huge_ok, &budgeted);
    assert!(find_op(ok_huge.plan(), "SpatialKnn").is_some());
    assert_eq!(ok_huge.rows().unwrap().len(), 1);

    let q_huge_key = "SELECT ?l ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:RHuge ; ex:huge ?h ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d ?h LIMIT 1 \
        } \
      }";
    let err_huge = query(snap.clone(), &format!("{P}{q_huge_key}"), &budgeted)
        .err()
        .expect("expected 600 KiB stored secondary sort key to exceed 512 KiB budget");
    assert!(
        matches!(
            err_huge,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for 600 KiB key, got {err_huge:?}"
    );

    // Part C: accumulated retained plain-variable secondary sort keys (~16 KiB × 80 ≈ 1.3 MiB)
    // exceed the 512 KiB budget across retained TopNeed entries under SpatialKnn.
    let q_accum = "SELECT ?l ?r ?d { \
        ?l a ex:L ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?r ?d { \
            ?r a ex:R ; ex:big ?b ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(BOUND(?d)) \
          } ORDER BY ?d ?b LIMIT 80 \
        } \
      }";
    let err_accum = query(snap.clone(), &format!("{P}{q_accum}"), &budgeted)
        .err()
        .expect("expected accumulated retained secondary sort keys to exceed budget");
    assert!(
        matches!(
            err_accum,
            sparkles_core::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::BudgetKind::Memory
        ),
        "expected BudgetExceeded(Memory) for accumulated keys, got {err_accum:?}"
    );
}

#[test]
fn per_row_knn_preserves_inclusive_non_metre_separate_distance_filter() {
    // Round-3 #2 + Round-4 P2: exact 1001 m EPSG:3857 pair must pass inclusive <= 1.001e0 km
    // bounds across (a) separate kilometre filter, (b) bound kilometre ?d variable (in
    // SpatialKnn), and (c) repeated kilometre ordering expression (in SpatialKnn), while
    // strict < 1.001e0 excludes it.
    let s = Store::in_memory(StoreOptions::default());
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:a a ex:A ; geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)"^^geo:wktLiteral .
ex:b a ex:B ; geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(1001 0)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();

    // (a) Separate kilometre filter when ordering by geof:metricDistance
    let q_sep = "SELECT ?a ?b ?d { \
        ?a a ex:A ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?b ?d { \
            ?b a ex:B ; geo:asWKT ?wr . \
            BIND(geof:metricDistance(?wl, ?wr) AS ?d) \
            FILTER(geof:distance(?wl, ?wr, uom:kilometre) <= 1.001e0) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let fast_sep = run(&snap, q_sep, &opts(true));
    let slow_sep = run(&snap, q_sep, &opts(false));
    assert_eq!(sorted_rows(&fast_sep), sorted_rows(&slow_sep));
    assert_eq!(sorted_rows(&fast_sep), vec!["a b 1001.000000"]);

    // (b) Bound non-metre variable `?d <= 1.001e0` — retains SpatialKnn and matches generic
    let q_bound = "SELECT ?a ?b ?d { \
        ?a a ex:A ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?b ?d { \
            ?b a ex:B ; geo:asWKT ?wr . \
            BIND(geof:distance(?wl, ?wr, uom:kilometre) AS ?d) \
            FILTER(?d <= 1.001e0) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let fast_bound = run(&snap, q_bound, &opts(true));
    let slow_bound = run(&snap, q_bound, &opts(false));
    let bound_op = find_op(fast_bound.plan(), "SpatialKnn").unwrap_or_else(|| {
        panic!(
            "expected SpatialKnn for bound km filter: {:#?}",
            fast_bound.plan()
        )
    });
    assert!(
        bound_op.description.contains("<= 1.001 unit[1000m]")
            && bound_op.description.contains("prune <= 1001m"),
        "expected inclusive unit bound and prune envelope in plan description, got: {}",
        bound_op.description
    );
    assert_eq!(sorted_rows(&fast_bound), sorted_rows(&slow_bound));
    assert_eq!(sorted_rows(&fast_bound), vec!["a b 1.001000"]);

    // (c) Repeated identical non-metre ordering expression — retains SpatialKnn
    let q_rep = "SELECT ?a ?b { \
        ?a a ex:A ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?b { \
            ?b a ex:B ; geo:asWKT ?wr . \
            FILTER(geof:distance(?wl, ?wr, uom:kilometre) <= 1.001e0) \
          } ORDER BY geof:distance(?wl, ?wr, uom:kilometre) LIMIT 1 \
        } \
      }";
    let fast_rep = run(&snap, q_rep, &opts(true));
    let slow_rep = run(&snap, q_rep, &opts(false));
    assert!(find_op(fast_rep.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&fast_rep), sorted_rows(&slow_rep));
    assert_eq!(sorted_rows(&fast_rep), vec!["a b"]);

    // (d) Strict `< 1.001e0` excludes the exact boundary match in SpatialKnn and labels
    // the plan description accurately as strict `< 1.001` (not `(<= 1001m)`).
    let q_strict = "SELECT ?a ?b ?d { \
        ?a a ex:A ; geo:asWKT ?wl . \
        LATERAL { \
          SELECT ?wl ?b ?d { \
            ?b a ex:B ; geo:asWKT ?wr . \
            BIND(geof:distance(?wl, ?wr, uom:kilometre) AS ?d) \
            FILTER(?d < 1.001e0) \
          } ORDER BY ?d LIMIT 1 \
        } \
      }";
    let fast_strict = run(&snap, q_strict, &opts(true));
    let slow_strict = run(&snap, q_strict, &opts(false));
    let strict_op = find_op(fast_strict.plan(), "SpatialKnn").expect("expected SpatialKnn");
    assert!(
        strict_op.description.contains("< 1.001 unit[1000m]")
            && strict_op.description.contains("prune <= 1001m")
            && !strict_op.description.contains("(<= 1001m)"),
        "expected strict unit bound and labelled prune envelope in plan description, got: {}",
        strict_op.description
    );
    assert_eq!(sorted_rows(&fast_strict), sorted_rows(&slow_strict));
    assert!(sorted_rows(&fast_strict).is_empty());
}

#[test]
fn qlever_spatial_search_exact_metre_boundary_with_km_binding() {
    // Round-2 #7: EPSG:3857 points separated by exactly 1001 m must pass `maxDistance 1001`
    // even when `bindDistance` uses the default kilometre unit (no 1001 -> 1.001 -> 1000.9999... loss).
    let s = Store::in_memory(StoreOptions::default());
    let data = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:a a ex:A ; geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)"^^geo:wktLiteral .
ex:b a ex:B ; geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(1001 0)"^^geo:wktLiteral .
"#;
    load_trig(&s, data);
    let snap = s.snapshot();
    let q = "SELECT ?a ?b ?d { \
        ?a a ex:A ; geo:asWKT ?wa . \
        SERVICE spatialSearch: { \
          _:c spatialSearch:left ?wa ; \
              spatialSearch:right ?wb ; \
              spatialSearch:numNearestNeighbors 1 ; \
              spatialSearch:maxDistance 1001 ; \
              spatialSearch:bindDistance ?d . \
          { ?b a ex:B ; geo:asWKT ?wb . } \
        } \
      }";
    let fast = run(&snap, q, &opts(true));
    let slow = run(&snap, q, &opts(false));
    assert!(find_op(fast.plan(), "SpatialKnn").is_some());
    assert_eq!(sorted_rows(&fast), sorted_rows(&slow));
    assert_eq!(sorted_rows(&fast), vec!["a b 1.001000"]);
}

#[test]
fn nearest_join_pulls_one_wide_left_row_and_resumes_its_ties() {
    let _serial = heap::serial();
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from(
        "@prefix ex: <http://example.org/> . @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
    );
    for i in 0..4096 {
        data.push_str(&format!(
            "ex:l{i} ex:origin \"POINT(0 0)\"^^geo:wktLiteral .\n"
        ));
    }
    for i in 0..96 {
        let x = match i {
            0 => 360,
            1 => -1,
            _ => 1,
        };
        data.push_str(&format!(
            "ex:r{i} ex:target \"POINT({x} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    load_trig(&s, &data);
    let snap = s.snapshot();
    let params = (0..24)
        .map(|i| format!("?v{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let values = "1 ".repeat(24);
    let full = format!(
        "{P} SELECT * {{ ?l ex:origin ?a . VALUES ({params}) {{ ({values}) }}
        LATERAL {{ SELECT ?a ?r ?d {{ ?r ex:target ?b . BIND(geof:metricDistance(?a,?b) AS ?d)
        FILTER(BOUND(?d)) }} ORDER BY ?d ?r LIMIT 8 }} }}"
    );
    let ((seen, probes, live), peak) = heap::peak(|| {
        let mut cursor = select_cursor(
            snap.clone(),
            &full,
            &opts(true),
            &CursorOptions {
                batch_rows: 1,
                fallback: sparkles_core::sparql::FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .unwrap();
        let meter = cursor.memory_meter();
        let mut seen = Vec::new();
        for _ in 0..8 {
            let batch = cursor.next_batch().unwrap().unwrap();
            assert_eq!(batch.len(), 1);
            seen.push(batch.row(0).unwrap().values().to_vec());
        }
        fn probes(plan: &sparkles_core::sparql::CursorPlan) -> Option<u64> {
            plan.operator
                .counters
                .as_ref()
                .and_then(|c| c.get("leftRows")?.as_u64())
                .or_else(|| plan.children.iter().find_map(probes))
        }
        (seen, probes(cursor.plan()), meter.live_bytes())
    });
    eprintln!(
        "wide nearest join left=4096 winners={} probes={probes:?} heap_peak={peak} live={live}",
        seen.len()
    );
    assert_eq!(probes, Some(1));
    assert!(
        peak < 4 << 20,
        "unexpectedly retained wide probe input: {peak}"
    );
    assert!(
        seen[0]
            .iter()
            .flatten()
            .any(|v| v.to_string().ends_with("/r0>"))
    );
    assert_eq!(
        seen.iter().collect::<std::collections::HashSet<_>>().len(),
        8
    );
}
