use super::*;

fn rows(c: Cands<'_>) -> Vec<u32> {
    c.iter().collect()
}

#[test]
fn terminal_export_preserves_live_rows_and_equality_probes() {
    for equality in [false, true] {
        let budget = Budget::unlimited();
        let mut graph = Graph::try_with_capacity(0, &budget).unwrap();
        graph
            .try_add_batch((0..1024).map(|i| [i, 8, i + 1]))
            .unwrap();
        graph.kill(&[10, 8, 11]).unwrap();
        if equality {
            let mut eq =
                crate::equiv::EquivTable::new(9, true, FxHashSet::default(), &budget).unwrap();
            eq.union(1, 2049).unwrap();
            graph.set_equiv(Some(eq));
        }
        let before = graph.live_facts().collect::<Vec<_>>();
        let prior = graph.heap_bytes();
        graph.prepare_terminal_export().unwrap();
        assert!(graph.heap_bytes() < prior);
        assert!(graph.live_facts().eq(before));
        if equality {
            assert!(graph.position(&[1, 8, 2]).is_some());
            assert!(graph.position(&[10, 8, 11]).is_none());
        }
    }
}

/// Growing a graph fact by fact from nothing charges each buffer once while it is
/// resized and not again after: the peak stays near the final heap, plus the keyed
/// entries of 16 bytes per new fact that sorting the batch's runs holds for a moment.
#[test]
fn add_rows_charges_the_final_buffers() {
    let b = Budget::unlimited();
    let mut g = Graph::try_with_capacity(0, &b).unwrap();
    g.try_add_batch((0..100_000u64).map(|i| [i, 1, i + 7]))
        .unwrap();
    assert!(
        b.peak() * 10 <= g.heap_bytes() * 19,
        "peak {} over 1.9 times the heap {}",
        b.peak(),
        g.heap_bytes()
    );
}

/// The rows of a relation that deletions kill and a compaction then drops from the
/// relation's list of ids still count as relation rows, from any id on, and never as
/// inferred triples, and hidden rows likewise stay hidden rows.
#[test]
fn compacted_rows_keep_their_kind() {
    let b = Budget::unlimited();
    let mut g = Graph::try_with_capacity(0, &b).unwrap();
    g.set_relations();
    let key = crate::ir::lower::key(crate::ir::RelId(0));
    let magic = 2u64;
    g.set_hidden(Arc::new([magic].into_iter().collect()));
    let rows: Vec<Triple> = (0..100u64).map(|i| [i + 10, key, i + 1000]).collect();
    let hidden: Vec<Triple> = (0..100u64).map(|i| [i + 10, magic, i + 1000]).collect();
    g.try_add_batch(rows.iter().copied()).unwrap();
    g.try_add_batch(hidden.iter().copied()).unwrap();
    g.try_add_batch((0..10u64).map(|i| [i + 10, 1, i + 7]))
        .unwrap();
    for t in rows[..60].iter().chain(&hidden[..60]) {
        assert!(g.kill(t).unwrap());
    }
    // the next batch of each predicate compacts its dead facts out of the lists of ids,
    // with no delta of a run to protect
    g.set_compaction_floor(u32::MAX);
    g.try_add_batch([[5000, key, 5001], [5000, magic, 5001]])
        .unwrap();
    let len = g.len();
    assert_eq!(
        g.count_p(key, 0, len),
        41,
        "the compaction dropped the dead rows"
    );
    assert_eq!(g.count_p(magic, 0, len), 41);
    assert_eq!(g.relation_rows(0), 101);
    assert_eq!(g.hidden_rows(0), 101);
    assert_eq!(g.inferred_since(0), 10);
    assert_eq!(g.facts_since(0), 111);
    // from an id within the dropped rows: rows 50 to 99 and the last batch's row
    assert_eq!(g.relation_rows(50), 51);
    assert_eq!(g.hidden_rows(150), 51);
    assert_eq!(g.inferred_since(50), 10);
    // from the last batch on, which no compaction reached
    assert_eq!(g.relation_rows(210), 1);
    assert_eq!(g.inferred_since(210), 0);
}

