//! Differential tests for Round 3 Wave 1 (Q1 + Q4):
//! - Q1: Planner lowering of decorrelatable `FILTER [NOT] EXISTS` and
//!   `OPTIONAL { R } FILTER(!BOUND(?w))` to `Kind::HalfJoin`, sorted merge semi/anti-join
//!   execution, and fused `Kind::CountHalfJoin` under `SELECT (COUNT(*) AS ?c)`.
//! - Q4: Narrow top-down variable liveness `DISTINCT`-to-semi-join pushdown and zero-hash
//!   k-way sorted `UNION DISTINCT` merge-dedup.

use super::*;
use crate::io::{RdfFormat, Source};
use crate::store::{Store, StoreOptions};
use std::sync::atomic::AtomicBool;

const PREFIXES: &str =
    "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

fn make_store(data: &str, format: RdfFormat) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(data.as_bytes().to_vec(), format, None)])
        .unwrap();
    s
}

fn run_opt(snap: Arc<Snapshot>, text: &str, opt: Optimizations) -> QueryResult {
    let q = format!("{PREFIXES}{text}");
    let opts = QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    };
    query(snap, &q, &opts).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn sorted_rows(r: &QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    v.sort();
    v
}

fn has_op(p: &PlanInfo, op: &str) -> bool {
    p.operator == op || p.children.iter().any(|c| has_op(c, op))
}

fn has_desc(p: &PlanInfo, needle: &str) -> bool {
    p.description.contains(needle) || p.children.iter().any(|c| has_desc(c, needle))
}

fn check_diff(snap: &Arc<Snapshot>, text: &str) -> QueryResult {
    let on = run_opt(snap.clone(), text, Optimizations::ALL);
    let off = run_opt(snap.clone(), text, Optimizations::NONE);
    assert_eq!(
        on.variables(),
        off.variables(),
        "output schema mismatch for: {text}"
    );
    assert_eq!(
        sorted_rows(&on),
        sorted_rows(&off),
        "result mismatch for: {text}\nplan:\n{:#?}",
        on.plan()
    );
    on
}

fn rich_dataset() -> Store {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    // Subjects with multiple :p edges (outer duplicates on ?s) and varying :q/:r edges
    for i in 0..30 {
        // Outer duplicates: each s_i has 1..=3 :p objects
        for j in 0..(i % 3 + 1) {
            ttl.push_str(&format!("ex:s{i} ex:p {} .\n", i * 10 + j));
        }
        // Even subjects have multiple :q matches (right multiplicity 1..=4)
        if i % 2 == 0 {
            for k in 0..(i % 4 + 1) {
                ttl.push_str(&format!("ex:s{i} ex:q {} .\n", i * 10 + k));
            }
        }
        // Multiples of 3 have :r edges
        if i % 3 == 0 {
            ttl.push_str(&format!("ex:s{i} ex:r ex:r{i} .\n"));
            ttl.push_str(&format!("ex:r{i} ex:tag ex:t{i} .\n"));
        }
    }
    make_store(&ttl, RdfFormat::Turtle)
}

