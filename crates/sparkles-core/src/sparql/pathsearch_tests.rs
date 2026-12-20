use super::*;

#[test]
fn r2_backward_frontier_admission_and_pruned_dfs_poll() {
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from("<urn:other> <urn:p> <urn:target>, \"a literal\" .\n");
    for i in 0..2048 {
        data.push_str(&format!("<urn:root> <urn:p> <urn:dead:{i}> .\n"));
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let find = |iri| snap.lookup_iri(iri).unwrap();
    let (root, target, p) = (find("urn:root"), find("urn:target"), find("urn:p"));
    let spec = PathSearchSpec {
        algorithm: Algorithm::All,
        source: PathEnd::Const(root),
        target: PathEnd::Const(target),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: Some(2),
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: None,
        default_weight: 1.0,
        reifies: None,
        path_index: Some(0),
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };
    let ctx = Arc::new(Ctx::new(snap.clone()));
    let mut held = super::super::ctx::OwnedCharge::new(&ctx, 0).unwrap();
    let mut search =
        SearchContext::open(&ctx, &spec, ChargedPatternEdges::new(), &mut held).unwrap();
    let mut state = AllPathsJob::open(
        &ctx,
        &spec,
        &mut search,
        root.0,
        true,
        Some(&[target.0]),
        &mut held,
        0,
    )
    .unwrap();
    ctx.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        state.next_path(&ctx, &spec, &mut search, &mut held, 0),
        Err(Error::Cancelled)
    ));
    assert_eq!(
        state.steps, 0,
        "the distance map must reject all visited neighbors"
    );
    assert_eq!(state.poll_ticks, 1024);

    let literal = snap
        .lookup_term(&oxrdf::Literal::new_simple_literal("a literal").into())
        .unwrap();
    let mut limited = Ctx::new(snap);
    let retained = search
        .retained_bytes()
        .saturating_add(state.retained_bytes());
    limited.mem_limit = retained + 128;
    let limited = Arc::new(limited);
    let mut held = super::super::ctx::OwnedCharge::new(&limited, retained).unwrap();
    search.sinks = true;
    let mut frontier = vec![target.0; 1024];
    frontier.push(literal.0);
    let mut edges = Vec::new();
    let result = search.expand(
        &limited,
        &spec,
        &frontier,
        false,
        &mut edges,
        &mut held,
        state.retained_bytes(),
    );
    assert!(matches!(
        result,
        Err(Error::BudgetExceeded(b))
            if b.kind == crate::error::BudgetKind::Memory && b.requested == retained + 8192
    ));
    assert_eq!(edges.capacity(), 0);
    assert_eq!(held.bytes(), retained);
}

fn parent(node: u64) -> Parent {
    Parent {
        node,
        p: 0,
        rev: false,
    }
}

#[test]
fn joining_halves_is_checked_against_the_deadline() {
    let edge = |from, to| Edge {
        from,
        to,
        p: 0,
        rev: false,
    };
    let front: Vec<Vec<Edge>> = (0..100).map(|i| vec![edge(0, 10 + i)]).collect();
    let back: Vec<Vec<Edge>> = (0..100).map(|i| vec![edge(1000 + i, 1)]).collect();
    let stop = || Err(Error::Cancelled);
    let mut budget = Budget {
        steps: 0,
        check: &stop,
    };
    let mut n = 0;
    let r = join_halves(&front, edge(5, 6), &back, &mut budget, &mut |_| {
        n += 1;
        Ok(true)
    });
    assert!(r.is_err());
    assert!(n < 4096, "{n} paths joined before the check");
    // without a failing check every pair is joined once
    let go = || Ok(());
    let mut budget = Budget {
        steps: 0,
        check: &go,
    };
    let mut n = 0;
    assert!(
        join_halves(&front, edge(5, 6), &back, &mut budget, &mut |_| {
            n += 1;
            Ok(true)
        })
        .unwrap()
    );
    assert_eq!(n, 10_000);
}

#[test]
fn pruning_work_is_checked_against_the_deadline() {
    // node 1 has the root as its first parent and K + 1 as an extra one, and K + 1
    // reaches 1 only through a chain of first parents, so the search for a way out
    // of K + 1 visits K parents and finds none
    const K: u64 = 3 * 4096;
    let mut t = Tree::new(0, true);
    t.first.insert(1, (parent(0), 0));
    for i in 2..=K + 1 {
        t.first.insert(i, (parent(i - 1), 0));
    }
    t.extra.insert(1, vec![parent(K + 1)]);
    t.order = (1..=K + 1).map(|i| (i, 0)).collect();
    let cost: FxHashMap<u64, Cost> = (1..=K + 1).map(|i| (i, Cost::ZERO)).collect();
    let check = || Err(Error::Timeout);
    let prune = Prune {
        cost: &cost,
        rank: t.ranks(),
    };
    let r = t.paths(1, true, 10, Some(&prune), &check);
    assert!(matches!(r, Err(Error::Timeout)), "{:?}", r.map(|p| p.len()));
}

/// A chain `0 -> 1 -> ... -> len` of first parents with every cost zero.
fn chain(len: u64) -> Tree {
    let mut t = Tree::new(0, true);
    for i in 1..=len {
        t.first.insert(i, (parent(i - 1), 0));
    }
    t.order = (1..=len).map(|i| (i, 0)).collect();
    t
}

#[test]
fn costs_add_up_alike_from_either_end() {
    let w = [1.0, 1.0, 1.0, 1e16];
    let fwd = w.iter().fold(Cost::ZERO, |c, &x| c.add(Cost::of(x)));
    let bwd = w.iter().rev().fold(Cost::ZERO, |c, &x| c.add(Cost::of(x)));
    assert_eq!(fwd, bwd);
    // the unit weights are kept, so this path is dearer than 1e16 + 2
    assert!(fwd > Cost::of(1e16).add(Cost::of(2.0)));
    // halves met in the middle add up to the whole
    let half = Cost::of(1.0).add(Cost::of(1.0));
    assert_eq!(half.add(Cost::of(1.0).add(Cost::of(1e16))), fwd);
    assert_eq!(Cost::of(f64::MAX).add(Cost::of(f64::MAX)), Cost::INFINITE);
    // the rounded parts overflow, the whole does not
    let u = 2f64.powi(969);
    let near = Cost {
        hi: f64::MAX,
        lo: -u,
    };
    assert_eq!(
        near.add(Cost::of(2.0 * u)),
        Cost {
            hi: f64::MAX,
            lo: u
        }
    );
    assert_eq!(Cost::INFINITE.add(Cost::of(1.0)), Cost::INFINITE);
}

#[test]
fn halves_that_share_a_node_are_cut_to_a_simple_path() {
    let e = |from, to| Edge {
        from,
        to,
        p: 9,
        rev: false,
    };
    // 1 → 2 → 3 → 2 → 4, where the halves met at 3 over zero-weight edges
    let cut = without_loops(1, vec![e(1, 2), e(2, 3), e(3, 2), e(2, 4)]);
    assert_eq!(cut, vec![e(1, 2), e(2, 4)]);
    // a loop back through the source
    let cut = without_loops(1, vec![e(1, 2), e(2, 1), e(1, 5)]);
    assert_eq!(cut, vec![e(1, 5)]);
    let plain = vec![e(1, 2), e(2, 3)];
    assert_eq!(without_loops(1, plain.clone()), plain);
}

#[test]
fn single_path_reconstruction_is_linear() {
    const L: u64 = 5000;
    let t = chain(L);
    let cost: FxHashMap<u64, Cost> = (1..=L).map(|i| (i, Cost::ZERO)).collect();
    let calls = Cell::new(0u32);
    let check = || {
        calls.set(calls.get() + 1);
        Ok(())
    };
    // an empty rank map disables the settling-order test, so only the `all` test
    // keeps this reconstruction linear
    let prune = Prune {
        cost: &cost,
        rank: FxHashMap::default(),
    };
    let r = t.paths(L, false, 1, Some(&prune), &check).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].len(), L as usize);
    assert!(calls.get() <= 2, "{} checks", calls.get());
}

#[test]
fn all_shortest_reconstruction_of_a_two_way_zero_weight_chain_is_linear() {
    const L: u64 = 5000;
    let mut t = chain(L);
    for i in 1..L {
        t.extra.insert(i, vec![parent(i + 1)]);
    }
    let cost: FxHashMap<u64, Cost> = (1..=L).map(|i| (i, Cost::ZERO)).collect();
    let calls = Cell::new(0u32);
    let check = || {
        calls.set(calls.get() + 1);
        Ok(())
    };
    let prune = Prune {
        cost: &cost,
        rank: t.ranks(),
    };
    // the walk takes three steps per node, which are a push of the first parent, a
    // skip of the extra parent on the path and a pop, so 3L + 1 steps make three checks
    let r = t.paths(L, true, 10, Some(&prune), &check).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].len(), L as usize);
    assert!(calls.get() <= 3, "{} checks", calls.get());
}

#[test]
fn all_shortest_reconstruction_of_a_one_way_zero_weight_chain_is_linear() {
    const L: u64 = 5000;
    let t = chain(L);
    let cost: FxHashMap<u64, Cost> = (1..=L).map(|i| (i, Cost::ZERO)).collect();
    let calls = Cell::new(0u32);
    let check = || {
        calls.set(calls.get() + 1);
        Ok(())
    };
    let prune = Prune {
        cost: &cost,
        rank: t.ranks(),
    };
    let r = t.paths(L, true, 10, Some(&prune), &check).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].len(), L as usize);
    assert!(calls.get() <= 2, "{} checks", calls.get());
}

