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
        .ensure_pred(q_der, &g_der, &short, None, &mut noop_visit)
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
        .ensure_pred(q_der, &g_der, &exact, None, &mut noop_visit)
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
    ops.ensure_pred(q, &g, &budget, None, &mut noop_visit)
        .unwrap();
    let pred = ops.base_graphs.get(&q).expect("entry cached");
    let reaches_vec_bytes = pred.reaches.capacity() * size_of::<BaseReach>();
    assert!(reaches_vec_bytes > 0);
    assert_eq!(pred._held.bytes(), reaches_vec_bytes);
    let reserved = pred._held.reserved();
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
    assert_eq!(
        budget.used(),
        used_with_cache - reserved + ops.held.reserved() + ops.dirty_held.reserved()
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

/// Guarded symmetric+transitive closure (`prp-symp` + `prp-trp`) produces the exact same
/// inferred triple set as naive join evaluation (`closure_operators: false`) — 0 missing
/// triples and 0 extra triples — across mixed symmetric-only, transitive-only, and
/// symmetric+transitive properties, including literal objects, edges arriving after the
/// first symmetry certificate, late-derived symmetry, and late-arriving literal edges.
#[test]
fn guarded_symmetric_transitive_closure_matches_naive_exactly() {
    use crate::{Profile, ReasonOptions, infer};
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::collections::BTreeSet;

    let ttl = r#"
@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

ex:knows a owl:SymmetricProperty, owl:TransitiveProperty .
ex:litSymTrp a owl:SymmetricProperty, owl:TransitiveProperty .
ex:lateLit a owl:SymmetricProperty, owl:TransitiveProperty .
ex:collab a owl:SymmetricProperty .
ex:partOf a owl:TransitiveProperty .
ex:subKnows rdfs:subPropertyOf ex:knows .
ex:subSubKnows rdfs:subPropertyOf ex:subKnows .
ex:subLateLit rdfs:subPropertyOf ex:lateLit .
ex:MySym rdfs:subClassOf owl:SymmetricProperty .
ex:lateSym a ex:MySym, owl:TransitiveProperty .

# Component 1 (chain of 7 nodes; n6 arrives via subKnows and n7 arrives even later via
# subSubKnows after ex:knows already received its first symmetry certificate)
ex:n1 ex:knows ex:n2 .
ex:n2 ex:knows ex:n3 .
ex:n3 ex:knows ex:n4 .
ex:n5 ex:knows ex:n4 .
ex:n6 ex:subKnows ex:n5 .
ex:n7 ex:subSubKnows ex:n6 .

# Component 2 (2 nodes)
ex:a ex:knows ex:b .

# Component 3 (isolated self-loop)
ex:solo ex:knows ex:solo .

# Symmetric+transitive property with a literal object: prp-symp has notLiteral(?y),
# so the literal must never become a subject.
ex:x1 ex:litSymTrp ex:x2 .
ex:x2 ex:litSymTrp "plain" .

# Symmetric+transitive property that starts literal-free (receives a symmetry certificate)
# and later receives a literal edge via subPropertyOf.
ex:ll1 ex:lateLit ex:ll2 .
ex:ll2 ex:subLateLit "late" .

# Transitive property whose owl:SymmetricProperty type is derived in a later iteration.
ex:ls1 ex:lateSym ex:ls2 .
ex:ls2 ex:lateSym ex:ls3 .

# Symmetric-only property (must still be closed by prp-symp)
ex:c1 ex:collab ex:c2 .
ex:c2 ex:collab ex:c3 .

# Transitive-only property (must NOT become symmetric)
ex:p1 ex:partOf ex:p2 .
ex:p2 ex:partOf ex:p3 .
"#;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            ttl.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    // Hold `same_as_compression` fixed across both arms so the differential test
    // isolates `closure_operators`.
    let run = |closures: bool| -> BTreeSet<String> {
        let (triples, _) = infer(
            store.snapshot(),
            &Profile::OwlRl,
            &ReasonOptions {
                closure_operators: closures,
                same_as_compression: false,
                threads: Some(2),
                ..ReasonOptions::default()
            },
        )
        .unwrap();
        triples
            .into_iter()
            .map(|t| format!("{} {} {}", t.subject, t.predicate, t.object))
            .collect()
    };

    let want = run(false);
    let got = run(true);
    let missing: Vec<_> = want.difference(&got).take(10).collect();
    let extra: Vec<_> = got.difference(&want).take(10).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "closure mismatch: missing={missing:?}, extra={extra:?}"
    );

    // Verify all 7*7 = 49 pairs in component 1 exist (as base or inferred):
    // Component 1: 49 - 4 base = 45; Component 2: 4 - 1 base = 3; Component 3: 1 - 1 base = 0.
    let knows_inferred = got
        .iter()
        .filter(|s| {
            s.split_whitespace()
                .nth(1)
                .is_some_and(|p| p == "<http://ex.org/knows>")
        })
        .count();
    assert_eq!(knows_inferred, 48);
    // Late-arriving node n7 must connect symmetrically to n1.
    assert!(got.contains("<http://ex.org/n1> <http://ex.org/knows> <http://ex.org/n7>"));
    assert!(got.contains("<http://ex.org/n7> <http://ex.org/knows> <http://ex.org/n1>"));
    // Late-derived symmetry on ex:lateSym must close all 3*3 = 9 pairs.
    assert!(got.contains("<http://ex.org/ls3> <http://ex.org/lateSym> <http://ex.org/ls1>"));
    // Late-arriving literal on ex:lateLit derives ll1->late without making "late" a subject.
    assert!(got.contains("<http://ex.org/ll1> <http://ex.org/lateLit> \"late\""));
    assert!(
        !got.iter()
            .any(|s| s.starts_with("\"late\" <http://ex.org/lateLit>"))
    );
    // Transitive-only ex:partOf must derive p1->p3 but NOT p2->p1.
    assert!(got.contains("<http://ex.org/p1> <http://ex.org/partOf> <http://ex.org/p3>"));
    assert!(!got.contains("<http://ex.org/p2> <http://ex.org/partOf> <http://ex.org/p1>"));
    // Symmetric-only ex:collab must derive c2->c1 and c3->c2 but NOT c1->c3.
    assert!(got.contains("<http://ex.org/c2> <http://ex.org/collab> <http://ex.org/c1>"));
    assert!(!got.contains("<http://ex.org/c1> <http://ex.org/collab> <http://ex.org/c3>"));
    // Literal object must never become subject, while x1->plain IS derived via transitivity.
    assert!(got.contains("<http://ex.org/x1> <http://ex.org/litSymTrp> \"plain\""));
    assert!(
        !got.iter()
            .any(|s| s.starts_with("\"plain\" <http://ex.org/litSymTrp>"))
    );
}

