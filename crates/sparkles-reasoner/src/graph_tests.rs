use super::*;

fn rows(c: Cands<'_>) -> Vec<u32> {
    c.iter().collect()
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
    assert_eq!(g.objects(&mut Memo::default(), 1, 10, 2), [3]);
    // added again as a new fact
    assert!(g.add([1, 10, 2]));
    assert_eq!(g.position(&[1, 10, 2]), Some(2));
    assert_eq!(g.objects(&mut Memo::default(), 1, 10, 3), [3, 2]);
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
    assert_eq!(g.list(m, 1, first, rest, nil, g.len()), Some(vec![7, 8]));
    assert_eq!(g.list(m, nil, first, rest, nil, g.len()), Some(vec![]));
    assert_eq!(g.list(m, 5, first, rest, nil, g.len()), None, "cycle");
    assert_eq!(g.list(m, 3, first, rest, nil, g.len()), None, "not a list");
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
    assert_eq!(
        (g.distinct_subjects(), g.distinct_objects()),
        (1_000, 1_000)
    );
}