#[test]
fn hb_table_growth_after_deletions_admits_old_plus_new_and_tombstone_reuse() {
    use crate::store::{Store, StoreOptions};
    use std::collections::VecDeque;
    use std::sync::Arc;

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let ctx_unbounded = Arc::new(Ctx::new(snap.clone()));

    // Build a 256-bucket HbSet (`full_cap = 224`), then churn inserts and deletions
    // without growing until tombstones pull `capacity()` below `full_cap / 2` (under
    // half the buckets). Topping up to `len == capacity` leaves a full table whose
    // next insert must pre-admit old + 2*old yet rehash in place (reusing tombstones)
    // before later inserts grow to 512 buckets.
    let mut charge = super::super::ctx::OwnedCharge::new(&ctx_unbounded, 0).unwrap();
    let mut set: HbSet<u64> = HbSet::default();
    let mut live: VecDeque<u64> = VecDeque::new();
    let mut base = 0u64;
    let mut next_key = 0u64;
    while set.capacity() < 224 {
        let (_, next) = insert_hb_set(&mut set, next_key, &mut charge, base).unwrap();
        base = next;
        live.push_back(next_key);
        next_key += 1;
    }
    let full_cap = set.capacity();
    let alloc_256 = set_bytes(&set);
    assert!(alloc_256 > 0);
    assert_eq!(base, alloc_256);
    let target_len = full_cap / 2;
    let drain_to = full_cap / 5;
    let mut rounds = 0usize;
    loop {
        while set.len() < set.capacity() {
            let (_, next) = insert_hb_set(&mut set, next_key, &mut charge, base).unwrap();
            base = next;
            live.push_back(next_key);
            next_key += 1;
        }
        assert_eq!(set_bytes(&set), alloc_256);
        if set.len() < target_len {
            break;
        }
        rounds += 1;
        assert!(
            rounds < 64,
            "HbSet tombstones did not pull full length below {target_len} (len={}, cap={})",
            set.len(),
            set.capacity()
        );
        while set.len() > drain_to {
            let k = live.pop_front().unwrap();
            assert!(set.remove(&k));
        }
    }
    let full_tombstone_len = set.len();
    assert_eq!(
        set.len(),
        set.capacity(),
        "tombstones must exhaust hashbrown growth_left for HbSet"
    );
    assert!(
        set.capacity() < target_len,
        "tombstone-laden HbSet capacity ({}) must be below half full capacity ({target_len})",
        set.capacity()
    );
    assert_eq!(
        set_bytes(&set),
        alloc_256,
        "physical allocation stays at 256 buckets after deletions"
    );

    // Under a tight budget that covers old + 256-bucket growth (`2 * alloc_256`) but
    // NOT old + 512-bucket growth (`3 * alloc_256`), inserting when `len == cap` must
    // refuse unconditionally BEFORE allocating or modifying the table.
    {
        let mut tight = Ctx::new(snap.clone());
        tight.mem_limit = alloc_256 + alloc_256;
        let tight = Arc::new(tight);
        let mut tight_charge = super::super::ctx::OwnedCharge::new(&tight, alloc_256).unwrap();
        let err = insert_hb_set(&mut set, 10_000_000, &mut tight_charge, alloc_256);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == crate::error::BudgetKind::Memory),
            "expected pre-allocation memory refusal for HbSet: {err:?}"
        );
        assert_eq!(set.len(), full_tombstone_len);
        assert_eq!(set_bytes(&set), alloc_256);
        assert_eq!(tight_charge.bytes(), alloc_256);
    }

    // Now allow old + 2*old and insert keys until allocating growth occurs. The first
    // insert at `len == cap` must reuse tombstones (in-place rehash: physical
    // allocation stays at `alloc_256` while `capacity()` recovers above `len()`)
    // BEFORE later inserts grow to 512 buckets.
    let mut saw_tombstone_reuse = false;
    let mut saw_growth = false;
    let mut steps = 0usize;
    while !saw_growth && steps < 1000 {
        let before_bytes = set_bytes(&set);
        let was_full = set.len() == set.capacity();
        let (_, next) = insert_hb_set(&mut set, next_key, &mut charge, base).unwrap();
        base = next;
        next_key += 1;
        steps += 1;
        let after_bytes = set_bytes(&set);
        assert_eq!(base, after_bytes);
        assert_eq!(charge.bytes(), after_bytes);
        if was_full && after_bytes == before_bytes && set.capacity() > set.len() {
            assert!(
                !saw_growth,
                "tombstone reuse should happen before allocating growth"
            );
            saw_tombstone_reuse = true;
        }
        if after_bytes > before_bytes {
            assert!(
                saw_tombstone_reuse,
                "expected tombstone reuse before 512-bucket growth for HbSet"
            );
            saw_growth = true;
        }
    }
    assert!(saw_tombstone_reuse, "expected HbSet tombstone reuse");
    assert!(saw_growth, "expected HbSet to grow past 256 buckets");

    // Same shape, unconditional refusal, tombstone reuse, and growth checks for HbMap.
    let mut map: HbMap<u64, u64> = HbMap::default();
    let mut mlive: VecDeque<u64> = VecDeque::new();
    let mut mcharge = super::super::ctx::OwnedCharge::new(&ctx_unbounded, 0).unwrap();
    let mut mbase = 0u64;
    let mut mkey = 0u64;
    while map.capacity() < 224 {
        let (_, next) = insert_hb_map(&mut map, mkey, mkey * 2, &mut mcharge, mbase).unwrap();
        mbase = next;
        mlive.push_back(mkey);
        mkey += 1;
    }
    let m_full_cap = map.capacity();
    let m_alloc_256 = map_bytes(&map);
    assert!(m_alloc_256 > 0);
    assert_eq!(mbase, m_alloc_256);
    let m_target_len = m_full_cap / 2;
    let m_drain_to = m_full_cap / 5;
    let mut mrounds = 0usize;
    loop {
        while map.len() < map.capacity() {
            let (_, next) = insert_hb_map(&mut map, mkey, mkey * 2, &mut mcharge, mbase).unwrap();
            mbase = next;
            mlive.push_back(mkey);
            mkey += 1;
        }
        assert_eq!(map_bytes(&map), m_alloc_256);
        if map.len() < m_target_len {
            break;
        }
        mrounds += 1;
        assert!(
            mrounds < 64,
            "HbMap tombstones did not pull full length below {m_target_len} (len={}, cap={})",
            map.len(),
            map.capacity()
        );
        while map.len() > m_drain_to {
            let k = mlive.pop_front().unwrap();
            assert!(map.remove(&k).is_some());
        }
    }
    let m_full_tombstone_len = map.len();
    assert_eq!(
        map.len(),
        map.capacity(),
        "tombstones must exhaust hashbrown growth_left for HbMap"
    );
    assert!(
        map.capacity() < m_target_len,
        "tombstone-laden HbMap capacity ({}) must be below half full capacity ({m_target_len})",
        map.capacity()
    );
    assert_eq!(map_bytes(&map), m_alloc_256);
    {
        let mut tight = Ctx::new(snap);
        tight.mem_limit = m_alloc_256 + m_alloc_256;
        let tight = Arc::new(tight);
        let mut tight_charge = super::super::ctx::OwnedCharge::new(&tight, m_alloc_256).unwrap();
        let err = insert_hb_map(
            &mut map,
            10_000_000,
            20_000_000,
            &mut tight_charge,
            m_alloc_256,
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == crate::error::BudgetKind::Memory),
            "expected pre-allocation memory refusal for HbMap: {err:?}"
        );
        assert_eq!(map.len(), m_full_tombstone_len);
        assert_eq!(map_bytes(&map), m_alloc_256);
        assert_eq!(tight_charge.bytes(), m_alloc_256);
    }
    let mut m_saw_tombstone_reuse = false;
    let mut m_saw_growth = false;
    let mut msteps = 0usize;
    while !m_saw_growth && msteps < 1000 {
        let before_bytes = map_bytes(&map);
        let was_full = map.len() == map.capacity();
        let (_, next) = insert_hb_map(&mut map, mkey, mkey * 2, &mut mcharge, mbase).unwrap();
        mbase = next;
        mkey += 1;
        msteps += 1;
        let after_bytes = map_bytes(&map);
        assert_eq!(mbase, after_bytes);
        assert_eq!(mcharge.bytes(), after_bytes);
        if was_full && after_bytes == before_bytes && map.capacity() > map.len() {
            assert!(
                !m_saw_growth,
                "tombstone reuse should happen before allocating growth"
            );
            m_saw_tombstone_reuse = true;
        }
        if after_bytes > before_bytes {
            assert!(
                m_saw_tombstone_reuse,
                "expected tombstone reuse before 512-bucket growth for HbMap"
            );
            m_saw_growth = true;
        }
    }
    assert!(m_saw_tombstone_reuse, "expected HbMap tombstone reuse");
    assert!(m_saw_growth, "expected HbMap to grow past 256 buckets");
}

#[test]
fn streaming_weight_lookup_handles_many_reifiers_and_many_weights_with_cancellation() {
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from("@prefix ex: <http://example.org/> .\n");
    data.push_str("ex:s ex:p ex:t1 .\nex:s ex:p ex:t2 .\nex:s ex:p ex:t3 .\n");
    // 5,000 distinct reifiers on (ex:s, ex:p, ex:t1) with minimum late in the scan.
    for i in 0..5000 {
        let w = if i == 4200 { "2.5" } else { "10.0" };
        data.push_str(&format!("<< ex:s ex:p ex:t1 ~ ex:r{i} >> ex:w {w} .\n"));
    }
    // Single reifier on (ex:s, ex:p, ex:t2) with 20,000 distinct xsd:integer weights
    // (Tag::Int = 3) plus 0.5 as xsd:decimal (Tag::Decimal = 9 > Tag::Int), placing
    // the minimum weight strictly LAST in Perm::Pso key order.
    data.push_str("<< ex:s ex:p ex:t2 ~ ex:singleR >> ex:w 0.5 .\n");
    for i in 10..20_010 {
        data.push_str(&format!("ex:singleR ex:w {i} .\n"));
    }
    // Small baseline edge (1 reifier, 1 weight) for poll-count comparison.
    data.push_str("<< ex:s ex:p ex:t3 ~ ex:smallR >> ex:w 3.0 .\n");
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let find = |iri| snap.lookup_iri(iri).unwrap();
    let s = find("http://example.org/s");
    let p = find("http://example.org/p");
    let t1 = find("http://example.org/t1");
    let t2 = find("http://example.org/t2");
    let t3 = find("http://example.org/t3");
    let w = find("http://example.org/w");
    let single_r = find("http://example.org/singleR");
    let reifies = find(RDF_REIFIES);
    assert_eq!(
        snap.count(Perm::Pso, &[w.0, single_r.0]).unwrap(),
        20_001,
        "ex:singleR must hold 20,001 distinct weight quads"
    );
    // Confirm the minimum 0.5 is genuinely the last key in Perm::Pso order.
    let mut last_weight_id = 0u64;
    let mut weight_count = 0usize;
    snap.scan_between_cols(
        Perm::Pso,
        pad(&[w.0, single_r.0], 0),
        pad(&[w.0, single_r.0], u64::MAX),
        1 << 2,
        |c| {
            match c {
                Chunk::Block(b, s_i, e_i) => {
                    weight_count += e_i - s_i;
                    last_weight_id = b.cols[2][e_i - 1];
                }
                Chunk::Row(k) => {
                    weight_count += 1;
                    last_weight_id = k[2];
                }
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(weight_count, 20_001);
    let ctx = Arc::new(Ctx::new(snap));
    assert_eq!(
        ctx.value(Id(last_weight_id))
            .as_ref()
            .and_then(super::super::value::approx_f64),
        Some(0.5),
        "minimum weight must be last in PSO key order"
    );
    let spec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Const(s),
        target: PathEnd::Const(t1),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: Some(Some(w.0)),
        default_weight: 1.0,
        reifies: Some(reifies.0),
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };
    // Warm ctx term cache for the endpoints so CHECKS measures scan polling only.
    let _ = (
        ctx.term(s),
        ctx.term(p),
        ctx.term(t1),
        ctx.term(t2),
        ctx.term(t3),
    );
    let c0 = super::super::ctx::CHECKS.with(Cell::get);
    assert_eq!(
        lookup_weight_charged(&ctx, &spec, Some(w.0), (s.0, p.0, t3.0)).unwrap(),
        3.0
    );
    let checks_small = super::super::ctx::CHECKS.with(Cell::get) - c0;

    let c1 = super::super::ctx::CHECKS.with(Cell::get);
    assert_eq!(
        lookup_weight_charged(&ctx, &spec, Some(w.0), (s.0, p.0, t1.0)).unwrap(),
        2.5
    );
    let checks_reifiers = super::super::ctx::CHECKS.with(Cell::get) - c1;
    assert!(
        checks_reifiers >= 5000,
        "outer reifier scan must poll during work, got only {checks_reifiers} checks"
    );

    let c2 = super::super::ctx::CHECKS.with(Cell::get);
    assert_eq!(
        lookup_weight_charged(&ctx, &spec, Some(w.0), (s.0, p.0, t2.0)).unwrap(),
        0.5
    );
    let checks_weights = super::super::ctx::CHECKS.with(Cell::get) - c2;
    assert!(
        checks_weights >= checks_small + 3,
        "inner 20,001-weight scan must poll mid-scan (got {checks_weights} vs baseline {checks_small})"
    );

    ctx.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        lookup_weight_charged(&ctx, &spec, Some(w.0), (s.0, p.0, t1.0)),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        lookup_weight_charged(&ctx, &spec, Some(w.0), (s.0, p.0, t2.0)),
        Err(Error::Cancelled)
    ));
}

