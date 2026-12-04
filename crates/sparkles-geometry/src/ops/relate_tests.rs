use super::*;
use std::sync::Arc;

fn g(s: &str) -> Geom {
    crate::ops::wkt(s)
}

fn rel(a: &str, b: &str, r: &str) -> bool {
    let r = Relation::from_local(r).unwrap();
    let v = relation(&g(a), &g(b), r).unwrap();
    // the prepared form agrees
    let p = Prepared::new(Arc::new(g(a)));
    assert_eq!(p.relation(&g(b), r).unwrap(), v, "prepared {r:?}({a}, {b})");
    v
}

const GA: &str = "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))";
const GB: &str = "POLYGON((5 5, 15 5, 15 15, 5 15, 5 5))";
const GC: &str = "POLYGON((10 0, 20 0, 20 10, 10 10, 10 0))";

/// `Prepared::relation_prepared` and `relate_prepared_tracked` reuse both geometry
/// graphs and agree with unprepared `relation`/`relate` across all 24 relations and
/// DE-9IM patterns, including large polygons with `RegionApprox` and mixed CRSs.
#[test]
fn prepared_to_prepared_matches_unprepared_across_all_relations() {
    let make_poly = |cx: f64, cy: f64, r_out: f64, r_in: f64, n: usize| -> String {
        let mut ring = Vec::with_capacity(n + 1);
        for i in 0..n {
            let a = std::f64::consts::TAU * (i as f64) / (n as f64);
            let r = if i % 2 == 0 { r_out } else { r_in };
            ring.push(format!("{:.6} {:.6}", cx + r * a.cos(), cy + r * a.sin()));
        }
        ring.push(ring[0].clone());
        format!("POLYGON(({}))", ring.join(", "))
    };
    let p1 = make_poly(0.0, 0.0, 5.0, 4.0, 48);
    let p2 = make_poly(3.0, 0.0, 4.0, 3.0, 48);
    let p3 = make_poly(0.0, 0.0, 2.0, 1.8, 48);
    let p4 = make_poly(20.0, 20.0, 2.0, 1.8, 48);
    let shapes = [
        GA.to_string(),
        GB.to_string(),
        GC.to_string(),
        p1,
        p2,
        p3,
        p4,
        "POINT(0 0)".to_string(),
        "LINESTRING(-10 0, 10 0)".to_string(),
        "<http://www.opengis.net/def/crs/EPSG/0/4326> POLYGON((0 0, 0 10, 10 10, 10 0, 0 0))"
            .to_string(),
        "<http://www.opengis.net/def/crs/EPSG/0/3857> POLYGON((0 0, 100000 0, 100000 100000, 0 100000, 0 0))"
            .to_string(),
    ];
    let geoms: Vec<GeomRef> = shapes.iter().map(|s| Arc::new(g(s))).collect();
    let preps: Vec<Prepared> = geoms.iter().map(|gr| Prepared::new(gr.clone())).collect();
    for p in &preps {
        assert!(p.mem_size() >= std::mem::size_of::<Prepared>());
    }
    let patterns = ["212101212", "T*F**F***", "FF*FF****", "F***T****"];
    for i in 0..geoms.len() {
        for j in 0..geoms.len() {
            for r in Relation::ALL {
                let exact = relation(&geoms[i], &geoms[j], r).unwrap();
                let both = preps[i].relation_prepared(&preps[j], r).unwrap();
                assert_eq!(both, exact, "{r:?}({}, {})", i, j);
            }
            for pat in patterns {
                let exact = relate(&geoms[i], &geoms[j], pat).unwrap();
                let (both, _) = preps[i].relate_prepared_tracked(&preps[j], pat).unwrap();
                assert_eq!(both, exact, "relate({pat})({}, {})", i, j);
            }
        }
    }
}

