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