#[test]
fn r2_deleted_adjacency_scan_and_inner_loops_poll_after_start() {
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    // 1. Deleted base edges in a delta: both non-sweep and sweep branches of
    //    `scan_lane_charged` must poll via `scan_between_cols_checked` even when
    //    the visible-row callback is never invoked.
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..5000 {
        data.push_str(&format!("<urn:del:s> <urn:del:p> <urn:del:o:{i}> .\n"));
    }
    // Extra distinct IRIs (without <urn:del:p> edges) to build a >=64 sweep frontier.
    for i in 0..512 {
        data.push_str(&format!("<urn:del:f:{i}> <urn:del:tag> 1 .\n"));
    }
    store
        .load_base(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap0 = store.snapshot();
    let s = snap0.lookup_iri("urn:del:s").unwrap();
    let p = snap0.lookup_iri("urn:del:p").unwrap();
    let mut tx = store.write();
    for i in 0..5000 {
        let o = snap0.lookup_iri(&format!("urn:del:o:{i}")).unwrap();
        assert!(tx.delete([s, p, o, Id::DEFAULT_GRAPH]).unwrap());
    }
    tx.commit().unwrap();
    let snap = store.snapshot();
    let ctx = Arc::new(Ctx::new(snap.clone()));
    let spec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Const(s),
        target: PathEnd::Var(0),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: None,
        default_weight: 1.0,
        reifies: None,
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };
    let lane = Lane {
        perm: Perm::Pso,
        p: Some(p.0),
        subject_side: true,
        pattern: false,
    };

    // Non-sweep branch: 0 visible rows, >= 5,000 delta deletion checks.
    let mut sweeps = 0u64;
    let mut out: Vec<(u64, Step)> = Vec::new();
    let before = super::super::ctx::CHECKS.with(Cell::get);
    scan_lane_charged(
        false,
        &mut sweeps,
        &ctx,
        &spec,
        &lane,
        &[s.0],
        false,
        false,
        &mut out,
        usize::MAX,
        None::<(&mut super::super::ctx::OwnedCharge, u64)>,
    )
    .unwrap();
    let non_sweep_checks = super::super::ctx::CHECKS.with(Cell::get) - before;
    assert!(out.is_empty());
    assert_eq!(sweeps, 0);
    assert!(
        non_sweep_checks >= 5000,
        "non-sweep scan must poll across 5,000 deleted delta rows, got {non_sweep_checks}"
    );

    // Sweep branch: 513-node sorted frontier forces sweep; 0 visible rows, >= 5,000 checks.
    let mut frontier: Vec<u64> = (0..512)
        .map(|i| snap.lookup_iri(&format!("urn:del:f:{i}")).unwrap().0)
        .collect();
    frontier.push(s.0);
    frontier.sort_unstable();
    frontier.dedup();
    let before_sweep = super::super::ctx::CHECKS.with(Cell::get);
    scan_lane_charged(
        false,
        &mut sweeps,
        &ctx,
        &spec,
        &lane,
        &frontier,
        false,
        false,
        &mut out,
        usize::MAX,
        None::<(&mut super::super::ctx::OwnedCharge, u64)>,
    )
    .unwrap();
    let sweep_checks = super::super::ctx::CHECKS.with(Cell::get) - before_sweep;
    assert!(out.is_empty());
    assert_eq!(sweeps, 1);
    assert!(
        sweep_checks >= 5000,
        "sweep scan must poll across 5,000 deleted delta rows, got {sweep_checks}"
    );

    ctx.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        scan_lane_charged(
            false,
            &mut sweeps,
            &ctx,
            &spec,
            &lane,
            &[s.0],
            false,
            false,
            &mut out,
            usize::MAX,
            None::<(&mut super::super::ctx::OwnedCharge, u64)>,
        ),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        scan_lane_charged(
            false,
            &mut sweeps,
            &ctx,
            &spec,
            &lane,
            &frontier,
            false,
            false,
            &mut out,
            usize::MAX,
            None::<(&mut super::super::ctx::OwnedCharge, u64)>,
        ),
        Err(Error::Cancelled)
    ));

    // 2. Wide grouped emission column copy/join/reset/append loops poll inside `Reader::next`.
    let gstore = Store::in_memory(StoreOptions::default());
    gstore
        .load(&[Source::from_bytes(
            b"<urn:g:s> <urn:g:p> <urn:g:t> .\n".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let gsnap = gstore.snapshot();
    let gs = gsnap.lookup_iri("urn:g:s").unwrap();
    let gp = gsnap.lookup_iri("urn:g:p").unwrap();
    let gt = gsnap.lookup_iri("urn:g:t").unwrap();
    let gspec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Var(0),
        target: PathEnd::Var(2),
        predicates: Some(vec![gp.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: None,
        default_weight: 1.0,
        reifies: None,
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: Some(1),
        cost: None,
        graph: GraphFilter::Default,
    };
    let run_grouped = |width: usize, n_rows: usize, length_val: i64| -> (usize, Table, u64) {
        let gctx = Arc::new(Ctx::new(gsnap.clone()));
        let vars: Vec<VarId> = (0..width as u32).collect();
        let mut in_table = Table::new(vars.clone());
        let mut row = vec![Id::from_i64(7).unwrap(); width];
        row[0] = gs;
        row[1] = Id::from_i64(length_val).unwrap();
        row[2] = gt;
        for _ in 0..n_rows {
            in_table.push_row(&row);
        }
        let in_charge = super::super::ctx::OwnedCharge::new(&gctx, 0).unwrap();
        let charge = super::super::ctx::OwnedCharge::new(&gctx, 0).unwrap();
        let mut reader = Reader::open(
            &gctx,
            &gspec,
            &vars,
            Some((in_table, in_charge)),
            ChargedPatternEdges::new(),
            charge,
        )
        .unwrap();
        let mut out_table = Table::new(vars.clone());
        let c_before = super::super::ctx::CHECKS.with(Cell::get);
        let done = reader
            .next(&gctx, &gspec, &vars, &mut out_table, 64)
            .unwrap();
        let checks = super::super::ctx::CHECKS.with(Cell::get) - c_before;
        assert!(done);
        let paths = reader
            .counters(&gspec)
            .get("paths")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        (checks, out_table, paths)
    };

    // 2a. Incompatible length join: verify the path reached emission (`paths == 1`)
    //     and wide column loops add polls over the narrow baseline.
    let (narrow_incompat, narrow_out, narrow_paths) = run_grouped(4, 50, 99);
    let (wide_incompat, wide_out, wide_paths) = run_grouped(200, 50, 99);
    assert_eq!(narrow_paths, 1);
    assert_eq!(wide_paths, 1);
    assert!(narrow_out.is_empty());
    assert!(wide_out.is_empty());
    // 50 rows * (200 input copy + 200 row_buf copy + 200 join) = 30,000 ops -> >= 7 extra polls.
    assert!(
        wide_incompat >= narrow_incompat + 6,
        "wide grouped incompatible join must poll more than narrow baseline: wide={wide_incompat}, narrow={narrow_incompat}"
    );

    // 2b. Wide compatible emission: exercises path_row reset, input copy, row_buf copy,
    //     join, and checked row append across 5,000 columns.
    let (narrow_compat, narrow_compat_out, narrow_compat_paths) = run_grouped(4, 4, 1);
    let (wide_compat, wide_compat_out, wide_compat_paths) = run_grouped(5000, 4, 1);
    assert_eq!(narrow_compat_paths, 1);
    assert_eq!(wide_compat_paths, 1);
    assert_eq!(narrow_compat_out.len(), 4);
    assert_eq!(wide_compat_out.len(), 4);
    for r in 0..4 {
        assert_eq!(wide_compat_out.get(r, 0), gs);
        assert_eq!(wide_compat_out.get(r, 1), Id::from_i64(1).unwrap());
        assert_eq!(wide_compat_out.get(r, 2), gt);
        assert_eq!(wide_compat_out.get(r, 4999), Id::from_i64(7).unwrap());
    }
    // 1 * 5,000 reset + 4 * (5,000 copy + 5,000 row_buf + 5,000 join + 5,000 append) = 85,000 ops -> >= 20 polls.
    assert!(
        wide_compat >= narrow_compat + 18,
        "wide grouped compatible emission must poll across reset/copy/join/append: wide={wide_compat}, narrow={narrow_compat}"
    );
}

#[test]
fn checked_sort_pattern_finish_and_cached_exact_cost_poll_cancellation() {
    use crate::store::{Store, StoreOptions};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let ctx = Arc::new(Ctx::new(snap));

    // 1. `sort_dedup_u64_checked` on >4096 elements produces sorted unique output.
    let mut big: Vec<u64> = (0..10_000u64).rev().map(|i| i / 2).collect();
    sort_dedup_u64_checked(&mut big, &ctx).unwrap();
    assert_eq!(big.len(), 5000);
    assert!(big.windows(2).all(|w| w[0] < w[1]));

    // 2. `ChargedPatternEdges::finish` on a single 10,000-entry adjacency list cancels.
    let mut pat = ChargedPatternEdges::new();
    pat.by_start
        .insert(1, (0..10_000u64).rev().collect::<Vec<u64>>());
    ctx.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(pat.finish(&ctx), Err(Error::Cancelled)));

    // 3. `SearchContext::exact_cost` on 5,000 cached edges polls cancellation even
    //    when every weight lookup hits the cache.
    let ctx_cost = Arc::new(Ctx::new(store.snapshot()));
    let mut held = super::super::ctx::OwnedCharge::new(&ctx_cost, 0).unwrap();
    let spec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Const(Id(1)),
        target: PathEnd::Const(Id(2)),
        predicates: None,
        directions: Vec::new(),
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: Some(Some(10)),
        default_weight: 1.0,
        reifies: Some(11),
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };
    let mut search =
        SearchContext::open(&ctx_cost, &spec, ChargedPatternEdges::new(), &mut held).unwrap();
    let edge = Edge {
        from: 1,
        to: 2,
        p: 3,
        rev: false,
    };
    let base = search.retained_bytes();
    let _ = insert_hb_map(&mut search.weights, edge.triple(), 2.0, &mut held, base).unwrap();
    let edges = vec![edge; 5000];
    ctx_cost.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        search.exact_cost(&ctx_cost, &spec, &edges, |x| x, &mut held, 0),
        Err(Error::Cancelled)
    ));
}

#[test]
fn r3_weighted_finalization_pruning_polls_and_cancels() {
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(StoreOptions::default());
    let ctx = Arc::new(Ctx::new(store.snapshot()));

    // 1. Direct `retain_hb_map_checked`: polls across both mostly-removed and mostly-kept
    //    maps and stops immediately on cancellation without scanning the remaining table.
    let mut mostly_removed: HbMap<u64, u64> = HbMap::default();
    for k in 0..10_000u64 {
        mostly_removed.insert(k, k);
    }
    let c0 = super::super::ctx::CHECKS.with(Cell::get);
    retain_hb_map_checked(&mut mostly_removed, &ctx, |&k| k < 2).unwrap();
    let removed_checks = super::super::ctx::CHECKS.with(Cell::get) - c0;
    assert_eq!(mostly_removed.len(), 2);
    assert!(mostly_removed.contains_key(&0) && mostly_removed.contains_key(&1));
    assert!(
        removed_checks >= 3,
        "pruning 10,000 entries must poll every 4096 entries, got {removed_checks}"
    );

    let mut mostly_kept: HbMap<u64, u64> = HbMap::default();
    for k in 0..10_000u64 {
        mostly_kept.insert(k, k);
    }
    let mut pred_calls = 0usize;
    let cancel_ctx = Arc::new(Ctx::new(store.snapshot()));
    let err = retain_hb_map_checked(&mut mostly_kept, &cancel_ctx, |&k| {
        pred_calls += 1;
        if pred_calls == 100 {
            cancel_ctx.cancel.store(true, Ordering::Relaxed);
        }
        k < 9999
    });
    assert!(matches!(err, Err(Error::Cancelled)));
    assert!(
        pred_calls <= 4096,
        "mid-scan cancellation must stop at the 4096 boundary instead of scanning all 10,000 entries (visited {pred_calls})"
    );

    // 2. High-degree weighted source with cheap target: `run_dijkstra` and
    //    `run_dijkstra_pair_all` (`all = true`) both prune large tentative tables with
    //    polling and leave only settled entries.
    let gstore = Store::in_memory(StoreOptions::default());
    let mut nt = String::new();
    nt.push_str("<urn:p:s> <urn:p:e> <urn:p:t> .\n");
    for i in 0..8_192 {
        nt.push_str(&format!("<urn:p:s> <urn:p:e> <urn:p:d:{i}> .\n"));
    }
    gstore
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let snap = gstore.snapshot();
    let s = snap.lookup_iri("urn:p:s").unwrap();
    let p = snap.lookup_iri("urn:p:e").unwrap();
    let t = snap.lookup_iri("urn:p:t").unwrap();
    let spec = PathSearchSpec {
        algorithm: Algorithm::AllShortest,
        source: PathEnd::Const(s),
        target: PathEnd::Const(t),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: Some(Some(10)),
        default_weight: 10.0,
        reifies: Some(11),
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };

    // Single-source `run_dijkstra` with cheap target `t` (weight 1.0 vs default 10.0 for 8,192 decoys).
    let run_ss = |cancel_on_poll: Option<usize>| -> (Result<(usize, usize)>, usize) {
        let gctx = Arc::new(Ctx::new(snap.clone()));
        let mut charge = super::super::ctx::OwnedCharge::new(&gctx, 0).unwrap();
        let mut search =
            SearchContext::open(&gctx, &spec, ChargedPatternEdges::new(), &mut charge).unwrap();
        let base = search.retained_bytes();
        let _ =
            insert_hb_map(&mut search.weights, (s.0, p.0, t.0), 1.0, &mut charge, base).unwrap();
        for i in 0..8_192 {
            let d = snap.lookup_iri(&format!("urn:p:d:{i}")).unwrap();
            let b = search.retained_bytes();
            let _ =
                insert_hb_map(&mut search.weights, (s.0, p.0, d.0), 10.0, &mut charge, b).unwrap();
        }
        let targets = [t.0];
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls_hook = polls.clone();
        let cancel_hook = gctx.cancel.clone();
        let _guard = test_hooks::on_prune_poll(move || {
            let n = polls_hook.fetch_add(1, Ordering::Relaxed) + 1;
            if cancel_on_poll == Some(n) {
                cancel_hook.store(true, Ordering::Release);
            }
        });
        let res = search
            .run_dijkstra(
                &gctx,
                &spec,
                s.0,
                true,
                Some(&targets),
                true,
                false,
                None,
                None,
                s.0,
                &mut charge,
                0,
            )
            .map(|(tree, dist)| (tree.first.len(), dist.len()));
        drop(_guard);
        (res, polls.load(Ordering::Relaxed))
    };
    let (ss_res, ss_prune_polls) = run_ss(None);
    let (first_len, dist_len) = ss_res.unwrap();
    assert_eq!(
        first_len, 1,
        "only settled target `t` remains in tree.first"
    );
    assert_eq!(dist_len, 2, "only settled `s` and `t` remain in dist");
    // 8,193 entries in `tree.first` (3 polls at 0, 4096, 8192) + 8,194 entries in `dist`
    // (3 polls at 0, 4096, 8192) = 6 finalization pruning checkpoints.
    assert_eq!(
        ss_prune_polls, 6,
        "run_dijkstra must poll 3 times in tree.first and 3 times in dist during finalization pruning"
    );
    for (cancel_at, label) in [(1, "tree.first"), (4, "dist")] {
        let (res, observed) = run_ss(Some(cancel_at));
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "run_dijkstra must cancel at finalization pruning checkpoint #{cancel_at} ({label}): {res:?}"
        );
        assert_eq!(
            observed, cancel_at,
            "run_dijkstra must abort immediately at finalization pruning checkpoint #{cancel_at} ({label})"
        );
    }

    // Bidirectional `run_dijkstra_pair_all` (`all = true`) on the same high-degree source.
    let run_bidi = |cancel_on_poll: Option<usize>| -> (Result<(usize, usize)>, usize) {
        let gctx = Arc::new(Ctx::new(snap.clone()));
        let mut charge = super::super::ctx::OwnedCharge::new(&gctx, 0).unwrap();
        let mut search =
            SearchContext::open(&gctx, &spec, ChargedPatternEdges::new(), &mut charge).unwrap();
        let base = search.retained_bytes();
        let _ =
            insert_hb_map(&mut search.weights, (s.0, p.0, t.0), 1.0, &mut charge, base).unwrap();
        for i in 0..8_192 {
            let d = snap.lookup_iri(&format!("urn:p:d:{i}")).unwrap();
            let b = search.retained_bytes();
            let _ =
                insert_hb_map(&mut search.weights, (s.0, p.0, d.0), 10.0, &mut charge, b).unwrap();
        }
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls_hook = polls.clone();
        let cancel_hook = gctx.cancel.clone();
        let _guard = test_hooks::on_prune_poll(move || {
            let n = polls_hook.fetch_add(1, Ordering::Relaxed) + 1;
            if cancel_on_poll == Some(n) {
                cancel_hook.store(true, Ordering::Release);
            }
        });
        let res = search
            .run_dijkstra_pair_all(&gctx, &spec, s.0, t.0, true, false, &mut charge, 0)
            .map(|outcome| match outcome {
                BidiWeightedOutcome::Stream(job) => (job.trees[0].first.len(), job.dist[0].len()),
                _ => panic!("expected BidiWeightedOutcome::Stream for tight weight ratio"),
            });
        drop(_guard);
        (res, polls.load(Ordering::Relaxed))
    };
    let (bidi_res, bidi_prune_polls) = run_bidi(None);
    let (bidi_first_len, bidi_dist_len) = bidi_res.unwrap();
    // Only `s` settled on the forward side before `heaps[1]` emptied and
    // `tops[0] + tops[1] > best` stopped the search, so all 8,193 tentative
    // forward entries (`t` plus 8,192 decoys) were pruned away.
    assert_eq!(bidi_first_len, 0);
    assert_eq!(bidi_dist_len, 1);
    // 8,193 entries in `trees[0].first` (3 polls) + 8,194 entries in `dist[0]` (3 polls),
    // plus any backward tentative entries pruned on side 1.
    assert!(
        bidi_prune_polls >= 6,
        "run_dijkstra_pair_all must poll at least 6 times across trees[0].first and dist[0] during finalization pruning, got {bidi_prune_polls}"
    );
    for (cancel_at, label) in [(1, "trees[0].first"), (4, "dist[0]")] {
        let (res, observed) = run_bidi(Some(cancel_at));
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "run_dijkstra_pair_all must cancel at finalization pruning checkpoint #{cancel_at} ({label}): {res:?}"
        );
        assert_eq!(
            observed, cancel_at,
            "run_dijkstra_pair_all must abort immediately at finalization pruning checkpoint #{cancel_at} ({label})"
        );
    }
}

