//! Counting-allocator audit of `Prepared::new` and `PreparedCache` (Review r3 P1.1).
//!
//! Verifies against physical allocator measurements (`global_live` / `global_peak`) that:
//! 1. `Prepared::estimate_mem_size(&geom) >= peak_alloc(Prepared::new(geom))` and
//!    `prepared.mem_size() >= retained_alloc(prepared)` across small, medium, and large
//!    polygons (including the 4,097-vertex circle, holes, extreme ribbons, MultiPolygons,
//!    and LineStrings), both with and without precomputed `RegionApprox`.
//! 2. `PreparedCache` admissions cover physical peak and retained allocations across
//!    insertions, cache hits, multi-victim evictions, tombstone rehashes, oversized
//!    refusals, and `clear()`, leaving zero live bytes after `clear()`.

use super::caller_allocations::{global_live, global_peak, reset_global_peak, serial};
use sparkles_core::geo::join::audit_prepared_cache_ops;
use sparkles_core::geo::ops::relate::Prepared;
use sparkles_core::geo::{WKT_LITERAL, parse};
use sparkles_core::id::Id;
use sparkles_core::sparql::Ctx;
use sparkles_core::store::{Store, StoreOptions};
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
    // LineString with 256 vertices.
    {
        let pts: Vec<String> = (0..256)
            .map(|i| format!("{:.4} {:.4}", i as f64 * 0.1, (i as f64 * 0.2).sin()))
            .collect();
        cases.push((
            "linestring_256".into(),
            format!("LINESTRING({})", pts.join(",")),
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

            let base = reset_global_peak();
            let prepared = std::hint::black_box(Prepared::new(geom.clone()));
            let retained = (global_live() - base).max(0) as usize;
            let peak = (global_peak() - base).max(0) as usize;
            let measured = prepared.mem_size();
            drop(prepared);
            let post_drop = global_live() - base;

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

    // Pre-parse a mix of small (33v), medium (129v), and larger (513v) polygons outside
    // the measured window so only PreparedCache + Prepared allocations are measured.
    let small: Vec<_> = (0..12)
        .map(|i| {
            let g = parse(&circle_wkt(32, i as f64 * 25.0, 0.0, 5.0), WKT_LITERAL).unwrap();
            (Id::vocab(100 + i as u64), Arc::new(g))
        })
        .collect();
    let medium: Vec<_> = (0..4)
        .map(|i| {
            let g = parse(&circle_wkt(128, i as f64 * 25.0, 30.0, 5.0), WKT_LITERAL).unwrap();
            (Id::vocab(200 + i as u64), Arc::new(g))
        })
        .collect();
    let huge = (
        Id::vocab(999),
        Arc::new(parse(&circle_wkt(4096, 0.0, 100.0, 10.0), WKT_LITERAL).unwrap()),
    );

    // Build an operation sequence exercising:
    // - initial `seen` table growth (unforced `should_prepare` on 33v polygons)
    // - forced insertions growing `slots` and `map` across multiple capacity doublings
    // - cache hits
    // - multi-victim LRU evictions growing `free` and leaving tombstones in `map`
    // - re-insertions reusing `free` slots (triggering tombstone rehashes in `map`)
    // - oversized entry refusal (`huge`)
    let mut ops = Vec::new();
    // Unforced sightings (`seen` table growth)
    for (id, g) in &small[..8] {
        ops.push((*id, g.clone(), false));
    }
    // Forced insertions of small polygons (growing `slots` + `map`, then evicting into `free`)
    for (id, g) in &small {
        ops.push((*id, g.clone(), true));
    }
    // Cache hit + medium polygons forcing multi-victim evictions
    ops.push((small[11].0, small[11].1.clone(), true));
    for (id, g) in &medium {
        ops.push((*id, g.clone(), true));
    }
    // Oversized entry that exceeds budget -> refused
    ops.push((huge.0, huge.1.clone(), true));
    // More insertions reusing `free` slots
    for (id, g) in &small[..6] {
        ops.push((*id, g.clone(), true));
    }

    // Budget big enough for several small/medium entries (~160 KiB) but smaller than `huge`.
    let budget = 160 * 1024;
    let base = reset_global_peak();
    audit_prepared_cache_ops(&ctx, budget, &ops, |step, step_peak_admitted, settled| {
        let live = (global_live() - base).max(0) as u64;
        let peak = (global_peak() - base).max(0) as u64;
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
        let _ = reset_global_peak();
    });
    let final_live = global_live() - base;
    assert_eq!(
        final_live, 0,
        "PreparedCache leaked {final_live} bytes on drop"
    );
}