/// Room made ahead is charged, later facts fit it without growing the buffers, and
/// a reservation the budget refuses fails without a charge.
#[test]
fn reserved_rows_are_charged() {
    let b = Budget::unlimited();
    let mut g = Graph::try_with_capacity(0, &b).unwrap();
    g.try_add_batch((0..10_000u64).map(|i| [i, 1, i + 7]))
        .unwrap();
    g.try_reserve_rows(1_000, 5_000).unwrap();
    let cap = g.tier.capacity();
    assert!(cap - g.tier.count() >= 5_000);
    assert!(b.used() >= cap * ROW + 5_000 * size_of::<u32>());
    let shards: Vec<usize> = g.index.iter().map(|t| t.capacity()).collect();
    g.try_add_batch((0..1_000u64).map(|i| [i, 2, i + 7]))
        .unwrap();
    assert_eq!(g.tier.capacity(), cap);
    assert_eq!(
        g.index.iter().map(|t| t.capacity()).collect::<Vec<_>>(),
        shards
    );
    // enough room already: nothing changes
    let used = b.used();
    g.try_reserve_rows(1_000, 5_000).unwrap();
    assert_eq!((g.tier.capacity(), b.used()), (cap, used));

    let tight = Budget::new(Some(4 << 20));
    let mut g = Graph::try_with_capacity(0, &tight).unwrap();
    g.try_add_batch((0..10_000u64).map(|i| [i, 1, i + 7]))
        .unwrap();
    let used = tight.used();
    assert!(g.try_reserve_rows(1 << 20, 1 << 20).is_err());
    assert!(
        tight.used() <= used,
        "{} after the refusal, {used} before",
        tight.used()
    );
    assert!(tight.peak() <= 4 << 20);
}

#[test]
fn ranges_and_indexes() {
    let mut g = Graph::default();
    assert!(g.add([1, 10, 2]));
    assert!(!g.add([1, 10, 2]));
    assert_eq!(g.add_batch([[1, 10, 3], [2, 11, 3], [1, 10, 3]]), 2);
    assert_eq!(g.len(), 3);
    assert_eq!(rows(g.cands(Some(1), Some(10), None, 0, 3)), [0, 1]);
    assert_eq!(rows(g.cands(Some(1), Some(10), None, 1, 3)), [1]);
    assert_eq!(g.cands(None, Some(10), Some(3), 0, 1).len(), 0);
    assert_eq!(rows(g.cands(Some(2), Some(11), Some(3), 0, 3)), [2]);
    assert_eq!(g.cands(Some(2), Some(11), Some(3), 0, 2).len(), 0);
    // without the order by subject the access falls back to a range scan
    assert_eq!(g.cands(Some(1), None, None, 0, 3).len(), 3);
    g.ensure_s_index();
    assert_eq!(rows(g.cands(Some(1), None, None, 0, 3)), [0, 1]);
    g.add([1, 12, 4]);
    assert_eq!(rows(g.cands(Some(1), None, None, 0, 4)), [0, 1, 3]);
    // two runs hold the facts of predicate 10, with one subject between them
    assert_eq!(g.pstats(10), (1, 2));
    assert_eq!(g.count_p(10, 1, 4), 1);
    assert_eq!(
        g.facts().collect::<Vec<_>>(),
        [[1, 10, 2], [1, 10, 3], [2, 11, 3], [1, 12, 4]]
    );
}

#[test]
fn dead_rows() {
    let mut g = Graph::default();
    g.add_batch([[1, 10, 2], [1, 10, 3]]);
    assert!(g.kill(&[1, 10, 2]).unwrap());
    assert!(!g.kill(&[1, 10, 2]).unwrap());
    assert!(!g.alive(0) && g.alive(1));
    assert_eq!(g.position(&[1, 10, 2]), None);
    assert_eq!(g.objects(&mut Memo::default(), 1, 10, 2).unwrap(), [3]);
    // added again as a new fact
    assert!(g.add([1, 10, 2]));
    assert_eq!(g.position(&[1, 10, 2]), Some(2));
    assert_eq!(g.objects(&mut Memo::default(), 1, 10, 3).unwrap(), [3, 2]);
    assert_eq!((g.live(), g.dead_rows()), (2, 1));
    assert!(!g.flagged(2));
    g.set_flag_with(2, true, true).unwrap();
    assert!(g.flagged(2) && !g.flagged(1));
}

#[test]
fn lists() {
    let (first, rest, nil) = (100, 101, 102);
    let mut g = Graph::default();
    g.add_batch([
        [1, first, 7],
        [1, rest, 2],
        [2, first, 8],
        [2, rest, nil],
        [5, first, 9],
        [5, rest, 5],
    ]);
    let m = &mut Memo::default();
    assert_eq!(
        g.list(m, 1, first, rest, nil, g.len()).unwrap(),
        Some(vec![7, 8])
    );
    assert_eq!(
        g.list(m, nil, first, rest, nil, g.len()).unwrap(),
        Some(vec![])
    );
    assert_eq!(
        g.list(m, 5, first, rest, nil, g.len()).unwrap(),
        None,
        "cycle"
    );
    assert_eq!(
        g.list(m, 3, first, rest, nil, g.len()).unwrap(),
        None,
        "not a list"
    );
}

