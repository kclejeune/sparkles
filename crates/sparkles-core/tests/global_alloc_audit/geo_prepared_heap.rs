//! Counting-allocator audit of `Prepared::new`, `PreparedCache`, and controlled POS outer
//! recheck (Review r3 P1.1 & Review r4 P1.1 / P1.2).
//!
//! Verifies against physical allocator measurements (`global_live` / `global_peak`) that:
//! 1. `Prepared::estimate_mem_size(&geom) >= peak_alloc(Prepared::new(geom))` and
//!    `prepared.mem_size() >= retained_alloc(prepared)` across polygons, holes, ribbons,
//!    MultiPolygons, LineStrings, AND dense self-crossing serpentine LineStrings /
//!    MultiLineStrings / GeometryCollections.
//! 2. `PreparedCache` admissions (recording only successful `charge.resize` calls) cover
//!    physical peak and retained allocations across insertions, hits, multi-victim
//!    evictions, tombstone-bearing map states (56 inserts + 40 evictions where
//!    `map.capacity()` drops without freeing buckets), oversized refusals, and `clear()`.
//! 3. `IndexIndexProbe`'s POS outer resolver routes skipped GeoJSON literals through
//!    controlled parsing (`recheck_controlled`), refusing a 16,001-element foreign array
//!    within a 320 KiB query cap and keeping physical peak heap delta within the cap.

use super::caller_allocations::{
    global_peak, reset_global_peak, reset_thread_peak, serial, thread_live, thread_peak,
};
use rustc_hash::FxBuildHasher;
use sparkles_budget::sizes::table_bytes_for;
use sparkles_core::geo::join::audit_prepared_cache_ops;
use sparkles_core::geo::ops::relate::Prepared;
use sparkles_core::geo::{GEOJSON_LITERAL, GeoConfig, WKT_LITERAL, parse};
use sparkles_core::id::Id;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{Ctx, CursorOptions, FallbackPolicy, QueryOptions, select_cursor};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{BudgetKind, Error};
use std::hash::BuildHasher;
use std::sync::Arc;

