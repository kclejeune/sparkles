//! A bounded read must refuse large transactions before their buffer allocation.
use super::caller_allocations::{measure_caller_moving_realloc, serial};
use sparkles_core::{
    Error,
    history::{At, HistoryOptions},
    sparql::{QueryOptions, update::update},
    store::{Store, StoreOptions},
};

fn measure<T>(operation: impl FnOnce() -> T) -> (T, usize, usize) {
    let (result, w) = measure_caller_moving_realloc(operation);
    (result, w.caller_largest, w.caller_allocated)
}

#[test]
fn measurement_excludes_explicit_background_allocation_from_caller_bound() {
    use std::sync::{Arc, Barrier};
    let _lock = serial();
    let barrier = Arc::new(Barrier::new(2));
    let other = barrier.clone();
    let worker = std::thread::spawn(move || {
        other.wait();
        let allocation = vec![1u8; 700_000];
        std::hint::black_box(&allocation);
        other.wait();
        other.wait();
        drop(allocation);
    });
    let (allocation, w) = measure_caller_moving_realloc(|| {
        barrier.wait();
        barrier.wait();
        let allocation = vec![2u8; 128];
        std::hint::black_box(&allocation);
        allocation
    });
    barrier.wait();
    worker.join().unwrap();
    assert!(
        w.global_largest >= 700_000,
        "outside allocation did not occur in the measured window"
    );
    assert!(w.caller_largest < 8192 && w.caller_allocated < 8192);
    assert_eq!(allocation.len(), 128);
}

#[test]
fn measurement_preexisting_frees_cannot_hide_new_caller_storage() {
    let _lock = serial();
    for cross_thread in [false, true] {
        let previous = if cross_thread {
            std::thread::spawn(|| vec![1u8; 1 << 20]).join().unwrap()
        } else {
            vec![1u8; 1 << 20]
        };
        std::hint::black_box(&previous);
        let (allocations, _, bound) = measure(|| {
            drop(previous);
            let allocations = (vec![2u8; 70_000], vec![3u8; 70_000]);
            std::hint::black_box(&allocations);
            allocations
        });
        assert!(bound >= 140_000, "a pre-window free hid new caller storage");
        assert_eq!(allocations.0.len() + allocations.1.len(), 140_000);
    }
}

#[test]
fn cold_replay_refuses_transaction_growth_before_allocating_the_transaction() {
    let _lock = serial();
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path(), StoreOptions::default()).unwrap();
    let data = (0..12_000)
        .map(|n| format!("<urn:s{n}> <urn:p> 1 ."))
        .collect::<String>();
    update(
        &store,
        &format!("INSERT DATA {{ {data} }}"),
        &QueryOptions::default(),
    )
    .unwrap();
    update(
        &store,
        "INSERT DATA { <urn:later> <urn:p> 2 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let cap = 64 << 10;
    let (result, largest, bound) =
        measure(|| store.snapshot_at_limited(&At::Commit(1), &HistoryOptions::default(), cap));
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
    eprintln!("bounded WAL refusal: largest={largest}, allocation_bound={bound}, cap={cap}");
    assert!(
        largest <= cap as usize,
        "whole transaction was allocated first: {largest}"
    );
    assert!(
        bound <= cap as usize,
        "cumulative caller allocation exceeded cap: {bound}"
    );
    // The refused attempt must not poison the history cache or select head.
    let (exact, resolved) = store
        .snapshot_at_limited(&At::Commit(1), &HistoryOptions::default(), 64 << 20)
        .unwrap();
    assert_eq!(resolved.commit.seq, 1);
    assert_eq!(exact.commit, 1);
}

#[test]
fn selector_metadata_is_refused_before_clone() {
    let _lock = serial();
    let store = Store::in_memory(StoreOptions::default());
    let name = "a".repeat(64);
    store.create_snapshot(&name, &At::Head, None).unwrap();
    let selector = At::Snapshot(name);
    let (result, largest, bound) =
        measure(|| store.snapshot_at_limited(&selector, &HistoryOptions::default(), 16));
    assert!(
        matches!(result, Err(Error::BudgetExceeded(_))),
        "selector name copied before metadata admission"
    );
    eprintln!("selector metadata refusal: largest={largest}, allocation_bound={bound}, cap=16");
    assert!(
        largest <= 16 && bound <= 16,
        "selector metadata copied before refusal: {largest}/{bound}"
    );
}

#[test]
fn moving_transaction_growth_counts_old_and_replacement_together() {
    let _lock = serial();
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path(), StoreOptions::default()).unwrap();
    let data = (0..12_000)
        .map(|n| format!("<urn:s{n}> <urn:p> 1 ."))
        .collect::<String>();
    update(
        &store,
        &format!("INSERT DATA {{ {data} }}"),
        &QueryOptions::default(),
    )
    .unwrap();
    update(
        &store,
        "INSERT DATA { <urn:later> <urn:p> 2 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let cap = 100 << 10;
    let (result, largest, bound) =
        measure(|| store.snapshot_at_limited(&At::Commit(1), &HistoryOptions::default(), cap));
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
    eprintln!("moving WAL refusal: largest={largest}, allocation_bound={bound}, cap={cap}");
    assert!(largest <= cap as usize);
    assert!(
        bound <= cap as usize,
        "moving allocation bound exceeded cap: {bound}"
    );
}

