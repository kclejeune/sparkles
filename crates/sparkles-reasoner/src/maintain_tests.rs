use super::*;

#[test]
fn logged_ids_admits_multigraph_conversion_after_the_wal_rows_fit() {
    use sparkles_core::sparql::update::update;
    use std::cell::Cell;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        sparkles_core::store::StoreOptions {
            bulk_threshold: 10_000,
            ..Default::default()
        },
    )
    .unwrap();
    let since = store.snapshot().commit;
    let mut text = String::from("INSERT DATA {");
    for (graph, nodes) in [("urn:g1", 0..1300), ("urn:g2", 1100..1500)] {
        text.push_str(&format!("GRAPH <{graph}> {{ "));
        for i in nodes {
            text.push_str(&format!("<urn:s{i}> <urn:p> 1 ."));
        }
        text.push_str(" }");
    }
    text.push('}');
    update(&store, &text, &Default::default()).unwrap();
    let snapshot = store.snapshot();
    let inputs = [
        GraphRef::Named("urn:g1".into()),
        GraphRef::Named("urn:g2".into()),
    ];
    let live = Cell::new(0);
    let peak = Cell::new(0);
    let found = store
        .changed_ids_metered(
            since,
            &snapshot,
            &input_ids(&snapshot, None, &inputs),
            &Default::default(),
            Some(&|bytes| {
                live.set(live.get() + bytes);
                peak.set(peak.get().max(live.get()));
                Ok(())
            }),
            &|bytes| live.set(live.get() - bytes),
        )
        .unwrap()
        .unwrap();
    assert_eq!(found.len(), 1700);
    let limited = Budget::new(Some(peak.get() as usize + 4096));
    let stage = Staging::new(&limited, None);
    let found = store
        .changed_ids_metered(
            since,
            &snapshot,
            &input_ids(&snapshot, None, &inputs),
            &Default::default(),
            Some(&|bytes| stage.admit(bytes)),
            &|bytes| stage.release(bytes),
        )
        .unwrap()
        .unwrap();
    // A sibling can take shared budget after the WAL table is freed but
    // while the returned ID vector still overlaps the conversion.
    let sibling = Held::try_new_exact(&limited, limited.available() - 64).unwrap();
    let mut converted = Vec::new();
    let q = found[0].0;
    let error = push_logged_change(&mut converted, [q[0].0, q[1].0, q[2].0], &stage).unwrap_err();
    assert!(matches!(error, sparkles_core::Error::BudgetExceeded(b)
        if b.kind == sparkles_core::error::BudgetKind::Memory));
    assert_eq!(converted.capacity(), 0);
    drop((found, sibling, stage));

    let wide = Budget::new(None);
    let stage = Staging::new(&wide, None);
    let RawChangeData::Ids { changes, .. } = logged_ids(&store, since, &snapshot, &inputs, &stage)
        .unwrap()
        .unwrap()
    else {
        panic!("expected ID changes");
    };
    assert_eq!(changes.base_added.len(), 1500);
    assert_eq!(stage.held.borrow().bytes(), changes.heap_bytes());
}

fn key(s: &str) -> Keys {
    [s.as_bytes().to_vec(), b"p".to_vec(), b"o".to_vec()]
}

/// A `.bin` whose header gives `count` facts.
fn bin(facts: &[Keys], count: u64) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(count.to_le_bytes());
    for k in facts {
        put_keys(&mut out, k);
    }
    out
}

fn record(out: &mut Vec<u8>, op: u8, k: &Keys) {
    out.push(op);
    put_keys(out, k);
}

fn checksum(bytes: &[u8]) -> String {
    format!("{:016x}", fnv(bytes, FNV_START))
}

/// Write the files and a description that matches them, with `log_bytes` claimed for
/// the log, and scan them: whether they are accepted, and the facts passed on.
fn scan(bin: &[u8], triples: u64, log: &[u8], log_bytes: u64) -> (bool, Vec<(bool, Keys)>) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(SAVED_BIN), bin).unwrap();
    std::fs::write(dir.path().join(SAVED_LOG), log).unwrap();
    let meta = SavedMeta {
        dataset_id: String::new(),
        commit: 1,
        rules: String::new(),
        triples,
        bytes: bin.len() as u64,
        checksum: checksum(bin),
        log_bytes,
        log_checksum: checksum(&log[..(log_bytes as usize).min(log.len())]),
        inputs: None,
    };
    let mut seen = Vec::new();
    let ok = scan_saved(dir.path(), &meta, |added, k| seen.push((added, k)));
    (ok, seen)
}

/// The saved generalized facts are read back when they are consistent, and refused
/// when a key is longer than the file, a log record has an unknown op, the count of
/// facts is wrong or the log is shorter than its description.
#[test]
fn corrupt_saved_files_are_refused() {
    let (a, b) = (key("a"), key("b"));
    let good = bin(&[a.clone(), b.clone()], 2);
    let mut log = Vec::new();
    record(&mut log, b'-', &a);
    record(&mut log, b'+', &key("c"));
    let n = log.len() as u64;
    let (ok, seen) = scan(&good, 2, &log, n);
    assert!(ok);
    assert_eq!(
        seen,
        vec![
            (true, a.clone()),
            (true, b.clone()),
            (false, a.clone()),
            (true, key("c"))
        ]
    );

    // a key whose length prefix passes the end of the `.bin`, before it allocates
    let mut long = MAGIC.to_vec();
    long.extend(1u64.to_le_bytes());
    long.extend(0xFFFF_FFF0u32.to_le_bytes());
    long.extend(b"abc");
    let (ok, seen) = scan(&long, 1, &[], 0);
    assert!(!ok && seen.is_empty());
    // and of the log
    let mut bad = vec![b'+'];
    bad.extend(0xFFFF_FFF0u32.to_le_bytes());
    bad.extend(b"abc");
    assert!(!scan(&good, 2, &bad, bad.len() as u64).0);

    // an unknown op
    let mut bad = Vec::new();
    record(&mut bad, b'*', &a);
    assert!(!scan(&good, 2, &bad, bad.len() as u64).0);

    // a header that disagrees with the description, and a count past the facts
    assert!(!scan(&good, 3, &log, n).0);
    assert!(!scan(&bin(&[a.clone(), b.clone()], 3), 3, &log, n).0);
    // a count short of the facts leaves bytes the description does not cover
    assert!(!scan(&bin(&[a.clone(), b.clone()], 1), 1, &log, n).0);

    // a log shorter than its description, and one cut inside a record
    assert!(!scan(&good, 2, &log, n + 5).0);
    assert!(!scan(&good, 2, &log[..log.len() - 2], n - 2).0);
}