#[test]
fn acceptance_relations() {
    for (r, b) in [
        ("sfTouches", GC),
        ("sfIntersects", GC),
        ("sfOverlaps", GB),
        ("sfContains", "POINT(2 2)"),
        ("rcc8ec", GC),
        ("rcc8po", GB),
        ("ehCovers", "LINESTRING(0 1, 5 1)"),
    ] {
        assert!(rel(GA, b, r), "{r}(gA, {b})");
    }
    assert!(rel("POINT(1 1)", "POINT(1.0 1.0)", "sfEquals"));
    assert!(!rel(GA, "LINESTRING(1 1, 5 1)", "ehCovers"));
    assert!(!rel(GA, GC, "sfOverlaps"));
    assert!(!rel(GA, "POINT(10 5)", "rcc8ec"));
    assert!(!rel("POINT(1 1)", "POINT(1 2)", "sfEquals"));
}

#[test]
fn relate_patterns() {
    let (a, b) = (g(GA), g(GB));
    assert!(relate(&a, &b, "212101212").unwrap());
    assert!(relate(&a, &b, "t*t***t**").unwrap());
    assert!(!relate(&a, &b, "FF*FF****").unwrap());
    for bad in [
        "TT",
        "",
        "T*T***T**T",
        "T*T***T*X",
        "T*T***T*é",
        "T*T***T* ",
    ] {
        assert!(relate(&a, &b, bad).is_err(), "{bad:?}");
        assert!(pattern_needs_intersection(bad).is_err(), "{bad:?}");
    }
    // empty geometries are related too: everything F but EE
    let e = g("POLYGON EMPTY");
    assert!(relate(&e, &a, "FFFFFF212").unwrap());
    assert!(relate(&e, &e, "FFFFFFFF2").unwrap());
    assert!(pattern_needs_intersection("T********").unwrap());
    assert!(pattern_needs_intersection("***0*****").unwrap());
    assert!(pattern_needs_intersection("F***1****").unwrap());
    assert!(!pattern_needs_intersection("FF*FF****").unwrap());
    assert!(!pattern_needs_intersection("**T***T**").unwrap());
    assert!(!pattern_needs_intersection("*********").unwrap());
}

#[test]
fn empty_geometries() {
    for e in [
        "POINT EMPTY",
        "LINESTRING EMPTY",
        "POLYGON EMPTY",
        "GEOMETRYCOLLECTION EMPTY",
    ] {
        for other in [GA, "POINT(1 1)", e] {
            for r in Relation::ALL {
                let want = matches!(r, Relation::SfDisjoint | Relation::EhDisjoint);
                assert_eq!(rel(e, other, r.local()), want, "{r:?}({e}, {other})");
                assert_eq!(rel(other, e, r.local()), want, "{r:?}({other}, {e})");
            }
        }
    }
}

#[test]
fn equal_points_and_crossing_lines() {
    for r in [
        "sfEquals",
        "ehEquals",
        "sfWithin",
        "sfContains",
        "sfIntersects",
    ] {
        assert!(rel("POINT(3 4)", "POINT(3 4)", r), "{r}");
    }
    assert!(!rel("POINT(3 4)", "POINT(3 4)", "sfTouches"));
    assert!(!rel("POINT(3 4)", "POINT(3 4)", "ehMeet"));
    assert!(rel(
        "MULTIPOINT((1 1),(2 2))",
        "MULTIPOINT((2 2),(1 1))",
        "sfEquals"
    ));
    assert!(!rel("POINT(3 4)", "POINT(3 4)", "rcc8eq"));
    // two lines crossing at a point
    let (x1, x2) = ("LINESTRING(0 0, 2 2)", "LINESTRING(0 2, 2 0)");
    assert!(rel(x1, x2, "sfCrosses"));
    assert!(!rel(x1, x2, "sfOverlaps"));
    // sharing a segment: overlap, not a crossing
    let (s1, s2) = ("LINESTRING(0 0, 2 0)", "LINESTRING(1 0, 3 0)");
    assert!(!rel(s1, s2, "sfCrosses"));
    assert!(rel(s1, s2, "sfOverlaps"));
    // meeting at an end point: touching, not crossing
    assert!(!rel(
        "LINESTRING(0 0, 1 1)",
        "LINESTRING(1 1, 2 0)",
        "sfCrosses"
    ));
    assert!(rel(
        "LINESTRING(0 0, 1 1)",
        "LINESTRING(1 1, 2 0)",
        "sfTouches"
    ));
    // a line through an area crosses it, but not the other way round
    let (l, a) = ("LINESTRING(-5 5, 5 5)", GA);
    assert!(rel(l, a, "sfCrosses"));
    assert!(!rel(a, l, "sfCrosses"));
    assert!(rel("MULTIPOINT((1 1),(20 20))", GA, "sfCrosses"));
    assert!(!rel(GA, GB, "sfCrosses"));
    // overlaps needs equal dimensions
    assert!(rel(
        "MULTIPOINT((1 1),(2 2))",
        "MULTIPOINT((2 2),(3 3))",
        "sfOverlaps"
    ));
    assert!(!rel("LINESTRING(-5 5, 5 5)", GA, "sfOverlaps"));
    assert!(rel("LINESTRING(-5 5, 5 5)", GA, "ehOverlap"));
}