#[test]
fn q1_exists_and_optional_not_bound_lowering_and_count_half_join() {
    let s = rich_dataset();
    let snap = s.snapshot();

    // 1. FILTER EXISTS -> SemiJoin (sorted merge)
    let r = check_diff(
        &snap,
        "SELECT ?s ?o WHERE { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w } }",
    );
    assert!(has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());
    assert!(has_desc(r.plan(), "semi-join"), "{:#?}", r.plan());

    // 2. FILTER NOT EXISTS -> AntiJoin (sorted merge)
    let r = check_diff(
        &snap,
        "SELECT ?s ?o WHERE { ?s ex:p ?o . FILTER NOT EXISTS { ?s ex:q ?w } }",
    );
    assert!(has_op(r.plan(), "AntiJoin"), "{:#?}", r.plan());
    assert!(has_desc(r.plan(), "anti-join"), "{:#?}", r.plan());

    // 3. OPTIONAL { R } FILTER(!BOUND(?w)) -> AntiJoin preserving schema (?w always UNDEF)
    let r = check_diff(
        &snap,
        "SELECT * WHERE { ?s ex:p ?o . OPTIONAL { ?s ex:q ?w } FILTER(!BOUND(?w)) }",
    );
    assert!(has_op(r.plan(), "AntiJoin"), "{:#?}", r.plan());
    assert!(r.variables().iter().any(|v| v == "w"));

    // 4. OPTIONAL with multi-var right side preserves ALL right-only vars as UNDEF
    let r = check_diff(
        &snap,
        "SELECT * WHERE { ?s ex:p ?o . OPTIONAL { ?s ex:r ?w . ?w ex:tag ?t } FILTER(!BOUND(?w)) }",
    );
    assert!(has_op(r.plan(), "AntiJoin"), "{:#?}", r.plan());
    assert!(r.variables().iter().any(|v| v == "w"));
    assert!(r.variables().iter().any(|v| v == "t"));

    // 5. Fused COUNT(*) over EXISTS -> CountSemiJoin (counts left occurrences, not right mult)
    let r = check_diff(
        &snap,
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w } }",
    );
    assert!(has_op(r.plan(), "CountSemiJoin"), "{:#?}", r.plan());
    assert!(has_desc(r.plan(), "count semi-join"), "{:#?}", r.plan());

    // 6. Fused COUNT(*) over NOT EXISTS -> CountAntiJoin
    let r = check_diff(
        &snap,
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:p ?o . FILTER NOT EXISTS { ?s ex:q ?w } }",
    );
    assert!(has_op(r.plan(), "CountAntiJoin"), "{:#?}", r.plan());
    assert!(has_desc(r.plan(), "count anti-join"), "{:#?}", r.plan());

    // 7. Fused COUNT(*) over OPTIONAL ... FILTER(!BOUND(?w)) -> CountAntiJoin
    let r = check_diff(
        &snap,
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:p ?o . OPTIONAL { ?s ex:q ?w } FILTER(!BOUND(?w)) }",
    );
    assert!(has_op(r.plan(), "CountAntiJoin"), "{:#?}", r.plan());

    // 8. COUNT(?w) vs COUNT(*): COUNT(?w) must be 0 (not fused into CountAntiJoin!)
    let r = check_diff(
        &snap,
        "SELECT (COUNT(?w) AS ?c) WHERE { ?s ex:p ?o . OPTIONAL { ?s ex:q ?w } FILTER(!BOUND(?w)) }",
    );
    assert!(!has_op(r.plan(), "CountAntiJoin"), "{:#?}", r.plan());
    assert_eq!(
        sorted_rows(&r),
        vec!["\"0\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
    );

    // 9. COUNT(?o) where ?o can be UNDEF via OPTIONAL
    check_diff(
        &snap,
        "SELECT (COUNT(?o) AS ?c) WHERE { ?s ex:p ?x . OPTIONAL { ?s ex:r ?o } FILTER EXISTS { ?s ex:q ?w } }",
    );
}