#[test]
fn generalized_growth_admits_both_tables_before_inserting() {
    let old = table_bytes(table_capacity(3), size_of::<Triple>());
    let new = table_bytes(table_capacity(4), size_of::<Triple>());
    let budget = Budget::new(Some(old + new));
    let mut held = Held::try_new_exact(&budget, old).unwrap();
    let mut set = FxHashSet::with_capacity_and_hasher(3, Default::default());
    set.extend((0..3).map(|i| [i, 1, 2]));
    assert_eq!(set.len(), set.capacity());
    let last = Held::try_new_exact(&budget, 1).unwrap();
    assert!(!insert_generalized(&mut set, &mut held, [0, 1, 2]).unwrap());
    assert!(insert_generalized(&mut set, &mut held, [3, 1, 2]).is_err());
    assert_eq!(set.len(), 3);
    assert_eq!(set_bytes(&set), old);
    assert_eq!(budget.used(), old + 1);
    drop(last);
    assert!(insert_generalized(&mut set, &mut held, [3, 1, 2]).unwrap());
    assert_eq!(budget.peak(), old + new);
    assert_eq!(set_bytes(&set), new);
    assert_eq!(held.bytes(), new);
    drop((set, held));
    assert_eq!(budget.used(), 0);
}

#[test]
fn generalized_growth_after_deletion_keeps_the_physical_charge() {
    let bytes = table_bytes(table_capacity(56), size_of::<Triple>());
    let budget = Budget::new(Some(2 * bytes));
    let mut held = Held::try_new_exact(&budget, bytes).unwrap();
    let mut set = FxHashSet::with_capacity_and_hasher(56, Default::default());
    // Fill one probe sequence so removing its first key leaves a tombstone.
    use std::hash::BuildHasher;
    set.extend(
        (0_u64..100_000)
            .map(|i| [i, 1, 2])
            .filter(|t| rustc_hash::FxBuildHasher.hash_one(t) & 63 == 0)
            .take(56),
    );
    assert_eq!(set.len(), 56);
    let removed = *set.iter().next().unwrap();
    assert!(set.remove(&removed));
    assert_eq!(set.capacity(), 55);
    assert!(insert_generalized(&mut set, &mut held, [100_000, 1, 2]).unwrap());
    assert!(!set.contains(&removed));
    assert_eq!(set.len(), 56);
    assert_eq!(set_bytes(&set), bytes);
    assert_eq!(held.bytes(), bytes);
    assert_eq!(budget.peak(), 2 * bytes);
}

#[test]
fn generalized_work_credit_survives_until_finish_or_rollback() {
    let store = delta_store();
    run(&store, "INSERT DATA { <urn:s> <urn:p> 1, 2, 3 }");
    let profile = crate::Profile::Rules("[g: (?x <urn:p> ?v) -> (?v <urn:mark> <urn:yes>)]".into());
    let extras = crate::Extras::default();
    let cache = Cache::default();
    let opts = crate::ReasonOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
        ..Default::default()
    };
    let mut inc = crate::Incremental {
        since: None,
        cache: Some(&cache),
    };
    let since = crate::materialize_incremental(&store, &profile, &extras, inc, &opts)
        .unwrap()
        .receipt
        .unwrap()
        .commit
        .seq;
    inc.since = Some(since);
    run(&store, "INSERT DATA { <urn:s> <urn:p> 4 }");
    let budget = Budget::new(Some(8 << 20));
    crate::admitted(&opts, |exec| {
        let mut laps = crate::Laps::new(std::time::Instant::now());
        let (mut txn, raw, resolved, _, _resolved_memory) =
            crate::lock_with_changes(&store, inc, &opts, &budget, None, &mut laps)?;
        let snap = txn.base().clone();
        let mut guard = crate::CacheRestoreGuard::new(inc.cache);
        let (done, _) = crate::update_closure(
            budget.clone(),
            exec,
            &store,
            &mut txn,
            &snap,
            &profile,
            &extras,
            since,
            crate::rules_digest(&profile, &extras),
            &resolved,
            inc,
            raw.unwrap(),
            &[],
            &opts,
            &Default::default(),
            &mut laps,
            &mut Default::default(),
            &mut guard.receipt,
            None,
        )?;
        assert!(guard.receipt.is_some());
        assert_eq!(done.generalized.len(), 4);
        let held = &done.generalized_held;
        assert!(Arc::ptr_eq(held.budget(), &budget));
        assert_eq!(held.bytes(), set_bytes(&done.generalized));
        // Pre-commit preparation can exhaust the remaining budget. Only
        // dropping the table and then its owner makes those bytes available.
        let bytes = held.bytes();
        let fill = Held::try_new_exact(&budget, budget.available())?;
        drop(done.generalized);
        assert_eq!(budget.available(), 0);
        drop(done.generalized_held);
        assert_eq!(budget.available(), bytes);
        drop(fill);
        Ok(())
    })
    .unwrap();
    assert_eq!(budget.used(), 0);
    assert_eq!(cache.kept(), Some((3, since)));
    let report = crate::materialize_incremental(&store, &profile, &extras, inc, &opts).unwrap();
    assert_eq!(report.method, crate::Method::Incremental);
    let slot = cache.kept.lock();
    let kept = slot.kept.as_ref().unwrap();
    assert_eq!(kept.generalized.len(), 4);
    assert_eq!(kept.generalized_held.bytes(), set_bytes(&kept.generalized));
}

#[test]
fn rollback_refusal_preserves_the_admitted_cache_and_returns_work_credit() {
    use sparkles_core::sparql::pool::QueryPool;

    let store = delta_store();
    let literal = "x".repeat(256 << 10);
    run(
        &store,
        &format!(r#"INSERT DATA {{ <urn:s> <urn:p> "{literal}" }}"#),
    );
    let profile = crate::Profile::Rules("[g: (?x <urn:p> ?v) -> (?v <urn:mark> <urn:yes>)]".into());
    let extras = crate::Extras::default();
    let pool = QueryPool::with_retained_capacity(8 << 20, 2 << 20).unwrap();
    let cache = Cache::default().with_retained_parent(Some(pool.retained_parent()));
    let since = crate::materialize_incremental(
        &store,
        &profile,
        &extras,
        crate::Incremental {
            since: None,
            cache: Some(&cache),
        },
        &crate::ReasonOptions::default(),
    )
    .unwrap()
    .receipt
    .unwrap()
    .commit
    .seq;
    let epoch = cache.epoch().unwrap();
    let retained = pool.domain_stats().retained_reserved;
    assert!(retained > 0);
    let limit = {
        let slot = cache.kept.lock();
        let k = slot.kept.as_ref().unwrap();
        assert_eq!(k.generalized.len(), 1);
        k.closure.heap_bytes() + set_bytes(&k.generalized)
    };
    let snap = store.snapshot();
    let inputs = [GraphRef::Default];
    let ids = input_ids(&snap, None, &inputs);
    // With no space beyond the admitted entry, refuse the working copy.
    // With room to copy it, exhaust all remaining credit before rollback.
    // Neither path should allocate a lexical copy of the stored literal.
    for room in [0, 0, 1 << 20, 1 << 20] {
        let work = Budget::with_parent(Some(limit + room), Some(pool.work_parent()));
        let raw = Staging::new(&work, None).finish(RawChangeData::Ids {
            changes: Changes::default(),
            generation_uid: Some(snap.generation.uid),
            source: crate::contract::DeltaSource::SnapshotDeltas,
        });
        let (result, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
            previous(
                &store,
                &snap,
                since,
                crate::rules_digest(&profile, &extras),
                &inputs,
                &ids,
                Some(&cache),
                Ok(raw),
                &work,
                None,
                true,
                &crate::ReasonOptions::default(),
            )
        });
        assert!(largest < literal.len(), "copied a {largest}-byte key");
        if room == 0 {
            let Err(err) = result else {
                panic!("unadmitted rollback state")
            };
            assert!(BudgetFailure::from_anyhow(&err).is_some(), "{err:#}");
            assert_eq!(work.peak(), limit);
        } else {
            let mut prev = result.unwrap();
            assert!(work.used() > limit);
            let receipt = prev.prior_receipt.take().unwrap();
            let fill = Held::try_new_exact(&work, work.available()).unwrap();
            let (_, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
                restore_prior(Some(&cache), receipt);
            });
            assert!(
                largest < literal.len(),
                "decoded a {largest}-byte key on rollback"
            );
            drop((prev, fill));
        }
        assert!(work.peak() <= limit + room);
        assert_eq!(work.used(), 0);
        drop(work);
        assert_eq!(pool.granted(), 0);
        assert_eq!(pool.domain_stats().retained_reserved, retained);
        assert_eq!(cache.epoch().as_ref(), Some(&epoch));
    }
    cache.clear();
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