/// A 1-pair closure batch that fits in existing spare row/shard capacity succeeds with
/// tight headroom (24 bytes for the single buffered triple, strictly below the old
/// 32-byte preflight) instead of being falsely rejected by memory preflight.
#[test]
fn tight_headroom_one_pair_batch_succeeds_in_spare_capacity() {
    use crate::terms::Terms;
    use sparkles_core::store::{Store, StoreOptions};

    let q = 7u64;

    // Transitive: 1 -> 2, 2 -> 3 => 1 missing pair (1, q, 3).
    {
        let mut g = Graph::with_capacity(64);
        g.add_batch([[1, q, 2], [2, q, 3]]);
        // Small limit so `Budget::step == 0` and accounting is byte-exact, with ample
        // setup room for `Local::scan`'s builder; a ballast then trims headroom right
        // before `transitive` to `work_bytes + 24` so the preflight sees exactly 24 B.
        let budget = Budget::new(Some(g.heap_bytes() + 4096));
        g.set_budget(&budget).unwrap();
        let mut poll = Poll::new(None);
        let local = Local::scan(&g, q, g.len(), &budget, &mut poll).unwrap();
        let n = local.ids.len();
        let ncomp = 3usize;
        let work_bytes = n * 4 * size_of::<u32>()
            + ncomp * (4 * size_of::<u32>() + size_of::<usize>() + size_of::<Vec<u32>>());
        let ballast_bytes = budget
            .available()
            .checked_sub(work_bytes + size_of::<Triple>())
            .expect("setup budget covers work + 24 B");
        let _ballast = Held::try_new(&budget, ballast_bytes).unwrap();
        assert_eq!(budget.available(), work_bytes + size_of::<Triple>());

        let mut sink = Sink::new(&mut g, &budget, 0, 1);
        local
            .transitive(q, false, &mut sink, None)
            .expect("1-pair transitive batch in spare capacity must fit with 24 B headroom");
        drop(local);
        assert_eq!(sink.finish().expect("finish fits after scratch drop"), 1);
        assert!(g.position(&[1, q, 3]).is_some());
    }

    // Equivalence: 1 -> 2, 1 -> 1, 2 -> 2 => 1 missing pair (2, q, 1).
    {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let mut g = Graph::with_capacity(64);
        g.add_batch([[1, q, 2], [1, q, 1], [2, q, 2]]);
        let budget = Budget::new(Some(g.heap_bytes() + 4096));
        g.set_budget(&budget).unwrap();
        let mut poll = Poll::new(None);
        let local = Local::scan(&g, q, g.len(), &budget, &mut poll).unwrap();
        let n = local.ids.len();
        let work_bytes = (n * 5 + 1) * size_of::<u32>();
        let ballast_bytes = budget
            .available()
            .checked_sub(work_bytes + size_of::<Triple>())
            .expect("setup budget covers work + 24 B");
        let _ballast = Held::try_new(&budget, ballast_bytes).unwrap();
        assert_eq!(budget.available(), work_bytes + size_of::<Triple>());

        let mut sink = Sink::new(&mut g, &budget, 0, 1);
        let ok = local
            .equivalence(q, false, &terms, &mut sink, None)
            .expect("1-pair equivalence batch in spare capacity must fit with 24 B headroom");
        assert!(ok);
        drop(local);
        assert_eq!(sink.finish().expect("finish fits after scratch drop"), 1);
        assert!(g.position(&[2, q, 1]).is_some());
    }
}

