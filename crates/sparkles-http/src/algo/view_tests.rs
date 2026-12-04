use super::*;
use oxrdf::{Literal, NamedNode};

fn iri(s: &str) -> Option<Term> {
    Some(NamedNode::new_unchecked(format!("http://ex/{s}")).into())
}
fn int(n: i64) -> Option<Term> {
    Some(Literal::from(n).into())
}
fn dbl(v: f64) -> Option<Term> {
    Some(Literal::from(v).into())
}

fn communities() -> Kept {
    let vars = vec!["node".into(), "community".into()];
    let rows = vec![
        vec![iri("a"), int(1)],
        vec![iri("b"), int(1)],
        vec![iri("c"), int(1)],
        vec![iri("d"), int(2)],
    ];
    Kept::new(vars, rows, Some(json!({"communities": 2})), 7)
}

#[test]
fn the_answer_holds_the_listed_nodes_with_their_community_sizes() {
    let k = communities();
    let view = ViewOpts {
        nodes: Some(vec![
            "http://ex/d".into(),
            "http://ex/a".into(),
            "http://ex/a".into(),
            "http://ex/hidden".into(),
        ]),
        ..Default::default()
    };
    let a = k.answer(&view, true, usize::MAX);
    assert_eq!(
        a["head"]["vars"],
        json!(["node", "community", "communitySize"])
    );
    let b = a["results"]["bindings"].as_array().unwrap();
    // listed order, each node once, and nothing for a node the projection lacks
    assert_eq!(b.len(), 2);
    assert_eq!(b[0]["node"]["value"], "http://ex/d");
    assert_eq!(b[0]["communitySize"]["value"], "1");
    assert_eq!(b[1]["communitySize"]["value"], "3");
    assert_eq!(a["run"]["rows"], 4);
    assert_eq!(a["run"]["cached"], true);
    assert_eq!(a["summary"]["communities"], 2);
}