#[test]
fn r4_p2_rollback_respects_slot_generation_and_preserves_contended_retained_credit() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::store::StoreOptions;

    let load = |store: &Store, ttl: &str| {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        let full = format!(
            "@prefix ex: <http://ex.org/> .\n\
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n{ttl}"
        );
        for quad in oxttl::TurtleParser::new().for_reader(full.as_bytes()) {
            let t = quad.unwrap();
            let q = oxrdf::Quad::new(t.subject, t.predicate, t.object, GraphName::DefaultGraph);
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        txn.commit().unwrap();
    };

    let store = Store::in_memory(StoreOptions::default());
    load(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

    let retained_cap: u64 = 512 << 10;
    let pool = QueryPool::with_retained_capacity(8 << 20, retained_cap).unwrap();
    let retained_parent = pool.retained_parent();
    let cache = Cache::default().with_retained_parent(Some(retained_parent.clone()));
    let profile = crate::Profile::RdfsSimple;
    let extras = crate::Extras::default();
    let digest = crate::rules_digest(&profile, &extras);
    let inputs = vec![GraphRef::Default];
    let opts = crate::ReasonOptions::default();

    // Seed cache at commit c1.
    let r1 = crate::materialize_incremental(
        &store,
        &profile,
        &extras,
        crate::Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    let c1 = r1.receipt.unwrap().commit.seq;
    assert_eq!(cache.kept().map(|(_, c)| c), Some(c1));
    assert!(pool.domain_stats().retained_reserved > 0);

    // 1. `return_unmutated` with a contended shared retained parent (0 free bytes) succeeds
    //    when the slot generation still matches.
    let snap1 = store.snapshot();
    let run_ids = input_ids(&snap1, None, &inputs);
    let work_budget = Budget::new(None);
    let err_res = previous(
        &store,
        &snap1,
        c1,
        digest,
        &inputs,
        &run_ids,
        Some(&cache),
        Err("simulated delta unavailable".into()),
        &work_budget,
        None,
        true,
        &opts,
    );
    assert!(err_res.is_err());
    assert_eq!(
        cache.kept().map(|(_, c)| c),
        Some(c1),
        "return_unmutated must restore unmutated entry on matching generation"
    );

    // Test `return_unmutated` directly while all remaining retained headroom is claimed,
    // and verify it refuses to restore after an intervening `cache.clear()`.
    let want = Want {
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        since: c1,
        generation: &snap1.generation,
        digest,
        inputs: &inputs,
        witnesses: None,
    };
    let Taken::Kept(taken) = cache.take_for(&work_budget, &want, true) else {
        panic!("expected cached closure");
    };
    let free_now = retained_cap.saturating_sub(pool.domain_stats().retained_reserved);
    let hog = retained_parent.reserve(free_now).unwrap();
    assert_eq!(pool.domain_stats().retained_reserved, retained_cap);
    return_unmutated(Some(&cache), *taken);
    assert_eq!(
        cache.kept().map(|(_, c)| c),
        Some(c1),
        "return_unmutated must keep entry even with 0 free retained bytes"
    );
    drop(hog);

    let Taken::Kept(taken_stale) = cache.take_for(&work_budget, &want, true) else {
        panic!("expected cached closure");
    };
    cache.clear();
    return_unmutated(Some(&cache), *taken_stale);
    assert!(
        cache.kept().is_none(),
        "return_unmutated must not resurrect an entry after cache.clear() advanced slot generation"
    );
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    // 2. Re-seed at c1, take out via `previous` to get `PriorCacheReceipt`, advance cache
    //    to a newer commit c2 (advancing slot generation), then call `restore_prior`:
    //    it MUST NOT overwrite the newer c2 entry.
    let r1b = crate::materialize_incremental(
        &store,
        &profile,
        &extras,
        crate::Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    let c1b = r1b.receipt.unwrap().commit.seq;
    load(&store, "ex:y a ex:B .");
    let snap2 = store.snapshot();
    let raw = changes(
        &store,
        c1b,
        &snap2,
        Some(&cache),
        &inputs,
        &work_budget,
        None,
    )
    .unwrap();
    let run_ids2 = input_ids(&snap2, None, &inputs);
    let mut prev = previous(
        &store,
        &snap2,
        c1b,
        digest,
        &inputs,
        &run_ids2,
        Some(&cache),
        raw,
        &work_budget,
        None,
        true,
        &opts,
    )
    .unwrap();
    let receipt_c1 = prev.prior_receipt.take().expect("prior receipt");
    drop(prev);

    // Install a newer entry at c2 into `cache` (slot generation advances).
    let r2 = crate::materialize_incremental(
        &store,
        &profile,
        &extras,
        crate::Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    let c2 = r2.receipt.unwrap().commit.seq;
    assert!(c2 > c1b);
    let gen_c2 = cache.generation();
    assert_eq!(cache.kept().map(|(_, c)| c), Some(c2));

    // Stale rollback from c1 must NOT overwrite c2 or change its generation.
    restore_prior(Some(&cache), receipt_c1);
    assert_eq!(
        cache.kept().map(|(_, c)| c),
        Some(c2),
        "restore_prior must not overwrite a newer cache generation"
    );
    assert_eq!(cache.generation(), gen_c2);

    // Clearing the cache releases all retained credit cleanly back to 0.
    cache.clear();
    assert_eq!(pool.domain_stats().retained_reserved, 0);
    assert_eq!(pool.granted(), 0);
}

/// The scan `delta_changes` replaced: every key of the four delta sets, checked against
/// both snapshots. It is the reference the ranged walk must agree with.
fn four_set_scan(old: &Snapshot, new: &Snapshot, inputs: &[GraphRef]) -> Changes {
    let i = Perm::Gspo.index();
    let inferred = new
        .lookup_iri(INFERRED_GRAPH)
        .or_else(|| old.lookup_iri(INFERRED_GRAPH));
    let ids = input_ids(new, Some(old), inputs);
    let in_union = |s: &Snapshot, t: &Triple| {
        ids.iter()
            .any(|g| s.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), *g]).unwrap())
    };
    let mut c = Changes::default();
    let mut seen: FxHashSet<[u64; 4]> = FxHashSet::default();
    let mut seen_base: FxHashSet<Triple> = FxHashSet::default();
    for set in [
        &old.delta.ins[i],
        &old.delta.del[i],
        &new.delta.ins[i],
        &new.delta.del[i],
    ] {
        for k in set.iter() {
            let base = ids.binary_search(&Id(k[0])).is_ok();
            if !(base || inferred.is_some_and(|g| g.0 == k[0])) || !seen.insert(*k) {
                continue;
            }
            let q = Perm::Gspo.to_quad(k);
            let t = [q[0].0, q[1].0, q[2].0];
            if base {
                if !seen_base.insert(t) {
                    continue;
                }
                match (in_union(old, &t), in_union(new, &t)) {
                    (false, true) => c.base_added.push(t),
                    (true, false) => c.base_removed.push(t),
                    _ if ids.len() > 1
                        && ids.iter().any(|g| {
                            let q = [Id(t[0]), Id(t[1]), Id(t[2]), *g];
                            old.contains(&q).unwrap() != new.contains(&q).unwrap()
                        }) =>
                    {
                        c.base_moved.push(t)
                    }
                    _ => {}
                }
                continue;
            }
            match (old.contains(&q).unwrap(), new.contains(&q).unwrap()) {
                (false, true) => c.inferred_added.push(t),
                (true, false) => c.inferred_removed.push(t),
                _ => {}
            }
        }
    }
    c
}

type SortedChanges = [Vec<Triple>; 5];

fn sorted(c: &Changes) -> SortedChanges {
    let mut out = [
        c.base_added.clone(),
        c.base_removed.clone(),
        c.base_moved.clone(),
        c.inferred_added.clone(),
        c.inferred_removed.clone(),
    ];
    for v in &mut out {
        v.sort_unstable();
    }
    out
}

/// The ranged snapshot-delta walk, with the bytes its staging admitted, after checking
/// that it agrees exactly with the four-set scan.
fn snapshot_deltas(old: &Snapshot, new: &Snapshot, inputs: &[GraphRef]) -> (SortedChanges, usize) {
    assert!(Arc::ptr_eq(&old.generation, &new.generation));
    let budget = Budget::new(None);
    let stage = Staging::new(&budget, None);
    let RawChangeData::Ids {
        changes, source, ..
    } = delta_changes(old, new, inputs, &stage).unwrap()
    else {
        panic!("expected ID changes");
    };
    assert_eq!(source, crate::contract::DeltaSource::SnapshotDeltas);
    let got = sorted(&changes);
    assert_eq!(got, sorted(&four_set_scan(old, new, inputs)));
    let admitted = stage.held.borrow().bytes();
    (got, admitted)
}

fn delta_store() -> Store {
    Store::in_memory(sparkles_core::store::StoreOptions {
        bulk_threshold: 1_000_000,
        ..Default::default()
    })
}

fn run(store: &Store, text: &str) {
    sparkles_core::sparql::update::update(store, text, &Default::default()).unwrap();
}

fn triple_id(snap: &Snapshot, s: &str, p: &str, o: &str) -> Triple {
    [
        snap.lookup_iri(s).unwrap().0,
        snap.lookup_iri(p).unwrap().0,
        snap.lookup_iri(o).unwrap().0,
    ]
}

#[test]
fn snapshot_deltas_walk_skips_the_accumulated_keys_one_commit_shares() {
    let store = delta_store();
    let mut text = String::from("INSERT DATA { GRAPH <urn:g1> {");
    for i in 0..20_000 {
        text.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> . "));
    }
    text.push_str(&format!("}} GRAPH <{INFERRED_GRAPH}> {{"));
    for i in 0..2_000 {
        text.push_str(&format!("<urn:s{i}> <urn:q> <urn:o{i}> . "));
    }
    text.push_str("} GRAPH <urn:other> {");
    for i in 0..2_000 {
        text.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> . "));
    }
    text.push_str("} }");
    run(&store, &text);
    let old = store.snapshot();
    assert!(old.delta.ins[Perm::Gspo.index()].len() >= 24_000);
    run(
        &store,
        "INSERT DATA { GRAPH <urn:g1> { <urn:new> <urn:p> <urn:o1> } }",
    );
    let new = store.snapshot();
    let inputs = [GraphRef::Named("urn:g1".into())];
    let (got, admitted) = snapshot_deltas(&old, &new, &inputs);
    let t = triple_id(&new, "urn:new", "urn:p", "urn:o1");
    assert_eq!(got[0], vec![t]);
    assert!(got[1..].iter().all(Vec::is_empty));
    // one candidate key is staged, not one per accumulated delta key
    assert_eq!(admitted, 256);

    // the same walk sees no change between a snapshot and itself
    let (got, admitted) = snapshot_deltas(&new, &new, &inputs);
    assert!(got.iter().all(Vec::is_empty));
    assert_eq!(admitted, 0);
}

#[test]
fn snapshot_deltas_keep_graph_moves_the_union_does_not_show() {
    let store = delta_store();
    run(
        &store,
        "INSERT DATA {
            GRAPH <urn:g1> { <urn:a> <urn:p> <urn:b> . <urn:c> <urn:p> <urn:d> . <urn:e> <urn:p> <urn:f> }
            GRAPH <urn:g2> { <urn:x> <urn:p> <urn:y> }
            GRAPH <urn:g3> { <urn:a> <urn:p> <urn:b> }
        }",
    );
    // fold these into the base, so the later deletions land in the deleted keys
    store.compact().unwrap();
    run(
        &store,
        "INSERT DATA { GRAPH <urn:g1> { <urn:pad> <urn:p> <urn:pad> } }",
    );
    let old = store.snapshot();
    run(
        &store,
        "DELETE DATA { GRAPH <urn:g1> { <urn:a> <urn:p> <urn:b> } } ;
         INSERT DATA { GRAPH <urn:g2> { <urn:a> <urn:p> <urn:b> } } ;
         INSERT DATA { GRAPH <urn:g2> { <urn:c> <urn:p> <urn:d> } } ;
         DELETE DATA { GRAPH <urn:g1> { <urn:e> <urn:p> <urn:f> } } ;
         DELETE DATA { GRAPH <urn:g2> { <urn:x> <urn:p> <urn:y> } } ;
         INSERT DATA { GRAPH <urn:g3> { <urn:n> <urn:p> <urn:n> } } ;
         DELETE DATA { GRAPH <urn:g3> { <urn:a> <urn:p> <urn:b> } }",
    );
    let new = store.snapshot();
    let inputs = [
        GraphRef::Named("urn:g1".into()),
        GraphRef::Named("urn:g2".into()),
    ];
    let (got, _) = snapshot_deltas(&old, &new, &inputs);
    let id = |s, o| triple_id(&old, s, "urn:p", o);
    // a moved from g1 to g2 and c copied into g2: the union keeps both
    let mut moved = vec![id("urn:a", "urn:b"), id("urn:c", "urn:d")];
    moved.sort_unstable();
    assert_eq!(got[2], moved);
    let mut removed = vec![id("urn:e", "urn:f"), id("urn:x", "urn:y")];
    removed.sort_unstable();
    assert_eq!(got[1], removed);
    // g3 is not an input
    assert!(got[0].is_empty());
    assert!(got[3].is_empty() && got[4].is_empty());

    // with one input graph a move into a graph outside the inputs is a removal
    let one = [GraphRef::Named("urn:g1".into())];
    let (got, _) = snapshot_deltas(&old, &new, &one);
    let mut removed = vec![id("urn:a", "urn:b"), id("urn:e", "urn:f")];
    removed.sort_unstable();
    assert_eq!(got[1], removed);
    assert!(got[2].is_empty());
}