#[test]
fn r3_wide_row_reset_and_append_poll_and_rollback() {
    use crate::store::{Store, StoreOptions};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(StoreOptions::default());
    let ctx = Arc::new(Ctx::new(store.snapshot()));
    let width = 9_000usize;

    // 1. `fill_undef_checked` polls across wide buffers and cancels.
    let mut buf = vec![Id::from_i64(42).unwrap(); width];
    let mut ticks = 0usize;
    let c0 = super::super::ctx::CHECKS.with(Cell::get);
    fill_undef_checked(&mut buf, &ctx, &mut ticks).unwrap();
    let fill_checks = super::super::ctx::CHECKS.with(Cell::get) - c0;
    assert!(
        fill_checks >= 2,
        "fill_undef_checked must poll on width={width}, got {fill_checks}"
    );
    assert!(buf.iter().all(|id| id.is_undef()));

    // 2. `copy_slice_checked` polls across wide buffers.
    let src = vec![Id::from_i64(7).unwrap(); width];
    let mut dst = vec![Id::UNDEF; width];
    ticks = 0;
    let c1 = super::super::ctx::CHECKS.with(Cell::get);
    copy_slice_checked(&mut dst, &src, &ctx, &mut ticks).unwrap();
    let copy_checks = super::super::ctx::CHECKS.with(Cell::get) - c1;
    assert!(
        copy_checks >= 2,
        "copy_slice_checked must poll on width={width}, got {copy_checks}"
    );
    assert_eq!(dst, src);

    // 3. `push_row_checked` polls on wide rows and rolls back partial columns on error.
    let vars: Vec<VarId> = (0..width as u32).collect();
    let mut table = Table::new(vars);
    let row0 = vec![Id::from_i64(11).unwrap(); width];
    ticks = 0;
    let c2 = super::super::ctx::CHECKS.with(Cell::get);
    push_row_checked(&mut table, &row0, &ctx, &mut ticks).unwrap();
    let push_checks = super::super::ctx::CHECKS.with(Cell::get) - c2;
    assert!(
        push_checks >= 2,
        "push_row_checked must poll on width={width}, got {push_checks}"
    );
    assert_eq!(table.len(), 1);

    // Start 6 ticks before the 4096 boundary with cancel=true so columns 0..5 are appended
    // before column 5 triggers `ctx.check()?` and must roll back cleanly.
    let row1 = vec![Id::from_i64(99).unwrap(); width];
    ctx.cancel.store(true, Ordering::Relaxed);
    let mut near_boundary = 4090usize;
    assert!(matches!(
        push_row_checked(&mut table, &row1, &ctx, &mut near_boundary),
        Err(Error::Cancelled)
    ));
    assert_eq!(table.len(), 1);
    assert!(
        table
            .cols
            .iter()
            .all(|col| col.len() == 1 && col[0] == Id::from_i64(11).unwrap()),
        "mid-row cancellation must roll back every partially appended column"
    );
    ticks = 0;
    assert!(matches!(
        fill_undef_checked(&mut buf, &ctx, &mut ticks),
        Err(Error::Cancelled)
    ));
}

#[test]
fn r3_yen_prefix_comparison_and_stale_dijkstra_pops_poll() {
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    // 1. Long Yen prefix comparison polls across chunks and cancels immediately.
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Arc::new(Ctx::new(store.snapshot()));
    let prefix_len = 10_000usize;
    let mut p0: Vec<Edge> = (0..prefix_len as u64)
        .map(|k| Edge {
            from: k + 1,
            to: k + 2,
            p: 1,
            rev: false,
        })
        .collect();
    let mut p1 = p0.clone();
    let tail0 = Edge {
        from: prefix_len as u64 + 1,
        to: 900_001,
        p: 1,
        rev: false,
    };
    let tail1 = Edge {
        from: prefix_len as u64 + 1,
        to: 900_002,
        p: 1,
        rev: false,
    };
    p0.push(tail0);
    p1.push(tail1);
    let paths = vec![(p0, Cost::of(1.0)), (p1, Cost::of(2.0))];
    let mut banned: HbSet<Edge> = HbSet::default();
    let mut charge = super::super::ctx::OwnedCharge::new(&ctx, 0).unwrap();
    let c0 = super::super::ctx::CHECKS.with(Cell::get);
    let _ = ban_yen_prefix_edges(&ctx, &paths, prefix_len, &mut banned, &mut charge, 0).unwrap();
    let yen_checks = super::super::ctx::CHECKS.with(Cell::get) - c0;
    assert_eq!(banned.len(), 2);
    assert!(banned.contains(&tail0) && banned.contains(&tail1));
    assert!(
        yen_checks >= 4,
        "comparing two 10,000-edge Yen prefixes must poll >= 4 times, got {yen_checks}"
    );

    ctx.cancel.store(true, Ordering::Relaxed);
    let mut banned2: HbSet<Edge> = HbSet::default();
    let c1 = super::super::ctx::CHECKS.with(Cell::get);
    assert!(matches!(
        ban_yen_prefix_edges(&ctx, &paths, prefix_len, &mut banned2, &mut charge, 0),
        Err(Error::Cancelled)
    ));
    let cancel_checks = super::super::ctx::CHECKS.with(Cell::get) - c1;
    assert_eq!(
        cancel_checks, 1,
        "cancelled Yen prefix comparison must abort on the first 4096-edge chunk"
    );

    // 2. Stale Dijkstra heap pops across `run_dijkstra`, `run_dijkstra_pair`, and
    //    `run_dijkstra_pair_all`: compare decreasing-weight relaxations (~8,850 stale
    //    pops on the forward side, 212 settled forward nodes) against an
    //    identical-topology baseline with 0 stale pops and identical shortest cost.
    //    9,500 heavy dead-end incoming edges on `t` keep `heaps[1].len() > heaps[0].len()`
    //    throughout both runs so bidirectional search expands the exact same nodes in
    //    both `base` and `stale`.
    let n_u = 60usize;
    let n_v = 150usize;
    let n_dead = 9_500usize;
    let gstore = Store::in_memory(StoreOptions::default());
    let mut nt = String::new();
    for i in 0..n_u {
        nt.push_str(&format!("<urn:st:s> <urn:st:p> <urn:st:u:{i}> .\n"));
        for j in 0..n_v {
            nt.push_str(&format!("<urn:st:u:{i}> <urn:st:p> <urn:st:v:{j}> .\n"));
        }
    }
    for j in 0..n_v {
        nt.push_str(&format!("<urn:st:v:{j}> <urn:st:p> <urn:st:m> .\n"));
    }
    nt.push_str("<urn:st:m> <urn:st:p> <urn:st:t> .\n");
    for k in 0..n_dead {
        nt.push_str(&format!("<urn:st:dead:{k}> <urn:st:p> <urn:st:t> .\n"));
    }
    gstore
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let snap = gstore.snapshot();
    let s = snap.lookup_iri("urn:st:s").unwrap();
    let p = snap.lookup_iri("urn:st:p").unwrap();
    let m = snap.lookup_iri("urn:st:m").unwrap();
    let t = snap.lookup_iri("urn:st:t").unwrap();
    let us: Vec<u64> = (0..n_u)
        .map(|i| snap.lookup_iri(&format!("urn:st:u:{i}")).unwrap().0)
        .collect();
    let vs: Vec<u64> = (0..n_v)
        .map(|j| snap.lookup_iri(&format!("urn:st:v:{j}")).unwrap().0)
        .collect();
    let deads: Vec<u64> = (0..n_dead)
        .map(|k| snap.lookup_iri(&format!("urn:st:dead:{k}")).unwrap().0)
        .collect();

    let spec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Const(s),
        target: PathEnd::Const(t),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: None,
        max_visited: 100_000,
        weight: Some(Some(10)),
        default_weight: 1.0,
        reifies: Some(11),
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };

    let build_search = |stale: bool| -> (Arc<Ctx>, SearchContext, super::super::ctx::OwnedCharge) {
        let gctx = Arc::new(Ctx::new(snap.clone()));
        let mut charge = super::super::ctx::OwnedCharge::new(&gctx, 0).unwrap();
        let mut search =
            SearchContext::open(&gctx, &spec, ChargedPatternEdges::new(), &mut charge).unwrap();
        let mut put_w = |from: u64, to: u64, w: f64| {
            let b = search.retained_bytes();
            let _ = insert_hb_map(&mut search.weights, (from, p.0, to), w, &mut charge, b).unwrap();
        };
        // For `stale == true`: `s->u_i` has weight `i+1`, `u_i->v_j` has weight `500 - 2*i`
        // so total distance to `v_j` strictly decreases from 501 down to 442 (`59*150 = 8,850`
        // stale entries). For `stale == false`: `u_i->v_j` has weight `441 + 2*i`, giving
        // the exact same optimal distance `442` via `u_0` with 0 stale heap entries.
        for (i, &u) in us.iter().enumerate() {
            let w_end = (i + 1) as f64;
            let w_mid = if stale {
                (500 - 2 * i) as f64
            } else {
                (441 + 2 * i) as f64
            };
            put_w(s.0, u, w_end);
            for &v in &vs {
                put_w(u, v, w_mid);
            }
        }
        for &v in &vs {
            put_w(v, m.0, 200.0);
        }
        put_w(m.0, t.0, 1_000.0);
        for &d in &deads {
            put_w(d, t.0, 2_000.0);
        }
        (gctx, search, charge)
    };

    // Warm the snapshot block cache on both directions before comparing `CHECKS`
    // so cold block decodes do not inflate the baseline measurement.
    {
        let (ctx_w, mut search_w, mut ch_w) = build_search(false);
        let _ = search_w
            .run_dijkstra_pair(&ctx_w, &spec, s.0, t.0, None, None, &mut ch_w, 0)
            .unwrap();
    }

    // 2a. Single-source `run_dijkstra`
    let (ctx_b, mut search_b, mut ch_b) = build_search(false);
    let cb = super::super::ctx::CHECKS.with(Cell::get);
    let (_, dist_b) = search_b
        .run_dijkstra(
            &ctx_b,
            &spec,
            s.0,
            true,
            Some(&[m.0]),
            false,
            false,
            None,
            None,
            s.0,
            &mut ch_b,
            0,
        )
        .unwrap();
    let ss_base_checks = super::super::ctx::CHECKS.with(Cell::get) - cb;

    let (ctx_s, mut search_s, mut ch_s) = build_search(true);
    let cs = super::super::ctx::CHECKS.with(Cell::get);
    let (_, dist_s) = search_s
        .run_dijkstra(
            &ctx_s,
            &spec,
            s.0,
            true,
            Some(&[m.0]),
            false,
            false,
            None,
            None,
            s.0,
            &mut ch_s,
            0,
        )
        .unwrap();
    let ss_stale_checks = super::super::ctx::CHECKS.with(Cell::get) - cs;
    assert_eq!(dist_b.get(&m.0).unwrap().hi, 642.0);
    assert_eq!(dist_s.get(&m.0).unwrap().hi, 642.0);
    assert_eq!(search_b.visited, search_s.visited);
    assert!(
        ss_stale_checks >= ss_base_checks + 2,
        "run_dijkstra stale heap pops must add polls: stale={ss_stale_checks}, base={ss_base_checks}"
    );

    // 2b. Bidirectional `run_dijkstra_pair`
    let (ctx_b, mut search_b, mut ch_b) = build_search(false);
    let cb = super::super::ctx::CHECKS.with(Cell::get);
    let (_, cost_b) = search_b
        .run_dijkstra_pair(&ctx_b, &spec, s.0, t.0, None, None, &mut ch_b, 0)
        .unwrap()
        .unwrap();
    let pair_base_checks = super::super::ctx::CHECKS.with(Cell::get) - cb;

    let (ctx_s, mut search_s, mut ch_s) = build_search(true);
    let cs = super::super::ctx::CHECKS.with(Cell::get);
    let (_, cost_s) = search_s
        .run_dijkstra_pair(&ctx_s, &spec, s.0, t.0, None, None, &mut ch_s, 0)
        .unwrap()
        .unwrap();
    let pair_stale_checks = super::super::ctx::CHECKS.with(Cell::get) - cs;
    assert_eq!(cost_b, 1_642.0);
    assert_eq!(cost_s, 1_642.0);
    assert_eq!(search_b.visited, search_s.visited);
    assert!(
        pair_stale_checks >= pair_base_checks + 2,
        "run_dijkstra_pair stale heap pops must add polls: stale={pair_stale_checks}, base={pair_base_checks}"
    );

    // 2c. Bidirectional `run_dijkstra_pair_all` (`all = false` and `all = true`)
    for all in [false, true] {
        let (ctx_b, mut search_b, mut ch_b) = build_search(false);
        let cb = super::super::ctx::CHECKS.with(Cell::get);
        let out_b = search_b
            .run_dijkstra_pair_all(&ctx_b, &spec, s.0, t.0, all, false, &mut ch_b, 0)
            .unwrap();
        let all_base_checks = super::super::ctx::CHECKS.with(Cell::get) - cb;

        let (ctx_s, mut search_s, mut ch_s) = build_search(true);
        let cs = super::super::ctx::CHECKS.with(Cell::get);
        let out_s = search_s
            .run_dijkstra_pair_all(&ctx_s, &spec, s.0, t.0, all, false, &mut ch_s, 0)
            .unwrap();
        let all_stale_checks = super::super::ctx::CHECKS.with(Cell::get) - cs;
        assert!(!matches!(
            out_b,
            BidiWeightedOutcome::Empty | BidiWeightedOutcome::FallbackSingleSource
        ));
        assert!(!matches!(
            out_s,
            BidiWeightedOutcome::Empty | BidiWeightedOutcome::FallbackSingleSource
        ));
        assert_eq!(search_b.visited, search_s.visited);
        assert!(
            all_stale_checks >= all_base_checks + 2,
            "run_dijkstra_pair_all(all={all}) stale heap pops must add polls: stale={all_stale_checks}, base={all_base_checks}"
        );
    }
}