/// Permission scans must admit decode and mask work before allocating them, just
/// as retained replay does. Reuse this binary's existing moving/counting allocator.
#[test]
fn controlled_permissions_refuse_before_oversized_scan_and_mask_allocations() {
    use sparkles_core::access::{
        Caller, GraphAccess, Graphs, Limits, Preparation, Protection, Rule, TripleRules,
    };
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::task::Control;
    use std::sync::Arc;
    let _serial = serial();
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for row in 0..6000 {
        data.push_str(&format!("<urn:s{row}> <urn:secret> <urn:o> .\n"));
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    for classes in [None, Some(vec!["urn:Class".into()])] {
        let view = GraphAccess::with_triples(
            Graphs::All,
            Graphs::none(),
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "secret".into(),
                        predicates: Some(vec!["urn:s*".into()]),
                        classes,
                        subclasses: true,
                        graphs: None,
                        pattern: None,
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        );
        let cap = 32 << 10;
        let preparation = Preparation::new(Control::none(), cap).unwrap();
        let (result, largest, allocated) = measure(|| view.masked_controlled(&snap, &preparation));
        assert!(
            matches!(result, Err(Error::BudgetExceeded(ref budget)) if budget.kind == sparkles_core::BudgetKind::Memory && budget.limit == cap && budget.requested == cap + 1)
        );
        assert!(
            largest <= cap as usize,
            "oversized allocation occurred before refusal: {largest}"
        );
        // This refused call performs only its small policy/key work. Its cumulative
        // caller allocation also bounds its newly owned peak, without subtracting
        // pre-window or other-thread frees.
        assert!(
            allocated <= cap as usize,
            "oversized preparation occurred before refusal: {allocated}"
        );
        assert_eq!(store.snapshot().commit, snap.commit);
        assert_eq!(store.snapshot().len(), 6000);
    }
}

/// An opt-in local cost diagnostic. The allocator and cold/warm stores are held
/// fixed across the two entry points. Published performance results use the
/// repository benchmark workflow; this produces private raw acceptance evidence.
#[test]
#[ignore = "local preparation allocation and latency diagnostic"]
fn controlled_permission_preparation_cost_diagnostic() {
    use sparkles_core::access::{
        Caller, GraphAccess, Graphs, Limits, Preparation, Protection, Rule, TripleRules,
    };
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::task::Control;
    use std::{collections::BTreeMap, sync::Arc, time::Instant};
    let _lock = serial();
    let view = GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "secret".into(),
                    predicates: Some(vec!["urn:secret".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: None,
                    prefixes: BTreeMap::new(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    );
    for rows in [1000, 6000] {
        let data = (0..rows)
            .map(|row| {
                format!(
                    "<urn:s{row}> <{}> <urn:o> .\n",
                    if row % 2 == 0 {
                        "urn:secret"
                    } else {
                        "urn:visible"
                    }
                )
            })
            .collect::<String>();
        for warm in [false, true] {
            for round in 0..3 {
                let build = || {
                    let store = Store::in_memory(StoreOptions::default());
                    store
                        .load(&[Source::from_bytes(
                            data.as_bytes().to_vec(),
                            RdfFormat::NTriples,
                            None,
                        )])
                        .unwrap();
                    store.compact().unwrap();
                    store
                };
                let old = build();
                let bounded = build();
                if warm {
                    view.masked(&old.snapshot()).unwrap();
                    view.masked_controlled(
                        &bounded.snapshot(),
                        &Preparation::new(Control::none(), 64 << 20).unwrap(),
                    )
                    .unwrap();
                }
                eprintln!("cost scenario rows={rows} warm={warm} round={round} path=legacy");
                let ((legacy, old_ns), old_largest, old_total) = measure(|| {
                    let start = Instant::now();
                    let result = view.masked(&old.snapshot()).unwrap();
                    (result, start.elapsed().as_nanos())
                });
                let preparation = Preparation::new(Control::none(), 64 << 20).unwrap();
                eprintln!("cost scenario rows={rows} warm={warm} round={round} path=controlled");
                let ((prepared, new_ns), new_largest, new_total) = measure(|| {
                    let start = Instant::now();
                    let result = view
                        .masked_controlled(&bounded.snapshot(), &preparation)
                        .unwrap();
                    (result, start.elapsed().as_nanos())
                });
                assert_eq!(prepared.len(), legacy.len());
                assert_eq!(prepared.len(), rows / 2);
                let render = |snapshot: &sparkles_core::store::Snapshot| {
                    let mut lines = snapshot
                        .scan_keys(sparkles_core::index::Perm::Spo, &[])
                        .unwrap()
                        .iter()
                        .map(|quad| {
                            quad.iter()
                                .map(|id| {
                                    snapshot
                                        .term(sparkles_core::id::Id(*id))
                                        .map(|term| term.to_string())
                                        .unwrap_or_else(|| {
                                            format!("{:?}", sparkles_core::id::Id(*id))
                                        })
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect::<Vec<_>>();
                    lines.sort();
                    lines
                };
                let render_prepared =
                    |view: &sparkles_core::access::PreparedView,
                     base: &sparkles_core::store::Snapshot| {
                        let mut lines = Vec::new();
                        view.for_each_visible_quad(|quad| {
                            let line = quad
                                .iter()
                                .map(|id| {
                                    base.term(*id)
                                        .map(|term| term.to_string())
                                        .unwrap_or_else(|| format!("{id:?}"))
                                })
                                .collect::<Vec<_>>()
                                .join(" ");
                            lines.push(line);
                            Ok(())
                        })
                        .unwrap();
                        lines.sort();
                        lines
                    };
                assert_eq!(
                    render_prepared(&prepared, &bounded.snapshot()),
                    render(&legacy)
                );
                // The preceding allocation attribution lines carry actual peak
                // above the pre-call live baseline, including moving reallocs.
                eprintln!(
                    "cost sample rows={rows} warm={warm} round={round} legacy_ns={old_ns} controlled_ns={new_ns} legacy_largest={old_largest} controlled_largest={new_largest} legacy_total={old_total} controlled_total={new_total}"
                );
            }
        }
    }
}
fn durable_bytes(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, [u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut pending = vec![root.to_path_buf()];
    let mut hashes = std::collections::BTreeMap::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                hashes.insert(
                    entry.path(),
                    Sha256::digest(std::fs::read(entry.path()).unwrap()).into(),
                );
            }
        }
    }
    hashes
}

fn segmented_base_lookup(backward: bool) {
    use sparkles_core::index::SEG_ROWS;
    let _lock = serial();
    let cap = if backward { 352 << 10 } else { 256 << 10 };
    // The same selector, WAL records and seed fit when the last segment is
    // short. Only the 52 bytes per row of point-decode workspace grow.
    for rows in [8, SEG_ROWS] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(
            root.path(),
            StoreOptions {
                cache_bytes: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let change = |text: &str| update(&store, text, &QueryOptions::default()).unwrap();
        let data = (0..rows)
            .map(|i| format!("<urn:s{i}> <urn:p> 1 ."))
            .collect::<String>();
        change(&format!("INSERT DATA {{ {data} }}"));
        store.compact().unwrap();
        let current = std::fs::read_to_string(root.path().join("CURRENT")).unwrap();
        let dir = root.path().join(current.trim());
        assert!(dir.join("spo.seg").is_file());
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["format_version"], 5);
        change("DELETE DATA { <urn:s0> <urn:p> 1 }");
        if backward {
            change("INSERT DATA { <urn:extra> <urn:p> 2 }");
        }
        let target = store.head_commit().seq;
        let contents = |snap: &sparkles_core::store::Snapshot| {
            let mut keys = Vec::new();
            snap.for_each_quad(|q| {
                keys.push(q.map(|id| id.0));
                Ok(())
            })
            .unwrap();
            keys.sort_unstable();
            keys
        };
        let expected = contents(&store.snapshot());
        if backward {
            // One undo is closer than the two transactions from the base.
            change("DELETE DATA { <urn:s1> <urn:p> 1 }");
        } else {
            // Two later transactions put the live seed farther away.
            change("INSERT DATA { <urn:future> <urn:p> 2 }");
            change("INSERT DATA { <urn:future2> <urn:p> 3 }");
        }
        store.flush_change_log().unwrap();
        let before = durable_bytes(root.path());
        let read = |limit| {
            store.snapshot_at_limited(&At::Commit(target), &HistoryOptions::default(), limit)
        };
        let (result, largest, total) = measure(|| read(cap));
        if rows == SEG_ROWS {
            assert!(
                matches!(result, Err(Error::BudgetExceeded(_))),
                "full segment unexpectedly admitted"
            );
            assert!(
                largest <= cap as usize && total <= cap as usize,
                "largest={largest}, cumulative={total}, cap={cap}"
            );
            assert_eq!(before, durable_bytes(root.path()));
        } else {
            assert_eq!(
                contents(&result.expect("short segment must fit").0),
                expected
            );
        }
        let (view, resolved) = read(2 << 20).unwrap();
        assert_eq!(resolved.commit.seq, target);
        assert_eq!(contents(&view), expected);
        assert_eq!(before, durable_bytes(root.path()));
    }
}

#[test]
fn cold_segmented_base_lookup_is_admitted_before_decode() {
    segmented_base_lookup(false);
}

#[test]
fn backward_segmented_base_lookup_is_admitted_before_decode() {
    segmented_base_lookup(true);
}