#[test]
fn snapshot_deltas_report_inferred_changes() {
    let store = delta_store();
    run(
        &store,
        &format!(
            "INSERT DATA {{
                GRAPH <{INFERRED_GRAPH}> {{ <urn:a> <urn:q> <urn:b> . <urn:c> <urn:q> <urn:d> }}
                GRAPH <urn:g1> {{ <urn:a> <urn:p> <urn:b> }}
            }}"
        ),
    );
    store.compact().unwrap();
    run(
        &store,
        &format!("INSERT DATA {{ GRAPH <{INFERRED_GRAPH}> {{ <urn:e> <urn:q> <urn:f> }} }}"),
    );
    let old = store.snapshot();
    run(
        &store,
        &format!(
            "DELETE DATA {{ GRAPH <{INFERRED_GRAPH}> {{ <urn:a> <urn:q> <urn:b> . <urn:e> <urn:q> <urn:f> }} }} ;
             INSERT DATA {{ GRAPH <{INFERRED_GRAPH}> {{ <urn:g> <urn:q> <urn:h> }} }}"
        ),
    );
    let new = store.snapshot();
    let inputs = [GraphRef::Named("urn:g1".into())];
    let (got, _) = snapshot_deltas(&old, &new, &inputs);
    let id = |snap: &Snapshot, s, o| triple_id(snap, s, "urn:q", o);
    assert_eq!(got[3], vec![id(&new, "urn:g", "urn:h")]);
    let mut removed = vec![id(&old, "urn:a", "urn:b"), id(&old, "urn:e", "urn:f")];
    removed.sort_unstable();
    assert_eq!(got[4], removed);
    assert!(got[..3].iter().all(Vec::is_empty));

    // an inferred graph that is also an input holds base facts
    let inputs = [
        GraphRef::Named("urn:g1".into()),
        GraphRef::Named(INFERRED_GRAPH.into()),
    ];
    let (got, _) = snapshot_deltas(&old, &new, &inputs);
    assert_eq!(got[0], vec![id(&new, "urn:g", "urn:h")]);
    assert_eq!(got[1], removed);
    assert!(got[2..].iter().all(Vec::is_empty));
}