#[test]
fn top_orders_by_the_score_and_puts_missing_values_last() {
    let vars = vec!["node".into(), "score".into()];
    let rows = vec![
        vec![iri("a"), dbl(0.1)],
        vec![iri("b"), None],
        vec![iri("c"), dbl(0.7)],
        vec![iri("d"), dbl(0.3)],
    ];
    let k = Kept::new(vars, rows, None, 1);
    let view = ViewOpts {
        top: Some(3),
        ..Default::default()
    };
    let a = k.answer(&view, false, usize::MAX);
    let names: Vec<&str> = a["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["node"]["value"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["http://ex/c", "http://ex/d", "http://ex/a"]);
    assert_eq!(a["head"]["vars"], json!(["node", "score"]));
    // the row limit cuts the answer and says so
    let a = k.answer(&ViewOpts::default(), false, 2);
    assert_eq!(a["run"]["truncated"], true);
    assert_eq!(a["run"]["returned"], 2);
}

#[test]
fn hierarchical_sizes_count_per_level() {
    let vars = vec!["node".into(), "community".into(), "level".into()];
    let rows = vec![
        vec![iri("a"), int(1), int(0)],
        vec![iri("b"), int(1), int(0)],
        vec![iri("a"), int(1), int(1)],
        vec![iri("b"), int(2), int(1)],
    ];
    let k = Kept::new(vars, rows, None, 1);
    let view = ViewOpts {
        nodes: Some(vec!["http://ex/a".into()]),
        ..Default::default()
    };
    let a = k.answer(&view, false, usize::MAX);
    let b = a["results"]["bindings"].as_array().unwrap();
    assert_eq!(b.len(), 2, "a row for each level");
    assert_eq!(b[0]["communitySize"]["value"], "2");
    assert_eq!(b[1]["communitySize"]["value"], "1");
}

#[test]
fn view_members_are_split_and_checked() {
    let mut j =
        json!({"algorithm": "pageRank", "nodes": ["<http://ex/a>"], "keep": true, "top": 5});
    let v = ViewOpts::split(&mut j).ok().flatten().unwrap();
    assert_eq!(v.nodes, Some(vec!["http://ex/a".to_string()]));
    assert!(v.keep && !v.background);
    assert_eq!(v.top, Some(5));
    assert_eq!(j, json!({"algorithm": "pageRank"}));
    let mut j = json!({"algorithm": "pageRank"});
    assert!(matches!(ViewOpts::split(&mut j), Ok(None)));
    for bad in [
        json!({"async": true}),
        json!({"keep": "yes"}),
        json!({"nodes": "http://ex/a"}),
        json!({"nodes": ["not an iri"]}),
        json!({"nodes": [1]}),
        json!({"top": 0}),
        json!({"top": 20001}),
        json!({"nodes": vec!["http://ex/a"; MAX_NODES + 1]}),
    ] {
        let mut j = bad.clone();
        assert!(ViewOpts::split(&mut j).is_err(), "{bad}");
    }
}

fn key(commit: u64, view: &str) -> Key {
    Key {
        branch: uuid::Uuid::nil(),
        commit,
        view: view.into(),
        extra: String::new(),
        request: "view-tests".into(),
    }
}

#[test]
fn the_cache_is_keyed_bounded_and_charged_to_the_pool() {
    let cache = ViewCache::new();
    let k = Arc::new(communities());
    assert!(cache.put(None, key(u64::MAX, "a"), k.clone()));
    assert!(cache.get(&key(u64::MAX, "a")).is_some());
    assert!(cache.get(&key(u64::MAX, "b")).is_none(), "another view");
    assert!(
        cache.get(&key(u64::MAX - 1, "a")).is_none(),
        "another commit"
    );
    for i in 0..(MAX_ENTRIES as u64 + 3) {
        assert!(cache.put(None, key(i, "bound"), k.clone()));
    }
    assert_eq!(cache.stats().0, MAX_ENTRIES);
    assert!(
        cache.get(&key(0, "bound")).is_none(),
        "the oldest went first"
    );
    // a pool holds the result's bytes while it is kept, and gets them back after
    let pool = sparkles::sparql::pool::QueryPool::new(64 << 20);
    {
        let cache = ViewCache::new();
        assert!(cache.put(Some(&pool), key(1, "pool"), Arc::new(communities())));
        assert!(pool.granted() >= k.bytes);
        // the result holds the grant, so it is given back when the cache drops it
    }
    assert_eq!(pool.granted(), 0);
    // a pool without room keeps nothing
    let held = pool.try_grant(64 << 20).unwrap();
    let cache = ViewCache::new();
    assert!(!cache.put(Some(&pool), key(2, "pool"), Arc::new(communities())));
    assert!(cache.get(&key(2, "pool")).is_none());
    drop(held);
    // a newer result takes the memory of older ones when the pool is short
    // (8 MiB: half of it is one 4 MiB granule, room for one result)
    let small = sparkles::sparql::pool::QueryPool::new(8 << 20);
    assert!(cache.put(Some(&small), key(3, "pool"), Arc::new(communities())));
    assert!(cache.put(Some(&small), key(4, "pool"), Arc::new(communities())));
    assert!(cache.get(&key(3, "pool")).is_none());
    assert!(cache.get(&key(4, "pool")).is_some());
    // a result larger than the whole cache is never kept
    let mut big = communities();
    big.bytes = MAX_BYTES + 1;
    assert!(!cache.put(None, key(5, "pool"), Arc::new(big)));
}

fn sized(mb: u64) -> Arc<Kept> {
    let mut k = communities();
    k.bytes = mb << 20;
    Arc::new(k)
}

#[test]
fn the_cache_holds_at_most_half_the_pool() {
    let pool = sparkles::sparql::pool::QueryPool::new(64 << 20);
    let cache = ViewCache::new();
    assert!(!cache.put(Some(&pool), key(1, "half"), sized(40)));
    assert_eq!(pool.granted(), 0);
    assert!(cache.put(Some(&pool), key(2, "half"), sized(20)));
    assert!(cache.put(Some(&pool), key(3, "half"), sized(20)));
    assert!(pool.granted() <= 32 << 20, "{}", pool.granted());
    assert!(
        cache.get(&key(2, "half")).is_none(),
        "the older one gave way"
    );
    assert!(cache.get(&key(3, "half")).is_some());
}

#[test]
fn a_reader_keeps_a_dropped_result_charged() {
    let pool = sparkles::sparql::pool::QueryPool::new(64 << 20);
    let cache = ViewCache::new();
    assert!(cache.put(Some(&pool), key(1, "reader"), sized(20)));
    let reading = cache.get(&key(1, "reader")).unwrap();
    // a newer result pushes it out of the cache while it is read
    assert!(cache.put(Some(&pool), key(2, "reader"), sized(20)));
    assert!(cache.get(&key(1, "reader")).is_none());
    assert!(pool.granted() >= 40 << 20, "{}", pool.granted());
    drop(reading);
    assert!(pool.granted() < 40 << 20, "{}", pool.granted());
}

#[test]
fn an_answered_result_too_large_to_keep_keeps_its_charge() {
    let pool = sparkles::sparql::pool::QueryPool::new(64 << 20);
    let request = Arc::new(pool.try_grant(16 << 20).unwrap());
    let opts = QueryOptions {
        grant: Some(request.clone()),
        ..Default::default()
    };
    let mut held = Held::new(&opts);
    held.charge(40 << 20).unwrap();
    // another query holds the rest, and one more waits for admission
    let _other = pool.try_grant(16 << 20).unwrap();
    let _waiting = pool.enter(16 << 20, None);
    assert!(!keep_answered(
        Some(&pool),
        key(1, "big"),
        sized(40),
        &mut held
    ));
    assert_eq!(held.held, 40 << 20);
    assert!(request.granted() >= 40 << 20, "{}", request.granted());
}

#[test]
fn an_answer_stops_at_the_result_limit_before_it_is_all_written() {
    let vars = vec!["node".into(), "score".into()];
    let rows: Vec<_> = (0..10_000)
        .map(|i| vec![iri(&format!("n{i}")), dbl(i as f64)])
        .collect();
    let k = Kept::new(vars, rows, None, 1);
    let mut held = Held::unbounded();
    let e = k
        .write_answer(
            &ViewOpts::default(),
            true,
            usize::MAX,
            Some(4096),
            &mut held,
        )
        .unwrap_err();
    assert!(
        matches!(&e, sparkles::Error::BudgetExceeded(b) if b.kind == sparkles::BudgetKind::ResultBytes),
        "{e}"
    );
    // the buffer stopped near the limit, and what it held was charged
    assert!(held.held < 64 << 10, "{}", held.held);
    assert!(held.held > 0);
}

#[test]
fn the_whole_answer_buffer_is_charged() {
    for n in [0usize, 1, 3, 17, 64, 200, 777] {
        let vars = vec!["node".into(), "score".into()];
        let rows: Vec<_> = (0..n)
            .map(|i| vec![iri(&format!("n{i}")), dbl(i as f64)])
            .collect();
        let k = Kept::new(vars, rows, Some(json!({"iterations": 3})), 1);
        let mut held = Held::unbounded();
        let out = k
            .write_answer(&ViewOpts::default(), true, usize::MAX, None, &mut held)
            .unwrap();
        assert!(
            held.held >= out.capacity() as u64,
            "{n} rows: {} charged for a buffer of {}",
            held.held,
            out.capacity()
        );
    }
}

#[test]
fn a_large_binding_counts_against_the_memory_budget() {
    // one node with an 8 MiB IRI: its binding and the buffer both count
    let long = format!("http://ex/{}", "a".repeat(8 << 20));
    let vars = vec!["node".into(), "score".into()];
    let rows = vec![vec![Some(NamedNode::new_unchecked(long).into()), dbl(1.0)]];
    let k = Kept::new(vars, rows, None, 1);
    let mut held = Held {
        grant: None,
        limit: Some(20 << 20),
        held: 0,
    };
    let e = k
        .write_answer(&ViewOpts::default(), true, usize::MAX, None, &mut held)
        .unwrap_err();
    assert!(
        matches!(&e, sparkles::Error::BudgetExceeded(b) if b.kind == sparkles::BudgetKind::Memory),
        "{e}"
    );
    // with room for it, the answer is written
    let mut held = Held {
        grant: None,
        limit: Some(64 << 20),
        held: 0,
    };
    let out = k
        .write_answer(&ViewOpts::default(), true, usize::MAX, None, &mut held)
        .unwrap();
    assert!(held.held >= out.capacity() as u64);
}
