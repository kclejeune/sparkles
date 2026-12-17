use super::*;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

fn g(s: &str) -> Geom {
    crate::ops::wkt(s)
}

fn metres(a: &str, b: &str, m: DistanceModel) -> f64 {
    distance_m(&g(a), &g(b), m).unwrap()
}

// a·π/180: one degree of longitude on the equator of WGS 84
const EQUATOR_DEGREE: f64 = 111_319.490_793_273_57;

#[test]
fn point_to_point() {
    let d = metres("POINT(0 0)", "POINT(1 0)", DistanceModel::Geodesic);
    assert!((d - EQUATOR_DEGREE).abs() < 1e-6, "{d}");
    let h = metres("POINT(0 0)", "POINT(1 0)", DistanceModel::Haversine);
    assert!((h - 111_195.079_734_368_7).abs() < 1e-6, "{h}");
    // GeographicLib's published test cases: Wellington to Salamanca (the classic
    // failure of Vincenty's method) and a nearly antipodal pair
    let d = metres(
        "POINT(174.816666666666666 -41.3166666666666667)",
        "POINT(-5.5 40.9666666666666667)",
        DistanceModel::Geodesic,
    );
    assert!((d - 19_960_543.857_179).abs() < 1e-5, "{d}");
    let d = metres(
        "POINT(0 27.2)",
        "POINT(179.5 -27.1)",
        DistanceModel::Geodesic,
    );
    assert!((d - 19_974_354.765_767).abs() < 1e-5, "{d}");
    assert_eq!(
        metres("POINT(3 4)", "POINT(3 4)", DistanceModel::Geodesic),
        0.0
    );
}

#[test]
fn projected() {
    // Euclidean in metres; the second geometry is transformed into the first's CRS
    let wm = |s: &str| g(&format!("<http://www.opengis.net/def/crs/EPSG/0/3857> {s}"));
    let d = distance_m(
        &wm("POINT(0 0)"),
        &wm("POINT(3 4)"),
        DistanceModel::Geodesic,
    );
    assert_eq!(d.unwrap(), 5.0);
    let d = distance_m(&wm("POINT(0 0)"), &g("POINT(1 0)"), DistanceModel::Geodesic);
    assert!((d.unwrap() - 111_319.490_793_273_57).abs() < 1e-6);
    let deg = Unit {
        kind: UnitKind::Angle,
        factor: 1f64.to_radians(),
    };
    assert!(
        distance(
            &wm("POINT(0 0)"),
            &wm("POINT(3 4)"),
            &deg,
            DistanceModel::Geodesic
        )
        .is_err()
    );
    let d = distance_m(
        &wm("LINESTRING(0 0, 10 0)"),
        &wm("POINT(5 2)"),
        DistanceModel::Geodesic,
    );
    assert_eq!(d.unwrap(), 2.0);
}

#[test]
fn units_and_angles() {
    let unit = |kind, factor| Unit { kind, factor };
    let (a, b) = (g("POINT(0 0)"), g("POINT(1 0)"));
    let km = distance(
        &a,
        &b,
        &unit(UnitKind::Length, 1000.0),
        DistanceModel::Geodesic,
    );
    assert!((km.unwrap() - EQUATOR_DEGREE / 1000.0).abs() < 1e-9);
    let deg = unit(UnitKind::Angle, std::f64::consts::PI / 180.0);
    for m in [DistanceModel::Geodesic, DistanceModel::Haversine] {
        let d = distance(&a, &b, &deg, m).unwrap();
        assert!((d - 1.0).abs() < 1e-9, "{d}");
    }
    assert!(distance(&a, &b, &unit(UnitKind::Area, 1.0), DistanceModel::Geodesic).is_err());
}

#[test]
fn errors() {
    let mars = g("<http://example.org/crs/mars> POINT(1 1)");
    assert!(distance_m(&mars, &mars, DistanceModel::Geodesic).is_err());
    assert!(distance_m(&mars, &g("POINT(1 1)"), DistanceModel::Geodesic).is_err());
    assert!(distance_m(&g("POINT(1 1)"), &mars, DistanceModel::Geodesic).is_err());
    assert!(distance_m(&g("POINT EMPTY"), &g("POINT(1 1)"), DistanceModel::Geodesic).is_err());
    assert!(
        distance_m(
            &g("POINT(1 1)"),
            &g("POLYGON EMPTY"),
            DistanceModel::Geodesic
        )
        .is_err()
    );
}

const GA: &str = "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))";