#[test]
fn rcc8_needs_regions() {
    for r in Relation::ALL.into_iter().filter(|r| r.areal_only()) {
        for other in ["POINT(5 5)", "LINESTRING(0 0, 20 20)", "POINT(50 50)"] {
            assert!(!rel(GA, other, r.local()), "{r:?}");
            assert!(!rel(other, GA, r.local()), "{r:?}");
        }
    }
    assert!(rel(GA, "POLYGON((30 30, 31 30, 31 31, 30 30))", "rcc8dc"));
    assert!(rel(GA, GA, "rcc8eq"));
    assert!(rel("POLYGON((1 1, 2 1, 2 2, 1 1))", GA, "rcc8ntpp"));
    assert!(rel(GA, "POLYGON((0 0, 2 0, 2 2, 0 0))", "rcc8tppi"));
    assert!(rel(
        "GEOMETRYCOLLECTION(POLYGON((1 1, 2 1, 2 2, 1 1)))",
        GA,
        "rcc8ntpp"
    ));
    assert!(!rel(
        "GEOMETRYCOLLECTION(POINT(1 1), POLYGON((1 1, 2 1, 2 2, 1 1)))",
        GA,
        "rcc8ntpp"
    ));
}

#[test]
fn unknown_crs() {
    let (m, p) = (
        g("<http://example.org/crs/mars> POINT(1 1)"),
        g("POINT(1 1)"),
    );
    assert!(relation(&m, &m, Relation::SfEquals).unwrap());
    assert!(relation(&m, &p, Relation::SfEquals).is_err());
    assert!(relation(&p, &m, Relation::SfIntersects).is_err());
    assert!(relate(&p, &m, "T********").is_err());
    assert!(
        Prepared::new(Arc::new(m.clone()))
            .relation(&p, Relation::SfDisjoint)
            .is_err()
    );
}