/// A literal-bearing symmetric+transitive predicate that falls back to directed
/// transitive closure must not be rescanned on subsequent unrelated rounds, and must
/// still re-evaluate when it gains a new edge.
#[test]
fn literal_bearing_symmetric_transitive_predicate_not_rescanned_on_unrelated_rounds() {
    use crate::budget::WorkingWarnings;
    use crate::engine::compile;
    use crate::parser::parse_rules;
    use crate::terms::Terms;
    use oxrdf::{Literal as RdfLiteral, NamedNode, Term};
    use sparkles_core::store::{Store, StoreOptions};

    let store = Store::in_memory(StoreOptions::default());
    let budget = Budget::unlimited();
    let terms = Terms::new_in(store.snapshot(), &budget).unwrap();
    let rules_src = "
        [prp-trp: (?p rdf:type owl:TransitiveProperty), (?x ?p ?y), (?y ?p ?z) -> (?x ?p ?z)]
        [prp-symp: (?p rdf:type owl:SymmetricProperty), (?x ?p ?y), notLiteral(?y) -> (?y ?p ?x)]
    ";
    let parsed = parse_rules(rules_src).unwrap();
    let mut warnings = WorkingWarnings::new(&budget);
    let rules = compile(&parsed, &terms, &mut warnings).unwrap();
    let mut closures = Closures::detect(&rules, &terms, None, None)
        .unwrap()
        .expect("prp-trp operator detected");

    let id = |iri: &str| {
        terms
            .id_for(&Term::NamedNode(NamedNode::new_unchecked(iri)))
            .unwrap()
    };
    let rdf_type = id("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let owl_sym = id("http://www.w3.org/2002/07/owl#SymmetricProperty");
    let owl_trp = id("http://www.w3.org/2002/07/owl#TransitiveProperty");
    let q = id("http://ex.org/litSymTrp");
    let other = id("http://ex.org/other");
    let x0 = id("http://ex.org/x0");
    let x1 = id("http://ex.org/x1");
    let x2 = id("http://ex.org/x2");
    let u1 = id("http://ex.org/u1");
    let u2 = id("http://ex.org/u2");
    let lit = terms
        .id_for(&Term::Literal(RdfLiteral::new_simple_literal("plain")))
        .unwrap();

    let mut g = Graph::try_with_capacity(0, &budget).unwrap();
    g.add_batch([
        [q, rdf_type, owl_sym],
        [q, rdf_type, owl_trp],
        [x1, q, x2],
        [x2, q, lit],
    ]);

    // Round 1: walks `q` once, falls back to directed transitive, derives x1 -> "plain".
    let s1 = closures
        .step(
            &mut g,
            &terms,
            &budget,
            None,
            (usize::MAX, usize::MAX),
            &rules,
        )
        .unwrap();
    assert_eq!(s1.added, 1);
    assert!(g.position(&[x1, q, lit]).is_some());
    assert!(g.position(&[lit, q, x2]).is_none());
    let walks_after_round_1 = closures.stats().walks;
    assert_eq!(walks_after_round_1, 1);

    // Round 2: an unrelated triple arrives; `q` must NOT be rescanned.
    g.add_batch([[u1, other, u2]]);
    let s2 = closures
        .step(
            &mut g,
            &terms,
            &budget,
            None,
            (usize::MAX, usize::MAX),
            &rules,
        )
        .unwrap();
    assert_eq!(s2.added, 0);
    assert_eq!(
        closures.stats().walks,
        walks_after_round_1,
        "unchanged literal-bearing predicate must not be rescanned on unrelated rounds"
    );

    // Round 3: `q` gains a new edge x0 -> x1; `q` re-evaluates and derives x0 -> x2 and x0 -> "plain".
    g.add_batch([[x0, q, x1]]);
    let s3 = closures
        .step(
            &mut g,
            &terms,
            &budget,
            None,
            (usize::MAX, usize::MAX),
            &rules,
        )
        .unwrap();
    assert_eq!(s3.added, 2);
    assert_eq!(closures.stats().walks, walks_after_round_1 + 1);
    assert!(g.position(&[x0, q, x2]).is_some());
    assert!(g.position(&[x0, q, lit]).is_some());
}

/// Quadratic symmetric+transitive closure fails cleanly with `MemoryLimitExceeded`
/// instead of allocating unboundedly when the closure exceeds `max_memory`.
#[test]
fn quadratic_symmetric_transitive_closure_respects_memory_cap() {
    use crate::{MemoryLimitExceeded, Profile, ReasonOptions, infer};
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write as _;

    // 400-node chain on a symmetric+transitive property -> 160,000 closure pairs
    // (>= 5.12 MiB minimum derived-tier storage).
    let mut nt = String::from(
        "<http://ex.org/knows> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#SymmetricProperty> .\n\
         <http://ex.org/knows> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#TransitiveProperty> .\n",
    );
    for i in 0..399 {
        writeln!(
            nt,
            "<http://ex.org/p{i}> <http://ex.org/knows> <http://ex.org/p{}> .",
            i + 1
        )
        .unwrap();
    }

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();

    // Tight 2 MiB budget must return MemoryLimitExceeded cleanly.
    let err = infer(
        store.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_memory: Some(2 << 20),
            max_inferred: usize::MAX,
            threads: Some(2),
            ..ReasonOptions::default()
        },
    )
    .expect_err("2 MiB cap must refuse 160k-triple symmetric+transitive closure");
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded, got: {err:#}"
    );

    // Ample 256 MiB budget succeeds and produces all 400*400 - 399 = 159,601 inferred knows pairs.
    let (triples, report) = infer(
        store.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_memory: Some(256 << 20),
            max_inferred: usize::MAX,
            threads: Some(2),
            ..ReasonOptions::default()
        },
    )
    .expect("256 MiB cap must admit 160k-triple closure");
    assert!(
        report.peak_bytes <= (256 << 20),
        "peak_bytes {} exceeded 256 MiB cap",
        report.peak_bytes
    );
    let knows_count = triples
        .iter()
        .filter(|t| t.predicate.as_str() == "http://ex.org/knows")
        .count();
    assert_eq!(knows_count, 400 * 400 - 399);
}