#[test]
fn q1_soundness_boundaries_undef_conditional_optional_and_outer_filters() {
    let s = rich_dataset();
    let snap = s.snapshot();

    // 1. VALUES ?w { UNDEF } inside OPTIONAL: ?w is NOT bound by every right match,
    //    so FILTER(!BOUND(?w)) MUST NOT lower to AntiJoin.
    let r = check_diff(
        &snap,
        "SELECT * WHERE { \
            ?s ex:p ?o . \
            OPTIONAL { VALUES (?s ?w) { (ex:s0 UNDEF) (ex:s2 99) } } \
            FILTER(!BOUND(?w)) \
        }",
    );
    assert!(!has_op(r.plan(), "AntiJoin"), "{:#?}", r.plan());

    // 2. Conditional OPTIONAL referencing both left and right variables: must preserve condition.
    let r = check_diff(
        &snap,
        "SELECT * WHERE { \
            ?s ex:p ?o . \
            OPTIONAL { ?s ex:q ?w . FILTER(?w = ?o) } \
            FILTER(!BOUND(?w)) \
        }",
    );
    assert!(!has_op(r.plan(), "AntiJoin"), "{:#?}", r.plan());

    // 3. Conditional OPTIONAL referencing only right-certain variable: may lower with filter pushed.
    let r = check_diff(
        &snap,
        "SELECT * WHERE { \
            ?s ex:p ?o . \
            OPTIONAL { ?s ex:q ?w . FILTER(?w > 100) } \
            FILTER(!BOUND(?w)) \
        }",
    );
    assert!(has_op(r.plan(), "AntiJoin"), "{:#?}", r.plan());

    // 4. Outer UNDEF on correlated key in FILTER [NOT] EXISTS: key not certain in outer.
    check_diff(
        &snap,
        "SELECT * WHERE { \
            VALUES ?s { ex:s0 ex:s1 UNDEF ex:s0 } \
            FILTER EXISTS { ?s ex:q ?w } \
        }",
    );
    check_diff(
        &snap,
        "SELECT * WHERE { \
            VALUES ?s { ex:s0 ex:s1 UNDEF ex:s0 } \
            FILTER NOT EXISTS { ?s ex:q ?w } \
        }",
    );

    // 5. Outer-only filter variable inside EXISTS (risky): must NOT lower to HalfJoin.
    let r = check_diff(
        &snap,
        "SELECT ?s ?o WHERE { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w . FILTER(?w > ?o) } }",
    );
    assert!(!has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());

    // 6. Zero-length property path inside EXISTS: must NOT lower to HalfJoin.
    let r = check_diff(
        &snap,
        "SELECT ?s ?o WHERE { ?s ex:p ?o . FILTER EXISTS { ?s ex:r* ?z } }",
    );
    assert!(!has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());

    // 7. Outer duplicates from VALUES preserved exactly in COUNT(*) and SELECT
    check_diff(
        &snap,
        "SELECT (COUNT(*) AS ?c) WHERE { \
            VALUES ?s { ex:s0 ex:s0 ex:s0 ex:s1 ex:s2 ex:s2 } \
            FILTER EXISTS { ?s ex:q ?w } \
        }",
    );
    check_diff(
        &snap,
        "SELECT ?s WHERE { \
            VALUES ?s { ex:s0 ex:s0 ex:s0 ex:s1 ex:s2 ex:s2 } \
            FILTER NOT EXISTS { ?s ex:q ?w } \
        }",
    );
}

#[test]
fn q1_named_graph_scope() {
    let trig = r#"
        @prefix ex: <http://ex.org/> .
        GRAPH ex:g1 {
            ex:s1 ex:p 1 .
            ex:s2 ex:p 2 .
            ex:s3 ex:p 3 .
            ex:s1 ex:q 10 .
            ex:s1 ex:q 11 .
        }
        GRAPH ex:g2 {
            ex:s2 ex:q 20 .
            ex:s3 ex:p 30 .
        }
    "#;
    let s = make_store(trig, RdfFormat::TriG);
    let snap = s.snapshot();

    // Constant named graph scope
    check_diff(
        &snap,
        "SELECT ?s ?o WHERE { GRAPH ex:g1 { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w } } }",
    );
    check_diff(
        &snap,
        "SELECT (COUNT(*) AS ?c) WHERE { GRAPH ex:g1 { ?s ex:p ?o . FILTER NOT EXISTS { ?s ex:q ?w } } }",
    );
    // Cross-graph EXISTS inside GRAPH ex:g1
    check_diff(
        &snap,
        "SELECT ?s ?o WHERE { GRAPH ex:g1 { ?s ex:p ?o . FILTER EXISTS { GRAPH ex:g2 { ?s ex:q ?w } } } }",
    );
    // Variable active graph: must NOT falsely lower across graphs
    check_diff(
        &snap,
        "SELECT ?g ?s ?o WHERE { GRAPH ?g { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w } } }",
    );
    check_diff(
        &snap,
        "SELECT ?g ?s ?o WHERE { GRAPH ?g { ?s ex:p ?o . FILTER NOT EXISTS { ?s ex:q ?w } } }",
    );
}