#[test]
fn pareto_frontier_pruning_and_lookup() {
    let mut v = Vec::new();
    assert!(pareto_insert(&mut v, 3, Cost::of(10.0)));
    assert_eq!(v, vec![(3, Cost::of(10.0))]);

    // Dominated: longer and equal/more expensive.
    assert!(!pareto_insert(&mut v, 3, Cost::of(10.0)));
    assert!(!pareto_insert(&mut v, 3, Cost::of(12.0)));
    assert!(!pareto_insert(&mut v, 5, Cost::of(10.0)));
    assert!(!pareto_insert(&mut v, 5, Cost::of(15.0)));

    // Shorter and more expensive: kept on frontier.
    assert!(pareto_insert(&mut v, 1, Cost::of(20.0)));
    assert_eq!(v, vec![(1, Cost::of(20.0)), (3, Cost::of(10.0))]);

    // Longer and strictly cheaper: kept on frontier.
    assert!(pareto_insert(&mut v, 5, Cost::of(4.0)));
    assert_eq!(
        v,
        vec![(1, Cost::of(20.0)), (3, Cost::of(10.0)), (5, Cost::of(4.0))]
    );

    // Lookup cheapest within length budget.
    assert_eq!(pareto_best_within(&v, 0), None);
    assert_eq!(pareto_best_within(&v, 1), Some((1, Cost::of(20.0))));
    assert_eq!(pareto_best_within(&v, 2), Some((1, Cost::of(20.0))));
    assert_eq!(pareto_best_within(&v, 3), Some((3, Cost::of(10.0))));
    assert_eq!(pareto_best_within(&v, 4), Some((3, Cost::of(10.0))));
    assert_eq!(pareto_best_within(&v, 5), Some((5, Cost::of(4.0))));
    assert_eq!(pareto_best_within(&v, 99), Some((5, Cost::of(4.0))));

    // Shorter and cheaper than several longer entries prunes them all.
    assert!(pareto_insert(&mut v, 2, Cost::of(4.0)));
    assert_eq!(v, vec![(1, Cost::of(20.0)), (2, Cost::of(4.0))]);

    // Same-length improvement replaces in place and prunes dominated tail.
    assert!(pareto_insert(&mut v, 4, Cost::of(2.0)));
    assert!(pareto_insert(&mut v, 2, Cost::of(1.5)));
    assert_eq!(v, vec![(1, Cost::of(20.0)), (2, Cost::of(1.5))]);
}

#[test]
fn opt_cost_lower_bound_handles_empty_and_infinite() {
    assert_eq!(opt_cost_min(None, None), None);
    assert_eq!(opt_cost_min(Some(Cost::of(3.0)), None), Some(Cost::of(3.0)));
    assert_eq!(opt_cost_min(None, Some(Cost::of(2.0))), Some(Cost::of(2.0)));
    assert_eq!(
        opt_cost_min(Some(Cost::of(3.0)), Some(Cost::of(2.0))),
        Some(Cost::of(2.0))
    );
    assert_eq!(opt_cost_add(None, Some(Cost::of(1.0))), None);
    assert_eq!(
        opt_cost_add(Some(Cost::of(1.0)), Some(Cost::INFINITE)),
        Some(Cost::INFINITE)
    );
    assert_eq!(
        opt_cost_min(Some(Cost::INFINITE), Some(Cost::of(5.0))),
        Some(Cost::of(5.0))
    );
}

struct FirstBatchWork {
    bound_slots: usize,
    ancestry_builds: usize,
    steps: usize,
    enqueues: usize,
}

fn reverse_first_rows(ttl: String, properties: &str, memory: Option<u64>) -> [(Term, usize); 2] {
    reverse_first_batches(ttl, properties, memory, 1)
        .map(|(rows, work)| (rows.unwrap().pop().unwrap(), work.steps))
}

fn reverse_first_batches(
    ttl: String,
    properties: &str,
    memory: Option<u64>,
    batch_rows: usize,
) -> [(Result<Vec<Term>>, FirstBatchWork); 2] {
    use crate::io::Source;
    use crate::sparql::{CursorOptions, FallbackPolicy, QueryOptions, query, select_cursor};
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let query_text = |limit: &str| {
        format!(
            "PREFIX ex: <http://example.org/> PREFIX path: <urn:x-sparkles:path#> \
             SELECT ?src {{ SERVICE path:search {{ [] {properties}{limit} }} }}"
        )
    };
    let opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: memory,
        ..Default::default()
    };
    let mut last_enqueues = 0;
    let mut last_builds = 0;
    let mut take_work = || {
        let total = test_hooks::REVERSE_WALK_ENQUEUES.with(|count| count.get());
        let builds = test_hooks::REVERSE_ANCESTRY_BUILDS.with(|count| count.get());
        let work = FirstBatchWork {
            bound_slots: test_hooks::REVERSE_BOUND_SLOTS.with(|count| count.replace(0)),
            ancestry_builds: builds - last_builds,
            steps: test_hooks::REVERSE_SUFFIX_STEPS.with(|count| count.replace(0)),
            enqueues: total - last_enqueues,
        };
        last_builds = builds;
        last_enqueues = total;
        work
    };
    take_work();
    let limit = format!(" ; path:limit {batch_rows}");
    let eager = query(snap.clone(), &query_text(&limit), &opts).and_then(|result| {
        let rows = result.rows()?;
        assert_eq!(rows.len(), batch_rows);
        Ok(rows
            .iter()
            .map(|row| row.values()[0].clone().unwrap())
            .collect())
    });
    let eager_work = take_work();

    let cursor_opts = CursorOptions {
        batch_rows,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let mut cursor = select_cursor(snap, &query_text(""), &opts, &cursor_opts).unwrap();
    let mut plans = vec![cursor.plan()];
    let path_plan = loop {
        let plan = plans.pop().expect("path-search operator in cursor plan");
        if plan.operator.operator == "PathSearch" {
            break plan;
        }
        plans.extend(&plan.children);
    };
    assert!(
        !path_plan.materializes
            && !path_plan.full_input_before_output
            && path_plan
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("streams matching paths")),
        "{path_plan:?}"
    );
    let streamed = cursor.next_batch().map(|batch| {
        let batch = batch.expect("cursor first batch");
        assert_eq!(batch.len(), batch_rows);
        (0..batch.len())
            .map(|i| batch.row(i).unwrap().values()[0].clone().unwrap())
            .collect()
    });
    [(eager, eager_work), (streamed, take_work())]
}

