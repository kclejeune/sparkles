use super::*;

/// A growth of the sink's buffer charges the new buffer beside the old one, which a
/// moving growth copies from: the growth from 1,024 to 2,048 pairs holds 3,072 pairs
/// of 24 bytes, 73,728, so a budget one byte short refuses it, where a charge of the
/// difference alone admitted 49,152.
#[test]
fn buffer_growth_charges_both_buffers() {
    let budget = Budget::new(Some(3072 * size_of::<Triple>() - 1));
    let mut g = Graph::default();
    let mut sink = Sink::new(&mut g, &budget, 0, usize::MAX);
    for i in 0..1024u64 {
        sink.emit([i, 1, 2]).expect("the first buffer fits");
    }
    let e = sink
        .emit([1024, 1, 2])
        .expect_err("the growth does not fit");
    assert!(e.is::<crate::budget::MemoryExceeded>(), "{e:#}");
    let budget = Budget::new(Some(3072 * size_of::<Triple>()));
    let mut g = Graph::default();
    let mut sink = Sink::new(&mut g, &budget, 0, usize::MAX);
    for i in 0..1025u64 {
        sink.emit([i, 1, 2]).expect("both buffers fit");
    }
    assert_eq!(sink.held.bytes(), 2048 * size_of::<Triple>());
}

/// The ledger charges a growth of its tables and range lists before it reserves them:
/// a budget too small for the first table refuses the record and leaves nothing
/// allocated, and extending the last range of a predicate charges nothing.
#[test]
fn ledger_charges_before_it_grows() {
    let first = table_bytes(16, size_of::<(u64, Vec<(u32, u32)>)>());
    let budget = Budget::new(Some(first - 1));
    let mut l = Ledger::default();
    let e = l
        .merge(7, 0, 4, &budget)
        .expect_err("the table does not fit");
    assert!(e.is::<crate::budget::MemoryExceeded>(), "{e:#}");
    assert_eq!(l.merged.capacity(), 0);
    let budget = Budget::new(Some(table_bytes(16, size_of::<(u64, (u32, bool))>()) - 1));
    let mut l = Ledger::default();
    let e = l
        .close(7, 4, false, &budget)
        .expect_err("the table does not fit");
    assert!(anyhow::Error::from(e).is::<crate::budget::MemoryExceeded>());
    assert_eq!(l.closed.capacity(), 0);
    let budget = Budget::new(None);
    let mut l = Ledger::default();
    l.merge(7, 0, 4, &budget).unwrap();
    let held = l.held.as_ref().unwrap().bytes();
    assert_eq!(held, first + 4 * size_of::<(u32, u32)>());
    l.merge(7, 4, 9, &budget).unwrap();
    assert_eq!(l.merged[&7], vec![(0, 9)]);
    assert_eq!(l.held.as_ref().unwrap().bytes(), held);
}

/// A growth of a full ledger table charges the old and the new table together, and
/// gives the old one's charge back after: a budget one byte short of both refuses it
/// and leaves the table as it was.
#[test]
fn ledger_growth_charges_both_tables() {
    let bytes = |cap: usize| table_bytes(cap, size_of::<(u64, (u32, bool))>());
    let fill = |l: &mut Ledger, budget: &Arc<Budget>| {
        let mut q = 0;
        while l.closed.is_empty() || l.closed.len() < l.closed.capacity() {
            l.close(q, 1, false, budget).unwrap();
            q += 1;
        }
        q
    };
    let mut l = Ledger::default();
    let q = fill(&mut l, &Budget::new(None));
    let cap = l.closed.capacity();
    assert_eq!(l.held.as_ref().unwrap().bytes(), bytes(cap));
    let both = bytes(cap) + bytes(2 * cap);
    let budget = Budget::new(Some(both - 1));
    let mut l = Ledger::default();
    assert_eq!(fill(&mut l, &budget), q);
    let e = l
        .close(q, 1, false, &budget)
        .expect_err("both tables do not fit");
    assert!(anyhow::Error::from(e).is::<crate::budget::MemoryExceeded>());
    assert_eq!(l.closed.capacity(), cap);
    let budget = Budget::new(Some(both));
    let mut l = Ledger::default();
    fill(&mut l, &budget);
    l.close(q, 1, false, &budget).expect("both tables fit");
    assert_eq!(l.closed.capacity(), 2 * cap);
    assert_eq!(l.held.as_ref().unwrap().bytes(), bytes(2 * cap));
}