#[test]
fn geometries() {
    for m in [DistanceModel::Geodesic, DistanceModel::Haversine] {
        assert_eq!(metres(GA, "POINT(2 2)", m), 0.0);
        assert_eq!(metres(GA, "POINT(10 5)", m), 0.0);
        assert_eq!(metres(GA, "LINESTRING(-5 5, 5 5)", m), 0.0);
        assert_eq!(metres(GA, "POLYGON((5 5, 15 5, 15 15, 5 5))", m), 0.0);
    }
    // from (12 5) to the edge at longitude 10: about the geodesic to (10 5), a
    // little shorter (the perpendicular foot is not on the parallel)
    let want = geodesic(Coord { x: 10.0, y: 5.0 }, Coord { x: 12.0, y: 5.0 });
    let d = metres(GA, "POINT(12 5)", DistanceModel::Geodesic);
    assert!(d <= want && d >= want * 0.9999, "{d} {want}");
    assert!((d - 221_800.0).abs() / 221_800.0 < 0.001, "{d}");
    // closest points of the spec's examples: B (5 5) ≈ 471 km and C (10 2) ≈ 890 km
    // from POINT(2 2), measured to the nearest corner/edge
    let b = metres(
        "POINT(2 2)",
        "POLYGON((5 5, 15 5, 15 15, 5 15, 5 5))",
        DistanceModel::Geodesic,
    );
    let to_corner = geodesic(Coord { x: 2.0, y: 2.0 }, Coord { x: 5.0, y: 5.0 });
    assert!(
        b <= to_corner + 1e-6 && b > to_corner * 0.999,
        "{b} {to_corner}"
    );
    assert!((b - 471_000.0).abs() < 1_000.0, "{b}");
    let c = metres(
        "POINT(2 2)",
        "POLYGON((10 0, 20 0, 20 10, 10 10, 10 0))",
        DistanceModel::Geodesic,
    );
    assert!((c - 890_000.0).abs() < 1_500.0, "{c}");
    // across the antimeridian
    let d = metres(
        "LINESTRING(179 0, 179 10)",
        "POINT(-179 5)",
        DistanceModel::Geodesic,
    );
    let want = geodesic(Coord { x: 179.0, y: 5.0 }, Coord { x: -179.0, y: 5.0 });
    assert!(d <= want && d >= want * 0.9999, "{d} {want}");
    let h = metres(
        "LINESTRING(179 0, 179 10)",
        "POINT(-179 5)",
        DistanceModel::Haversine,
    );
    assert!((h - haversine(Coord { x: 179.0, y: 5.0 }, Coord { x: -179.0, y: 5.0 })).abs() < 1e-6);
}

#[test]
fn large_shapes_use_the_tree() {
    // 2,000-vertex polylines, so both sides search an R-tree
    let line = |x0: f64, y: f64| {
        let pts: Vec<String> = (0..2000)
            .map(|i| format!("{} {}", x0 + f64::from(i) * 0.001, y))
            .collect();
        format!("LINESTRING({})", pts.join(", "))
    };
    let (a, b) = (line(0.0, 0.0), line(0.5, 0.5));
    let d = metres(&a, &b, DistanceModel::Geodesic);
    let want = geodesic(Coord { x: 0.5, y: 0.0 }, Coord { x: 0.5, y: 0.5 });
    assert!(d >= want - 1e-6 && d <= want * 1.0001, "{d} {want}");
}

/// A brute-force reference: both geometries densified along their edges (straight
/// in longitude/latitude), each sample against the other's edges by a fine 1-D
/// search.
fn brute(a: &[Coord<f64>], b: &[Coord<f64>]) -> f64 {
    let dense = |l: &[Coord<f64>]| -> Vec<Coord<f64>> {
        let mut out = vec![l[0]];
        for w in l.windows(2) {
            for k in 1..=40 {
                let t = f64::from(k) / 40.0;
                out.push(Coord {
                    x: w[0].x + (w[1].x - w[0].x) * t,
                    y: w[0].y + (w[1].y - w[0].y) * t,
                });
            }
        }
        out
    };
    let edge_min = |p: Coord<f64>, s0: Coord<f64>, s1: Coord<f64>| {
        let at = |t: f64| {
            geodesic(
                p,
                Coord {
                    x: s0.x + (s1.x - s0.x) * t,
                    y: s0.y + (s1.y - s0.y) * t,
                },
            )
        };
        let (mut best_t, mut best) = (0.0, f64::INFINITY);
        for k in 0..=40 {
            let t = f64::from(k) / 40.0;
            let d = at(t);
            if d < best {
                (best_t, best) = (t, d);
            }
        }
        let (mut lo, mut hi) = ((best_t - 0.025_f64).max(0.0), (best_t + 0.025_f64).min(1.0));
        for _ in 0..60 {
            let (m1, m2) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
            if at(m1) <= at(m2) { hi = m2 } else { lo = m1 }
        }
        best.min(at((lo + hi) / 2.0))
    };
    let one_way = |x: &[Coord<f64>], y: &[Coord<f64>]| {
        dense(x)
            .into_iter()
            .map(|p| {
                y.windows(2)
                    .map(|w| edge_min(p, w[0], w[1]))
                    .fold(f64::INFINITY, f64::min)
            })
            .fold(f64::INFINITY, f64::min)
    };
    one_way(a, b).min(one_way(b, a))
}