#[test]
fn reverse_chain_first_row_does_not_rewalk_closed_subtrees() {
    use std::fmt::Write as _;

    let n = 1024;
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> . \
         ex:a ex:p ex:x0 {| ex:w 0.5e0 |} . \
         ex:b ex:p ex:x0 {| ex:w 1e12 |} . ",
    );
    for i in 1..=n {
        write!(ttl, "ex:x{i} ex:p ex:x{} . ", i - 1).unwrap();
        if i < n {
            write!(ttl, "ex:x{i} ex:p ex:x{} . ", i + 1).unwrap();
        }
    }
    // The r -> xN edge wins the equal-length parent choice.
    let mut sibling_chain = String::new();
    for i in 1..=n {
        let prev = if i == 1 {
            "x0".to_owned()
        } else {
            format!("z{}", i - 1)
        };
        write!(sibling_chain, "ex:z{i} ex:p ex:{prev} . ").unwrap();
    }
    let sibling_exit =
        format!("{sibling_chain}ex:r ex:p ex:x{n} . ex:r ex:p ex:z{n} {{| ex:w 2.0e0 |}} . ");
    let sibling_entry = format!("{sibling_exit}ex:z{n} ex:p ex:r . ");
    let external_entry = format!("{sibling_exit}ex:b ex:p ex:r {{| ex:w 1e12 |}} . ");
    let ancestor_entry = format!("{sibling_exit}ex:x1 ex:p ex:r . ");
    let long_exit = format!("{sibling_chain}ex:x{n} ex:p ex:z{n} {{| ex:w 2.0e0 |}} . ");
    let target_cycle = format!(
        "ex:x0 ex:p ex:x{n} . ex:x0 ex:p ex:a {{| ex:w {}e0 |}} . ",
        n + 2
    );
    let expected = Term::NamedNode(oxrdf::NamedNode::new("http://example.org/a").unwrap());
    let mut regressions = Vec::new();
    for (case, extra, max_visited) in [
        ("closed chain", "", n + 3),
        ("unreachable sibling exit", sibling_exit.as_str(), 2 * n + 4),
        ("sibling entry", sibling_entry.as_str(), 2 * n + 4),
        ("external entry", external_entry.as_str(), 2 * n + 4),
        ("ancestor entry", ancestor_entry.as_str(), 2 * n + 4),
        ("out-of-budget exit", long_exit.as_str(), 2 * n + 3),
        ("target cycle", target_cycle.as_str(), n + 4),
    ] {
        let properties = format!(
            "path:source ?src ; path:target ex:x0 ; path:predicate ex:p ; \
             path:weight ex:w ; path:maxLength {} ; path:maxVisited {max_visited}",
            n + 2
        );
        // The cheapest source has no branches. Its one suffix check must be
        // independent of every unrelated branch on either chain.
        let rows = reverse_first_rows(format!("{ttl}{extra}"), &properties, None);
        for (engine, (first, steps)) in ["eager", "cursor"].into_iter().zip(rows) {
            assert_eq!(first, expected);
            if steps != 1 {
                regressions.push(format!(
                    "{engine} {case} took {steps} suffix steps for {max_visited} settled nodes"
                ));
            }
        }
    }
    assert!(regressions.is_empty(), "{regressions:#?}");

    // Make the branching x1 the first row. Its only exit via xN is too
    // long. One walk can examine the chain, even under the exact visit cap.
    ttl.push_str("ex:x1 ex:p ex:x0 {| ex:w 0.25e0 |} . ");
    let properties = format!(
        "path:source ?src ; path:target ex:x0 ; path:predicate ex:p ; \
         path:weight ex:w ; path:maxLength {} ; path:maxVisited {}",
        n + 2,
        2 * n + 3
    );
    for (source, steps) in reverse_first_rows(format!("{ttl}{long_exit}"), &properties, None) {
        assert_eq!(
            source,
            Term::NamedNode(oxrdf::NamedNode::new("http://example.org/x1").unwrap())
        );
        assert!(
            (n..=5 * n).contains(&steps),
            "branch took {steps} suffix steps"
        );
    }
}

#[test]
fn reverse_first_row_settles_shallow_hops_before_indexing() {
    // The reverse search records a's hops in cost order: t, then h, then y.
    // The route through y settles the competing length without indexing h.
    assert_shallow_first_row(
        "ex:a ex:p ex:t {| ex:w 0.5e0 |} . ex:a ex:p ex:h, ex:y . \
         ex:h ex:p ex:z . ex:z ex:p ex:w . ex:w ex:p ex:t . \
         ex:y ex:p ex:t {| ex:w 10e0 |} . ",
        4,
        8,
        8,
    );
}

#[test]
fn reverse_walk_settles_shallow_hops_before_indexing() {
    // At u the walk sees the return to a, then the deep exit through h,
    // then the exit through z that attains the three-edge lower bound.
    assert_shallow_first_row(
        "ex:a ex:p ex:t {| ex:w 0.5e0 |} . ex:a ex:p ex:u {| ex:w 2e0 |} . \
         ex:u ex:p ex:a, ex:z . ex:u ex:p ex:h {| ex:w 2e0 |} . \
         ex:h ex:p ex:c . ex:c ex:p ex:d . ex:d ex:p ex:t . \
         ex:z ex:p ex:t {| ex:w 10e0 |} . ",
        5,
        9,
        12,
    );
}

#[test]
fn reverse_walk_sibling_exit_precedes_deep_certificate() {
    assert_shallow_first_row(
        "ex:a ex:p ex:t {| ex:w 0.5e0 |} . ex:u1 ex:p ex:a {| ex:w 0.8e0 |} . \
         ex:u2 ex:p ex:a, ex:z . ex:h ex:p ex:c . ex:c ex:p ex:d . ex:d ex:p ex:t . \
         ex:a ex:p ex:u1 {| ex:w 2e0 |}, ex:u2 {| ex:w 2e0 |} . \
         ex:u1 ex:p ex:h {| ex:w 2e0 |} . ex:z ex:p ex:t {| ex:w 10e0 |} . ",
        5,
        10,
        20,
    );
}

#[test]
fn reverse_walk_descendant_exit_precedes_deep_certificate() {
    assert_shallow_first_row(
        "ex:a ex:p ex:t {| ex:w 0.5e0 |} . ex:u ex:p ex:a . ex:w ex:p ex:u, ex:z . \
         ex:h ex:p ex:c1 . ex:c1 ex:p ex:c2 . ex:c2 ex:p ex:c3 . ex:c3 ex:p ex:t . \
         ex:z ex:p ex:y . ex:a ex:p ex:u {| ex:w 2e0 |} . \
         ex:u ex:p ex:w {| ex:w 2e0 |}, ex:h {| ex:w 2e0 |} . ex:y ex:p ex:t {| ex:w 10e0 |} . ",
        6,
        12,
        24,
    );
}

#[test]
fn reverse_walk_deep_exit_prunes_dense_descendants() {
    assert_dense_first_row(
        "ex:a ex:p ex:b {| ex:w 2e0 |} . ex:b ex:p ex:a, ex:u . ex:u ex:p ex:b, ex:h . \
         ex:h ex:p ex:c . ex:c ex:p ex:d . ex:d ex:p ex:t . ",
        "u",
        1024,
        7,
        10,
        Some(2),
    );
}

#[test]
fn reverse_walk_tied_deep_children_yield_to_intervals() {
    assert_dense_first_row(
        "ex:a ex:p ex:b {| ex:w 2e0 |} . ex:b ex:p ex:a, ex:u . ex:u ex:p ex:b, ex:h . \
         ex:h ex:p ex:c1 {| ex:w 0.1e0 |} . ex:c1 ex:p ex:c2 . ex:c2 ex:p ex:d . ex:d ex:p ex:t . ",
        "u",
        128,
        7,
        11,
        Some(2),
    );
}

#[test]
fn reverse_walk_indexed_return_reaches_exit_before_tied_children() {
    // At u the shortest suffix through v returns via r, b and a. Visiting
    // v exposes the exit through z before any tied clique child expands.
    assert_dense_first_row(
        "ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:b, ex:v . ex:b ex:p ex:a . \
         ex:v ex:p ex:r, ex:z . ex:r ex:p ex:b . ex:z ex:p ex:y . ex:y ex:p ex:x . \
         ex:x ex:p ex:t {| ex:w 10e0 |} . ",
        "u",
        128,
        6,
        12,
        Some(3),
    );
}

#[test]
fn reverse_walk_tree_child_reaches_exit_before_tied_indexed_returns() {
    // At u the clique suffixes return through r. The tree child v can
    // instead take the exit through z at the same six-edge bound.
    assert_dense_first_row(
        "ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:b, ex:v . ex:b ex:p ex:a . \
         ex:v ex:p ex:u, ex:z . ex:r ex:p ex:b . ex:z ex:p ex:y . ex:y ex:p ex:x . \
         ex:x ex:p ex:t {| ex:w 10e0 |} . ",
        "r",
        128,
        6,
        12,
        Some(2),
    );
}

#[test]
fn reverse_walk_tied_clique_yields_after_one_visit() {
    // The reverse costs put the clique between the two indexed returns
    // in u's hop list. Its shorter slice starts first, then yields to v.
    assert_dense_first_row(
        "ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:b, ex:v, ex:s . ex:b ex:p ex:a . \
         ex:v ex:p ex:r {| ex:w 0.25e0 |}, ex:z . ex:s ex:p ex:r {| ex:w 2e0 |} . \
         ex:r ex:p ex:b . ex:z ex:p ex:y . ex:y ex:p ex:x . ex:x ex:p ex:t {| ex:w 10e0 |} . ",
        "u",
        128,
        6,
        13,
        Some(4),
    );
}

#[test]
fn reverse_walk_mixed_bound_clique_waits_for_tied_tree_exit() {
    // The return through s has six edges. Each clique return ties the
    // seven-edge exit through the tree child x.
    let edges = "ex:b1 ex:p ex:a . ex:b2 ex:p ex:b1 . ex:r2 ex:p ex:b1 . \
                 ex:u ex:p ex:b2, ex:s, ex:x . ex:r3 ex:p ex:r2 . ex:s ex:p ex:r2 {| ex:w 1.1e0 |} . \
                 ex:x ex:p ex:u, ex:z . ex:z ex:p ex:y1 . ex:y1 ex:p ex:y2 . ex:y2 ex:p ex:y3 . \
                 ex:y3 ex:p ex:t {| ex:w 10e0 |} . ex:a ex:p ex:u {| ex:w 2e0 |} . ";
    assert_dense_first_row(edges, "r3", 128, 7, 16, Some(5));

    // Reverse cost puts this second six-edge return after the entire
    // seven-edge clique. Resuming it reaches y1 before x can run.
    let interleaved = format!(
        "{edges} ex:u ex:p ex:late . ex:r2b ex:p ex:b1 . \
         ex:late ex:p ex:r2b {{| ex:w 2.5e0 |}}, ex:y1 . "
    );
    assert_dense_first_row(&interleaved, "r3", 128, 7, 18, Some(6));
}

#[test]
fn reverse_walk_pre_index_clique_yields_to_returning_interval() {
    // Checking v's interval finds a return via r. Visiting v then
    // exposes the exit through z at the same bound as the clique.
    assert_dense_first_row(
        "ex:u ex:p ex:a, ex:v . ex:r ex:p ex:a . ex:a ex:p ex:u {| ex:w 2e0 |} . \
         ex:v ex:p ex:r, ex:z . ex:z ex:p ex:y . ex:y ex:p ex:t {| ex:w 10e0 |} . ",
        "u",
        128,
        5,
        10,
        Some(4),
    );
}

#[test]
fn reverse_walk_tied_shallow_children_have_bounded_work() {
    assert_dense_first_row(
        "ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:a, ex:h . \
         ex:h ex:p ex:c {| ex:w 0.1e0 |} . ex:c ex:p ex:d . ex:d ex:p ex:t . ",
        "u",
        128,
        5,
        9,
        None,
    );
}

#[test]
fn reverse_walk_tied_sparse_child_can_settle_without_intervals() {
    assert_shallow_first_row(
        "ex:a ex:p ex:t {| ex:w 0.5e0 |} . ex:u ex:p ex:a . ex:w ex:p ex:u, ex:z . \
         ex:h ex:p ex:c . ex:c ex:p ex:d . ex:d ex:p ex:t . ex:z ex:p ex:y . \
         ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:w, ex:h . ex:y ex:p ex:t {| ex:w 10e0 |} . ",
        5,
        11,
        24,
    );
}

#[test]
fn reverse_walk_sparse_distinct_bounds_scan_only_current_groups() {
    use std::fmt::Write as _;

    let n = 128;
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> . ex:a ex:p ex:t {| ex:w 0.5e0 |} . \
         ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:b2 . ex:b2 ex:p ex:b1 . \
         ex:b1 ex:p ex:a . ex:r1 ex:p ex:a . ex:w ex:p ex:t {| ex:w 1e12 |} . ",
    );
    let mut detours = String::new();
    for i in 2..=n + 2 {
        write!(ttl, "ex:r{i} ex:p ex:r{} . ", i - 1).unwrap();
        if i >= 3 {
            write!(ttl, "ex:u ex:p ex:v{i} . ex:v{i} ex:p ex:r{i} . ").unwrap();
            if i <= n {
                write!(detours, "ex:v{i} ex:p ex:r{}, ex:r{} . ", i + 1, i + 2).unwrap();
            }
        }
    }
    let properties = format!(
        "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
         path:weight ex:w ; path:maxLength {} ; path:maxVisited {}",
        n + 6,
        2 * n + 8
    );
    let expected = Term::NamedNode(oxrdf::NamedNode::new("http://example.org/a").unwrap());
    // After u's N bounds, visits either have no mixed bounds or just two.
    for (extra, max_slots) in [("", 2 * n), (detours.as_str(), 6 * n)] {
        let rows = reverse_first_batches(format!("{ttl}{extra}"), &properties, None, 1);
        for (batch, _) in &rows {
            assert_eq!(batch.as_ref().unwrap(), std::slice::from_ref(&expected));
        }
        let slots = rows.each_ref().map(|(_, work)| work.bound_slots);
        let steps = rows.map(|(_, work)| work.steps);
        assert!(
            slots.iter().all(|&count| (n..=max_slots).contains(&count)),
            "eager and cursor bound-table slots {slots:?} for {n} distinct bounds"
        );
        assert!(
            steps.iter().all(|&count| count <= 64 * n),
            "eager and cursor suffix steps {steps:?}"
        );
    }
}