/// A growth of a full range list charges the old and the new list together, as a
/// table's growth does: four ranges apart fill the first list, and the fifth needs
/// room for twelve.
#[test]
fn ledger_range_growth_charges_both_lists() {
    let four = |l: &mut Ledger, budget: &Arc<Budget>| {
        for r in 0..4u32 {
            l.merge(7, 2 * r, 2 * r + 1, budget).unwrap();
        }
    };
    let mut l = Ledger::default();
    four(&mut l, &Budget::new(None));
    assert_eq!(l.merged[&7].capacity(), 4);
    let h = l.held.as_ref().unwrap().bytes();
    let pair = size_of::<(u32, u32)>();
    let budget = Budget::new(Some(h + 8 * pair - 1));
    let mut l = Ledger::default();
    four(&mut l, &budget);
    let e = l
        .merge(7, 8, 9, &budget)
        .expect_err("both lists do not fit");
    assert!(e.is::<crate::budget::MemoryExceeded>(), "{e:#}");
    assert_eq!(l.merged[&7].len(), 4);
    assert_eq!(l.merged[&7].capacity(), 4);
    let budget = Budget::new(Some(h + 8 * pair));
    let mut l = Ledger::default();
    four(&mut l, &budget);
    l.merge(7, 8, 9, &budget).expect("both lists fit");
    assert_eq!(l.merged[&7].capacity(), 8);
    assert_eq!(l.held.as_ref().unwrap().bytes(), h + 4 * pair);
}