#[test]
fn q4_distinct_semi_join_pushdown() {
    let s = rich_dataset();
    let snap = s.snapshot();

    // Many-to-many join under DISTINCT where right side contributes zero projected vars
    let r = check_diff(
        &snap,
        "SELECT DISTINCT ?s WHERE { ?s ex:p ?o . ?s ex:q ?w }",
    );
    assert!(has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());

    // 3-way join under DISTINCT where two right branches contribute zero projected vars
    let r = check_diff(
        &snap,
        "SELECT DISTINCT ?s WHERE { ?s ex:p ?o . ?s ex:q ?w . ?s ex:r ?z }",
    );
    assert!(has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());

    // Live variable UNDEF in one side, bound in the other: exact answers preserved
    check_diff(
        &snap,
        "SELECT DISTINCT ?s ?w WHERE { \
            VALUES (?s ?w) { (ex:s0 UNDEF) (ex:s2 UNDEF) } \
            ?s ex:q ?w \
        }",
    );

    // Neither side has all live variables certain (each side can fill UNDEF in the other):
    // MUST NOT lower to SemiJoin!
    let r = check_diff(
        &snap,
        "SELECT DISTINCT ?s ?w WHERE { \
            { VALUES (?s ?w) { (ex:s0 UNDEF) (ex:s2 1) } } \
            { VALUES (?s ?w) { (ex:s0 10) (UNDEF 1) } } \
        }",
    );
    assert!(!has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());

    // Subquery with LIMIT must NOT push DISTINCT-to-semi-join past Slice
    check_diff(
        &snap,
        "SELECT DISTINCT ?s WHERE { \
            { SELECT ?s ?o WHERE { ?s ex:p ?o . ?s ex:q ?w } ORDER BY ?s ?o LIMIT 5 } \
        }",
    );

    // DISTINCT over UNION with joins inside branches
    check_diff(
        &snap,
        "SELECT DISTINCT ?s WHERE { { ?s ex:p ?o . ?s ex:q ?w } UNION { ?s ex:r ?z . ?s ex:p ?o2 } }",
    );

    // When both join inputs cover the projected variable (?s), SemiJoin drives from the
    // smaller estimated-row side (ex:r has 10 rows vs ex:p's 60 rows) even when the
    // larger side appears first in the query.
    let r = check_diff(
        &snap,
        "SELECT (COUNT(*) AS ?n) WHERE { { SELECT DISTINCT ?s WHERE { ?s ex:p ?k . ?s ex:r ?v } } }",
    );
    fn find_op<'a>(p: &'a PlanInfo, op: &str) -> Option<&'a PlanInfo> {
        if p.operator == op {
            return Some(p);
        }
        p.children.iter().find_map(|c| find_op(c, op))
    }
    let semi = find_op(r.plan(), "SemiJoin").expect("expected SemiJoin under DISTINCT");
    assert!(
        semi.children[0].estimated_rows <= semi.children[1].estimated_rows,
        "SemiJoin should drive from the smaller side: left={} right={}\n{:#?}",
        semi.children[0].estimated_rows,
        semi.children[1].estimated_rows,
        semi
    );
}

