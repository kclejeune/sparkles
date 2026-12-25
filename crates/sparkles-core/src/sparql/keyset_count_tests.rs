//! `COUNT(*)` over a semi-join or anti-join counted against a set of the right input's
//! keys (`keyset_half_count`, roadmap item 1738): the eager kernel and the cursor's count
//! of a streamed join give the answer of the hash and merge kernels and of the generic
//! operators, with duplicate left rows, duplicate right keys, unbound left keys, a delta
//! and a cancelled query.

use super::cursor::{CursorOptions, FallbackPolicy, select_cursor};
use super::opt_tests::{PREFIXES, has_desc, load, solutions, update};
use super::*;
use crate::id::Id;
use crate::io::RdfFormat;
use crate::store::{Snapshot, Store, StoreOptions};
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn opts(opt: Optimizations) -> QueryOptions {
    QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    }
}

fn without() -> Optimizations {
    Optimizations::ALL.disable("keyset_half_count").unwrap()
}

fn eager(snap: &Arc<Snapshot>, text: &str, o: &QueryOptions) -> QueryResult {
    let text = format!("{PREFIXES}{text}");
    query(snap.clone(), &text, o).unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// The rows of a cursor over `text`, sorted, and its plan.
fn streamed(snap: &Arc<Snapshot>, text: &str, o: &QueryOptions) -> (Vec<String>, String) {
    let text = format!("{PREFIXES}{text}");
    let c = CursorOptions {
        batch_rows: 64,
        fallback: FallbackPolicy::AllowMaterialization,
        ..Default::default()
    };
    let mut cur =
        select_cursor(snap.clone(), &text, o, &c).unwrap_or_else(|e| panic!("{text}: {e}"));
    let mut out = Vec::new();
    while let Some(b) = cur.next_batch().unwrap() {
        for i in 0..b.len() {
            out.push(format!("{:?}", b.row(i).unwrap()));
        }
    }
    out.sort();
    (out, cur.plan_json().unwrap())
}

/// Whether one node of a cursor's plan, in its JSON form, counted by key set and spilled.
fn keyed_and_spilled(plan: &str) -> bool {
    use serde_json::Value;
    fn walk(v: &Value) -> bool {
        match v {
            Value::Object(m) => {
                if let Some(Value::Object(c)) = m.get("counters")
                    && c.get("countedByKey") == Some(&Value::Bool(true))
                    && c.get("spilledBytes")
                        .and_then(Value::as_u64)
                        .is_some_and(|n| n > 0)
                {
                    return true;
                }
                m.values().any(walk)
            }
            Value::Array(l) => l.iter().any(walk),
            _ => false,
        }
    }
    walk(&serde_json::from_str(plan).unwrap())
}

/// Every executor and switch gives one answer; returns it with whether the eager and
/// the cursor plan counted by key.
fn same(snap: &Arc<Snapshot>, text: &str) -> (Vec<String>, bool, bool) {
    let fast = eager(snap, text, &opts(Optimizations::ALL));
    let slow = eager(snap, text, &opts(Optimizations::NONE));
    let old = eager(snap, text, &opts(without()));
    assert_eq!(solutions(&fast), solutions(&slow), "{text}");
    assert_eq!(solutions(&fast), solutions(&old), "{text}");
    assert!(!has_desc(old.plan(), "by key set"), "{text}");
    let (sfast, plan) = streamed(snap, text, &opts(Optimizations::ALL));
    let (sslow, _) = streamed(snap, text, &opts(Optimizations::NONE));
    let (sold, oplan) = streamed(snap, text, &opts(without()));
    assert_eq!(sfast, sslow, "{text}");
    assert_eq!(sfast, sold, "{text}");
    assert!(!oplan.contains("countedByKey"), "{text}: {oplan}");
    (
        solutions(&fast),
        has_desc(fast.plan(), "by key set"),
        plan.contains("countedByKey"),
    )
}

/// Students with zero, one or two advisors, advisors who work for zero, one or two
/// organizations (one key many times on the right), and organizations in a few cities.
fn campus(students: usize) -> String {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for o in 0..40 {
        let city = ["Kyoto", "Lima", "Oslo"][o % 3];
        ttl.push_str(&format!("ex:o{o} a ex:Org ; ex:city \"{city}\" .\n"));
    }
    for a in 0..200 {
        ttl.push_str(&format!("ex:a{a} a ex:Professor .\n"));
        for k in 0..(a % 3) {
            ttl.push_str(&format!(
                "ex:a{a} ex:worksFor ex:o{} .\n",
                (a * 7 + k * 3) % 40
            ));
        }
    }
    for s in 0..students {
        ttl.push_str(&format!("ex:s{s} a ex:Student .\n"));
        for k in 0..(s % 3) {
            ttl.push_str(&format!(
                "ex:s{s} ex:advisor ex:a{} .\n",
                (s * 13 + k * 101) % 200
            ));
        }
    }
    ttl
}

const QUERIES: &[&str] = &[
    // the benchmark's exists-join
    "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Kyoto\" } }",
    "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER NOT EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Kyoto\" } }",
    "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:advisor ?a FILTER EXISTS { ?a ex:worksFor ?o } }",
    "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:advisor ?a FILTER NOT EXISTS { ?a ex:worksFor ?o } }",
    // a left key that OPTIONAL leaves unbound for students without an advisor
    "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student OPTIONAL { ?s ex:advisor ?a } OPTIONAL { ?a ex:worksFor ?w } FILTER(!BOUND(?w)) }",
    // the rows themselves, and a count of a variable, are not counted by key
    "SELECT ?s ?a WHERE { ?s a ex:Student ; ex:advisor ?a FILTER EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Kyoto\" } }",
    "SELECT (COUNT(?a) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER EXISTS { ?a ex:worksFor ?o } }",
    // nothing on the right
    "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Paris\" } }",
    "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER NOT EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Paris\" } }",
];

fn check(snap: &Arc<Snapshot>) -> bool {
    let mut used = false;
    for q in QUERIES {
        let (_, e, c) = same(snap, q);
        used |= e || c;
    }
    used
}

#[test]
fn counts_match_every_executor() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &campus(3000), RdfFormat::Turtle);
    let snap = s.snapshot();
    assert!(check(&snap), "no plan counted by key");
    // the benchmark's shape counts each student-advisor row once, however many Kyoto
    // organizations the advisor works for
    let (rows, _, _) = same(&snap, QUERIES[0]);
    let (none, _, _) = same(&snap, QUERIES[1]);
    let (all, _, _) = same(
        &snap,
        "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a }",
    );
    let n = |r: &[String]| -> i64 {
        r[0].trim_matches('"')
            .split('"')
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_eq!(n(&rows) + n(&none), n(&all), "{rows:?} {none:?} {all:?}");
    assert!(n(&rows) > 0 && n(&none) > 0);
}