/// A bounded miss may cause overdeletion, but it cannot populate a partial
/// component or certify a self-pair without a cycle.
#[test]
fn demanded_reachability_keeps_cutoffs_and_cycles_distinct() {
    let budget = Budget::new(Some(8 << 20));
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let terms = Terms::new(store.snapshot());
    let mut g = Graph::default();
    let n = MAX_PROBE_STEPS as u64 + 2;
    let q = n + 10;
    let mut edges: Vec<_> = (1..n).map(|i| [i, q, i + 1]).collect();
    edges.extend([[n + 1, q, n + 2], [n + 2, q, n + 1]]);
    g.try_add_batch(edges).unwrap();
    for row in 0..g.len() {
        g.set_flag_with(row, true, false).unwrap();
    }
    let mode = |reverse| BaseReach {
        irreflexive: false,
        reverse,
        components: parking_lot::RwLock::new((FxHashMap::default(), Held::new(&budget))),
    };
    let mut scratch = ReachScratch::new(&budget);
    let mut proves = |reach: &BaseReach, x, z| {
        reach
            .proves([x, q, z], &g, &terms, &mut scratch, None, &mut |_| Ok(()))
            .unwrap()
    };
    let directed = mode(None);
    assert!(!proves(&directed, 1, n));
    assert!(proves(&directed, 2, n));
    assert!(!proves(&directed, n - 1, n - 1));
    assert!(proves(&directed, n + 1, n + 1));
    let symmetric = mode(Some(false));
    assert!(!proves(&symmetric, 1, n));
    assert!(symmetric.components.read().0.is_empty());
    assert!(proves(&symmetric, n, n - 1));
    assert!(symmetric.components.read().0.is_empty());
    assert!(proves(&symmetric, n + 1, n + 2));
    assert_eq!(symmetric.components.read().0.len(), 2);
    assert!(!proves(&symmetric, n + 2, n));
}