fn linestring(cs: &[Coord<f64>]) -> String {
    let pts: Vec<String> = cs.iter().map(|c| format!("{} {}", c.x, c.y)).collect();
    format!("LINESTRING({})", pts.join(", "))
}

/// Random disjoint polylines with gaps up to about 1,000 km: the geodesic result is
/// never below the reference by more than its own sampling error, and at most
/// 0.1 % above it.
fn gap_search(pairs: usize) {
    let mut rng = StdRng::seed_from_u64(7);
    let mut checked = 0;
    while checked < pairs {
        let lat0: f64 = rng.random_range(-70.0..70.0);
        let lon0: f64 = rng.random_range(-180.0..180.0);
        let walk = |rng: &mut StdRng, x: f64, y: f64| -> Vec<Coord<f64>> {
            let mut c = Coord { x, y };
            let mut out = vec![c];
            for _ in 0..rng.random_range(1..4) {
                c = Coord {
                    x: c.x + rng.random_range(-2.0..2.0),
                    y: (c.y + rng.random_range(-2.0..2.0)).clamp(-85.0, 85.0),
                };
                out.push(c);
            }
            out
        };
        let a = walk(&mut rng, lon0, lat0);
        let (dx, dy): (f64, f64) = (rng.random_range(-8.0..8.0), rng.random_range(-8.0..8.0));
        let b = walk(&mut rng, lon0 + dx, lat0 + dy);
        let (ga, gb) = (g(&linestring(&a)), g(&linestring(&b)));
        let d = distance_m(&ga, &gb, DistanceModel::Geodesic).unwrap();
        if d == 0.0 || d > 1_000_000.0 {
            continue;
        }
        let r = brute(&a, &b);
        assert!(
            d >= r * (1.0 - 1e-9),
            "{d} below the reference {r}: {a:?} {b:?}"
        );
        assert!(d <= r * 1.001, "{d} more than 0.1 % above {r}: {a:?} {b:?}");
        checked += 1;
    }
}

#[test]
fn gap_search_against_brute_force() {
    gap_search(100);
}

#[test]
#[ignore = "slow: 1,000 pairs"]
fn gap_search_against_brute_force_full() {
    gap_search(1000);
}

#[test]
fn lower_bound() {
    // inside, beside, beyond the antimeridian, near a pole
    assert_eq!(lower_bound_m([5.0, 5.0], [0.0, 0.0, 10.0, 10.0]), 0.0);
    let d = lower_bound_m([5.0, 12.0], [0.0, 0.0, 10.0, 10.0]);
    assert!((d - 2f64.to_radians() * LOWER_BOUND_RADIUS).abs() < 1e-6);
    let mut rng = StdRng::seed_from_u64(11);
    for _ in 0..2000 {
        let x0: f64 = rng.random_range(-180.0..170.0);
        let y0: f64 = rng.random_range(-89.0..80.0);
        let bbox = [
            x0,
            y0,
            x0 + rng.random_range(0.0..10.0),
            (y0 + rng.random_range(0.0..10.0)).min(90.0),
        ];
        let p = [
            rng.random_range(-180.0..180.0),
            rng.random_range(-90.0..90.0),
        ];
        let lb = lower_bound_m(p, bbox);
        // never above the geodesic or haversine distance to any point of the box
        for _ in 0..20 {
            let q = Coord {
                x: rng.random_range(bbox[0]..=bbox[2]),
                y: rng.random_range(bbox[1]..=bbox[3]),
            };
            let pc = Coord { x: p[0], y: p[1] };
            assert!(lb <= geodesic(pc, q) + 1e-6, "{p:?} {bbox:?} {q:?}");
            assert!(lb <= haversine(pc, q) + 1e-6);
        }
    }
    let d = lower_bound_m([179.5, 0.0], [-180.0, -1.0, -179.5, 1.0]);
    assert!(
        (d - 0.5f64.to_radians() * LOWER_BOUND_RADIUS).abs() < 1e-6,
        "{d}"
    );
    // Round-2 #2: at either pole all longitudes coincide, so lower_bound_m must be
    // exact 0.0 (no floating-point cos(±π/2) > 0 positive residual).
    assert_eq!(lower_bound_m([0.0, 90.0], [180.0, 90.0, 180.0, 90.0]), 0.0);
    assert_eq!(
        lower_bound_m([0.0, -90.0], [180.0, -90.0, 180.0, -90.0]),
        0.0
    );
    let near_pole = lower_bound_m([0.0, 89.0], [180.0, 90.0, 180.0, 90.0]);
    assert!(
        (near_pole - 1.0f64.to_radians() * LOWER_BOUND_RADIUS).abs() < 1e-6,
        "{near_pole}"
    );
}