#[test]
fn counts_follow_a_delta() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &campus(2000), RdfFormat::Turtle);
    let before = same(&s.snapshot(), QUERIES[0]).0;
    update(
        &s,
        "INSERT DATA { ex:s1 ex:advisor ex:a1 . ex:a1 ex:worksFor ex:o0 . ex:znew a ex:Student ; ex:advisor ex:a2 . ex:a2 ex:worksFor ex:o3 } ; \
         DELETE WHERE { ex:a5 ex:worksFor ?o }",
    );
    assert!(!s.snapshot().delta.is_empty());
    let after = same(&s.snapshot(), QUERIES[0]).0;
    assert_ne!(before, after);
    check(&s.snapshot());
}

#[test]
fn the_cursor_counts_a_streamed_semi_join_by_key_set() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &campus(3000), RdfFormat::Turtle);
    let snap = s.snapshot();
    let mut counted = false;
    for q in &QUERIES[..5] {
        let (_, plan) = streamed(&snap, q, &opts(Optimizations::ALL));
        counted |= plan.contains("countedByKey");
    }
    assert!(counted, "no cursor plan counted by key");
}

#[test]
fn the_eager_kernel_counts_left_rows() {
    let s = Store::in_memory(StoreOptions::default());
    let ctx = super::ctx::Ctx::new(s.snapshot());
    let id = |i: i64| Id::from_i64(i).unwrap();
    // left rows repeat keys and leave some unbound, right keys repeat
    let lk = vec![
        id(1),
        id(2),
        id(2),
        Id::UNDEF,
        id(3),
        id(9),
        id(1),
        Id::UNDEF,
    ];
    let rk = vec![id(2), id(1), id(2), id(2), id(7)];
    // 1, 2, 2, 1 match and both unbound rows are compatible with every right row
    assert_eq!(
        super::exec::keyset_half_count(&ctx, &lk, &rk, false).unwrap(),
        6
    );
    assert_eq!(
        super::exec::keyset_half_count(&ctx, &lk, &rk, true).unwrap(),
        2
    );
    // a left input long enough to be counted in parallel pieces
    let big: Vec<Id> = (0..200_000).map(|i| id(i % 1000)).collect();
    let right: Vec<Id> = (0..500).map(|i| id(i * 2)).collect();
    assert_eq!(
        super::exec::keyset_half_count(&ctx, &big, &right, false).unwrap(),
        100_000
    );
    assert_eq!(
        super::exec::keyset_half_count(&ctx, &big, &right, true).unwrap(),
        100_000
    );
    // a cancelled query stops
    ctx.cancel.store(true, Ordering::Relaxed);
    assert!(super::exec::keyset_half_count(&ctx, &big, &right, false).is_err());
}