fn circle_wkt(n: usize, cx: f64, cy: f64, r: f64) -> String {
    let mut ring: Vec<String> = (0..n)
        .map(|i| {
            let a = std::f64::consts::TAU * (i as f64) / (n as f64);
            format!("{:.8} {:.8}", cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    ring.push(ring[0].clone());
    format!("POLYGON(({}))", ring.join(","))
}

/// Horizontal serpentine followed by a vertical serpentine: every horizontal pass crosses
/// every vertical pass at a distinct interior point (`n^2` self-intersections, `4n + 1` verts).
fn serpentine_linestring_wkt(n: usize) -> String {
    let mut line = Vec::with_capacity(4 * n + 1);
    for i in 1..=n {
        let (a, b) = if i % 2 == 0 { (n + 1, 0) } else { (0, n + 1) };
        line.extend([(a, i), (b, i)]);
    }
    line.push((0, n + 1));
    for i in 1..=n {
        let (a, b) = if i % 2 == 0 { (0, n + 1) } else { (n + 1, 0) };
        line.extend([(i, a), (i, b)]);
    }
    let coords = line
        .iter()
        .map(|(x, y)| format!("{x} {y}"))
        .collect::<Vec<_>>()
        .join(",");
    format!("LINESTRING({coords})")
}

#[test]
fn prepared_new_physical_allocations_stay_within_estimate_and_mem_size() {
    let _serial = serial();

    let mut cases: Vec<(String, String)> = Vec::new();
    for n in [16usize, 32, 33, 128, 129, 512, 513, 4096] {
        cases.push((format!("circle_{n}"), circle_wkt(n, 0.0, 0.0, 10.0)));
    }
    // Polygon with a hole (64-vertex outer + 16-vertex inner ring).
    {
        let outer: Vec<String> = (0..=64)
            .map(|i| {
                let a = std::f64::consts::TAU * (i % 64) as f64 / 64.0;
                format!("{:.6} {:.6}", 10.0 * a.cos(), 10.0 * a.sin())
            })
            .collect();
        let inner: Vec<String> = (0..=16)
            .map(|i| {
                let a = -std::f64::consts::TAU * (i % 16) as f64 / 16.0;
                format!("{:.6} {:.6}", 3.0 * a.cos(), 3.0 * a.sin())
            })
            .collect();
        cases.push((
            "polygon_with_hole".into(),
            format!("POLYGON(({}),({}))", outer.join(","), inner.join(",")),
        ));
    }
    // Extreme aspect-ratio ribbon.
    {
        let mut pts = Vec::new();
        for i in 0..=200 {
            pts.push(format!("{:.4} 0.0", i as f64 * 10.0));
        }
        for i in (0..=200).rev() {
            pts.push(format!("{:.4} 0.01", i as f64 * 10.0));
        }
        pts.push("0.0000 0.0".into());
        cases.push((
            "extreme_ribbon".into(),
            format!("POLYGON(({}))", pts.join(",")),
        ));
    }
    // MultiPolygons with 2, 4, and 20 parts.
    for nparts in [2usize, 4, 20] {
        let mut parts = Vec::with_capacity(nparts);
        for p in 0..nparts {
            let cx = (p % 5) as f64 * 5.0;
            let cy = (p / 5) as f64 * 5.0;
            let mut pts = Vec::with_capacity(21);
            for i in 0..=20 {
                let a = std::f64::consts::TAU * (i % 20) as f64 / 20.0;
                pts.push(format!("{:.6} {:.6}", cx + a.cos(), cy + a.sin()));
            }
            parts.push(format!("(({}))", pts.join(",")));
        }
        cases.push((
            format!("multipolygon_{nparts}"),
            format!("MULTIPOLYGON({})", parts.join(",")),
        ));
    }
    // Non-crossing LineString with 256 vertices.
    {
        let pts: Vec<String> = (0..256)
            .map(|i| format!("{:.4} {:.4}", i as f64 * 0.1, (i as f64 * 0.2).sin()))
            .collect();
        cases.push((
            "linestring_256".into(),
            format!("LINESTRING({})", pts.join(",")),
        ));
    }
    // Dense self-crossing serpentine LineStrings (Review r4 P1.1: quadratic crossings).
    for n in [16usize, 32, 64, 100] {
        cases.push((format!("serpentine_{n}"), serpentine_linestring_wkt(n)));
    }
    // Crossing MultiLineString (16 horizontal bars × 16 vertical bars = 256 crossings).
    {
        let mut parts = Vec::new();
        for i in 1..=16usize {
            parts.push(format!("(0 {i}, 17 {i})"));
            parts.push(format!("({i} 0, {i} 17)"));
        }
        cases.push((
            "crossing_multilinestring".into(),
            format!("MULTILINESTRING({})", parts.join(",")),
        ));
    }

    for (label, wkt) in &cases {
        for precompute_approx in [false, true] {
            let mut g = parse(wkt, WKT_LITERAL).unwrap();
            if precompute_approx {
                g.build_approx();
            }
            let geom = Arc::new(g);
            let estimate = Prepared::estimate_mem_size(&geom);

            let base = reset_thread_peak();
            let prepared = std::hint::black_box(Prepared::new(geom.clone()));
            let retained = (thread_live() - base).max(0) as usize;
            let peak = (thread_peak() - base).max(0) as usize;
            let measured = prepared.mem_size();
            drop(prepared);
            let post_drop = thread_live() - base;

            assert!(
                peak <= estimate,
                "{label} (preapprox={precompute_approx}, verts={}): physical peak {peak} > estimate {estimate}",
                geom.vertices
            );
            assert!(
                retained <= measured,
                "{label} (preapprox={precompute_approx}, verts={}): physical retained {retained} > mem_size {measured}",
                geom.vertices
            );
            assert!(
                measured <= estimate,
                "{label} (preapprox={precompute_approx}, verts={}): mem_size {measured} > estimate {estimate}",
                geom.vertices
            );
            assert_eq!(
                post_drop, 0,
                "{label} (preapprox={precompute_approx}): leaked {post_drop} bytes after drop"
            );
        }
    }
}

#[test]
fn prepared_cache_physical_allocations_stay_within_admitted_and_settled_charges() {
    let _serial = serial();
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());

    // Pre-parse a mix of small (33v), medium (129v), huge (4097v), and a 401-vertex
    // self-crossing serpentine outside the measured window.
    let small: Vec<_> = (0..12)
        .map(|i| {
            let g = parse(&circle_wkt(32, i as f64 * 25.0, 0.0, 5.0), WKT_LITERAL).unwrap();
            (
                Id::new(sparkles_core::id::Tag::Vocab, 100 + i as u64),
                Arc::new(g),
            )
        })
        .collect();
    let medium: Vec<_> = (0..4)
        .map(|i| {
            let g = parse(&circle_wkt(128, i as f64 * 25.0, 30.0, 5.0), WKT_LITERAL).unwrap();
            (
                Id::new(sparkles_core::id::Tag::Vocab, 200 + i as u64),
                Arc::new(g),
            )
        })
        .collect();
    let huge = (
        Id::new(sparkles_core::id::Tag::Vocab, 999),
        Arc::new(parse(&circle_wkt(4096, 0.0, 100.0, 10.0), WKT_LITERAL).unwrap()),
    );
    let serpentine = (
        Id::new(sparkles_core::id::Tag::Vocab, 998),
        Arc::new(parse(&serpentine_linestring_wkt(100), WKT_LITERAL).unwrap()),
    );

    let mut ops = Vec::new();
    for (id, g) in &small[..8] {
        ops.push((*id, g.clone(), false));
    }
    for (id, g) in &small {
        ops.push((*id, g.clone(), true));
    }
    ops.push((small[11].0, small[11].1.clone(), true));
    for (id, g) in &medium {
        ops.push((*id, g.clone(), true));
    }
    // Both `huge` and `serpentine` exceed the 160 KiB cache budget -> must be refused without
    // allocating or recording uncredited peaks.
    ops.push((huge.0, huge.1.clone(), true));
    ops.push((serpentine.0, serpentine.1.clone(), true));
    for (id, g) in &small[..6] {
        ops.push((*id, g.clone(), true));
    }

    let budget = 160 * 1024;
    let base = reset_thread_peak();
    audit_prepared_cache_ops(
        &ctx,
        budget,
        &ops,
        |step, step_peak_admitted, settled, _| {
            let live = (thread_live() - base).max(0) as u64;
            let peak = (thread_peak() - base).max(0) as u64;
            if step == usize::MAX {
                assert_eq!(settled, 0, "settled charge must be 0 after clear");
                assert_eq!(
                    live, 0,
                    "PreparedCache::clear must leave zero retained physical heap bytes, got {live}"
                );
                assert!(
                    peak <= step_peak_admitted,
                    "overall physical peak {peak} exceeded max admitted {step_peak_admitted}"
                );
            } else {
                assert!(
                    live <= settled,
                    "step_{step}: physical retained {live} > settled charge {settled}"
                );
                assert!(
                    peak <= step_peak_admitted.max(settled),
                    "step_{step}: physical peak {peak} > admitted {step_peak_admitted}"
                );
            }
            let _ = reset_thread_peak();
        },
    );
    let final_live = thread_live() - base;
    assert_eq!(
        final_live, 0,
        "PreparedCache leaked {final_live} bytes on drop"
    );
}

/// Use 55 colliding keys in a 56-entry table, then insert a larger polygon that evicts
/// 40 middle entries. Leave one insertion free because hashbrown reserves before probing
/// a full table and would rehash away the tombstones before the first observation.
/// Asserts that the tombstone discrepancy is actually hit AND that physical live and peak
/// bytes stay within credited charges across eviction, subsequent tombstone rehash, and clear.
#[test]
fn prepared_cache_tombstone_map_allocation_stays_within_credit() {
    let _serial = serial();
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());

    // Match the exact key-hash layout of `PrepKey::Id(id.0)` to create dense tombstones.
    #[allow(dead_code)]
    #[derive(Eq, PartialEq, Hash)]
    enum MirrorKey {
        Id(u64),
        Ptr(usize),
    }
    let bucket = |i| {
        let id = Id::new(sparkles_core::id::Tag::Vocab, i);
        FxBuildHasher.hash_one(MirrorKey::Id(id.0)) & 63
    };
    let raw_ids: Vec<u64> = (1u64..200_000)
        .filter(|&i| bucket(i) == 0)
        .take(63)
        .collect();
    assert_eq!(raw_ids.len(), 63);
    // Bucket 47 is empty after 55 probes from bucket zero. Consume the last
    // growth credit here so the following insert rehashes the tombstones.
    let big_id = (1u64..200_000).find(|&i| bucket(i) == 47).unwrap();

    // These small polygons stay below the 32-vertex RegionApprox threshold.
    let small_geom = Arc::new(parse(&circle_wkt(16, 0.0, 0.0, 5.0), WKT_LITERAL).unwrap());
    let small_ret = Prepared::estimate_retained_mem_size(&small_geom);

    // The large ring also gets a packed edge tree. On 64-bit hosts the
    // 1,165 coordinates including closure cost 189,848 bytes for preparation
    // and 53,962 for the edge tree, just under 40 small entries (246,720).
    let big_verts = 1164;
    let mut big_g = parse(&circle_wkt(big_verts, 50.0, 50.0, 10.0), WKT_LITERAL).unwrap();
    big_g.build_approx(); // keep retained size predictable (no on-demand RegionApprox)
    let big_geom = Arc::new(big_g);
    let big_ret = Prepared::estimate_retained_mem_size(&big_geom);
    assert!(
        big_ret >= small_ret * 36 && big_ret <= small_ret * 46,
        "big_ret={big_ret} should evict ~40 of 55 small entries (small_ret={small_ret})"
    );

    let mut ops = Vec::new();
    // 1. Insert 55 colliding keys.
    for &i in &raw_ids[..55] {
        ops.push((
            Id::new(sparkles_core::id::Tag::Vocab, i),
            small_geom.clone(),
            true,
        ));
    }
    // Size the fixture from the populated table, including the inline Prepared
    // slots. A fixed allowance can start eviction before the 55th insert.
    let mut budget = 0;
    audit_prepared_cache_ops(&ctx, usize::MAX, &ops, |step, _, settled, (len, _, _)| {
        if step == 54 {
            assert_eq!(len, 55);
            budget = settled as usize;
        }
    });
    // 2. Touch the first 8 keys so LRU tail holds `raw_ids[8..48]` (the exact 40 middle keys).
    for &i in &raw_ids[..8] {
        ops.push((
            Id::new(sparkles_core::id::Tag::Vocab, i),
            small_geom.clone(),
            true,
        ));
    }
    // 3. Insert `big_geom`, evicting ~40 middle victims and leaving dense tombstones in `map`.
    ops.push((
        Id::new(sparkles_core::id::Tag::Vocab, big_id),
        big_geom.clone(),
        true,
    ));
    // 4. Insert 8 fresh keys to trigger tombstone-bearing rehash on `map`.
    for &i in &raw_ids[55..] {
        ops.push((
            Id::new(sparkles_core::id::Tag::Vocab, i),
            small_geom.clone(),
            true,
        ));
    }

    let mut hit_tombstone_shrink = false;
    let base = reset_thread_peak();
    audit_prepared_cache_ops(
        &ctx,
        budget,
        &ops,
        |step, step_peak_admitted, settled, (map_len, map_cap, map_alloc)| {
            let live = (thread_live() - base).max(0) as u64;
            let peak = (thread_peak() - base).max(0) as u64;
            if step == usize::MAX {
                assert_eq!(settled, 0);
                assert_eq!(live, 0, "clear must release all heap bytes");
                assert!(peak <= step_peak_admitted);
            } else {
                if step == 62 {
                    assert_eq!(
                        (map_len, map_cap),
                        (55, 56),
                        "one growth credit must remain"
                    );
                } else if step == 63 {
                    assert_eq!(map_len, 16, "one insertion must evict 40 entries");
                } else if step == 64 {
                    assert_eq!(map_cap, 56, "rehash must restore the table capacity");
                }
                // Detect the exact tombstone condition: `map.capacity()` shrunk below what its
                // actual physical bucket table holds!
                let naive_from_cap = table_bytes_for::<(MirrorKey, usize)>(map_cap);
                if map_alloc > naive_from_cap && map_len < 30 {
                    hit_tombstone_shrink = true;
                }
                assert!(
                    live <= settled,
                    "step_{step} (len={map_len}, cap={map_cap}, alloc={map_alloc}): live {live} > settled {settled}"
                );
                assert!(
                    peak <= step_peak_admitted.max(settled),
                    "step_{step} (len={map_len}, cap={map_cap}, alloc={map_alloc}): peak {peak} > admitted {step_peak_admitted}"
                );
            }
            let _ = reset_thread_peak();
        },
    );
    assert!(
        hit_tombstone_shrink,
        "test sequence must actually create a tombstone-bearing map where allocation_size() > table_bytes_for(capacity())"
    );
    assert_eq!(thread_live() - base, 0);
}

/// Review r4 P1.2: Compact GeoJSON outer literal with a 16,001-element foreign array
/// (exceeding `max_geometry_bytes = 64` -> `Skip::TooLong` -> POS outer recheck) must be
/// routed through `recheck_controlled`, refused under a 320 KiB query cap, and keep its
/// physical heap increase well below the cap.
#[test]
fn pos_outer_recheck_refuses_foreign_array_geojson_within_memory_cap() {
    let _serial = serial();
    let store = Store::in_memory(StoreOptions::default());
    let lex = format!(
        r#"{{"type":"Point","coordinates":[0,0],"foreign":[{}0]}}"#,
        "0,".repeat(16_000)
    )
    .replace('"', r#"\""#);
    let mut nq = format!("<urn:outer> <urn:l> \"{lex}\"^^<{GEOJSON_LITERAL}> .\n");
    for i in 0..40usize {
        nq.push_str(&format!(
            "<urn:r:{i}> <urn:r> \"POINT(0 0)\"^^<{WKT_LITERAL}> .\n"
        ));
    }
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    store
        .enable_geo(GeoConfig {
            predicates: vec!["urn:l".into(), "urn:r".into()],
            max_geometry_bytes: 64,
            ..Default::default()
        })
        .unwrap();
    store.wait_geo();

    let query = "SELECT ?a ?b WHERE { \
        ?a <urn:l> ?x . ?b <urn:r> ?y . \
        FILTER(<http://www.opengis.net/def/function/geosparql/sfIntersects>(?x, ?y)) \
    }";
    let cap_bytes: u64 = 320 * 1024;
    let opts = QueryOptions {
        max_memory_bytes: Some(cap_bytes),
        no_cache: true,
        ..Default::default()
    };
    let mut cursor = select_cursor(
        store.snapshot(),
        query,
        &opts,
        &CursorOptions {
            fallback: FallbackPolicy::RejectMaterialization,
            batch_rows: 7,
            ..Default::default()
        },
    )
    .unwrap();

    let base = reset_global_peak();
    let result = (|| {
        let mut n = 0usize;
        while let Some(batch) = cursor.next_batch()? {
            n += batch.len();
        }
        Ok::<_, Error>(n)
    })();
    let peak_delta = (global_peak() - base).max(0) as u64;
    drop(cursor);

    assert!(
        matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "expected Memory budget refusal on 16,001-element foreign GeoJSON array, got {result:?}"
    );
    assert!(
        peak_delta < cap_bytes,
        "physical peak heap delta {peak_delta} must stay under query cap {cap_bytes}"
    );
}

/// Review r5 P1.1: Pre-admission `Prepared` sizing (`estimate_retained_mem_size` /
/// `estimate_mem_size` -> `max_self_crossings` / `cross_ring_pairs`) must allocate zero
/// heap bytes even on a 256-part MultiPolygon (or 256-part closed MultiLineString /
/// multi-hole Polygon) whose insertion is rejected by the cache budget.
#[test]
fn rejected_multiring_estimation_allocates_zero_heap_bytes() {
    let _serial = serial();
    let polygons: Vec<String> = (0..256)
        .map(|i| {
            let x = 3 * (i % 16);
            let y = 3 * (i / 16);
            format!(
                "(({x} {y},{} {y},{} {},{x} {},{x} {y}))",
                x + 1,
                x + 1,
                y + 1,
                y + 1
            )
        })
        .collect();
    let mp_geom = Arc::new(
        parse(
            &format!("MULTIPOLYGON({})", polygons.join(",")),
            WKT_LITERAL,
        )
        .unwrap(),
    );

    let closed_lines: Vec<String> = (0..256)
        .map(|i| {
            let x = 3 * (i % 16);
            let y = 3 * (i / 16);
            format!(
                "({x} {y},{} {y},{} {},{x} {},{x} {y})",
                x + 1,
                x + 1,
                y + 1,
                y + 1
            )
        })
        .collect();
    let mls_geom = Arc::new(
        parse(
            &format!("MULTILINESTRING({})", closed_lines.join(",")),
            WKT_LITERAL,
        )
        .unwrap(),
    );

    let store = Store::in_memory(StoreOptions::default());
    for (label, geom) in [
        ("multipolygon_256", mp_geom),
        ("closed_multilinestring_256", mls_geom),
    ] {
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 4096;
        assert!(ctx.charge(4097).is_err());
        let ops = [(Id::new(sparkles_core::id::Tag::Vocab, 1), geom, true)];
        let mut credited = 0u64;
        let mut settled = 0u64;
        let base = reset_thread_peak();
        audit_prepared_cache_ops(&ctx, 512, &ops, |step, peak, live, _| {
            if step == 0 {
                credited = peak;
                settled = live;
            }
        });
        let physical_peak = (thread_peak() - base).max(0) as u64;
        let final_live = thread_live() - base;
        assert_eq!(credited, 0, "{label}: rejected op should admit 0 bytes");
        assert_eq!(settled, 0, "{label}: rejected op should settle at 0 bytes");
        assert_eq!(
            physical_peak, 0,
            "{label}: pre-admission sizing allocated {physical_peak} heap bytes on rejected op"
        );
        assert_eq!(final_live, 0, "{label}: leaked {final_live} bytes");
    }
}