#[test]
fn windows() {
    let covered = |ws: &[[f64; 4]], q: Coord<f64>| {
        ws.iter().any(|w| {
            q.y >= w[1]
                && q.y <= w[3]
                && [q.x, q.x - 360.0, q.x + 360.0]
                    .iter()
                    .any(|&x| x >= w[0] && x <= w[2])
        })
    };
    assert_eq!(radius_windows([0.0, 85.0, 1.0, 86.0], 1_000_000.0).len(), 1);
    assert_eq!(
        radius_windows([0.0, 85.0, 1.0, 86.0], 1_000_000.0)[0][0],
        -180.0
    );
    let w = radius_windows([179.0, 0.0, 179.5, 1.0], 200_000.0);
    assert_eq!(w.len(), 2, "{w:?}");
    assert!(w.iter().all(|b| b[0] >= -180.0 && b[2] <= 180.0));
    // every point within the radius (geodesic and haversine) is in a window
    let mut rng = StdRng::seed_from_u64(5);
    for _ in 0..500 {
        let c = Coord {
            x: rng.random_range(-180.0..180.0),
            y: rng.random_range(-80.0..80.0),
        };
        let r: f64 = rng.random_range(1.0..2_000_000.0);
        let ws = radius_windows([c.x, c.y, c.x, c.y], r);
        for _ in 0..40 {
            let az: f64 = rng.random_range(0.0..360.0);
            let s = r * rng.random_range(0.0..1.0_f64).sqrt();
            let (lat, lon): (f64, f64) =
                geographiclib_rs::DirectGeodesic::direct(wgs84(), c.y, c.x, az, s);
            assert!(
                covered(&ws, Coord { x: lon, y: lat }),
                "{c:?} r={r} {lon} {lat} {ws:?}"
            );
        }
    }
}

#[test]
fn shortlist_matches_stable_sort_on_ties_and_zero_length_segments() {
    for n in [1, 13, 4096] {
        let line = |y| {
            let mut shape = Shape {
                pts: vec![],
                segs: vec![],
            };
            shape.path((0..n).map(|i| Coord {
                x: f64::from(i / 2) * 0.001,
                y,
            }));
            shape
        };
        let (a, b) = (line(0.0), line(1.0));
        let mut all = Vec::new();
        nearest_to(&a.pts, &b, &b.pts, true, |c| all.push(c));
        nearest_to(&b.pts, &a, &a.pts, false, |c| all.push(c));
        all.sort_by(|x, y| x.d2.total_cmp(&y.d2));
        for keep in [1, 3] {
            let got = nearest_pairs(&a, &a.pts, &b, &b.pts, keep);
            assert_eq!(got.len(), keep.min(all.len()));
            assert_eq!(got.capacity(), keep);
            eprintln!(
                "candidates={} full_bytes={} shortlist_bytes={}",
                all.len(),
                all.len() * size_of::<Cand>(),
                got.capacity() * size_of::<Cand>()
            );
            for (x, y) in got.iter().zip(&all) {
                assert_eq!(
                    (x.a_vertex, x.v, x.seg, x.t.to_bits()),
                    (y.a_vertex, y.v, y.seg, y.t.to_bits())
                );
                let expected = y.refine(&a, &b).metres;
                let actual = x.refine(&a, &b).metres;
                assert_eq!(actual.to_bits(), expected.to_bits());
                for threshold in [expected.next_down(), expected, expected.next_up()] {
                    assert_eq!(
                        (actual < threshold, actual <= threshold),
                        (expected < threshold, expected <= threshold)
                    );
                }
            }
        }
    }
}