/// A merge in parallel gives the ids of a merge on one thread, and the same
/// candidates for every probe.
#[test]
fn merge_matches_sequential() {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D) % 5000
    };
    let mut outs: Vec<Vec<Triple>> = Vec::new();
    for _ in 0..40 {
        outs.push((0..3000).map(|_| [next(), next() % 7, next()]).collect());
    }
    let mut a = Graph::default();
    a.add_batch([[1, 2, 3], outs[3][5]]);
    let mut b = Graph::default();
    b.add_batch([[1, 2, 3], outs[3][5]]);
    b.ensure_s_index();
    a.add_batch(outs.iter().flatten().copied());
    assert!(
        b.merge(outs.clone(), Held::new(&Budget::unlimited()))
            .unwrap()
            > PAR_MIN
    );
    assert_eq!(a.facts().collect::<Vec<_>>(), b.facts().collect::<Vec<_>>());
    for t in a.facts() {
        assert_eq!(a.position(&t), b.position(&t));
    }
    let sorted = |c: Cands<'_>| {
        let mut v = rows(c);
        v.sort_unstable();
        v
    };
    for p in 0..7 {
        assert_eq!(
            sorted(a.cands(None, Some(p), None, 0, a.len())),
            sorted(b.cands(None, Some(p), None, 0, b.len()))
        );
        assert_eq!(a.count_p(p, 0, a.len()), b.count_p(p, 0, b.len()));
        for s in 0..50 {
            assert_eq!(
                sorted(a.cands(Some(s), Some(p), None, 0, a.len())),
                sorted(b.cands(Some(s), Some(p), None, 0, b.len()))
            );
            assert_eq!(
                sorted(a.cands(None, Some(p), Some(s), 0, a.len())),
                sorted(b.cands(None, Some(p), Some(s), 0, b.len()))
            );
        }
    }
    a.ensure_s_index();
    for s in 0..50 {
        assert_eq!(
            sorted(a.cands(Some(s), None, None, 0, a.len())),
            sorted(b.cands(Some(s), None, None, 0, b.len()))
        );
    }
    // the charge follows the heap
    assert_eq!(b.held.bytes(), b.heap_bytes());
}

/// The probes of a graph built by several merges, whose orders hold several runs
/// and compact, give the facts a set of the same triples gives.
#[test]
fn runs_and_compactions_keep_every_probe() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut g = Graph::default();
    let mut all: Vec<Triple> = Vec::new();
    let mut bounds = vec![0u32];
    for round in 0..30 {
        let n = 1 + (next() % 3000) as usize;
        let batch: Vec<Triple> = (0..n)
            .map(|_| [next() % 400, next() % 5, next() % 400])
            .collect();
        // every other round is like an engine run: everything before it may compact
        if round % 2 == 0 {
            g.set_compaction_floor(u32::MAX);
        }
        g.add_batch(batch.iter().copied());
        for t in batch {
            if !all.contains(&t) {
                all.push(t);
            }
        }
        bounds.push(g.len());
        if round % 7 == 3 {
            let victim = all[(next() as usize) % all.len()];
            g.kill(&victim).unwrap();
        }
        assert_eq!(g.len() as usize, all.len());
    }
    let live: Vec<(u32, Triple)> = (0..g.len())
        .filter(|&r| g.alive(r))
        .map(|r| (r, g.triple(r)))
        .collect();
    let check = |g: &Graph, s: Option<u64>, p: Option<u64>, o: Option<u64>, lo: u32, hi: u32| {
        let mut want: Vec<u32> = live
            .iter()
            .filter(|(r, t)| {
                *r >= lo
                    && *r < hi
                    && s.is_none_or(|x| x == t[0])
                    && p.is_none_or(|x| x == t[1])
                    && o.is_none_or(|x| x == t[2])
            })
            .map(|x| x.0)
            .collect();
        want.sort_unstable();
        let mut got: Vec<u32> = g
            .cands(s, p, o, lo, hi)
            .iter()
            .filter(|&r| g.alive(r))
            .filter(|&r| {
                let t = g.triple(r);
                s.is_none_or(|x| x == t[0])
                    && p.is_none_or(|x| x == t[1])
                    && o.is_none_or(|x| x == t[2])
            })
            .collect();
        got.sort_unstable();
        assert_eq!(got, want, "pattern {s:?} {p:?} {o:?} in [{lo}, {hi})");
    };
    for p in 0..5u64 {
        for &(lo, hi) in &[
            (0, g.len()),
            (bounds[10], bounds[20]),
            (bounds[29], g.len()),
            (7, 4000),
        ] {
            check(&g, None, Some(p), None, lo, hi);
            for s in (0..400).step_by(37) {
                check(&g, Some(s), Some(p), None, lo, hi);
                check(&g, None, Some(p), Some(s), lo, hi);
                check(&g, Some(s), Some(p), Some(s + 1), lo, hi);
            }
        }
        assert_eq!(
            g.count_p(p, bounds[10], bounds[20]),
            live.iter()
                .filter(|(r, t)| t[1] == p && *r >= bounds[10] && *r < bounds[20])
                .count()
                + g.facts()
                    .enumerate()
                    .filter(|(r, t)| t[1] == p
                        && (*r as u32) >= bounds[10]
                        && (*r as u32) < bounds[20]
                        && !g.alive(*r as u32))
                    .count()
        );
    }
    g.ensure_s_index();
    g.ensure_index(false, false).unwrap();
    for s in (0..400).step_by(23) {
        check(&g, Some(s), None, None, 0, g.len());
        check(&g, None, None, Some(s), 0, g.len());
        check(&g, Some(s), None, Some(s), bounds[5], bounds[25]);
    }
    assert_eq!(g.held.bytes(), g.heap_bytes());
}