/// Every relation over pairs of points, curves and areas, against its definition
/// as DE-9IM patterns and dimension conditions.
#[test]
fn relations_against_their_patterns() {
    let shapes = [
        "POINT(2 2)",
        "POINT(0 5)",
        "POINT(10 10)",
        "POINT(30 30)",
        "MULTIPOINT((2 2),(30 30))",
        "MULTIPOINT((1 1),(2 2))",
        "LINESTRING(1 1, 4 4)",
        "LINESTRING(-5 5, 5 5)",
        "LINESTRING(0 0, 10 0)",
        "LINESTRING(0 0, 5 0)",
        "LINESTRING(2 0, 2 20)",
        "LINESTRING(0 10, 20 10)",
        "LINESTRING(30 30, 40 40)",
        "MULTILINESTRING((1 1, 4 4),(-5 5, 5 5))",
        GA,
        GB,
        GC,
        "POLYGON((1 1, 4 1, 4 4, 1 4, 1 1))",
        "POLYGON((0 0, 5 0, 5 5, 0 5, 0 0))",
        "POLYGON((30 30, 40 30, 40 40, 30 30))",
        "POLYGON((-5 -5, 15 -5, 15 15, -5 15, -5 -5),(1 1, 2 1, 2 2, 1 2, 1 1))",
        "MULTIPOLYGON(((1 1, 2 1, 2 2, 1 1)),((30 30, 31 30, 31 31, 30 30)))",
    ];
    let any = |a: &Geom, b: &Geom, ps: &[&str]| ps.iter().any(|p| relate(a, b, p).unwrap());
    let mut tested = 0;
    for sa in shapes {
        for sb in shapes {
            let (a, b) = (g(sa), g(sb));
            let (da, db) = (dim(&a.g), dim(&b.g));
            let regions = da == 2 && db == 2;
            for r in Relation::ALL {
                use Relation::*;
                let want = match r {
                    SfEquals | EhEquals => any(&a, &b, &["T*F**FFF*"]),
                    SfDisjoint | EhDisjoint => any(&a, &b, &["FF*FF****"]),
                    SfIntersects => any(
                        &a,
                        &b,
                        &["T********", "*T*******", "***T*****", "****T****"],
                    ),
                    SfTouches | EhMeet => {
                        !(da == 0 && db == 0)
                            && any(&a, &b, &["FT*******", "F**T*****", "F***T****"])
                    }
                    SfWithin => any(&a, &b, &["T*F**F***"]),
                    SfContains => any(&a, &b, &["T*****FF*"]),
                    SfOverlaps => match (da, db) {
                        (0, 0) | (2, 2) => any(&a, &b, &["T*T***T**"]),
                        (1, 1) => any(&a, &b, &["1*T***T**"]),
                        _ => false,
                    },
                    SfCrosses => match (da, db) {
                        (0, 1) | (0, 2) | (1, 2) => any(&a, &b, &["T*T***T**"]),
                        (1, 1) => any(&a, &b, &["0********"]),
                        _ => false,
                    },
                    EhOverlap => any(&a, &b, &["T*T***T**"]),
                    EhCovers => any(&a, &b, &["T*TFT*FF*"]),
                    EhCoveredBy => any(&a, &b, &["TFF*TFT**"]),
                    EhInside => any(&a, &b, &["TFF*FFT**"]),
                    EhContains => any(&a, &b, &["T*TFF*FF*"]),
                    Rcc8Eq => regions && any(&a, &b, &["TFFFTFFFT"]),
                    Rcc8Dc => regions && any(&a, &b, &["FFTFFTTTT"]),
                    Rcc8Ec => regions && any(&a, &b, &["FFTFTTTTT"]),
                    Rcc8Po => regions && any(&a, &b, &["TTTTTTTTT"]),
                    Rcc8Tppi => regions && any(&a, &b, &["TTTFTTFFT"]),
                    Rcc8Tpp => regions && any(&a, &b, &["TFFTTFTTT"]),
                    Rcc8Ntpp => regions && any(&a, &b, &["TFFTFFTTT"]),
                    Rcc8Ntppi => regions && any(&a, &b, &["TTTFFTFFT"]),
                };
                assert_eq!(rel(sa, sb, r.local()), want, "{r:?}({sa}, {sb})");
                // the converse relation with the arguments swapped
                if let Some(c) = r.converse() {
                    assert_eq!(rel(sb, sa, c.local()), want, "{c:?}({sb}, {sa})");
                }
                tested += 1;
            }
        }
    }
    assert_eq!(tested, 24 * shapes.len() * shapes.len());
}

/// A region of 2 × 30 vertices with a hole, prepared with its cell grid: every
/// relation and a DE-9IM pattern agree with the unprepared computation for points,
/// small squares and small lines over and around it, in both argument orders.
#[test]
fn the_cell_grid_agrees_with_the_exact_relations() {
    let mut ring = Vec::new();
    for i in 0..60 {
        let a = std::f64::consts::PI * f64::from(i) / 30.0;
        let r = if i % 2 == 0 { 10.0 } else { 6.0 };
        ring.push(format!("{} {}", r * a.cos(), r * a.sin()));
    }
    ring.push(ring[0].clone());
    let region = format!(
        "POLYGON(({}), (-1 -1, 1 -1, 1 1, -1 1, -1 -1))",
        ring.join(", ")
    );
    let a = Arc::new(g(&region));
    let p = Prepared::new(a.clone());
    assert!(p.approx.is_some());
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % 24_000) as f64 / 1000.0 - 12.0
    };
    let mut by_cells = 0;
    for i in 0..1500 {
        let (cx, cy) = (next(), next());
        let b = match i % 3 {
            0 => format!("POINT({cx} {cy})"),
            1 => format!(
                "POLYGON(({cx} {cy}, {} {cy}, {} {}, {cx} {}, {cx} {cy}))",
                cx + 0.3,
                cx + 0.3,
                cy + 0.3,
                cy + 0.3
            ),
            _ => format!("LINESTRING({cx} {cy}, {} {})", cx + 0.2, cy + 0.1),
        };
        let b = g(&b);
        if p.matrix_by_cells(&Facts::of(&b), None).is_some() {
            by_cells += 1;
        }
        for r in Relation::ALL {
            let exact = relation(&a, &b, r).unwrap();
            assert_eq!(p.relation(&b, r).unwrap(), exact, "{r:?}(region, {b:?})");
            let pb = Prepared::new(Arc::new(b.clone()));
            assert_eq!(pb.relation(&a, r).unwrap(), relation(&b, &a, r).unwrap());
        }
        let im = a.g.relate(&b.g);
        for pattern in [
            "T*F**FFF*",
            "0F2FF1FF2",
            "FF2FF1212",
            "2121F1212",
            "****T****",
        ] {
            assert_eq!(
                p.relate(&b, pattern).unwrap(),
                im.matches(pattern).unwrap(),
                "{pattern} {b:?}"
            );
        }
    }
    assert!(by_cells > 600, "{by_cells}");
}