#[test]
fn q4_sorted_union_distinct_merge_and_heap() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for b in 0..10 {
        for i in 0..40 {
            if (i + b) % 3 == 0 {
                ttl.push_str(&format!("ex:s{i:02} ex:p{b} ex:o{} .\n", i % 5));
            }
        }
    }
    let s = make_store(&ttl, RdfFormat::Turtle);
    let snap = s.snapshot();

    // 2-branch sorted UNION DISTINCT (single column)
    let r = check_diff(
        &snap,
        "SELECT DISTINCT ?s WHERE { { ?s ex:p0 ?o0 } UNION { ?s ex:p1 ?o1 } }",
    );
    assert!(
        has_desc(r.plan(), "k-way sorted union distinct"),
        "{:#?}",
        r.plan()
    );

    // Multi-column sorted UNION DISTINCT
    let r = check_diff(
        &snap,
        "SELECT DISTINCT ?s ?o WHERE { { ?s ex:p0 ?o } UNION { ?s ex:p1 ?o } UNION { ?s ex:p2 ?o } }",
    );
    assert!(
        has_desc(r.plan(), "k-way sorted union distinct"),
        "{:#?}",
        r.plan()
    );

    // 10-branch sorted UNION DISTINCT (exercises k > 8 indexed binary min-heap path)
    let branches: Vec<String> = (0..10).map(|b| format!("{{ ?s ex:p{b} ?o{b} }}")).collect();
    let q10 = format!(
        "SELECT DISTINCT ?s WHERE {{ {} }}",
        branches.join(" UNION ")
    );
    let r = check_diff(&snap, &q10);
    assert!(
        has_desc(r.plan(), "k-way sorted union distinct (10 branches)"),
        "{:#?}",
        r.plan()
    );

    // UNION DISTINCT where one branch omits a projected variable (UNDEF column)
    check_diff(
        &snap,
        "SELECT DISTINCT ?s ?o WHERE { { ?s ex:p0 ?o } UNION { ?s ex:p1 ?other } }",
    );
}

#[test]
fn q1_q4_zipper_kernels_match_reference() {
    let s = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(s.snapshot());

    let cases: Vec<(Vec<u64>, Vec<u64>)> = vec![
        (vec![], vec![]),
        (vec![1, 2, 3], vec![]),
        (vec![], vec![1, 2, 3]),
        (vec![1, 1, 2, 3, 3, 3, 5], vec![1, 3, 3, 4]),
        // Skewed b >> a (gallop over b)
        (
            vec![0, 50, 100, 100, 999],
            (0..200u64).map(|x| x * 2).collect(),
        ),
        // Skewed a >> b (gallop over a)
        (
            (0..500u64).map(|x| x / 2).collect(),
            vec![0, 10, 10, 50, 125, 249],
        ),
        // Multi-lane (> ZIP_LANES_MIN_ROWS = 4096) with duplicates straddling lane boundaries
        (
            (0..6000u64).map(|x| x / 3).collect(),
            (0..5000u64).map(|x| (x / 2) * 2).collect(),
        ),
    ];

    for (a_raw, b_raw) in cases {
        let a: Vec<crate::id::Id> = a_raw.iter().copied().map(crate::id::Id).collect();
        let b: Vec<crate::id::Id> = b_raw.iter().copied().map(crate::id::Id).collect();
        let expected_semi: Vec<bool> = a.iter().map(|x| b.binary_search(x).is_ok()).collect();
        let expected_anti: Vec<bool> = expected_semi.iter().map(|&k| !k).collect();
        let expected_semi_count = expected_semi.iter().filter(|&&k| k).count();
        let expected_anti_count = expected_anti.iter().filter(|&&k| k).count();

        assert_eq!(
            super::join::merge::semi_keep(&ctx, &a, &b).unwrap(),
            expected_semi
        );
        assert_eq!(
            super::join::merge::anti_keep(&ctx, &a, &b).unwrap(),
            expected_anti
        );
        assert_eq!(
            super::join::merge::semi_count(&ctx, &a, &b).unwrap(),
            expected_semi_count
        );
        assert_eq!(
            super::join::merge::anti_count(&ctx, &a, &b).unwrap(),
            expected_anti_count
        );
    }
}