/// `DeletionOps` admits bookkeeping table growth (`base_graphs`, `dead_guards`,
/// `dirty`, `scanned_all`, `dead_counts`) and per-predicate `Vec<BaseReach>` buffers
/// before allocation, and releases `Vec<BaseReach>` charges when a dead guard drops
/// the cached entry.
#[test]
fn deletion_ops_bookkeeping_charges_before_growth_and_releases_on_removal() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap);
    let iri = |u: &str| {
        terms
            .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(u)))
            .unwrap()
    };
    let q = iri("http://www.w3.org/2000/01/rdf-schema#subClassOf");
    let gp = iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let go = iri("http://www.w3.org/2002/07/owl#TransitiveProperty");
    let rules = crate::engine::compile(
        &crate::parse_rules(
            "@prefix owl: <http://www.w3.org/2002/07/owl#>.\n\
                 @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>.\n\
                 [trp: (?p rdf:type owl:TransitiveProperty), (?x ?p ?y), (?y ?p ?z) -> (?x ?p ?z)]",
        )
        .unwrap(),
        &terms,
        &mut crate::budget::WorkingWarnings::new(&Budget::unlimited()),
    )
    .unwrap();

    let mut g = Graph::default();
    let mut init_rows = vec![[q, gp, go]];
    for i in 0..64u64 {
        init_rows.push([10_000 + i, q, 10_001 + i]);
    }
    let n_init = init_rows.len() as u32;
    g.try_add_batch(init_rows).unwrap();
    for r in 0..n_init {
        g.set_flag_with(r, true, false).unwrap();
    }

    // Test `base_graphs` table reservation directly using a derived (unflagged) guard so
    // `ensure_pred` builds no `BaseReach` structures and reaches `reserve_map_rehash`
    // before any other allocation.
    let q_der = 60_000u64;
    let mut g_der = Graph::default();
    g_der.try_add_batch(vec![[q_der, gp, go]]).unwrap();
    let first_bg_bytes = table_bytes(table_capacity(14), size_of::<(u64, PredReaches)>());
    let short = Budget::new(Some(first_bg_bytes - 1));
    let mut noop_visit = |_: u64| Ok(());
    let mut ops_short = DeletionOps::detect(&rules, &g_der, &terms, &short, None, &mut noop_visit)
        .unwrap()
        .expect("guarded transitive op");
    let err = ops_short
        .ensure_pred(q_der, &g_der, &terms, &short, None, &mut noop_visit)
        .expect_err("budget 1 byte short of first base_graphs table must refuse reservation");
    assert!(
        crate::budget::BudgetFailure::from_anyhow(&err).is_some(),
        "{err:#}"
    );
    assert_eq!(ops_short.base_graphs.capacity(), 0);
    assert_eq!(ops_short.base_graphs_held.bytes(), 0);
    drop(ops_short);
    assert_eq!(short.used(), 0);

    let exact = Budget::new(Some(first_bg_bytes));
    let mut ops_exact = DeletionOps::detect(&rules, &g_der, &terms, &exact, None, &mut noop_visit)
        .unwrap()
        .expect("guarded transitive op");
    ops_exact
        .ensure_pred(q_der, &g_der, &terms, &exact, None, &mut noop_visit)
        .expect("exact first base_graphs table fits");
    assert_eq!(ops_exact.base_graphs_held.bytes(), first_bg_bytes);
    drop(ops_exact);
    assert_eq!(exact.used(), 0);

    // Generous budget charges both `base_graphs` and the `Vec<BaseReach>` backing
    // allocation, and removing the guard releases the `PredReaches` buffer charge.
    let budget = Budget::new(Some(256 * 1024));
    let mut ops = DeletionOps::detect(&rules, &g, &terms, &budget, None, &mut noop_visit)
        .unwrap()
        .expect("guarded transitive op");
    ops.ensure_pred(q, &g, &terms, &budget, None, &mut noop_visit)
        .unwrap();
    let pred = ops.base_graphs.get(&q).expect("entry cached");
    let reaches_vec_bytes = pred.reaches.capacity() * size_of::<BaseReach>();
    assert!(reaches_vec_bytes > 0);
    assert_eq!(pred._held.bytes(), reaches_vec_bytes);
    let table_bytes_before = ops.base_graphs_held.bytes();
    assert_eq!(
        table_bytes_before,
        table_bytes(ops.base_graphs.capacity(), size_of::<(u64, PredReaches)>())
    );
    let used_with_cache = budget.used();
    assert!(used_with_cache >= table_bytes_before + reaches_vec_bytes);

    // Deleting the guard drops `base_graphs[q]` (releasing its `PredReaches._held` and
    // inner `BaseReach` buffers) while admitting `dead_guards`, `dirty`, `scanned_all`.
    let mut emitted = Vec::new();
    ops.consequences(
        &[[q, gp, go]],
        &g,
        &terms,
        &budget,
        None,
        &mut noop_visit,
        &mut |t| {
            emitted.push(t);
            Ok(())
        },
    )
    .unwrap();
    assert!(!ops.base_graphs.contains_key(&q));
    assert_eq!(ops.base_graphs_held.bytes(), table_bytes_before);
    assert_eq!(
        ops.dirty_held.bytes(),
        table_bytes(ops.dirty.capacity(), size_of::<u64>())
    );
    let expected_tables = table_bytes(ops.dead_guards.capacity(), size_of::<(u64, u64, u64)>())
        + table_bytes(ops.scanned_all.capacity(), size_of::<u64>());
    assert_eq!(ops.held.bytes(), expected_tables);
    assert!(
        budget.used() < used_with_cache,
        "dropping cached BaseReach must release memory: {} >= {used_with_cache}",
        budget.used()
    );

    // Moving `dirty` out keeps it charged until dropped while releasing the other tables.
    let (dirty, dirty_held) = ops.take_dirty_preds();
    assert!(dirty.contains(&q));
    assert_eq!(
        dirty_held.bytes(),
        table_bytes(dirty.capacity(), size_of::<u64>())
    );
    assert!(
        budget.used() >= dirty_held.bytes() && budget.used() < used_with_cache,
        "dirty_held must remain charged after moving out: used={}, dirty={}",
        budget.used(),
        dirty_held.bytes()
    );
    drop(dirty);
    drop(dirty_held);
    assert_eq!(budget.used(), 0);
}