#[test]
fn reverse_walk_sparse_two_child_tie_settles_without_intervals() {
    let ttl = "@prefix ex: <http://example.org/> . ex:a ex:p ex:t {| ex:w 0.5e0 |} . \
               ex:a ex:p ex:u {| ex:w 2e0 |} . ex:u ex:p ex:a, ex:w1, ex:w2, ex:h . \
               ex:w1 ex:p ex:u, ex:w2, ex:h . ex:w2 ex:p ex:u {| ex:w 1.1e0 |}, ex:z . \
               ex:h ex:p ex:c . ex:c ex:p ex:d . ex:d ex:p ex:t . \
               ex:z ex:p ex:y . ex:y ex:p ex:t {| ex:w 1e12 |} . ";
    let properties = "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
                      path:weight ex:w ; path:maxLength 5";
    let expected = Term::NamedNode(oxrdf::NamedNode::new("http://example.org/a").unwrap());
    // A third child needs one hop and a two-unit visit. The two unrelated
    // leaves keep the larger tree's tie allowance exactly sufficient.
    let third = "ex:u ex:p ex:w0 . ex:w0 ex:p ex:u {| ex:w 0.9e0 |} . \
                 ex:s1 ex:p ex:t {| ex:w 1e12 |} . ex:s2 ex:p ex:t {| ex:w 1e12 |} . ";
    for extra in ["", third] {
        let rows = reverse_first_batches(format!("{ttl}{extra}"), properties, None, 1);
        for (batch, _) in &rows {
            assert_eq!(batch.as_ref().unwrap(), std::slice::from_ref(&expected));
        }
        assert_eq!(rows.map(|(_, work)| work.ancestry_builds), [0, 0]);
    }
}

#[test]
fn reverse_walk_cached_intervals_prune_returning_peers_before_enqueue() {
    use std::fmt::Write as _;

    let n = 1024;
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> . ex:a ex:p ex:t {| ex:w 0.5e0 |} . \
         ex:a ex:p ex:u {| ex:w 2e0 |} . ex:b ex:p ex:a . ex:u ex:p ex:b, ex:z . \
         ex:z ex:p ex:y . ex:y ex:p ex:t {| ex:w 10e0 |} . ex:w ex:p ex:t {| ex:w 1e12 |} . ",
    );
    for i in 0..n {
        write!(ttl, "ex:u ex:p ex:v{i} . ex:v{i} ex:p ex:b . ").unwrap();
    }
    let properties = format!(
        "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
         path:weight ex:w ; path:maxLength 5 ; path:maxVisited {}",
        n + 9
    );
    test_hooks::REVERSE_WALK_ENQUEUES.with(|count| count.set(0));
    test_hooks::REVERSE_ANCESTRY_BUILDS.with(|count| count.set(0));
    for (first, _) in reverse_first_rows(ttl, &properties, None) {
        assert_eq!(
            first,
            Term::NamedNode(oxrdf::NamedNode::new("http://example.org/a").unwrap())
        );
    }
    test_hooks::REVERSE_ANCESTRY_BUILDS.with(|count| assert_eq!(count.get(), 2));
    // Both engines need only the prefix through u to find the exit at z.
    test_hooks::REVERSE_WALK_ENQUEUES.with(|count| assert_eq!(count.get(), 2));
}

fn assert_dense_first_row(
    edges: &str,
    clique_parent: &str,
    n: usize,
    max_len: u32,
    visits: usize,
    enqueues: Option<usize>,
) {
    use std::fmt::Write as _;

    let mut ttl = format!(
        "@prefix ex: <http://example.org/> . ex:a ex:p ex:t {{| ex:w 0.5e0 |}} . \
         ex:w ex:p ex:t {{| ex:w 1e12 |}} . {edges}"
    );
    for i in 0..n {
        write!(ttl, "ex:u ex:p ex:v{i} . ex:v{i} ex:p ex:{clique_parent}").unwrap();
        for j in 0..n {
            if i != j {
                write!(ttl, ", ex:v{j}").unwrap();
            }
        }
        ttl.push_str(" . ");
    }
    let properties = format!(
        "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
         path:weight ex:w ; path:maxLength {max_len} ; path:maxVisited {}",
        n + visits
    );
    let rows = reverse_first_batches(ttl, &properties, None, 1);
    let steps = rows.each_ref().map(|(_, work)| work.steps);
    assert!(
        steps.iter().all(|&count| count <= 6 * n + 64),
        "eager and cursor suffix steps {steps:?} for {n} clique nodes"
    );
    for (batch, work) in rows {
        assert_eq!(
            batch.unwrap(),
            [Term::NamedNode(
                oxrdf::NamedNode::new("http://example.org/a").unwrap()
            )]
        );
        if let Some(expected) = enqueues {
            assert_eq!(work.enqueues, expected);
        }
    }
}

fn assert_shallow_first_row(edges: &str, max_len: u32, visits: usize, max_steps: usize) {
    use std::fmt::Write as _;

    for n in [1, 1024] {
        let mut ttl = format!("@prefix ex: <http://example.org/> . {edges}");
        for i in 0..n {
            write!(ttl, "ex:b{i} ex:p ex:t {{| ex:w 1e12 |}} . ").unwrap();
        }
        let properties = |cap| {
            format!(
                "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
                 path:weight ex:w ; path:maxLength {max_len} ; path:maxVisited {cap}"
            )
        };
        let cap = n + visits;
        // A competing route requires the forward ranking visits for a and t.
        for (result, _) in reverse_first_batches(ttl.clone(), &properties(cap - 1), None, 1) {
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains(&format!("visited more than {} nodes", cap - 1)),
                "{err}"
            );
        }
        test_hooks::REVERSE_ANCESTRY_BUILDS.with(|count| count.set(0));
        let rows = reverse_first_rows(ttl, &properties(cap), None);
        test_hooks::REVERSE_ANCESTRY_BUILDS.with(|count| assert_eq!(count.get(), 0));
        for (first, _) in &rows {
            assert_eq!(
                first,
                &Term::NamedNode(oxrdf::NamedNode::new("http://example.org/a").unwrap())
            );
        }
        let steps = rows.map(|(_, steps)| steps);
        assert!(
            steps.iter().all(|&count| count <= max_steps),
            "eager and cursor suffix steps with {n} unrelated sources: {steps:?}"
        );
    }
}

#[test]
fn reverse_batch_shared_deeper_neighbor_has_linear_suffix_work() {
    assert_shared_neighbor_batch(0, false);
}

#[test]
fn reverse_batch_shared_distant_neighbor_has_linear_suffix_work() {
    assert_shared_neighbor_batch(1, false);
    assert_shared_neighbor_batch(1024, false);
}

#[test]
fn reverse_batch_certifies_shared_hub_after_returning_child() {
    assert_shared_neighbor_batch(0, true);
    assert_shared_neighbor_batch(1, true);
}

fn assert_shared_neighbor_batch(extra_depth: usize, returning_child: bool) {
    use std::fmt::Write as _;

    let n = 1024;
    let mut ttl =
        String::from("@prefix ex: <http://example.org/> . ex:b ex:p ex:t {| ex:w 1e12 |} . ");
    let mut tail = "t".to_owned();
    for j in 0..extra_depth {
        write!(ttl, "ex:y{j} ex:p ex:{tail} . ").unwrap();
        tail = format!("y{j}");
    }
    let mut expected = Vec::new();
    for i in 0..n {
        let entry = if returning_child {
            write!(
                ttl,
                "ex:u{i} ex:p ex:a{i} . ex:a{i} ex:p ex:u{i} {{| ex:w 2e0 |}} . "
            )
            .unwrap();
            format!("u{i}")
        } else {
            format!("a{i}")
        };
        write!(
            ttl,
            "ex:a{i} ex:p ex:t {{| ex:w 0.5e0 |}} . ex:{entry} ex:p ex:h {{| ex:w 2e0 |}} . \
             ex:h ex:p ex:z{i} . ex:z{i} ex:p ex:{tail} . "
        )
        .unwrap();
        expected.push(format!("http://example.org/a{i}"));
    }
    expected.sort_unstable();

    // Each returning child adds one reverse visit and one edge to the detour.
    // Forward ranking settles only a_i and t per requested one-edge path.
    let cap = (4 + usize::from(returning_child)) * n + 3 + extra_depth;
    let max_len = 3 + usize::from(returning_child) + extra_depth;
    let batch = |visits| {
        let properties = format!(
            "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
             path:weight ex:w ; path:maxLength {max_len} ; path:maxVisited {visits}"
        );
        reverse_first_batches(ttl.clone(), &properties, None, n)
    };
    for (result, _) in batch(cap - 1) {
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains(&format!("visited more than {} nodes", cap - 1)),
            "{err}"
        );
    }

    let batches = batch(cap);
    for (result, _) in &batches {
        let mut sources: Vec<_> = result
            .as_ref()
            .unwrap()
            .iter()
            .map(|term| {
                let Term::NamedNode(source) = term else {
                    panic!("expected a source IRI: {term}")
                };
                source.as_str()
            })
            .collect();
        sources.sort_unstable();
        assert_eq!(sources, expected);
    }
    let steps = batches.map(|(_, work)| work.steps);
    // Include the single linear ancestry build when the depth gap exceeds one.
    let bound = if extra_depth == 0 {
        8 * n
    } else {
        16 * (n + extra_depth)
    };
    // Through a returning child the walk also checks the source and child hops.
    let bound = bound + if returning_child { 6 * n } else { 0 };
    assert!(
        steps.iter().all(|&count| (n..=bound).contains(&count)),
        "eager and cursor suffix steps for {n} branches and {extra_depth} extra levels: {steps:?}"
    );
}

#[test]
fn reverse_narrow_default_weights_fit_dense_branches_under_a_memory_cap() {
    use std::fmt::Write as _;

    let n = 256;
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> . \
         ex:a ex:q ex:b {| ex:unrelated 1 |} . ",
    );
    for i in 0..n {
        write!(ttl, "ex:d{i} ex:p ex:t . ").unwrap();
        for j in 0..n {
            write!(ttl, "ex:s{j} ex:p ex:d{i} . ").unwrap();
        }
    }
    let properties = "path:source ?src ; path:target ex:t ; path:predicate ex:p ; \
                      path:weight ex:absent ; path:maxLength 2";
    // The branch destinations alone would take at least 8 * n^2 bytes.
    for (first, steps) in reverse_first_rows(ttl, properties, Some(320 * 1024)) {
        let Term::NamedNode(source) = first else {
            panic!("expected an IRI, got {first}");
        };
        assert!(source.as_str().starts_with("http://example.org/d"));
        assert_eq!(steps, 0);
    }
}

#[test]
fn reverse_sparse_dead_backtrack_fits_under_a_memory_cap() {
    use std::fmt::Write as _;

    // Just past the 7/8 load factor of an 8192-bucket index. The cap admits
    // the reverse search but cannot absorb the interval index.
    let n = 7 * 8192 / 8 + 1;
    let mut ttl = String::from("@prefix ex: <http://example.org/> . ex:x1 ex:p ex:x2 . ");
    for i in 1..=n {
        write!(ttl, "ex:x{i} ex:p ex:x{} . ", i - 1).unwrap();
    }
    let properties = format!(
        "path:source ?src ; path:target ex:x0 ; path:predicate ex:p ; path:weight ex:absent ; \
         path:defaultWeight 1e308 ; path:maxLength {} ; path:maxVisited {}",
        n + 1,
        n + 1
    );
    let expected = Term::NamedNode(oxrdf::NamedNode::new("http://example.org/x1").unwrap());
    for (first, steps) in reverse_first_rows(ttl, &properties, Some(2700 * 1024)) {
        assert_eq!(first, expected);
        assert_eq!(steps, 3);
    }
}