#[test]
fn snapshot_deltas_walk_stops_when_cancelled() {
    let store = delta_store();
    let mut text = String::from("INSERT DATA { GRAPH <urn:g1> {");
    for i in 0..5_000 {
        text.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> . "));
    }
    text.push_str("} }");
    let old = store.snapshot();
    run(&store, &text);
    let new = store.snapshot();
    let budget = Budget::new(None);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let stage = Staging::new(&budget, Some(&cancel));
    let error = match delta_changes(&old, &new, &[GraphRef::Named("urn:g1".into())], &stage) {
        Ok(_) => panic!("a cancelled walk must fail"),
        Err(e) => e,
    };
    assert!(matches!(
        error.downcast_ref::<sparkles_core::Error>(),
        Some(sparkles_core::Error::Cancelled)
    ));
}

#[test]
fn no_op_retains_the_store_snapshot_after_a_tiered_write() {
    use sparkles_core::store::{
        StoreOptions,
        tier::{SegmentBackend, SegmentTier},
    };
    use std::io::Read;
    struct UnusedBackend;
    impl SegmentBackend for UnusedBackend {
        fn id(&self) -> uuid::Uuid {
            uuid::Uuid::from_u128(1)
        }
        fn create(&self, _: &str, _: u64, _: &mut dyn Read) -> sparkles_core::Result<String> {
            unreachable!()
        }
        fn get(&self, _: &str, _: &str) -> sparkles_core::Result<Box<dyn Read + Send>> {
            unreachable!()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let tier =
        SegmentTier::open(&dir.path().join("cache"), Arc::new(UnusedBackend), 1 << 20).unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            segment_tier: Some(tier),
            ..Default::default()
        },
    )
    .unwrap();
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &Default::default(),
    )
    .unwrap();
    let cache = Cache::default();
    let run = || {
        crate::materialize_incremental(
            &store,
            &crate::Profile::Rules("[copy: (?s <urn:p> ?v) -> (?s <urn:q> ?v)]".into()),
            &crate::Extras::default(),
            crate::Incremental {
                since: None,
                cache: Some(&cache),
            },
            &crate::ReasonOptions::default(),
        )
        .unwrap()
        .receipt
        .unwrap()
    };
    assert!(run().committed);
    assert!(!run().committed);
    let kept = cache.kept.lock();
    let closure = &kept.kept.as_ref().unwrap().closure;
    let current = store.snapshot();
    assert!(Arc::ptr_eq(&closure.terms.snap, &current));
    assert!(Arc::ptr_eq(&closure.graph.base().unwrap().snap, &current));
}