/// Tombstone-producing removals in `base_graphs` lower `HashMap::capacity()` while
/// keeping the full bucket table allocated. `reserve_map_rehash` tracks the true old
/// allocation, refuses growth when the budget fits the old table but is 1 byte short of
/// old + new, and refunds the exact old allocation on success.
#[test]
fn base_graphs_growth_after_tombstone_removals_charges_full_tables() {
    let elem = size_of::<(u64, PredReaches)>();
    let old_64_bytes = table_bytes(56, elem);

    // Construct a 64-bucket table (capacity 56), then perform tombstone-producing
    // removals (refilling whenever an empty slot is freed) until `len == capacity() <= 28`,
    // so `HashMap::capacity()` under-reports the live 64-bucket allocation by at least half.
    let build_tombstoned = |budget: &Arc<Budget>| -> (FxHashMap<u64, PredReaches>, Held, u64) {
        let mut map: FxHashMap<u64, PredReaches> = FxHashMap::default();
        let mut held = Held::new(budget);
        let empty_pred = |b: &Arc<Budget>| PredReaches {
            reaches: Vec::new(),
            _held: Held::new(b),
        };
        // Fill to 56 entries (64 buckets).
        for k in 1..=56u64 {
            reserve_map_rehash(&mut map, &k, &mut held).unwrap();
            map.insert(k, empty_pred(budget));
        }
        assert_eq!(map.capacity(), 56);
        assert_eq!(held.bytes(), old_64_bytes);
        // Remove entries while the table stays dense so removals create `DELETED`
        // tombstones instead of `EMPTY` slots, lowering `capacity()` below 28 while
        // keeping all 64 buckets allocated.
        let mut live_keys: Vec<u64> = (1..=56u64).collect();
        let mut next_k = 1_000u64;
        let mut idx = 0usize;
        while map.capacity() > 28 && idx < live_keys.len() {
            let k = live_keys[idx];
            idx += 1;
            map.remove(&k);
            while map.len() < map.capacity() {
                map.insert(next_k, empty_pred(budget));
                live_keys.push(next_k);
                next_k += 1;
            }
        }
        assert_eq!(map.len(), map.capacity());
        assert!(
            map.capacity() <= 28,
            "expected tombstones to lower capacity to <= 28, got {}",
            map.capacity()
        );
        assert_eq!(held.bytes(), old_64_bytes);
        (map, held, next_k)
    };

    // Measure the required new table size for the tombstoned state.
    let probe_budget = Budget::unlimited();
    let (probe_map, _probe_held, _) = build_tombstoned(&probe_budget);
    let want_items = probe_map.len().saturating_mul(2).max(14);
    let new_cap = table_capacity(want_items);
    let new_bytes = table_bytes(new_cap, elem);
    drop(probe_map);

    // 1 byte short of `old_64_bytes + new_bytes`: admits filling the 64-bucket table
    // (32 + 64 buckets < 64 + new) and refuses the rebuild before allocating.
    let short_budget = Budget::new(Some(old_64_bytes + new_bytes - 1));
    let (mut map_short, mut held_short, trigger_k) = build_tombstoned(&short_budget);
    let cap_before = map_short.capacity();
    let len_before = map_short.len();
    let err = reserve_map_rehash(&mut map_short, &trigger_k, &mut held_short)
        .expect_err("budget 1 byte short of old + new must refuse tombstone rebuild");
    assert!(anyhow::Error::from(err).is::<crate::budget::MemoryExceeded>());
    assert_eq!(map_short.capacity(), cap_before);
    assert_eq!(map_short.len(), len_before);
    assert_eq!(held_short.bytes(), old_64_bytes);
    drop(map_short);
    drop(held_short);
    assert_eq!(short_budget.used(), 0);

    // Exact `old_64_bytes + new_bytes`: succeeds, clears tombstones, and refunds the
    // full old 64-bucket allocation.
    let exact_budget = Budget::new(Some(old_64_bytes + new_bytes));
    let (mut map_exact, mut held_exact, trigger_k) = build_tombstoned(&exact_budget);
    reserve_map_rehash(&mut map_exact, &trigger_k, &mut held_exact)
        .expect("exact old + new budget fits tombstone rebuild");
    assert_eq!(map_exact.capacity(), new_cap);
    assert_eq!(held_exact.bytes(), new_bytes);
    assert_eq!(exact_budget.used(), new_bytes);
    drop(map_exact);
    drop(held_exact);
    assert_eq!(exact_budget.used(), 0);
}