/// F16 review finding F6: the candidates of an identity rule are all facts of the
/// base tier. The cache of base facts that merges found keeps a fixed size however
/// many there are, and a fact it forgot is still found in the base tier, so repeated
/// merges add nothing to the derived tier, with one input graph or two.
#[test]
fn f16_identity_rule_membership_cache_bound() {
    use sparkles_core::id::Id;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    const N: usize = 20_000;
    let mut nq = String::new();
    for i in 0..N {
        nq.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{}> .\n", i % 97));
        if i % 3 == 0 {
            nq.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{}> <urn:g> .\n", i % 97));
        }
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    let snap = store.snapshot();
    let g2 = snap.lookup_iri("urn:g").unwrap();
    for graphs in [vec![Id::DEFAULT_GRAPH], vec![Id::DEFAULT_GRAPH, g2]] {
        let base = Arc::new(Base::new(snap.clone(), &graphs).unwrap());
        let mut all = Vec::new();
        base.for_each(None, None, None, |t| {
            all.push(t);
            true
        })
        .unwrap();
        assert_eq!(all.len(), N);
        let mut g = Graph::with_base(base);
        for round in 0..3 {
            let new = g
                .merge(vec![all.clone()], Held::new(&Budget::unlimited()))
                .unwrap();
            assert_eq!(new, 0, "round {round}");
            let cached: usize = g.in_base.iter().map(|s| s.len()).sum();
            assert!(
                cached <= SHARDS * IN_BASE_SHARD,
                "{cached} cached base facts"
            );
            let cap: usize = g.in_base.iter().map(|s| s.capacity()).sum();
            assert!(
                cap <= SHARDS * table_capacity(IN_BASE_SHARD),
                "capacity {cap}"
            );
            assert_eq!(g.derived_len(), 0);
        }
        assert!(all.iter().all(|t| g.contains(t)));
        assert!(g.heap_bytes() < 2 << 20, "{} bytes", g.heap_bytes());
    }
}

/// P3-5 of the follow-up's review: after [`Graph::set_base`] the distinct-count
/// estimates follow the new base tier's size, not the size the graph was made with.
#[test]
fn f16_estimates_follow_the_new_base() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:s0> <urn:p> <urn:o0> .\n".to_vec(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    let graphs = [sparkles_core::id::Id::DEFAULT_GRAPH];
    let mut g = Graph::with_base(Arc::new(Base::new(store.snapshot(), &graphs).unwrap()));
    let before = (g.distinct_subjects(), g.distinct_objects());
    let mut u = String::from("INSERT DATA {");
    for i in 1..4_000 {
        u.push_str(&format!(" <urn:s{i}> <urn:p> <urn:o{i}> ."));
    }
    u.push('}');
    sparkles_core::sparql::update::update(
        &store,
        &u,
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    g.set_base(Arc::new(Base::new(store.snapshot(), &graphs).unwrap()))
        .unwrap();
    assert_eq!(before, (1, 1));
    assert_eq!((g.offset(), g.fact_count()), (BASE_IDS, 4_000));
    assert_eq!(
        (g.distinct_subjects(), g.distinct_objects()),
        (1_000, 1_000)
    );
}

/// The last row ids are given out and the next fact is refused, before anything is added
/// or prepared, on each path that adds facts.
#[test]
fn exhausted_row_ids_are_refused_before_a_fact_is_added() {
    let budget = Budget::unlimited();
    let near_the_end = || {
        let mut g = Graph::try_with_capacity(0, &budget).unwrap();
        g.tier.set_offset(u32::MAX - 3);
        g
    };
    let facts: Vec<Triple> = (0..4).map(|i| [i, 27, i + 1]).collect();
    let exhausted = |e: anyhow::Error| {
        assert!(e.to_string().contains("row id space exhausted"), "{e:#}");
        assert!(!e.is::<crate::MemoryLimitExceeded>());
    };
    let full = |g: &Graph| {
        assert_eq!((g.len(), g.live()), (u32::MAX, 3));
        assert_eq!(
            rows(g.cands(None, Some(27), None, 0, u32::MAX)),
            [u32::MAX - 3, u32::MAX - 2, u32::MAX - 1]
        );
    };

    for strict in [true, false] {
        let mut g = near_the_end();
        assert_eq!(
            g.add_batch_with(facts[..3].iter().copied(), strict)
                .unwrap(),
            3
        );
        full(&g);
        // a fact the graph holds needs no id
        assert_eq!(g.add_batch_with([facts[1]], strict).unwrap(), 0);
        exhausted(g.add_batch_with([facts[3]], strict).unwrap_err().into());
        full(&g);
    }

    let mut g = near_the_end();
    let used = budget.used();
    let mut check = || anyhow::Ok(());
    exhausted(
        g.prepare_batch(&facts, None, None, "", &mut check)
            .err()
            .unwrap(),
    );
    assert_eq!((g.derived_len(), budget.used()), (0, used));
    let batch = g
        .prepare_batch(&facts[..3], None, None, "", &mut check)
        .unwrap();
    g.commit_batch(&facts[..3], batch);
    full(&g);
    exhausted(
        g.prepare_batch(&facts[3..], None, None, "", &mut check)
            .err()
            .unwrap(),
    );

    let mut g = near_the_end();
    exhausted(
        g.append_unique_unindexed(&facts, Held::new(&budget))
            .unwrap_err(),
    );
    assert_eq!(g.derived_len(), 0);
}

/// The base tier takes one id whatever its size, and the counts the estimates read hold
/// its facts all the same, before and after the base is replaced.
#[test]
fn the_base_tier_takes_one_id_and_counts_in_full() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    let graphs = [sparkles_core::id::Id::DEFAULT_GRAPH];
    let budget = Budget::unlimited();
    for n in [0u64, 1, 500] {
        let store = Store::in_memory(StoreOptions::default());
        let nt: String = (0..n)
            .map(|i| format!("<urn:s{i}> <urn:p> <urn:o{i}> .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let base = || Arc::new(Base::new(store.snapshot(), &graphs).unwrap());
        assert_eq!(base().len(), n);
        let stored = n.max(1);
        for mut g in [
            Graph::with_base_in(base(), &budget).unwrap(),
            Graph::try_with_base_capacity(base(), 8, &budget).unwrap(),
        ] {
            assert_eq!((g.offset(), g.len()), (BASE_IDS, BASE_IDS));
            assert_eq!((g.base_facts(), g.fact_count()), (stored, stored));
            // ids no term of the store has
            let derived: Vec<Triple> = (0..10).map(|i| [900_000 + i, 800_000, 7]).collect();
            g.merge(vec![derived.clone()], Held::new(&budget)).unwrap();
            assert_eq!(g.position(&derived[3]), Some(BASE_IDS + 3));
            assert_eq!(g.len(), BASE_IDS + 10);
            assert_eq!(g.fact_count(), stored + 10);
            // the base tier alone, a delta of derived facts, and nothing
            assert_eq!(g.span(0, BASE_IDS), stored);
            assert_eq!(g.span(BASE_IDS + 4, g.len()), 6);
            assert_eq!(g.span(0, BASE_IDS + 4), stored + 4);
            assert_eq!(g.span(0, 0), 0);
            assert_eq!(g.span(5, 5), 0);
            assert!(g.reads_base(0, BASE_IDS) && !g.reads_base(BASE_IDS, g.len()));
            assert_eq!(g.try_like(0, &budget, true).unwrap().offset(), BASE_IDS);
            g.set_base(base()).unwrap();
            assert_eq!(g.position(&derived[9]), Some(BASE_IDS + 9));
            assert_eq!(g.fact_count(), stored + 10);
        }
    }
    let g = Graph::default();
    assert_eq!((g.offset(), g.base_facts(), g.fact_count()), (0, 0, 0));
}

#[test]
fn shard_reserve_add_and_merge_account_for_rehash_in_place_and_doubling() {
    let alloc_64 = sparkles_budget::sizes::table_bytes_for::<u32>(56);
    let alloc_128 = sparkles_budget::sizes::table_bytes_for::<u32>(112);
    assert_eq!(sparkles_budget::sizes::buckets(56), 64);
    assert_eq!(sparkles_budget::sizes::buckets(112), 128);
    assert!(alloc_128 > alloc_64 + 200);

    // Collect distinct triples that all hash to shard 0 with predicate 10.
    let mut shard0: Vec<Triple> = Vec::new();
    let mut next_id = 1u64;
    while shard0.len() < 400 {
        let t = [next_id, 10, next_id + 10_000];
        next_id += 1;
        if Graph::shard_of(&t) == 0 {
            shard0.push(t);
        }
    }

    // Build a graph whose shard 0 has 64 physical buckets (`phys_cap = 56`), churned with
    // tombstones until `len == capacity == target_cap` (`growth_left == 0`), with spare row
    // and non-shard-0 capacities pre-settled so shard 0 is the only table that needs reserve.
    let build_tombstoned_shard0 =
        |target_budget: &Arc<Budget>, target_cap: usize| -> (Graph, usize) {
            let setup_budget = Budget::new(Some(1 << 20));
            let mut g = Graph::try_with_capacity(0, &setup_budget).unwrap();
            // Reserve generous row capacity upfront so follow-up 1-triple operations never grow `rows`.
            g.try_reserve_rows(128, 128).unwrap();
            g.try_add_batch(shard0[..56].iter().copied()).unwrap();
            let (len, cap, alloc) = g.index_shard_stats(0);
            assert_eq!((len, cap, alloc), (56, 56, alloc_64));
            let mut live: Vec<usize> = (0..56).collect();
            let mut nxt = 56usize;
            let mut cur = 0usize;
            while cur < live.len() && nxt < shard0.len() {
                let (l, c, a) = g.index_shard_stats(0);
                assert_eq!(a, alloc_64);
                if l == target_cap && c == target_cap {
                    break;
                }
                let k = live[cur];
                cur += 1;
                g.kill(&shard0[k]).unwrap();
                while nxt < shard0.len() {
                    let (ll, cc, aa) = g.index_shard_stats(0);
                    assert_eq!(aa, alloc_64);
                    if ll >= cc {
                        break;
                    }
                    g.try_add_batch([shard0[nxt]]).unwrap();
                    live.push(nxt);
                    nxt += 1;
                }
            }
            let (l, c, a) = g.index_shard_stats(0);
            assert_eq!((l, c, a), (target_cap, target_cap, alloc_64));
            g.try_settle().unwrap();
            let h = Held::try_new_exact(target_budget, g.heap_bytes()).unwrap();
            drop(g.replace_credit(h));
            assert_eq!(setup_budget.used(), 0);
            (g, nxt)
        };

    // 1. Rehash-in-place (`len + 1 <= phys_cap / 2 == 28`):
    //    `try_reserve_rows` and `try_add_batch` must succeed under a tight budget with 0
    //    new shard bytes and MUST NOT subtract the still-live 64-bucket allocation.
    {
        // 1a. `try_reserve_rows` rehashes shard 0 in place at exact settled budget (0 headroom!).
        let probe_b = Budget::new(Some(1 << 20));
        let (probe_g, _) = build_tombstoned_shard0(&probe_b, 27);
        let settled_heap = probe_g.heap_bytes();
        drop(probe_g);
        assert_eq!(probe_b.used(), 0);

        let tight_b = Budget::new(Some(settled_heap));
        let (mut g, _) = build_tombstoned_shard0(&tight_b, 27);
        assert_eq!(tight_b.available(), 0);
        // Set `min = 1, want = 1` (per-shard `div_ceil(SHARDS) == 1`) with `rows` already having
        // spare capacity, so shard 0 is the only shard needing `reserve(1, ...)`.
        g.try_reserve_rows(1, 1)
            .expect("in-place rehash must fit with zero extra budget");
        let (l, c, a) = g.index_shard_stats(0);
        assert_eq!(l, 27);
        assert_eq!(c, 56, "in-place rehash restores full 64-bucket capacity");
        assert_eq!(a, alloc_64, "allocation size stays at 64 buckets");
        assert_eq!(
            tight_b.used(),
            g.heap_bytes(),
            "in-place rehash must never subtract the still-live 64-bucket allocation"
        );
        drop(g);
        assert_eq!(tight_b.used(), 0);

        // 1b. `try_add_batch` (via `add_rows`) rehashes shard 0 in place without subtracting `alloc_64`.
        let b = Budget::new(Some(1 << 20));
        let (mut g, nxt) = build_tombstoned_shard0(&b, 27);
        assert_eq!(shard_reserve_charge(&g.index[0], 1), 0);
        g.try_add_batch([shard0[nxt]]).unwrap();
        let (l, c, a) = g.index_shard_stats(0);
        assert_eq!((l, c, a), (28, 56, alloc_64));
        assert!(b.used() >= g.heap_bytes());
        drop(g);
        assert_eq!(b.used(), 0);
    }

    // 2. Actual doubling growth (`len + 1 > phys_cap / 2 == 28`, e.g. `len = cap = 40`):
    //    `table_grown(40, 40, 1)` would wrongly charge 64 buckets (`alloc_64`), whereas
    //    hashbrown actually doubles from 64 buckets to 128 buckets (`alloc_128`) while
    //    `alloc_64` is still live. Verify `try_reserve_rows`, `try_add_batch`, and `merge`
    //    all refuse between `heap + alloc_64` and `heap + alloc_128`, and succeed above it.
    {
        let probe_b = Budget::new(Some(1 << 20));
        let (probe_g, _) = build_tombstoned_shard0(&probe_b, 40);
        let base_heap = probe_g.heap_bytes();
        assert_eq!(shard_reserve_charge(&probe_g.index[0], 1), alloc_128);
        drop(probe_g);
        assert_eq!(probe_b.used(), 0);

        // 2a. `try_reserve_rows`: tight budget strictly between `base_heap + alloc_64` and
        //     `base_heap + alloc_128` must refuse BEFORE reallocating shard 0.
        let tight_reserve_limit = base_heap + alloc_64 + (alloc_128 - alloc_64) / 2;
        assert!(tight_reserve_limit > base_heap + alloc_64);
        assert!(tight_reserve_limit < base_heap + alloc_128);
        let tight_b = Budget::new(Some(tight_reserve_limit));
        let (mut g, _) = build_tombstoned_shard0(&tight_b, 40);
        let err = g
            .try_reserve_rows(1, 1)
            .expect_err("budget between alloc_64 and alloc_128 must refuse doubling reserve");
        assert!(
            anyhow::Error::from(err)
                .downcast_ref::<crate::MemoryLimitExceeded>()
                .is_some()
        );
        assert_eq!(
            g.index_shard_stats(0).2,
            alloc_64,
            "refused reserve must keep 64-bucket allocation intact"
        );
        drop(g);
        assert_eq!(tight_b.used(), 0);

        // Sufficient budget succeeds and doubles shard 0 to 128 buckets.
        let ok_b = Budget::new(Some(base_heap + alloc_128 + 1024));
        let (mut g, _) = build_tombstoned_shard0(&ok_b, 40);
        g.try_reserve_rows(1, 1).unwrap();
        assert_eq!(g.index_shard_stats(0), (40, 112, alloc_128));
        drop(g);
        assert_eq!(ok_b.used(), 0);

        // 2b. `try_add_batch` (`add_rows`): `rel` and `rows` already have capacity, so the
        //     first charge in `add_rows` is shard 0 doubling (`alloc_128`). A tight budget
        //     strictly between `base_heap + alloc_64` and `base_heap + alloc_128` must
        //     refuse before `tbl.reserve` runs, while an ample budget doubles shard 0.
        let tight_add_limit = base_heap + alloc_64 + (alloc_128 - alloc_64) / 2;
        assert!(tight_add_limit > base_heap + alloc_64);
        assert!(tight_add_limit < base_heap + alloc_128);
        let tight_b = Budget::new(Some(tight_add_limit));
        let (mut g, nxt) = build_tombstoned_shard0(&tight_b, 40);
        let err = g
            .try_add_batch([shard0[nxt]])
            .expect_err("budget between alloc_64 and alloc_128 must refuse add_rows doubling");
        assert!(
            anyhow::Error::from(err)
                .downcast_ref::<crate::MemoryLimitExceeded>()
                .is_some()
        );
        assert_eq!(
            g.index_shard_stats(0).2,
            alloc_64,
            "refused add_rows must not double shard 0"
        );
        drop(g);
        assert_eq!(tight_b.used(), 0);

        let ok_b = Budget::new(Some(1 << 20));
        let (mut ok_g, nxt) = build_tombstoned_shard0(&ok_b, 40);
        ok_g.try_add_batch([shard0[nxt]]).unwrap();
        assert_eq!(ok_g.index_shard_stats(0), (41, 112, alloc_128));
        drop(ok_g);
        assert_eq!(ok_b.used(), 0);

        // 2c. `merge` (`merge_charged` with a base tier): disable compaction (`floor = 0`)
        //     so `work.try_grow(grow)` (containing shard 0's `alloc_128`) is the exact peak;
        //     a budget `(alloc_128 - alloc_64) / 2` below that peak must refuse before
        //     `tbl.reserve` runs (keeping `alloc_64`), whereas a sufficient budget succeeds.
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let base_arc =
            Arc::new(Base::new(store.snapshot(), &[sparkles_core::id::Id::DEFAULT_GRAPH]).unwrap());
        let build_with_base = |target_budget: &Arc<Budget>| -> (Graph, usize) {
            let setup_budget = Budget::new(Some(1 << 20));
            let mut g = Graph::with_base_in(base_arc.clone(), &setup_budget).unwrap();
            g.try_reserve_rows(128, 128).unwrap();
            g.try_add_batch(shard0[..56].iter().copied()).unwrap();
            let mut live: Vec<usize> = (0..56).collect();
            let mut nxt = 56usize;
            let mut cur = 0usize;
            while cur < live.len() && nxt < shard0.len() {
                let (l, c, a) = g.index_shard_stats(0);
                assert_eq!(a, alloc_64);
                if l == 40 && c == 40 {
                    break;
                }
                let k = live[cur];
                cur += 1;
                g.kill(&shard0[k]).unwrap();
                while nxt < shard0.len() {
                    let (ll, cc, aa) = g.index_shard_stats(0);
                    assert_eq!(aa, alloc_64);
                    if ll >= cc {
                        break;
                    }
                    g.try_add_batch([shard0[nxt]]).unwrap();
                    live.push(nxt);
                    nxt += 1;
                }
            }
            g.set_compaction_floor(0);
            g.try_settle().unwrap();
            let h = Held::try_new_exact(target_budget, g.heap_bytes()).unwrap();
            drop(g.replace_credit(h));
            assert_eq!(setup_budget.used(), 0);
            (g, nxt)
        };
        // Probe `merge_unindexed` (exact `merge_charged` path without `index_from`) with a
        // small-step budget so `work.try_grow(grow)` containing shard 0's `alloc_128` is
        // the exact peak.
        let probe_b = Budget::new(Some(32 << 10));
        let (mut probe_g, nxt) = build_with_base(&probe_b);
        let base_merge_heap = probe_g.heap_bytes();
        let before_merge = probe_b.used();
        probe_g
            .merge_unindexed(vec![shard0[nxt]], Held::new(&probe_b))
            .unwrap();
        let merge_peak_delta = probe_b.peak() - before_merge;
        assert_eq!(probe_g.index_shard_stats(0), (41, 112, alloc_128));
        assert!(merge_peak_delta >= alloc_128);
        drop(probe_g);
        assert_eq!(probe_b.used(), 0);

        let tight_merge_limit = base_merge_heap + merge_peak_delta - (alloc_128 - alloc_64) / 2;
        assert!(tight_merge_limit < base_merge_heap + merge_peak_delta);
        let tight_b = Budget::new(Some(tight_merge_limit));
        let (mut g, nxt) = build_with_base(&tight_b);
        let err = g
            .merge_unindexed(vec![shard0[nxt]], Held::new(&tight_b))
            .expect_err("budget below doubling peak must refuse merge_charged shard growth");
        assert!(err.downcast_ref::<crate::MemoryLimitExceeded>().is_some());
        assert_eq!(g.index_shard_stats(0).2, alloc_64);
        drop(g);
        assert_eq!(tight_b.used(), 0);
    }
}

#[test]
fn tagged_rows_promote_losslessly_even_with_spare_capacity() {
    let budget = Budget::unlimited();
    let mut g = Graph::try_with_capacity(0, &budget).unwrap();
    let input: Vec<_> = (0..32768u64)
        .map(|i| [(i % 16) << 60 | i, 27, (8 << 60) | ((1 << 28) - i - 1)])
        .collect();
    g.append_unique_unindexed(&input, Held::new(&budget))
        .unwrap();
    g.index_pending().unwrap();
    assert_eq!(g.tier.row_width(), 12);
    assert!(g.facts().eq(input.iter().copied()));
    g.try_reserve_rows(1, 16).unwrap();
    let wide = [1 << 28, 27, u64::MAX];
    let tight = Budget::new(Some(g.heap_bytes() + 32768));
    g.set_budget(&tight).unwrap();
    let used = tight.used();
    assert!(
        g.prepare_batch(&[wide], None, None, "promotion", &mut || Ok(()))
            .is_err()
    );
    assert_eq!(tight.used(), used);
    assert_eq!(g.tier.row_width(), 12);
    assert!(g.facts().eq(input.iter().copied()));
    g.set_budget(&budget).unwrap();
    let prepared = g
        .prepare_batch(&[wide], None, None, "promotion", &mut || Ok(()))
        .unwrap();
    assert_eq!(g.tier.row_width(), 12);
    g.commit_batch(&[wide], prepared);
    assert_eq!(g.tier.row_width(), ROW);
    assert!(g.facts().eq(input.iter().copied().chain([wide])));
    for (i, t) in input.iter().enumerate() {
        assert_eq!(g.position(t), Some(i as u32));
    }
    assert_eq!(g.position(&wide), Some(input.len() as u32));
    assert!(budget.used() >= g.heap_bytes());
}

#[test]
fn r2_discarded_wide_base_hit_keeps_packed_rows() {
    use sparkles_core::id::Id;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:s> <urn:p> \"-5\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n".to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let base = Arc::new(Base::new(store.snapshot(), &[Id::DEFAULT_GRAPH]).unwrap());
    let mut wide = [0; 3];
    base.for_each(None, None, None, |t| {
        wide = t;
        true
    })
    .unwrap();
    assert!(!crate::tier::rows::fits(&wide));
    let budget = Budget::unlimited();
    let mut g = Graph::with_base_in(base, &budget).unwrap();
    let input: Vec<_> = (0..32768u64).map(|i| [i, 27, i + 1]).collect();
    g.append_unique_unindexed(&input, Held::new(&budget))
        .unwrap();
    g.index_pending().unwrap();
    assert_eq!(g.tier.row_width(), 12);
    for candidates in [vec![wide], vec![wide, [123, 27, 9]]] {
        let added = candidates.len() - 1;
        assert_eq!(
            g.merge(vec![candidates], Held::new(&budget)).unwrap(),
            added
        );
        assert_eq!(g.tier.row_width(), 12);
        assert_eq!(g.derived_len(), input.len() + added);
    }
}