#[test]
fn lowering_max_bytes_evicts_on_refused_transfer_and_rollback() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::store::StoreOptions;

    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:B> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:A> . \
         <urn:x> a <urn:B> . }",
        &Default::default(),
    )
    .unwrap();

    let pool = QueryPool::with_retained_capacity(8 << 20, 512 << 10).unwrap();
    let cache = Cache::default().with_retained_parent(Some(pool.retained_parent()));
    let profile = crate::Profile::RdfsSimple;
    let extras = crate::Extras::default();
    let digest = crate::rules_digest(&profile, &extras);
    let inputs = vec![GraphRef::Default];
    let opts = crate::ReasonOptions::default();

    // Seed closure into cache.
    let r1 = crate::materialize_incremental(
        &store,
        &profile,
        &extras,
        crate::Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    let c1 = r1.receipt.unwrap().commit.seq;
    assert_eq!(cache.kept().map(|(_, c)| c), Some(c1));
    assert!(pool.domain_stats().retained_reserved > 0);

    // 1. Lowering max_bytes to 0 before a refused work-budget transfer must drop the entry
    //    rather than restoring it above the new ceiling.
    cache.set_max_bytes(0);
    let snap1 = store.snapshot();
    let want = Want {
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        since: c1,
        generation: &snap1.generation,
        digest,
        inputs: &inputs,
        witnesses: None,
    };
    let tiny_work = Budget::new(Some(1));
    assert!(matches!(
        cache.take_for(&tiny_work, &want, true),
        Taken::Refused(_)
    ));
    assert!(
        cache.kept().is_none(),
        "failed work-budget transfer must not restore entry past lowered max_bytes"
    );
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    // 2. Re-seed, take for rollback, then lower max_bytes before `return_unmutated`:
    //    rollback must respect the lowered byte ceiling and release all retained credit.
    cache.set_max_bytes(DEFAULT_CACHE_BYTES);
    let r2 = crate::materialize_incremental(
        &store,
        &profile,
        &extras,
        crate::Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    let receipt = r2.receipt.unwrap();
    let c2 = receipt.commit.seq;
    let snap2 = store.snapshot();
    let want2 = Want {
        dataset_id: store.dataset_id(),
        branch_id: store.branch_id(),
        since: c2,
        generation: &snap2.generation,
        digest,
        inputs: &inputs,
        witnesses: None,
    };
    let work_budget = Budget::new(None);
    let Taken::Kept(taken) = cache.take_for(&work_budget, &want2, true) else {
        panic!("expected cached closure");
    };
    cache.set_max_bytes(0);
    return_unmutated(Some(&cache), *taken);
    assert!(
        cache.kept().is_none(),
        "return_unmutated must not restore entry past lowered max_bytes"
    );
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    // 3. SHACL rollback (`restore_shacl`) also enforces lowered max_bytes.
    cache.set_max_bytes(DEFAULT_CACHE_BYTES);
    let before = store.snapshot();
    assert!(keep_shacl(
        &store,
        Some(&cache),
        &receipt,
        &before,
        &before,
        digest,
        &inputs,
        ShaclState::Blocked("blocked".into()),
    ));
    assert!(cache.has_shacl_entry());
    let taken_shacl = {
        let mut slot = cache.kept.lock();
        TakenShacl {
            slot_generation: slot.generation,
            entry: slot.shacl.take().expect("shacl entry"),
        }
    };
    cache.set_max_bytes(0);
    restore_shacl(Some(&cache), taken_shacl);
    assert!(
        !cache.has_shacl_entry(),
        "restore_shacl must not restore entry past lowered max_bytes"
    );
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

#[test]
fn cache_admission_accounts_for_graph_iri_metadata_and_shacl_blocked() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::store::StoreOptions;

    let store = Store::in_memory(StoreOptions::default());
    let huge_iri = format!("http://example.org/graph/{}", "x".repeat(16 * 1024));
    sparkles_core::sparql::update::update(
        &store,
        &format!(
            "INSERT DATA {{ GRAPH <{huge_iri}> {{ \
             <urn:B> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:A> . \
             <urn:x> a <urn:B> . }} }}"
        ),
        &Default::default(),
    )
    .unwrap();

    let pool = QueryPool::with_retained_capacity(8 << 20, 512 << 10).unwrap();
    let inputs = crate::Inputs {
        data_graphs: vec![GraphRef::Named(huge_iri.clone())],
        ..Default::default()
    };
    let opts = crate::ReasonOptions {
        inputs,
        ..Default::default()
    };

    // First measure closure-only heap bytes on an accepted run so we can pick a ceiling
    // between closure heap and closure + metadata bytes.
    let probe_cache = Cache::default().with_retained_parent(Some(pool.retained_parent()));
    let probe_rep = crate::materialize_incremental(
        &store,
        &crate::Profile::RdfsSimple,
        &crate::Extras::default(),
        crate::Incremental {
            since: None,
            cache: Some(&probe_cache),
        },
        &opts,
    )
    .unwrap();
    let receipt = probe_rep.receipt.unwrap();
    let (closure_only, total_retained) = {
        let slot = probe_cache.kept.lock();
        let kept = slot.kept.as_ref().expect("seeded closure");
        (
            kept.closure.heap_bytes() + kept.generalized_held.bytes(),
            kept.retained_bytes(),
        )
    };
    assert!(
        total_retained >= closure_only + 16 * 1024,
        "retained_bytes ({total_retained}) must include large graph IRI metadata beyond closure_only ({closure_only})"
    );
    assert!(
        pool.domain_stats().retained_reserved >= total_retained as u64,
        "retained pool must charge owned metadata bytes"
    );
    probe_cache.clear();
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    // A ceiling above closure_only but below closure_only + metadata must decline retention.
    // Pick the midpoint so small per-run variance in `Terms::now`'s lexical formatting
    // (trailing fractional zeros stripped by `DateTime::now().to_string()`) cannot push
    // the second run below the ceiling.
    let tight_cap = closure_only + (total_retained - closure_only) / 2;
    let tight_cache = Cache::default()
        .with_max_bytes(tight_cap)
        .with_retained_parent(Some(pool.retained_parent()));
    crate::materialize_incremental(
        &store,
        &crate::Profile::RdfsSimple,
        &crate::Extras::default(),
        crate::Incremental {
            since: None,
            cache: Some(&tight_cache),
        },
        &opts,
    )
    .unwrap();
    assert!(
        tight_cache.kept().is_none(),
        "ceiling below closure + graph IRI metadata must decline retention"
    );
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    // `ShaclState::Blocked` must be rejected under a zero-byte ceiling and when its
    // metadata exceeds max_bytes, and charged when admitted.
    let snap = store.snapshot();
    let graph_refs = vec![GraphRef::Named(huge_iri)];
    let zero_cache = Cache::default()
        .with_max_bytes(0)
        .with_retained_parent(Some(pool.retained_parent()));
    assert!(!keep_shacl(
        &store,
        Some(&zero_cache),
        &receipt,
        &snap,
        &snap,
        42,
        &graph_refs,
        ShaclState::Blocked("cannot maintain".into()),
    ));
    assert!(!zero_cache.has_shacl_entry());
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    let small_cache = Cache::default()
        .with_max_bytes(1024)
        .with_retained_parent(Some(pool.retained_parent()));
    assert!(!keep_shacl(
        &store,
        Some(&small_cache),
        &receipt,
        &snap,
        &snap,
        42,
        &graph_refs,
        ShaclState::Blocked("cannot maintain".into()),
    ));
    assert!(!small_cache.has_shacl_entry());
    assert_eq!(pool.domain_stats().retained_reserved, 0);

    let roomy_cache = Cache::default().with_retained_parent(Some(pool.retained_parent()));
    assert!(keep_shacl(
        &store,
        Some(&roomy_cache),
        &receipt,
        &snap,
        &snap,
        42,
        &graph_refs,
        ShaclState::Blocked("cannot maintain".into()),
    ));
    assert!(roomy_cache.has_shacl_entry());
    assert!(pool.domain_stats().retained_reserved >= 16 * 1024);
    assert!(matches!(
        take_shacl(&store, Some(&roomy_cache), &snap, snap.commit, 42, &graph_refs, true),
        ShaclTaken::Blocked(ref msg) if msg == "cannot maintain"
    ));
    // Lowering max_bytes to 0 must cause `take_shacl` (even with `preserve_on_mismatch = true`,
    // as in `IncrementalOnly`) to evict the pinned `ShaclState::Blocked` entry and release its
    // retained-pool charge instead of returning `ShaclTaken::Blocked`.
    roomy_cache.set_max_bytes(0);
    assert!(matches!(
        take_shacl(
            &store,
            Some(&roomy_cache),
            &snap,
            snap.commit,
            42,
            &graph_refs,
            true
        ),
        ShaclTaken::None
    ));
    assert!(!roomy_cache.has_shacl_entry());
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

#[test]
fn cold_proof_checkpoint_recovers_exactness_and_rejects_corruption() {
    use crate::{Extras, Incremental, Profile, ReasonOptions, materialize_incremental};
    use sparkles_core::sparql::update::update;
    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(dir.path(), Default::default()).unwrap();
    let store = open();
    let edit = |s: &Store, body: &str| {
        update(
            s,
            &format!("PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> {body}"),
            &Default::default(),
        )
        .unwrap();
    };
    edit(
        &store,
        "INSERT DATA { <urn:i> a <urn:A>, <urn:B> . <urn:A> rdfs:subClassOf <urn:C> . <urn:B> rdfs:subClassOf <urn:C> . <urn:C> rdfs:subClassOf <urn:D> . <urn:D> rdfs:subClassOf <urn:C> }",
    );
    let run = |s: &Store, since, max| {
        let cache = Cache::default();
        let r = materialize_incremental(
            s,
            &Profile::RdfsSimple,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &ReasonOptions {
                witnesses: Some(max),
                ..Default::default()
            },
        )
        .unwrap();
        (
            r.receipt.unwrap().commit.seq,
            r.witnesses.unwrap().built,
            cache,
        )
    };
    let target = oxrdf::Triple::new(
        oxrdf::NamedNode::new_unchecked("urn:i"),
        rdf::TYPE.into_owned(),
        oxrdf::NamedNode::new_unchecked("urn:D"),
    );
    let (seq, built, cache) = run(&store, None, 1);
    assert!(
        built
            && cache
                .witnesses(&target)
                .unwrap()
                .unwrap()
                .annotation
                .truncated
    );
    let path = dir.path().join(crate::witness::persist::FILE);
    assert!(path.exists());
    drop((cache, store));
    let store = open();
    edit(&store, "DELETE DATA { <urn:i> a <urn:B> }");
    let (mut seq, built, cache) = run(&store, Some(seq), 1);
    assert!(!built);
    let recovered = cache.witnesses(&target).unwrap().unwrap().annotation;
    assert!(!recovered.truncated);
    assert_eq!(recovered.witnesses.len(), 1);
    drop(cache);
    for pos in [8, 12, 90, 100, 105] {
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[pos] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        let (next, built, cache) = run(&store, Some(seq), 1);
        assert!(built);
        assert_eq!(
            cache.witnesses(&target).unwrap().unwrap().annotation,
            recovered
        );
        seq = next;
    }
    assert!(run(&store, Some(seq), 2).1);
}

#[test]
fn o4_rejects_rechecksummed_wrong_assertion_before_visibility() {
    use crate::{Extras, Incremental, Inputs, Profile, ReasonOptions, materialize_incremental};
    use sparkles_core::access::{GraphAccess, Graphs};
    use sparkles_core::jobs::Sha256Stream;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Default::default()).unwrap();
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .
         GRAPH <urn:hidden> { <urn:secret> a <urn:A> } }",
        &Default::default(),
    )
    .unwrap();
    let run = |since| {
        let cache = Cache::default();
        let r = materialize_incremental(
            &store,
            &Profile::RdfsSimple,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &ReasonOptions {
                witnesses: Some(8),
                inputs: Inputs {
                    data_graphs: vec![GraphRef::Default, GraphRef::Named("urn:hidden".into())],
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        (
            r.receipt.unwrap().commit.seq,
            r.witnesses.unwrap().built,
            cache,
        )
    };
    let (since, _, cache) = run(None);
    drop(cache);
    let (since, built, cache) = run(Some(since));
    assert!(!built, "valid checkpoint should restore");
    drop(cache);
    let snap = store.snapshot();
    let id = |s| snap.lookup_iri(s).unwrap();
    let hidden = [id("urn:secret"), id(rdf::TYPE.as_str()), id("urn:A")];
    let target = [hidden[0], hidden[1], id("urn:B"), id(crate::INFERRED_GRAPH)];
    let path = dir.path().join(crate::witness::persist::FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    let triple = hidden.map(|i| i.0.to_le_bytes()).concat();
    let pos = bytes
        .windows(triple.len())
        .position(|w| w == triple)
        .unwrap()
        + triple.len();
    assert_ne!(bytes[pos] & 4, 0);
    bytes[pos + 1] ^= 1; // leave the original leaf in every derived support
    let end = bytes.len() - 64;
    let mut hash = Sha256Stream::new();
    hash.update(&bytes[..end]);
    bytes[end..].copy_from_slice(hash.finalize_hex().as_bytes());
    std::fs::write(&path, bytes).unwrap();

    let (_, built, _cache) = run(Some(since));
    let snap = store.snapshot();
    assert!(snap.contains(&target).unwrap());
    let policy = GraphAccess::graphs(
        Graphs::All.without_iri("urn:hidden").supported(),
        Graphs::none(),
    );
    assert!(!policy.masked(&snap).unwrap().contains(&target).unwrap());
    assert!(built, "the inconsistent checkpoint must be rebuilt");
}

/// A generalized fact read back from the dataset names the same terms as before, also
/// when its literal has an inline id or its term is a blank node. Deletions and joins
/// after a reopening otherwise miss it.
#[test]
fn saved_generalized_facts_keep_inline_and_blank_terms() {
    let profile = crate::Profile::Rules(
        "[g: (?x <urn:p> ?v) (?x <urn:o> ?w) -> (?v <urn:mark> ?w)]
         [h: (?v <urn:mark> ?w) (?y <urn:q> ?v) -> (?y <urn:found> ?w)]"
            .into(),
    );
    let extras = crate::Extras::default();
    let opts = crate::ReasonOptions::default();
    for value in ["3", "2.5", "true", "\"text\"", "_:b"] {
        for reopened in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("db");
            let mut store = Store::open(&path, Default::default()).unwrap();
            let cache = Cache::default();
            let step = |store: &Store, since: Option<u64>| {
                let inc = crate::Incremental {
                    since,
                    cache: (!reopened).then_some(&cache),
                };
                let done =
                    crate::materialize_incremental(store, &profile, &extras, inc, &opts).unwrap();
                if since.is_some() {
                    assert_eq!(
                        done.method,
                        crate::Method::Incremental,
                        "{:?}",
                        done.fallback
                    );
                }
                (store.snapshot().commit, done.inferred, done.warnings)
            };
            let found = |store: &Store| {
                let snap = store.snapshot();
                let g = snap.lookup_iri(INFERRED_GRAPH).unwrap();
                snap.count(Perm::Gspo, &[g.0]).unwrap()
            };
            run(
                &store,
                &format!(
                    "INSERT DATA {{ <urn:s> <urn:p> {value} ; <urn:o> _:w . <urn:y> <urn:q> {value} }}"
                ),
            );
            let (since, ..) = step(&store, None);
            let held = found(&store);
            assert!(held > 0);
            if reopened {
                drop(store);
                store = Store::open(&path, Default::default()).unwrap();
            }
            // Another reader of the kept fact, then the loss of its support.
            run(
                &store,
                "INSERT { <urn:z> <urn:q> ?v } WHERE { <urn:s> <urn:p> ?v }",
            );
            let (since, _, warnings) = step(&store, Some(since));
            assert!(found(&store) > held, "{value} {reopened}");
            if value != "_:b" {
                assert!(
                    warnings
                        .iter()
                        .any(|w| w.starts_with("1 derived generalized")),
                    "{value} {reopened}: {warnings:?}"
                );
            }
            run(&store, "DELETE WHERE { <urn:s> <urn:p> ?v }");
            step(&store, Some(since));
            assert_eq!(found(&store), 0, "{value} {reopened}");
        }
    }
}

/// Files whose log adds `added` facts to a `.bin` of one, saved for commit 1.
fn saved_with_log(added: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let base = bin(&[key("a")], 1);
    let mut log = Vec::new();
    for i in 0..added {
        record(&mut log, b'+', &key(&format!("k{i}")));
    }
    // Removing and adding facts again leaves the table's tombstones to be cleared.
    for i in 0..added / 2 {
        record(&mut log, b'-', &key(&format!("k{i}")));
        record(&mut log, b'+', &key(&format!("again{i}")));
    }
    let meta = SavedMeta {
        dataset_id: uuid::Uuid::nil().to_string(),
        commit: 1,
        rules: format!("{:016x}", 7),
        triples: 1,
        bytes: base.len() as u64,
        checksum: checksum(&base),
        log_bytes: log.len() as u64,
        log_checksum: checksum(&log),
        inputs: None,
    };
    std::fs::write(dir.path().join(SAVED_BIN), base).unwrap();
    std::fs::write(dir.path().join(SAVED_LOG), log).unwrap();
    std::fs::write(
        dir.path().join(SAVED_META),
        serde_json::to_vec(&meta).unwrap(),
    )
    .unwrap();
    dir
}

#[test]
fn a_saved_log_is_replayed_under_the_budget_and_its_controls() {
    const ADDED: usize = 20_000;
    let dir = saved_with_log(ADDED);
    let read = |budget: &Arc<Budget>, check: &dyn Fn() -> anyhow::Result<()>| {
        diagnostic_summary::read_saved(dir.path(), uuid::Uuid::nil(), 1, 7, budget, check)
    };
    let free = || Ok(());

    let budget = Budget::with_parent(None, None);
    let Saved::Found(_, facts, held) = read(&budget, &free).unwrap() else {
        panic!("the saved facts were not found");
    };
    assert_eq!(facts.len(), ADDED + 1);
    let distinct: FxHashSet<&Keys> = facts.iter().collect();
    assert_eq!(distinct.len(), facts.len());
    let payload: usize = facts
        .iter()
        .map(|fact| size_of::<Keys>() + fact.iter().map(Vec::len).sum::<usize>())
        .sum();
    assert!(held.bytes() >= payload, "{} {payload}", held.bytes());
    drop(held);
    assert_eq!(budget.used(), 0);

    // The one fact of the `.bin` says nothing of the size of the log.
    let small = Budget::with_parent(Some(payload), None);
    let error = read(&small, &free).map(|_| ()).unwrap_err();
    assert!(error.is::<crate::MemoryLimitExceeded>(), "{error:?}");
    assert_eq!(small.used(), 0);

    // A replay stops where it is asked to, long before its end.
    let polls = std::cell::Cell::new(0usize);
    let stop = || {
        polls.set(polls.get() + 1);
        anyhow::ensure!(polls.get() < 100, "stopped");
        Ok(())
    };
    let error = read(&budget, &stop).map(|_| ()).unwrap_err();
    assert_eq!((error.to_string().as_str(), polls.get()), ("stopped", 100));
    assert_eq!(budget.used(), 0);
}

/// Rebuild the closure of `snap` over `inputs`, and return the number of polls. With
/// `stop`, the poll of that number fails, no later one may follow, and the error returns.
fn rebuild(snap: &Arc<Snapshot>, inputs: &[Id], stop: Option<usize>) -> anyhow::Result<usize> {
    let budget = Budget::with_parent(None, None);
    let polls = std::cell::Cell::new(0usize);
    let done = reconstruct(
        snap,
        Terms::new_in(snap.clone(), &budget).unwrap(),
        &Changes::default(),
        &FxHashSet::default(),
        inputs,
        &budget,
        &|| {
            polls.set(polls.get() + 1);
            anyhow::ensure!(Some(polls.get()) != stop, "stopped");
            Ok(())
        },
    )
    .map(|_| ());
    assert_eq!(budget.used(), 0);
    if let Some(stop) = stop {
        assert_eq!(polls.get(), stop, "a poll followed the one that stopped");
    }
    done.map(|()| polls.get())
}

/// Stop the rebuild at about forty of its polls, the first and the last included.
fn stops_everywhere(snap: &Arc<Snapshot>, inputs: &[Id], polls: usize) {
    let steps = (1..=polls).step_by((polls / 40).max(1));
    for stop in steps.chain(std::iter::once(polls)) {
        let error = rebuild(snap, inputs, Some(stop)).unwrap_err();
        assert_eq!(error.to_string(), "stopped", "{stop} of {polls}");
    }
}

fn insert_inferred(store: &Store, facts: usize) {
    let body: String = (0..facts)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o> . "))
        .collect();
    run(
        store,
        &format!("INSERT DATA {{ GRAPH <{INFERRED_GRAPH}> {{ {body} }} }}"),
    );
}

#[test]
fn a_run_from_saved_facts_stops_while_it_rebuilds_the_closure() {
    let store = Store::in_memory(Default::default());
    insert_inferred(&store, 5_000);
    let snap = store.snapshot();
    let inputs = [Id::DEFAULT_GRAPH];
    let polls = rebuild(&snap, &inputs, None).unwrap();
    assert!(polls > 8, "{polls}");
    stops_everywhere(&snap, &inputs, polls);
}

#[test]
fn a_rebuild_polls_while_it_reads_rows_that_deletions_hide() {
    const FACTS: usize = 2_000;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), Default::default()).unwrap();
    insert_inferred(&store, FACTS);
    store.compact_with(&Default::default()).unwrap();
    let inferred = store.snapshot().lookup_iri(INFERRED_GRAPH).unwrap();
    run(
        &store,
        &format!("DELETE WHERE {{ GRAPH <{INFERRED_GRAPH}> {{ ?s ?p ?o }} }}"),
    );
    let snap = store.snapshot();
    // Tombstones hide every row of the graph, so the scan shows its visitor nothing.
    assert_eq!(snap.count(Perm::Gspo, &[inferred.0]).unwrap(), 0);
    assert_eq!(snap.delta.del[Perm::Gspo.index()].len(), FACTS);
    let inputs = [Id::DEFAULT_GRAPH];
    let polls = rebuild(&snap, &inputs, None).unwrap();
    assert!(polls > FACTS, "{polls}");
    stops_everywhere(&snap, &inputs, polls);
}

#[test]
fn a_rebuild_polls_between_the_input_graphs_it_probes() {
    const GRAPHS: usize = 40;
    let store = Store::in_memory(Default::default());
    insert_inferred(&store, 10);
    for i in 0..GRAPHS {
        run(
            &store,
            &format!("INSERT DATA {{ GRAPH <urn:in{i}> {{ <urn:other{i}> <urn:p> <urn:o> }} }}"),
        );
    }
    let snap = store.snapshot();
    let inputs: Vec<Id> = (0..GRAPHS)
        .map(|i| snap.lookup_iri(&format!("urn:in{i}")).unwrap())
        .collect();
    let one = rebuild(&snap, &inputs[..1], None).unwrap();
    let all = rebuild(&snap, &inputs, None).unwrap();
    assert_eq!(all - one, GRAPHS - 1);
    stops_everywhere(&snap, &inputs, all);
}