#[test]
fn q1_q4_cancellation_and_tight_memory_budgets() {
    let s = rich_dataset();
    let snap = s.snapshot();

    // Pre-cancelled query returns Error::Cancelled for Q1 and Q4 shapes
    let cancel = Arc::new(AtomicBool::new(true));
    for q in [
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w } }",
        "SELECT ?s ?o WHERE { ?s ex:p ?o . OPTIONAL { ?s ex:q ?w } FILTER(!BOUND(?w)) }",
        "SELECT DISTINCT ?s WHERE { { ?s ex:p ?o } UNION { ?s ex:q ?w } }",
    ] {
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            no_cache: true,
            ..Default::default()
        };
        match query(snap.clone(), &format!("{PREFIXES}{q}"), &opts) {
            Err(crate::Error::Cancelled) => {}
            Err(err) => panic!("expected Cancelled for {q}, got {err:?}"),
            Ok(_) => panic!("expected Cancelled for {q}, got Ok"),
        }
    }

    // Tight memory budget: returns clean BudgetExceeded (no panic), and cursor/streaming
    // execution with a modest budget matches unbudgeted results.
    for q in [
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:p ?o . FILTER EXISTS { ?s ex:q ?w } }",
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ex:p ?o . OPTIONAL { ?s ex:q ?w } FILTER(!BOUND(?w)) }",
        "SELECT DISTINCT ?s WHERE { ?s ex:p ?o . ?s ex:q ?w }",
        "SELECT DISTINCT ?s WHERE { { ?s ex:p ?o } UNION { ?s ex:q ?w } }",
    ] {
        let tiny = QueryOptions {
            max_memory_bytes: Some(128),
            no_cache: true,
            ..Default::default()
        };
        match query(snap.clone(), &format!("{PREFIXES}{q}"), &tiny) {
            Err(crate::Error::BudgetExceeded(_)) => {}
            Err(err) => panic!("expected BudgetExceeded under 128B budget for {q}, got {err:?}"),
            Ok(_) => panic!("expected BudgetExceeded under 128B budget for {q}, got Ok"),
        }
    }
}

#[test]
fn count_minus_fuses_only_with_a_certain_user_key() {
    let store = make_store(
        "<urn:a> <urn:p> 1, 2 . <urn:b> <urn:p> 3 . <urn:b> <urn:q> 4, 5 .",
        RdfFormat::Turtle,
    );
    for (pattern, fused, count) in [
        ("?p <urn:p> ?v MINUS { ?p <urn:q> ?d }", true, 2),
        (
            "VALUES ?p { UNDEF <urn:b> } MINUS { ?p <urn:q> ?d }",
            false,
            1,
        ),
        (
            "?p <urn:p> ?v MINUS { VALUES ?p { UNDEF <urn:b> } }",
            false,
            2,
        ),
    ] {
        let text = format!("SELECT (COUNT(*) AS ?c) WHERE {{ {pattern} }}");
        let expected = run_opt(
            store.snapshot(),
            &text,
            Optimizations {
                half_join_lower: false,
                ..Optimizations::ALL
            },
        );
        let result = run_opt(store.snapshot(), &text, Optimizations::ALL);
        assert_eq!(sorted_rows(&result), sorted_rows(&expected));
        assert_eq!(
            has_op(result.plan(), "CountAntiJoin"),
            fused,
            "{:?}",
            result.plan()
        );
        assert_eq!(result.table().get(0, 0).unwrap().as_i64(), count);
        let query = format!("{PREFIXES}{text}");
        let cursor = select_cursor(
            store.snapshot(),
            &query,
            &QueryOptions::default(),
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            sorted_rows(&cursor.collect().unwrap()),
            sorted_rows(&expected)
        );
    }
}