#[test]
fn large_inputs_count_in_parallel_and_under_a_budget() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &campus(40_000), RdfFormat::Turtle);
    let snap = s.snapshot();
    assert!(check(&snap));
    // a budget too small for the inputs fails cleanly rather than overrunning
    let tight = QueryOptions {
        max_memory_bytes: Some(64 * 1024),
        ..opts(Optimizations::ALL)
    };
    let text = format!("{PREFIXES}{}", QUERIES[0]);
    assert!(query(snap.clone(), &text, &tight).is_err());
}

/// With spill on, the cursor's count still reads the build input through the streamed
/// join, which partitions it when the budget is tight, and the counts stay exact.
#[test]
fn cursor_counts_with_spill() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &campus(30_000), RdfFormat::Turtle);
    let snap = s.snapshot();
    let tmp = tempfile::tempdir().unwrap();
    let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
        dir: tmp.path().to_path_buf(),
        max_bytes: 1 << 28,
        query_bytes: 1 << 28,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    // a one-column right input of 30,000 students: the planner lowers the EXISTS under
    // a budget of 1 MiB, since the estimated 240 KB of its rows fit a quarter of it, and
    // the key set of 590 KB outgrows half of the room, so the count hands its keys to
    // the partitioned join; the left input is joined on ?s, so not sorted on ?a, and
    // takes the streamed join rather than a merge
    let wide = [
        "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER EXISTS { ?a a ex:Student } }",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s a ex:Student ; ex:advisor ?a FILTER NOT EXISTS { ?a a ex:Student } }",
        "SELECT (COUNT(*) AS ?c) WHERE { ?a a ex:Student ; ex:advisor ?b FILTER EXISTS { ?a a ex:Student } }",
    ];
    let mut spilled = false;
    for budget in [None, Some(1_000_000), Some(1 << 20), Some(1_100_000)] {
        let spilling = |opt| QueryOptions {
            max_memory_bytes: budget,
            spill: Some(spill.clone()),
            ..opts(opt)
        };
        for q in QUERIES[..5].iter().chain(&wide) {
            let (expected, _) = streamed(&snap, q, &opts(Optimizations::NONE));
            let (fast, plan) = streamed(&snap, q, &spilling(Optimizations::ALL));
            spilled |= keyed_and_spilled(&plan);
            let (old, _) = streamed(&snap, q, &spilling(without()));
            assert_eq!(fast, expected, "{q} under {budget:?}");
            assert_eq!(old, expected, "{q} under {budget:?}");
        }
    }
    assert!(
        spilled,
        "no key-set count handed its keys to the partitioned join"
    );
}

/// A count over a streamed half-join keeps to the cursor's batch caps: with a large row
/// cap and a small byte cap, its scratch is sized from the probe batches it reads, and a
/// spilled join's batches from the byte cap, so a budget smaller than the row cap's
/// scratch still counts. Joins on two variables count through the join's index, and
/// only a count by key set reports `countedByKey`.
#[test]
fn counts_keep_to_the_cursor_caps() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &campus(3000), RdfFormat::Turtle);
    let snap = s.snapshot();
    let tmp = tempfile::tempdir().unwrap();
    let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
        dir: tmp.path().to_path_buf(),
        max_bytes: 1 << 28,
        query_bytes: 1 << 28,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    let two = [
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:advisor ?a FILTER EXISTS { ?s ex:advisor ?a . ?a ex:worksFor ?o } }",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:advisor ?a FILTER NOT EXISTS { ?s ex:advisor ?a . ?a ex:worksFor ?o } }",
    ];
    let capped = CursorOptions {
        batch_rows: 1_000_000,
        batch_bytes: 4096,
        fallback: FallbackPolicy::AllowMaterialization,
    };
    let run = |q: &str, o: &QueryOptions| -> (Vec<String>, String) {
        let text = format!("{PREFIXES}{q}");
        let mut cur = select_cursor(snap.clone(), &text, o, &capped)
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        let mut out = Vec::new();
        while let Some(b) = cur.next_batch().unwrap_or_else(|e| panic!("{text}: {e}")) {
            for i in 0..b.len() {
                out.push(format!("{:?}", b.row(i).unwrap()));
            }
        }
        out.sort();
        (out, cur.plan_json().unwrap())
    };
    for q in two.iter().chain(&QUERIES[..5]) {
        let (expected, _) = streamed(&snap, q, &opts(Optimizations::NONE));
        for budget in [None, Some(2 << 20)] {
            for spill in [None, Some(spill.clone())] {
                let o = QueryOptions {
                    max_memory_bytes: budget,
                    spill,
                    ..opts(Optimizations::ALL)
                };
                let (got, plan) = run(q, &o);
                assert_eq!(got, expected, "{q} under {budget:?}: {plan}");
                if two.contains(q) {
                    assert!(!plan.contains("countedByKey"), "{q}: {plan}");
                }
            }
        }
    }
}