/// Two large regions (100+ vertices each, non-convex stars and thin diagonal strips
/// with holes): RegionApprox (cell grid, simplified outer ring <= 64 vertices, interior
/// rectangles) agrees 100% with exact DE-9IM on all 24 relations and skips >50% of
/// exact tests on overlapping-envelope pairs, and round-trips through binary encoding.
#[test]
fn region_approx_agrees_on_pairs_of_large_regions_and_round_trips() {
    let make_star = |cx: f64, cy: f64, r_out: f64, r_in: f64, pts: usize, hole: bool| {
        let mut ring = Vec::with_capacity(2 * pts + 1);
        for i in 0..2 * pts {
            let a = std::f64::consts::PI * i as f64 / pts as f64;
            let r = if i % 2 == 0 { r_out } else { r_in };
            ring.push(format!("{} {}", cx + r * a.cos(), cy + r * a.sin()));
        }
        ring.push(ring[0].clone());
        let wkt = if hole {
            let hr = r_in * 0.25;
            format!(
                "POLYGON(({}), ({} {}, {} {}, {} {}, {} {}, {} {}))",
                ring.join(", "),
                cx - hr,
                cy - hr,
                cx + hr,
                cy - hr,
                cx + hr,
                cy + hr,
                cx - hr,
                cy + hr,
                cx - hr,
                cy - hr
            )
        } else {
            format!("POLYGON(({}))", ring.join(", "))
        };
        let mut geom = g(&wkt);
        geom.build_approx();
        geom
    };

    let a = make_star(0.0, 0.0, 10.0, 5.0, 60, true);
    let approx = a.approx.as_ref().expect("region approx built");
    assert!(approx.outer.iter().all(|p| p.exterior().0.len() <= 64));
    assert!(!approx.interior_rects.is_empty());

    // Binary encoding round-trip
    let mut buf = Vec::new();
    approx.encode(&mut buf);
    assert_eq!(buf.len(), approx.encoded_len());
    let mut at = 0;
    let decoded = RegionApprox::decode(&buf, &mut at).expect("decoded approx");
    assert_eq!(at, buf.len());
    assert_eq!(decoded.interior_rects, approx.interior_rects);
    assert_eq!(decoded.outer.len(), approx.outer.len());

    // Compare exact DE-9IM (without approx) against relation_tracked (with approx)
    let mut a_plain = a.clone();
    a_plain.approx = None;
    let mut x: u64 = 0x517c_c1b7_2722_0a95;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % 20_000) as f64 / 1000.0 - 10.0
    };
    let mut total_overlap_env = 0usize;
    let mut skipped_overlap_env = 0usize;
    for i in 0..80 {
        let (cx, cy) = (next(), next());
        let r_out = if i % 3 == 0 { 8.0 } else { 2.5 };
        let r_in = if i % 3 == 0 { 4.0 } else { 1.2 };
        let b = make_star(cx, cy, r_out, r_in, 40, i % 2 == 0);
        let mut b_plain = b.clone();
        b_plain.approx = None;
        let env_meets =
            a.g.bounding_rect()
                .zip(b.g.bounding_rect())
                .is_some_and(|(ra, rb)| ra.intersects(&rb));
        for r in Relation::ALL {
            let exact = relation(&a_plain, &b_plain, r).unwrap();
            let (got, skipped) = relation_tracked(&a, &b, r).unwrap();
            assert_eq!(got, exact, "{r:?} at ({cx}, {cy}) i={i}");
            if env_meets && matches!(r, Relation::SfIntersects | Relation::SfContains) {
                total_overlap_env += 1;
                if skipped {
                    skipped_overlap_env += 1;
                }
            }
        }
    }
    assert!(
        skipped_overlap_env * 2 >= total_overlap_env,
        "expected >=50% exact tests skipped on overlapping envelopes: {skipped_overlap_env}/{total_overlap_env}"
    );
}