#[test]
fn guarded_demand_checks_only_matching_seeds_before_the_watermark() {
    let budget = Budget::unlimited();
    let mut g = Graph::default();
    g.try_add_batch(vec![
        [3, 7, 42],
        [1, 7, 42],
        [3, 7, 43],
        [2, 7, 99],
        [5, 8, 9],
        [3, 8, 9],
        [1, 8, 9],
    ])
    .unwrap();
    let mut seed = Seeded {
        m: 7,
        fixed: vec![(2, 42)],
        end: None,
        p_at: Some(0),
        mm: None,
    };
    let op = Op {
        rules: vec![0],
        over: Over::Guarded(8, 9),
        shape: Shape::Transitive,
        irreflexive: false,
        marks: FxHashMap::default(),
        off: false,
        kept: None,
        seeded: None,
        conds: vec![],
        lists: None,
        guarded_sym: None,
    };
    let select = |s: &Seeded, hi| {
        let mut poll = Poll::new(None);
        let f = s.facts(&g, hi, &budget, &mut poll).unwrap();
        op.predicates(&g, hi, Some(&f), &budget, &mut poll)
            .unwrap()
            .0
    };
    assert_eq!(select(&seed, 7), [1, 3]);
    seed.fixed = vec![(0, 3)];
    assert!(select(&seed, 5).is_empty());
    assert_eq!(select(&seed, 6), [3]);
    seed.fixed.push((2, 99));
    assert!(select(&seed, 7).is_empty());
    assert_eq!(budget.used(), 0);
}

#[test]
fn unflagged_clique_never_proves_its_own_edges() {
    let budget = Budget::unlimited();
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let terms = Terms::new(store.snapshot());
    let mut g = Graph::default();
    g.try_add_batch((1..5000).map(|i| [0, 7, i])).unwrap();
    let mode = BaseReach {
        irreflexive: false,
        reverse: Some(false),
        components: parking_lot::RwLock::new((FxHashMap::default(), Held::new(&budget))),
    };
    let mut visits = 0;
    let mut scratch = ReachScratch::new(&budget);
    assert!(
        !mode
            .proves([0, 7, 1], &g, &terms, &mut scratch, None, &mut |n| {
                visits += n;
                Ok(())
            })
            .unwrap()
    );
    assert_eq!(visits, 1);
    assert!(mode.components.read().0.is_empty());
}

#[test]
fn excluded_predicate_blocks_still_poll_raw_rows() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::Store;
    use std::fmt::Write;

    let store = Store::in_memory(Default::default());
    let mut nq = String::from("<urn:a> <urn:other> <urn:b> <urn:included> .\n");
    let rows = 2 * BLOCK_ROWS + 13;
    for i in 0..rows {
        writeln!(nq, "<urn:s{i}> <urn:p> <urn:o> <urn:excluded> .").unwrap();
    }
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    let snap = store.snapshot();
    let q = snap.lookup_iri("urn:p").unwrap().0;
    let o = snap.lookup_iri("urn:o").unwrap().0;
    let included = snap.lookup_iri("urn:included").unwrap();
    let base = Arc::new(Base::new(snap, &[included]).unwrap());
    assert!(base.blocks(None, Some(q), None) > 1);
    let g = Graph::with_base(base);
    let budget = Budget::unlimited();
    let cancel = AtomicBool::new(false);
    let mut poll = Poll::new(Some(&cancel));
    let local = Local::scan(&g, q, g.len(), &budget, &mut poll).unwrap();
    assert!(local.ids.is_empty());
    drop(local);
    // Even the rejected tail advances the shared row counter.
    assert_eq!(poll.steps, (rows - 1) % POLL_EVERY);
    cancel.store(true, Ordering::Relaxed);
    let result = Local::scan(&g, q, g.len(), &budget, &mut poll);
    assert!(matches!(result, Err(e) if e.to_string().contains("cancelled")));
    // The block check runs before the next 32-row interval expires.
    assert_eq!(poll.steps, (rows - 1) % POLL_EVERY);
    // The bound guard scan also polls even when no triple reaches its visitor.
    let mut poll = Poll::new(Some(&cancel));
    let result = poll.scan_base(g.base().unwrap(), q, Some(o), |_| unreachable!());
    assert!(matches!(result, Err(e) if e.to_string().contains("cancelled")));
    assert_eq!(budget.used(), 0);
}