/// Semi, anti and MINUS joins that return rows filter by the set of the right keys in
/// both executors, and give the rows of the hash index and of the reference evaluator,
/// with keys either side leaves unbound, keys of every kind of term, and a delta.
#[test]
fn filtering_joins_return_the_rows_of_the_hash_index() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = campus(1500);
    for (i, term) in [
        "1",
        "\"01\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "1.0",
        "\"a\"@en",
        "\"a\"@en--ltr",
        "\"a\"",
        "true",
        "<<( ex:a ex:b \"c\" )>>",
        "<<( ex:a ex:b <<( ex:a ex:b 1 )>> )>>",
        "_:shared",
    ]
    .iter()
    .enumerate()
    {
        data.push_str(&format!("ex:l{i} ex:left {term} .\n"));
        if i % 2 == 0 {
            data.push_str(&format!("ex:r{i} ex:right {term} , {term} .\n"));
        }
    }
    load(&s, &data, RdfFormat::Turtle);
    let without = || Optimizations::ALL.disable("keyset_filter").unwrap();
    let queries = [
        "SELECT ?s ?a WHERE { ?s a ex:Student ; ex:advisor ?a MINUS { ?a ex:worksFor ?o . ?o ex:city \"Kyoto\" } }",
        "SELECT ?s ?a WHERE { ?s a ex:Student ; ex:advisor ?a FILTER EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Kyoto\" } }",
        "SELECT ?s ?a WHERE { ?s a ex:Student ; ex:advisor ?a FILTER NOT EXISTS { ?a ex:worksFor ?o . ?o ex:city \"Kyoto\" } }",
        // the left side leaves the key unbound, and then the right side does
        "SELECT ?s ?a WHERE { ?s a ex:Student OPTIONAL { ?s ex:advisor ?a } MINUS { ?a ex:worksFor ?o } }",
        "SELECT ?s ?a WHERE { ?s ex:advisor ?a MINUS { VALUES ?a { ex:a1 UNDEF ex:a4 ex:a1 } } }",
        // every kind of term as the key, compared as terms and not as values
        "SELECT ?s ?t WHERE { ?s ex:left ?t MINUS { ?r ex:right ?t } }",
        "SELECT ?s ?t WHERE { ?s ex:left ?t FILTER EXISTS { ?r ex:right ?t } }",
        // two shared variables keep the index
        "SELECT ?s ?a WHERE { ?s ex:advisor ?a MINUS { ?s a ex:Student ; ex:advisor ?a . ?a ex:worksFor ex:o3 } }",
    ];
    let check = |snap: &Arc<Snapshot>| {
        let mut used = false;
        for q in queries {
            let fast = eager(snap, q, &opts(Optimizations::ALL));
            let old = eager(snap, q, &opts(without()));
            let slow = eager(snap, q, &opts(Optimizations::NONE));
            assert_eq!(solutions(&fast), solutions(&old), "{q}");
            assert_eq!(solutions(&fast), solutions(&slow), "{q}");
            assert!(!has_desc(old.plan(), "by compact key set"), "{q}");
            used |= has_desc(fast.plan(), "by compact key set");
            super::opt_tests::same_as_reference_on(snap, &format!("{PREFIXES}{q}"), &fast);
            let (sfast, _) = streamed(snap, q, &opts(Optimizations::ALL));
            let (sold, _) = streamed(snap, q, &opts(without()));
            assert_eq!(sfast, sold, "{q}");
            assert_eq!(sfast.len(), solutions(&fast).len(), "{q}");
        }
        assert!(used, "no join filtered by its key set");
    };
    check(&s.snapshot());
    update(
        &s,
        "INSERT DATA { ex:a0 ex:worksFor ex:o0 . ex:lnew ex:left \"new\" . ex:rnew ex:right \"new\" } ; \
         DELETE WHERE { ex:a7 ex:worksFor ?o }",
    );
    check(&s.snapshot());
}