#[test]
fn prepared_estimate_mem_size_is_upper_bound_without_precomputed_approx() {
    // 1. 4,097-vertex circle (the exact Sol r2 reproducer where `CellGrid` hits 256×256 = 65,536 B).
    let n = 4096usize;
    let mut ring = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let a = (i % n) as f64 * std::f64::consts::TAU / n as f64;
        ring.push(format!("{:.8} {:.8}", a.cos() * 10.0, a.sin() * 10.0));
    }
    let circle = g(&format!("POLYGON(({}))", ring.join(", ")));
    assert!(circle.approx.is_none());
    assert_eq!(circle.vertices, 4097);
    let est_circle = Prepared::estimate_mem_size(&circle);
    let actual_circle = Prepared::new(circle.into()).mem_size();
    assert!(
        est_circle >= actual_circle,
        "4097-vertex circle estimate {est_circle} < actual {actual_circle}"
    );

    // 2. Extreme aspect-ratio ribbon (tests axis clamping MIN_SIDE=8 / MAX_SIDE=256).
    let mut ribbon_pts = Vec::new();
    for i in 0..=200 {
        ribbon_pts.push(format!("{:.4} 0.0", i as f64 * 10.0));
    }
    for i in (0..=200).rev() {
        ribbon_pts.push(format!("{:.4} 0.01", i as f64 * 10.0));
    }
    ribbon_pts.push("0.0000 0.0".to_string());
    let ribbon = g(&format!("POLYGON(({}))", ribbon_pts.join(", ")));
    assert!(ribbon.approx.is_none());
    let est_ribbon = Prepared::estimate_mem_size(&ribbon);
    let actual_ribbon = Prepared::new(ribbon.into()).mem_size();
    assert!(
        est_ribbon >= actual_ribbon,
        "extreme aspect-ratio ribbon estimate {est_ribbon} < actual {actual_ribbon}"
    );

    // 3. MultiPolygon with 100 polygons of 20 vertices each (tests multi-part outer rings).
    let mut parts = Vec::new();
    for p in 0..100 {
        let cx = (p % 10) as f64 * 3.0;
        let cy = (p / 10) as f64 * 3.0;
        let mut pts = Vec::with_capacity(21);
        for i in 0..=20 {
            let a = (i % 20) as f64 * std::f64::consts::TAU / 20.0;
            pts.push(format!("{:.6} {:.6}", cx + a.cos(), cy + a.sin()));
        }
        parts.push(format!("(({}))", pts.join(", ")));
    }
    let mp = g(&format!("MULTIPOLYGON({})", parts.join(", ")));
    assert!(mp.approx.is_none());
    let est_mp = Prepared::estimate_mem_size(&mp);
    let actual_mp = Prepared::new(mp.into()).mem_size();
    assert!(
        est_mp >= actual_mp,
        "100-part MultiPolygon estimate {est_mp} < actual {actual_mp}"
    );

    // 4. Small 5-vertex polygon (below RegionApprox threshold).
    let sq = g("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))");
    assert!(sq.approx.is_none());
    let est_sq = Prepared::estimate_mem_size(&sq);
    let actual_sq = Prepared::new(sq.into()).mem_size();
    assert!(
        est_sq >= actual_sq,
        "small polygon estimate {est_sq} < actual {actual_sq}"
    );
}