#[test]
fn reverse_uncertified_hop_can_beat_a_longer_certified_suffix() {
    let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());
    let (root, source, exit) = (0, 1, 2);
    let mut dist = HbMap::default();
    let mut parent = HbMap::default();
    let mut link = |node, depth, next| {
        dist.insert(node, depth);
        parent.insert(
            (node, depth),
            Parent {
                node: next,
                p: 0,
                rev: false,
            },
        );
    };
    link(root, 0, root);
    link(source, 1, root);
    link(exit, 1, root);
    for node in 3..=6 {
        link(node, node as u32 - 1, node - 1);
    }

    let mut alternatives = ReverseAlternatives::default();
    let mut charge = ctx.charge(0).unwrap();
    alternatives
        .record(source, 6, Some(root), &mut charge, 0)
        .unwrap();
    let n = 128;
    for leaf in 100..100 + n {
        link(leaf, 2, source);
        alternatives
            .record(source, leaf, Some(root), &mut charge, alternatives.bytes)
            .unwrap();
        alternatives
            .record(leaf, exit, Some(source), &mut charge, alternatives.bytes)
            .unwrap();
    }
    let mut ancestry = None;
    let mut tree = ReverseHopTree {
        parent: &parent,
        dist: &dist,
        ancestry: &mut ancestry,
        charge_index: &|bytes| ctx.charge(bytes),
    };
    // The deep hop could certify length six. A returning child reaches
    // the length-three lower bound before the deep hop needs an index.
    let mut steps = 0;
    let threshold = alternatives
        .competing_length(
            &ctx,
            &mut tree,
            source,
            &alternatives.branches[&source],
            6,
            &mut || {
                steps += 1;
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(threshold, Some(3));
    assert!(ancestry.is_none());
    assert!(steps < 6 * n + 50, "{steps} steps");
}

#[test]
fn reverse_competing_suffixes_are_cached_and_poll_during_a_walk() {
    use std::sync::atomic::Ordering;

    let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());
    let (root, source, exit, upstream) = (0, 1, 2, 3);
    let mut dist = HbMap::default();
    let mut parent = HbMap::default();
    let mut link = |node, depth, p| {
        dist.insert(node, depth);
        parent.insert(
            (node, depth),
            Parent {
                node: p,
                p: 0,
                rev: false,
            },
        );
    };
    link(root, 0, root);
    link(source, 1, root);
    link(exit, 1, root);
    link(upstream, 2, source);
    let mut alternatives = ReverseAlternatives::default();
    let mut charge = ctx.charge(0).unwrap();
    for leaf in 1000..3048 {
        link(leaf, 2, source);
        alternatives
            .record(source, leaf, Some(root), &mut charge, alternatives.bytes)
            .unwrap();
        // Each leaf can return to the forbidden source. Only the last can exit.
        let dest = if leaf == 3047 { exit } else { source };
        alternatives
            .record(leaf, dest, Some(source), &mut charge, alternatives.bytes)
            .unwrap();
    }
    let mut ancestry = None;
    let mut tree = ReverseHopTree {
        parent: &parent,
        dist: &dist,
        ancestry: &mut ancestry,
        charge_index: &|bytes| ctx.charge(bytes),
    };
    // The first checkpoint during the walk must observe cancellation and
    // release its scratch without caching a partial answer.
    let cancel = ctx.cancel.clone();
    let hook = test_hooks::on_traversal_poll(move || cancel.store(true, Ordering::Relaxed));
    let retained = ctx.live_bytes();
    assert!(matches!(
        alternatives.chain_has_multi(&ctx, &mut tree, upstream, 2, 3),
        Err(Error::Cancelled)
    ));
    assert!(alternatives.branches[&source].competing.get().is_none());
    assert_eq!(ctx.live_bytes(), retained);
    drop(hook);
    ctx.cancel.store(false, Ordering::Relaxed);

    let mut limited = Ctx::new(store.snapshot());
    limited.mem_limit = 1024;
    assert!(matches!(
        alternatives.chain_has_multi(&limited, &mut tree, upstream, 2, 3),
        Err(Error::BudgetExceeded(_))
    ));
    assert!(alternatives.branches[&source].competing.get().is_none());
    assert_eq!(limited.live_bytes(), 0);

    // The upstream prefix leaves only two hops. Cache the exact threshold
    // of three so that a later request starting at the branch can use it.
    assert!(
        !alternatives
            .chain_has_multi(&ctx, &mut tree, upstream, 2, 3)
            .unwrap()
    );
    assert_eq!(
        alternatives.branches[&source].competing.get(),
        Some(&Some(3))
    );
    test_hooks::REVERSE_SUFFIX_STEPS.with(|count| count.set(0));
    assert!(
        alternatives
            .chain_has_multi(&ctx, &mut tree, source, 1, 3)
            .unwrap()
    );
    test_hooks::REVERSE_SUFFIX_STEPS.with(|count| assert_eq!(count.get(), 1));
}

/// Regression for Sol r4 P3: eager direct reconstruction in `ReverseWide` must transfer
/// the edge buffer credit into `eng.charge` instead of charging `len * size_of::<Edge>()`
/// on both the tree charge and `eng.charge` at the same time.
#[test]
fn eager_reverse_wide_direct_reconstruction_does_not_double_charge_edge_buffer() {
    use crate::io::Source;
    use crate::sparql::pool::QueryPool;
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;

    let chain_len = 400usize;
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         ex:c1 ex:p ex:t {| ex:w 1.0e-12 |} .\n\
         ex:b ex:p ex:t {| ex:w 1.0e0 |} .\n\
         ex:b ex:p ex:x {| ex:w 5.0e-1 |} .\n\
         ex:x ex:p ex:t {| ex:w 5.0e-1 |} .\n",
    );
    for i in 2..=chain_len {
        ttl += &format!("ex:c{i} ex:p ex:c{} {{| ex:w 0.0e0 |}} .\n", i - 1);
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let p = snap.lookup_iri("http://example.org/p").unwrap();
    let w = snap.lookup_iri("http://example.org/w").unwrap();
    let t = snap.lookup_iri("http://example.org/t").unwrap();
    let reifies = snap
        .lookup_iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies")
        .map(|id| id.0);
    let spec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Var(0),
        target: PathEnd::Const(t),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: Some(chain_len as u32),
        k: 1,
        limit: Some(chain_len),
        max_visited: 100_000,
        weight: Some(Some(w.0)),
        default_weight: 1.0,
        reifies,
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };

    // Measure the exact retained tree charge and weight cache charge directly so the
    // tight budget below depends on no magic constants.
    let measure_ctx = Ctx::new(snap.clone());
    let eng = Engine::new(&measure_ctx, &spec, None).unwrap();
    let (outcome, tree_charge) = eng.dijkstra_bounded(t.0, false, chain_len as u32).unwrap();
    assert!(
        matches!(outcome, BoundedTreeOutcome::ReverseWide { .. }),
        "fixture must exercise the ReverseWide direct-reconstruction arm"
    );
    let retained_tree = tree_charge.bytes();
    let weight_cache = eng.charge.bytes();
    let retained_results: u64 = (1..=chain_len as u64)
        .map(|k| k * (size_of::<Edge>() as u64) + 64)
        .sum();
    drop(tree_charge);
    drop(eng);
    drop(measure_ctx);

    // Allow retained tree + weight cache + all 400 retained results + 4 KiB headroom.
    // The 400th path's edge buffer is `400 * 32 = 12_800` bytes, so double-charging it
    // overflows this budget while single-charging via credit transfer fits cleanly.
    let tight_limit = retained_tree
        .saturating_add(weight_cache)
        .saturating_add(retained_results)
        .saturating_add(4 * 1024);

    let mut fast_ctx = Ctx::new(snap.clone());
    fast_ctx.mem_limit = tight_limit;
    let (tbl, _) = super::run(&fast_ctx, &spec, None, None, &[0])
        .expect("eager ReverseWide direct reconstruction must fit without double-charging");
    assert_eq!(tbl.len(), chain_len);
    assert!(
        fast_ctx.mem_peak() <= tight_limit,
        "fast peak {} exceeded tight limit {tight_limit}",
        fast_ctx.mem_peak()
    );
    drop(tbl);
    drop(fast_ctx);

    // Also exercise the pooled ledger path end-to-end through `query`.
    let q = format!(
        "PREFIX ex: <http://example.org/>\n\
         PREFIX path: <urn:x-sparkles:path#>\n\
         SELECT ?src WHERE {{ SERVICE path:search {{ [] path:source ?src ; \
          path:target ex:t ; path:predicate ex:p ; path:weight ex:w ; \
          path:maxLength {chain_len} ; path:limit {chain_len} }} }}"
    );
    let pool = QueryPool::new(tight_limit.saturating_add(256 * 1024));
    let pooled_opts = QueryOptions {
        max_memory_bytes: Some(tight_limit.saturating_add(64 * 1024)),
        pool: Some(pool.clone()),
        no_cache: true,
        ..Default::default()
    };
    let pooled_res = query(snap, &q, &pooled_opts)
        .expect("pooled eager ReverseWide direct reconstruction must succeed");
    drop(pooled_res);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn eager_unbounded_preserves_polling_and_visit_budget_precedence() {
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use rustc_hash::FxHashSet;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(StoreOptions::default());
    let data = "<urn:s> <urn:p> <urn:t> .\n";
    store
        .load(&[Source::from_bytes(
            data.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let find = |iri| snap.lookup_iri(iri).unwrap();
    let (s, p, t) = (find("urn:s"), find("urn:p"), find("urn:t"));

    let spec = PathSearchSpec {
        algorithm: Algorithm::Shortest,
        source: PathEnd::Const(s),
        target: PathEnd::Const(t),
        predicates: Some(vec![p.0]),
        directions: vec![Direction::Forward],
        direction: Direction::Forward,
        exclude: Vec::new(),
        max_degree: None,
        edge_pattern: None,
        min_len: 1,
        max_len: None,
        k: 1,
        limit: Some(1),
        max_visited: 0,
        weight: Some(None),
        default_weight: 1.0,
        reifies: None,
        path_index: None,
        edge_index: None,
        edge_s: None,
        edge_p: None,
        edge_o: None,
        edge: None,
        length: None,
        cost: None,
        graph: GraphFilter::Default,
    };

    // Pre-cancelled context: eager setup (`populate_lanes`) does not poll cancellation,
    // and eager unbounded `Engine::dijkstra` reports the `max_visited` error on the first
    // settled node before any `ctx.check()` runs.
    let cancelled_ctx = Arc::new(Ctx::new(snap.clone()));
    cancelled_ctx.cancel.store(true, Ordering::Relaxed);
    let eng = Engine::new(&cancelled_ctx, &spec, None)
        .expect("eager Engine::new must not poll during lane setup");
    let targets: FxHashSet<u64> = [t.0].into_iter().collect();
    let eager_err = eng
        .dijkstra(s.0, true, Some(&targets), false, false, None, None, s.0)
        .err()
        .expect("max_visited = 0 must fail");
    assert!(
        matches!(eager_err, Error::Invalid(ref msg) if msg.contains("maxVisited")),
        "eager unbounded Dijkstra must preserve visit-budget precedence over cancellation: {eager_err:?}"
    );

    // Streaming `SearchContext::open` polls during `populate_lanes` setup and reports
    // cancellation immediately.
    let mut charge = super::super::ctx::OwnedCharge::new(&cancelled_ctx, 0).unwrap();
    let stream_open_err = SearchContext::open(
        &cancelled_ctx,
        &spec,
        ChargedPatternEdges::new(),
        &mut charge,
    )
    .err()
    .expect("streaming SearchContext::open must poll cancellation during lane setup");
    assert!(
        matches!(stream_open_err, Error::Cancelled),
        "expected Error::Cancelled from streaming SearchContext::open, got {stream_open_err:?}"
    );

    // When opened before cancellation, streaming `run_dijkstra` polls on target setup
    // and reports `Error::Cancelled` before reaching `visit(1)`.
    cancelled_ctx.cancel.store(false, Ordering::Relaxed);
    let mut search = SearchContext::open(
        &cancelled_ctx,
        &spec,
        ChargedPatternEdges::new(),
        &mut charge,
    )
    .unwrap();
    cancelled_ctx.cancel.store(true, Ordering::Relaxed);
    let stream_err = search
        .run_dijkstra(
            &cancelled_ctx,
            &spec,
            s.0,
            true,
            Some(&[t.0]),
            false,
            false,
            None,
            None,
            s.0,
            &mut charge,
            0,
        )
        .err()
        .expect("streaming run_dijkstra must fail when cancelled");
    assert!(
        matches!(stream_err, Error::Cancelled),
        "expected Error::Cancelled from streaming run_dijkstra, got {stream_err:?}"
    );
}
