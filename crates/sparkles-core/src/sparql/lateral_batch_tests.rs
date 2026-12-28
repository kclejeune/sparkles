//! Differential equivalence, plan-count, and memory-budget tests for batched `LATERAL`
//! and correlated `EXISTS` execution.

use super::*;
use crate::io::{RdfFormat, Source};
use crate::sparql::extensions::{ExtensionRegistry, ScalarContext, ScalarDescriptor};
use crate::sparql::pool::QueryPool;
use crate::sparql::{CursorOptions, QueryExecution, query_cursor};
use crate::sparql::{Optimizations, PlanInfo, QueryOptions, QueryResult, query};
use crate::store::{Store, StoreOptions};
use oxrdf::Term;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const PREFIXES: &str =
    "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

fn store_ttl(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        ttl.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn store_trig(trig: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        trig.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    s
}

fn opts_default() -> QueryOptions {
    QueryOptions {
        no_cache: true,
        ..Default::default()
    }
}

fn format_rows(r: &QueryResult, ordered: bool) -> Vec<String> {
    let mut rows: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("-".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    if !ordered {
        rows.sort();
    }
    rows
}

fn reset_counters() {
    LATERAL_PLANS.with(|n| n.set(0));
    LATERAL_BATCH_RUNS.with(|n| n.set(0));
    EXISTS_BATCH_RUNS.with(|n| n.set(0));
    EXISTS_BATCH_PLANS.with(|n| n.set(0));
}

struct ResetForce(bool);
impl Drop for ResetForce {
    fn drop(&mut self) {
        FORCE_PER_KEY.with(|f| f.set(self.0));
    }
}

fn run_with_mode(
    snap: Arc<crate::store::Snapshot>,
    q: &str,
    options: &QueryOptions,
    per_key: bool,
) -> (QueryResult, usize, usize, usize, usize) {
    let full = format!("{PREFIXES}{q}");
    let _guard = ResetForce(FORCE_PER_KEY.with(|f| f.replace(per_key)));
    reset_counters();
    let res = query(snap, &full, options).unwrap_or_else(|e| panic!("{q}: {e}"));
    let lp = LATERAL_PLANS.with(|n| n.get());
    let lb = LATERAL_BATCH_RUNS.with(|n| n.get());
    let eb = EXISTS_BATCH_RUNS.with(|n| n.get());
    let ep = EXISTS_BATCH_PLANS.with(|n| n.get());
    (res, lp, lb, eb, ep)
}

fn assert_lateral_differential(
    s: &Store,
    q: &str,
    ordered: bool,
    expect_batched: bool,
) -> (Vec<String>, usize, usize) {
    let opts = opts_default();
    let (batched, b_plans, b_runs, _, _) = run_with_mode(s.snapshot(), q, &opts, false);
    let (per_key, p_plans, p_runs, _, _) = run_with_mode(s.snapshot(), q, &opts, true);
    let br = format_rows(&batched, ordered);
    let pr = format_rows(&per_key, ordered);
    assert_eq!(br, pr, "batched vs per-key mismatch for:\n{q}");
    assert_eq!(p_runs, 0, "per-key mode must not batch: {q}");
    if expect_batched {
        assert!(b_runs > 0, "expected batched execution for:\n{q}");
    } else {
        assert_eq!(b_runs, 0, "expected per-key fallback for:\n{q}");
    }
    (br, b_plans, p_plans)
}

fn find_counter(plan: &PlanInfo, key: &str) -> Option<u64> {
    if let Some(v) = plan
        .counters
        .as_ref()
        .and_then(|c| c.get(key))
        .and_then(|v| v.as_u64())
    {
        return Some(v);
    }
    plan.children.iter().find_map(|c| find_counter(c, key))
}

#[test]
fn lateral_topk_differential_core_shapes() {
    let ttl = r#"
@prefix ex: <http://ex.org/> .
ex:a a ex:Grp ; ex:w 10 ; ex:p 1, 2, 3, 4, 5 .
ex:b a ex:Grp ; ex:w 1 ; ex:p 10, 20 .
ex:c a ex:Grp ; ex:w 5 ; ex:p 7 .
ex:d a ex:Grp ; ex:w 2 .
ex:e a ex:Grp ; ex:w 3 ; ex:p -5, 0, 5, 10 .
"#;
    let s = store_ttl(ttl);

    let cases: &[(&str, bool)] = &[
        // ASC + LIMIT
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY ?v LIMIT 2 } }",
            true,
        ),
        // DESC + LIMIT
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY DESC(?v) LIMIT 2 } }",
            true,
        ),
        // DESC + LIMIT + OFFSET
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY DESC(?v) LIMIT 2 OFFSET 1 } }",
            true,
        ),
        // OFFSET beyond all group sizes
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY ?v LIMIT 3 OFFSET 10 } }",
            true,
        ),
        // OFFSET without LIMIT
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY ?v OFFSET 2 } }",
            true,
        ),
        // LIMIT 0 (plain)
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY ?v LIMIT 0 } }",
            true,
        ),
        // LIMIT 0 inside OPTIONAL preserves every outer row with UNDEF
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { OPTIONAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY ?v LIMIT 0 } } }",
            true,
        ),
        // OPTIONAL with ORDER BY + LIMIT + OFFSET preserves empty group ex:d and short groups
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { OPTIONAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY DESC(?v) LIMIT 2 OFFSET 1 } } }",
            true,
        ),
        // ORDER BY expression referencing an outer variable (?w)
        (
            "SELECT ?g ?w ?v { ?g a ex:Grp ; ex:w ?w . LATERAL { SELECT ?g ?w ?v { ?g ex:p ?v } ORDER BY DESC(?v + ?w) ASC(?v) LIMIT 2 } }",
            true,
        ),
        // BIND inside LATERAL body used in ORDER BY
        (
            "SELECT ?g ?v ?dbl { ?g a ex:Grp . LATERAL { SELECT ?g ?v ?dbl { ?g ex:p ?v . BIND(?v * 2 AS ?dbl) } ORDER BY DESC(?dbl) LIMIT 2 } }",
            true,
        ),
        // Non-sliced correlated FILTER over outer variable (?w)
        (
            "SELECT ?g ?w ?v { ?g a ex:Grp ; ex:w ?w . LATERAL { ?g ex:p ?v . FILTER(?v > ?w) } }",
            true,
        ),
        // Non-deterministic ORDER BY RAND() must fall back to per-key
        (
            "SELECT ?g ?v { ?g a ex:Grp . LATERAL { SELECT ?g ?v { ?g ex:p ?v } ORDER BY RAND() LIMIT 0 } }",
            false,
        ),
    ];

    for &(q, expect_batched) in cases {
        let (_rows, b_plans, p_plans) = assert_lateral_differential(&s, q, false, expect_batched);
        if expect_batched {
            assert!(
                b_plans <= 1 && b_plans < p_plans,
                "expected <= 1 batched plan (vs {p_plans} per-key) for:\n{q}\ngot {b_plans}"
            );
        }
    }
}

#[test]
fn lateral_duplicate_outer_rows_optional_and_callbacks() {
    let ttl = r#"
@prefix ex: <http://ex.org/> .
ex:a ex:tag "t1", "t2", "t3" .
ex:b ex:tag "t1", "t2" .
ex:c ex:tag "t1", "t2" .
ex:a ex:item ex:i1, ex:i2, ex:i3 .
ex:b ex:item ex:i4 .
ex:i1 ex:score 10 .
ex:i2 ex:score 30 .
ex:i3 ex:score 20 .
ex:i4 ex:score 5 .
"#;
    let s = store_ttl(ttl);

    // Duplicate outer rows (projected to ?g so ex:a appears 3×, ex:b 2×, ex:c 2×).
    let q_plain = "SELECT ?g ?i ?sc { \
        { SELECT ?g { ?g ex:tag ?t } } \
        LATERAL { SELECT ?g ?i ?sc { ?g ex:item ?i . ?i ex:score ?sc } ORDER BY DESC(?sc) LIMIT 2 } \
    }";
    let (rows_plain, b_plans, p_plans) = assert_lateral_differential(&s, q_plain, false, true);
    // ex:a: 3 dupes × 2 top items = 6; ex:b: 2 dupes × 1 item = 2; ex:c: 0 -> 8 rows total.
    assert_eq!(rows_plain.len(), 8);
    assert_eq!(b_plans, 1);
    assert_eq!(p_plans, 3);

    // OPTIONAL preserves both duplicate rows of empty group ex:c with UNDEF.
    let q_opt = "SELECT ?g ?i ?sc { \
        { SELECT ?g { ?g ex:tag ?t } } \
        LATERAL { OPTIONAL { SELECT ?g ?i ?sc { ?g ex:item ?i . ?i ex:score ?sc } ORDER BY DESC(?sc) LIMIT 2 } } \
    }";
    let (rows_opt, b_plans, _) = assert_lateral_differential(&s, q_opt, false, true);
    assert_eq!(rows_opt.len(), 10); // 6 + 2 + 2 unmatched ex:c rows
    assert_eq!(b_plans, 1);

    // Registered extension callback inside LATERAL must NOT batch and must fire once per
    // duplicate outer row (preserving lateral.rs callback observation semantics).
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);
    let mut reg = ExtensionRegistry::builder();
    reg.register_scalar(
        ScalarDescriptor::new(
            "http://ex.org/obs",
            1..=1,
            move |_ctx: &ScalarContext<'_>, args: &[Term]| {
                calls_cb.fetch_add(1, Ordering::Relaxed);
                Ok(args[0].clone())
            },
        )
        .unwrap(),
    )
    .unwrap();
    let opts = QueryOptions {
        no_cache: true,
        extensions: Some(reg.build()),
        ..Default::default()
    };
    let q_cb = "SELECT ?g ?i ?v { \
        { SELECT ?g { ?g ex:tag ?t } } \
        LATERAL { SELECT ?g ?i ?v { ?g ex:item ?i . BIND(<http://ex.org/obs>(?i) AS ?v) } ORDER BY ?i LIMIT 1 } \
    }";
    let (res_cb, _, b_runs, _, _) = run_with_mode(s.snapshot(), q_cb, &opts, false);
    assert_eq!(b_runs, 0, "callbacks inside LATERAL must bypass batching");
    // ex:a (3 outer rows × 3 items = 9 calls) + ex:b (2 outer rows × 1 item = 2 calls) = 11 calls.
    assert_eq!(calls.load(Ordering::Relaxed), 11);
    assert_eq!(res_cb.len(), 5);
}

#[test]
fn lateral_unbound_outer_keys_and_partial_masks() {
    let ttl = r#"
@prefix ex: <http://ex.org/> .
ex:a1 ex:p ex:b1 ; ex:v 10 .
ex:a1 ex:p ex:b2 ; ex:v 20 .
ex:a2 ex:p ex:b1 ; ex:v 30 .
ex:a2 ex:p ex:b3 ; ex:v 40 .
ex:a3 ex:p ex:b2 ; ex:v 50 .
ex:a4 ex:p ex:b4 ; ex:v 60 .
ex:b1 ex:score 1 .
ex:b2 ex:score 5 .
ex:b3 ex:score 3 .
ex:b4 ex:score 2 .
"#;
    let s = store_ttl(ttl);

    // Mixed bound/unbound masks:
    // - 2 rows with both (?a, ?b) bound
    // - 2 rows with only ?a bound (?b = UNDEF) -> batched mask 0b01
    // - 2 rows with only ?b bound (?a = UNDEF) -> batched mask 0b10
    // - 1 row with both UNDEF -> per-key fallback for mask 0b00
    let q = "SELECT ?a ?b ?sc { \
        VALUES (?a ?b) { \
            (ex:a1 ex:b1) (ex:a2 ex:b1) \
            (ex:a1 UNDEF) (ex:a2 UNDEF) \
            (UNDEF ex:b1) (UNDEF ex:b2) \
            (UNDEF UNDEF) \
        } \
        LATERAL { \
            SELECT ?a ?b ?sc { ?a ex:p ?b . ?b ex:score ?sc } \
            ORDER BY DESC(?sc) ASC(?a) ASC(?b) LIMIT 1 \
        } \
    }";
    let (_rows, b_plans, p_plans) = assert_lateral_differential(&s, q, false, true);
    // 3 batched masks (1 plan each) + 1 fallback mask (1 plan) = 4 plans vs 7 per-key plans.
    assert_eq!(b_plans, 4);
    assert_eq!(p_plans, 7);

    // Same with OPTIONAL wrapper.
    let q_opt = "SELECT ?a ?b ?sc { \
        VALUES (?a ?b) { \
            (ex:a1 ex:b4) (ex:a2 ex:b4) \
            (ex:a3 UNDEF) (ex:a4 UNDEF) \
            (UNDEF UNDEF) \
        } \
        LATERAL { OPTIONAL { \
            SELECT ?a ?b ?sc { ?a ex:p ?b . ?b ex:score ?sc } \
            ORDER BY DESC(?sc) ASC(?a) ASC(?b) LIMIT 1 \
        } } \
    }";
    assert_lateral_differential(&s, q_opt, false, true);
}

#[test]
fn lateral_hidden_variables_and_order_ties() {
    let ttl = r#"
@prefix ex: <http://ex.org/> .
ex:p1 ex:age 99 ; ex:knows ex:f1, ex:f2, ex:f3 .
ex:p2 ex:age 88 ; ex:knows ex:f2, ex:f3, ex:f4 .
ex:p3 ex:age 77 ; ex:knows ex:f1, ex:f4 .
ex:f1 ex:age 20 .
ex:f2 ex:age 40 .
ex:f3 ex:age 40 .
ex:f4 ex:age 10 .
"#;
    let s = store_ttl(ttl);

    // Outer ?age (99/88/77) is hidden from sub-select; inner ?age (friend's age) orders
    // friends, and outer ?age must survive untouched in the output.
    let q_hidden = "SELECT ?p ?age ?f { \
        ?p ex:age ?age . \
        FILTER(?p IN (ex:p1, ex:p2, ex:p3)) \
        LATERAL { SELECT ?p ?f { ?p ex:knows ?f . ?f ex:age ?age } ORDER BY DESC(?age) ASC(?f) LIMIT 2 } \
    }";
    let (rows_hidden, b_plans, _) = assert_lateral_differential(&s, q_hidden, false, true);
    assert_eq!(b_plans, 1);
    assert!(
        rows_hidden
            .iter()
            .any(|r| r.contains("99") && r.contains("f2"))
    );
    assert!(
        rows_hidden
            .iter()
            .any(|r| r.contains("88") && r.contains("f2"))
    );

    // Hidden variable referenced in ORDER BY (unbound inside sub-select, NOT outer ?age).
    let q_hidden_order = "SELECT ?p ?f { \
        ?p ex:age ?outer . \
        FILTER(?p IN (ex:p1, ex:p2, ex:p3)) \
        LATERAL { SELECT ?p ?f { ?p ex:knows ?f } ORDER BY (?outer + 1) ASC(?f) LIMIT 1 } \
    }";
    assert_lateral_differential(&s, q_hidden_order, false, true);

    // Tied primary ORDER BY key (ex:f2 and ex:f3 both have age 40) with LIMIT 1:
    // verify determinism across repeated runs and valid top-1 score per group.
    let q_ties = "SELECT ?p ?f { \
        VALUES ?p { ex:p1 ex:p2 ex:p3 } \
        LATERAL { SELECT ?p ?f { ?p ex:knows ?f . ?f ex:age ?a } ORDER BY DESC(?a) LIMIT 1 } \
    }";
    let opts = opts_default();
    let (r1, b_plans1, b_runs1, _, _) = run_with_mode(s.snapshot(), q_ties, &opts, false);
    let (r2, _, _, _, _) = run_with_mode(s.snapshot(), q_ties, &opts, false);
    assert_eq!(b_plans1, 1);
    assert_eq!(b_runs1, 1);
    let rows1 = format_rows(&r1, false);
    let rows2 = format_rows(&r2, false);
    assert_eq!(rows1, rows2, "tied ORDER BY top-K must be deterministic");
    assert_eq!(rows1.len(), 3);
    // For p1 and p2, the sole top-1 friend MUST be one of the age-40 ties (f2 or f3).
    for prefix in ["<http://ex.org/p1> ", "<http://ex.org/p2> "] {
        let hit = rows1.iter().find(|r| r.starts_with(prefix)).unwrap();
        assert!(
            hit.contains("f2") || hit.contains("f3"),
            "unexpected tie winner: {hit}"
        );
    }
    // For p3, max age is f1 (20 > 10).
    assert!(
        rows1
            .iter()
            .any(|r| r == "<http://ex.org/p3> <http://ex.org/f1>")
    );
}

#[test]
fn lateral_scoped_graph_and_domain_checks() {
    let trig = r#"
@prefix ex: <http://ex.org/> .
ex:def ex:v 999 .
ex:g1 {
    ex:s1 ex:v 10, 30, 20 .
    ex:s2 ex:v 5 .
}
ex:g2 {
    ex:s1 ex:v 100, 50 .
    ex:s3 ex:v 7, 9, 8 .
}
ex:g3 {
    ex:s1 ex:v 1 .
}
"#;
    let s = store_trig(trig);

    // Correlated GRAPH ?g including non-existent graph and literal (invalid graph domain).
    let q_graph_var = "SELECT ?g ?s ?v { \
        VALUES ?g { ex:g1 ex:g2 ex:g3 ex:missing \"not-a-graph\" } \
        LATERAL { SELECT ?g ?s ?v { GRAPH ?g { ?s ex:v ?v } } ORDER BY DESC(?v) ASC(?s) LIMIT 2 } \
    }";
    let (rows_g, b_plans, p_plans) = assert_lateral_differential(&s, q_graph_var, false, true);
    assert_eq!(b_plans, 1);
    assert_eq!(p_plans, 5);
    assert!(
        !rows_g
            .iter()
            .any(|r| r.contains("missing") || r.contains("not-a-graph") || r.contains("999"))
    );

    // FROM NAMED restriction must exclude ex:g3 cleanly in both batched and per-key.
    let q_from_named = "SELECT ?g ?s ?v \
        FROM NAMED ex:g1 FROM NAMED ex:g2 \
        WHERE { \
            VALUES ?g { ex:g1 ex:g2 ex:g3 } \
            LATERAL { SELECT ?g ?s ?v { GRAPH ?g { ?s ex:v ?v } } ORDER BY DESC(?v) ASC(?s) LIMIT 2 } \
        }";
    let (rows_fn, b_plans, _) = assert_lateral_differential(&s, q_from_named, false, true);
    assert_eq!(b_plans, 1);
    assert!(!rows_fn.iter().any(|r| r.contains("ex.org/g3")));

    // LATERAL inside GRAPH ?g scope.
    let q_inside_graph = "SELECT ?g ?s ?v { \
        GRAPH ?g { \
            ?s ex:v ?any . \
            LATERAL { SELECT ?s ?v { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 1 } \
        } \
    }";
    assert_lateral_differential(&s, q_inside_graph, false, true);

    // Correlated GRAPH ?g with OPTIONAL preserving invalid/missing graphs as UNDEF.
    let q_graph_opt = "SELECT ?g ?s ?v { \
        VALUES ?g { ex:g1 ex:g2 ex:missing \"lit\" } \
        LATERAL { OPTIONAL { SELECT ?g ?s ?v { GRAPH ?g { ?s ex:v ?v } } ORDER BY DESC(?v) ASC(?s) LIMIT 1 } } \
    }";
    assert_lateral_differential(&s, q_graph_opt, false, true);
}

#[test]
fn lateral_500_distinct_keys_single_batched_plan() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for k in 0..500usize {
        ttl.push_str(&format!("ex:k{k} a ex:Group .\n"));
        for j in 0..8usize {
            let score = (k * 13 + j * 7) % 97;
            ttl.push_str(&format!(
                "ex:k{k} ex:has ex:i_{k}_{j} .\nex:i_{k}_{j} ex:score {score} .\n"
            ));
        }
    }
    // Add 20 empty groups with no items.
    for k in 500..520usize {
        ttl.push_str(&format!("ex:k{k} a ex:Group .\n"));
    }
    let s = store_ttl(&ttl);

    let q = "SELECT ?k ?item ?score { \
        ?k a ex:Group . \
        LATERAL { \
            SELECT ?k ?item ?score { ?k ex:has ?item . ?item ex:score ?score } \
            ORDER BY DESC(?score) ASC(?item) LIMIT 3 \
        } \
    }";
    let opts = opts_default();
    let (batched, b_plans, b_runs, _, _) = run_with_mode(s.snapshot(), q, &opts, false);
    let (per_key, p_plans, p_runs, _, _) = run_with_mode(s.snapshot(), q, &opts, true);

    assert_eq!(format_rows(&batched, false), format_rows(&per_key, false));
    assert_eq!(batched.len(), 500 * 3);
    assert_eq!(p_runs, 0);
    assert_eq!(p_plans, 520, "per-key baseline plans once per distinct key");
    assert_eq!(b_runs, 1, "batched path must handle the query");
    assert_eq!(
        b_plans, 1,
        "500+ distinct outer keys must run in a single batched plan, not 520 re-plans"
    );
    assert_eq!(find_counter(batched.plan(), "lateralPlans"), Some(1));
    assert_eq!(find_counter(batched.plan(), "lateralGroups"), Some(520));
    assert_eq!(find_counter(batched.plan(), "lateralBatched"), Some(1));
}

#[test]
fn lateral_tight_memory_budget_refusal() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for k in 0..300usize {
        ttl.push_str(&format!("ex:k{k} a ex:Group .\n"));
        for j in 0..6usize {
            ttl.push_str(&format!(
                "ex:k{k} ex:has ex:i_{k}_{j} .\nex:i_{k}_{j} ex:score {} .\n",
                j * 10 + (k % 5)
            ));
        }
    }
    let s = store_ttl(&ttl);
    let q = format!(
        "{PREFIXES}SELECT ?k ?item ?score {{ \
            ?k a ex:Group . \
            LATERAL {{ \
                SELECT ?k ?item ?score {{ ?k ex:has ?item . ?item ex:score ?score }} \
                ORDER BY DESC(?score) ASC(?item) LIMIT 3 \
            }} \
        }}"
    );

    // 1. Tight per-query `max_memory_bytes` refuses cleanly with BudgetExceeded.
    let tight_opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(2048),
        ..Default::default()
    };
    let err = match query(s.snapshot(), &q, &tight_opts) {
        Err(e) => e,
        Ok(r) => panic!(
            "expected BudgetExceeded under tight max_memory_bytes, got {} rows",
            r.len()
        ),
    };
    assert!(
        matches!(err, crate::error::Error::BudgetExceeded(_)),
        "expected BudgetExceeded under tight max_memory_bytes, got {err:?}"
    );

    // 2. Tight shared `QueryPool` refuses cleanly with BudgetExceeded.
    let pool = QueryPool::new(4096);
    let pool_opts = QueryOptions {
        no_cache: true,
        pool: Some(pool),
        ..Default::default()
    };
    let err = match query(s.snapshot(), &q, &pool_opts) {
        Err(e) => e,
        Ok(r) => panic!(
            "expected BudgetExceeded under tight QueryPool, got {} rows",
            r.len()
        ),
    };
    assert!(
        matches!(err, crate::error::Error::BudgetExceeded(_)),
        "expected BudgetExceeded under tight QueryPool, got {err:?}"
    );

    // 3. Roomy pool succeeds and records peak memory above zero.
    let roomy = QueryPool::new(64 << 20);
    let roomy_opts = QueryOptions {
        no_cache: true,
        pool: Some(roomy),
        ..Default::default()
    };
    let ok = query(s.snapshot(), &q, &roomy_opts).unwrap();
    assert_eq!(ok.len(), 300 * 3);
    assert!(ok.mem_peak_bytes > 0);
}

#[test]
fn exists_batched_semijoin_differential_and_plan_count() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for d in 0..120usize {
        for e in 0..5usize {
            let sal = 50 + ((d * 7 + e * 13) % 40);
            ttl.push_str(&format!("ex:e_{d}_{e} ex:dept ex:d{d} ; ex:sal {sal} .\n"));
        }
        ttl.push_str(&format!("ex:d{d} ex:alt ex:e_{d}_0 .\n"));
    }
    let s = store_ttl(&ttl);

    let cases = [
        // Inequality-correlated NOT EXISTS (highest salary per department)
        "SELECT ?d ?e ?sal { \
            ?e ex:dept ?d ; ex:sal ?sal . \
            FILTER NOT EXISTS { ?e2 ex:dept ?d ; ex:sal ?sal2 . FILTER(?sal2 > ?sal) } \
        }",
        // Inequality-correlated EXISTS
        "SELECT ?d ?e ?sal { \
            ?e ex:dept ?d ; ex:sal ?sal . \
            FILTER EXISTS { ?e2 ex:dept ?d ; ex:sal ?sal2 . FILTER(?sal2 > ?sal) } \
        }",
        // BIND(EXISTS { ... } AS ?hasHigher)
        "SELECT ?e ?hasHigher { \
            ?e ex:dept ?d ; ex:sal ?sal . \
            BIND(EXISTS { ?e2 ex:dept ?d ; ex:sal ?sal2 . FILTER(?sal2 > ?sal) } AS ?hasHigher) \
        }",
        // UNION inside EXISTS
        "SELECT ?d ?e { \
            ?e ex:dept ?d . \
            FILTER EXISTS { { ?d ex:alt ?e } UNION { ?e ex:sal 89 } } \
        }",
        // BIND + FILTER inside EXISTS
        "SELECT ?d ?e ?sal { \
            ?e ex:dept ?d ; ex:sal ?sal . \
            FILTER EXISTS { ?e2 ex:dept ?d ; ex:sal ?sal2 . BIND(?sal2 - 5 AS ?adj) FILTER(?adj > ?sal) } \
        }",
        // Partial unbound keys via OPTIONAL (with BIND inside EXISTS so exists.rs
        // declines and lateral_batch exercises both bound and unbound key masks)
        "SELECT ?d ?e ?sal { \
            ?e ex:dept ?d . \
            OPTIONAL { ?e ex:sal ?sal FILTER(?sal > 70) } \
            FILTER EXISTS { ?e2 ex:dept ?d ; ex:sal ?sal2 . BIND(?sal2 + 0 AS ?s3) FILTER(!BOUND(?sal) || ?s3 > ?sal) } \
        }",
    ];

    let opt_on = opts_default();
    let opt_off = QueryOptions {
        no_cache: true,
        optimizations: Some(Optimizations {
            decorrelate_exists: false,
            ..Optimizations::ALL
        }),
        ..Default::default()
    };

    for q in cases {
        let (on, _, _, eb_runs, eb_plans) = run_with_mode(s.snapshot(), q, &opt_on, false);
        let (off, _, _, off_runs, _) = run_with_mode(s.snapshot(), q, &opt_off, false);
        assert_eq!(
            format_rows(&on, false),
            format_rows(&off, false),
            "batched EXISTS mismatch for:\n{q}"
        );
        assert_eq!(off_runs, 0);
        assert!(eb_runs >= 1, "expected batched EXISTS to trigger for:\n{q}");
        assert!(
            eb_plans <= 2,
            "expected <= 2 batched plans instead of per-key planning for:\n{q}, got {eb_plans}"
        );
    }
}

#[test]
fn lateral_and_exists_reject_rdfs_member_inside_graph_var() {
    // Regression (Sol P1): `rdfs:member` rewrites to a container property function when
    // containers exist in the store, scanning without emitting a `?g` column. Batching
    // inside `GRAPH ?g` must reject it so rows from another graph never leak.
    let trig = r#"
@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:g1 {
    ex:bag1 a rdf:Bag ; rdf:_1 ex:m1 ; rdf:_2 ex:m2 .
}
ex:g2 {
    ex:bag2 a rdf:Bag ; rdf:_1 ex:m3 ; rdf:_2 ex:m4 .
}
"#;
    let s = store_trig(trig);

    let q_lat = "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
        SELECT ?g ?c ?m { \
            VALUES ?g { ex:g1 ex:g2 } \
            LATERAL { SELECT ?g ?c ?m { GRAPH ?g { ?c rdfs:member ?m } } ORDER BY ?m LIMIT 2 } \
        }";
    let (rows_lat, _, _) = assert_lateral_differential(&s, q_lat, false, false);
    assert_eq!(
        rows_lat,
        vec![
            "<http://ex.org/g1> <http://ex.org/bag1> <http://ex.org/m1>",
            "<http://ex.org/g1> <http://ex.org/bag1> <http://ex.org/m2>",
            "<http://ex.org/g2> <http://ex.org/bag2> <http://ex.org/m3>",
            "<http://ex.org/g2> <http://ex.org/bag2> <http://ex.org/m4>",
        ]
    );

    let q_exists = "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
        SELECT ?g ?target { \
            VALUES (?g ?target) { \
                (ex:g1 ex:m1) (ex:g1 ex:m3) \
                (ex:g2 ex:m1) (ex:g2 ex:m3) \
                (ex:g1 ex:m2) (ex:g2 ex:m4) \
            } \
            FILTER EXISTS { GRAPH ?g { ?c rdfs:member ?target } } \
        }";
    let opt_on = opts_default();
    let opt_off = QueryOptions {
        no_cache: true,
        optimizations: Some(Optimizations {
            decorrelate_exists: false,
            ..Optimizations::ALL
        }),
        ..Default::default()
    };
    let (on, _, _, eb_runs, _) = run_with_mode(s.snapshot(), q_exists, &opt_on, false);
    let (off, _, _, _, _) = run_with_mode(s.snapshot(), q_exists, &opt_off, false);
    assert_eq!(format_rows(&on, false), format_rows(&off, false));
    assert_eq!(eb_runs, 0, "rdfs:member inside EXISTS must not batch");
    assert_eq!(
        format_rows(&on, false),
        vec![
            "<http://ex.org/g1> <http://ex.org/m1>",
            "<http://ex.org/g1> <http://ex.org/m2>",
            "<http://ex.org/g2> <http://ex.org/m3>",
            "<http://ex.org/g2> <http://ex.org/m4>",
        ]
    );

    // Also test a filter-correlated EXISTS so exists.rs declines on the risky variable
    // `?other` and `lateral_batch::apply_exists` is directly exercised rejecting `rdfs:member`.
    let q_exists_risky = "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
        SELECT ?g ?target { \
            VALUES (?g ?target ?other) { \
                (ex:g1 ex:m1 ex:x) (ex:g1 ex:m3 ex:x) \
                (ex:g2 ex:m1 ex:x) (ex:g2 ex:m3 ex:x) \
                (ex:g1 ex:m2 ex:x) (ex:g2 ex:m4 ex:x) \
            } \
            FILTER EXISTS { GRAPH ?g { ?c rdfs:member ?target } FILTER(?target != ?other) } \
        }";
    let (on_r, _, _, eb_runs_r, _) = run_with_mode(s.snapshot(), q_exists_risky, &opt_on, false);
    let (off_r, _, _, _, _) = run_with_mode(s.snapshot(), q_exists_risky, &opt_off, false);
    assert_eq!(format_rows(&on_r, false), format_rows(&off_r, false));
    assert_eq!(
        eb_runs_r, 0,
        "rdfs:member inside risky EXISTS must not batch"
    );
    assert_eq!(
        format_rows(&on_r, false),
        vec![
            "<http://ex.org/g1> <http://ex.org/m1>",
            "<http://ex.org/g1> <http://ex.org/m2>",
            "<http://ex.org/g2> <http://ex.org/m3>",
            "<http://ex.org/g2> <http://ex.org/m4>",
        ]
    );
}

#[test]
fn exists_batch_does_not_suppress_observable_cache_rm() {
    // Regression (Sol P1): hoisting a batched EXISTS ahead of an observable conjunct like
    // `se:cacheRm()` would skip `se:cacheRm()` when EXISTS returns false for every row.
    use crate::sparql::svccache::{Parts, Rows, Slice, key};
    use oxrdf::Literal;

    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for d in 0..10usize {
        ttl.push_str(&format!("ex:e{d} ex:dept ex:d{d} ; ex:sal {d} .\n"));
    }
    let s = store_ttl(&ttl);
    let snap = s.snapshot();
    let cache_key = key("", "http://e/sparql", "?s ?p ?o .", &[]);
    snap.results.service.put(
        cache_key.clone(),
        Parts::of("", "http://e/sparql", "?s ?p ?o ."),
        Slice::ALL,
        Arc::new(Rows {
            vars: vec!["x".into()],
            rows: vec![vec![Some(Term::Literal(Literal::from(1i64)))]],
        }),
    );
    assert!(snap.results.service.get(&cache_key, Slice::ALL).is_some());

    let q = "PREFIX se: <http://jena.apache.org/service-enhancer#> \
        SELECT ?d ?e { \
            ?e ex:dept ?d ; ex:sal ?sal . \
            FILTER(se:cacheRm() >= 0 && EXISTS { ?e2 ex:dept ?d ; ex:sal ?sal2 . FILTER(?sal2 > ?sal + 9999) }) \
        }";
    let opts = QueryOptions {
        no_cache: true,
        service_cache_mgmt: true,
        ..Default::default()
    };
    let (res, _, _, eb_runs, _) = run_with_mode(snap.clone(), q, &opts, false);
    assert_eq!(res.len(), 0);
    assert_eq!(
        eb_runs, 0,
        "batched EXISTS must not hoist past observable se:cacheRm()"
    );
    assert!(
        snap.results.service.get(&cache_key, Slice::ALL).is_none(),
        "se:cacheRm() side effect must still run even when EXISTS fails on every row"
    );
}

#[test]
fn id_decided_filter_does_not_suppress_observable_cache_rm() {
    // Regression (Astra P1): running the id-decided `?x = ?y` first would drop every row
    // before `se:cacheRm()` ran.
    use crate::sparql::svccache::{Parts, Rows, Slice, key};
    use oxrdf::Literal;

    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..3000usize {
        ttl.push_str(&format!("ex:s{i} ex:from ex:a{i} ; ex:to ex:b{i} .\n"));
    }
    let s = store_ttl(&ttl);
    let snap = s.snapshot();
    let cache_key = key("", "http://e/sparql", "?s ?p ?o .", &[]);
    for filter in [
        "se:cacheRm() >= 0 && ?x = ?y",
        "?x != ?y && se:cacheRm() >= 0 && ?x = ?y",
    ] {
        snap.results.service.put(
            cache_key.clone(),
            Parts::of("", "http://e/sparql", "?s ?p ?o ."),
            Slice::ALL,
            Arc::new(Rows {
                vars: vec!["x".into()],
                rows: vec![vec![Some(Term::Literal(Literal::from(1i64)))]],
            }),
        );
        assert!(snap.results.service.get(&cache_key, Slice::ALL).is_some());
        let q = format!(
            "PREFIX se: <http://jena.apache.org/service-enhancer#> \
             SELECT ?s {{ ?s ex:from ?x ; ex:to ?y FILTER({filter}) }}"
        );
        let opts = QueryOptions {
            no_cache: true,
            service_cache_mgmt: true,
            ..Default::default()
        };
        let (res, ..) = run_with_mode(snap.clone(), &q, &opts, false);
        assert_eq!(res.len(), 0, "{filter}");
        assert!(
            snap.results.service.get(&cache_key, Slice::ALL).is_none(),
            "se:cacheRm() must run before the rows are dropped: {filter}"
        );
    }
}

#[test]
fn keyed_optional_does_not_skip_observable_cache_rm() {
    // Regression (Astra P1): an OPTIONAL's FILTER is the condition of the left join. A
    // join keyed on `?x = ?y` tests only the second pair, whose `se:cacheRm()` then still
    // finds the entry and is 1. The generic join removes it on the first pair.
    use crate::sparql::svccache::{Parts, Rows, Slice, key};
    use oxrdf::Literal;

    let s = Store::in_memory(StoreOptions::default());
    let snap = s.snapshot();
    let cache_key = key("", "http://e/sparql", "?s ?p ?o .", &[]);
    let q = "PREFIX se: <http://jena.apache.org/service-enhancer#> \
             SELECT ?y WHERE { VALUES ?x { <urn:b> } \
             OPTIONAL { VALUES ?y { <urn:a> <urn:b> } \
             FILTER(se:cacheRm() = 0 && ?x = ?y) } }";
    let run = |keyed_left_join| {
        snap.results.service.put(
            cache_key.clone(),
            Parts::of("", "http://e/sparql", "?s ?p ?o ."),
            Slice::ALL,
            Arc::new(Rows {
                vars: vec!["x".into()],
                rows: vec![vec![Some(Term::Literal(Literal::from(1i64)))]],
            }),
        );
        assert!(snap.results.service.get(&cache_key, Slice::ALL).is_some());
        let opts = QueryOptions {
            no_cache: true,
            service_cache_mgmt: true,
            optimizations: Some(Optimizations {
                keyed_left_join,
                ..Optimizations::ALL
            }),
            ..Default::default()
        };
        let (res, ..) = run_with_mode(snap.clone(), q, &opts, false);
        assert!(snap.results.service.get(&cache_key, Slice::ALL).is_none());
        format_rows(&res, false)
    };
    let generic = run(false);
    assert_eq!(generic, ["<urn:b>"]);
    assert_eq!(run(true), generic);
}

#[test]
fn bind_exists_preserves_undef_on_fallback_error_in_mixed_batch() {
    // Regression (Sol P2):
    // 1. Mixed batched + fallback rows in `BIND(EXISTS/NOT EXISTS ...)` match per-row.
    // 2. When a fallback row hits a non-resource expression error (TypeError), `exists_column`
    //    must yield `Id::UNDEF` rather than collapsing to `false`.
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..8usize {
        ttl.push_str(&format!("ex:s{i} ex:p ex:m{i} .\nex:m{i} ex:w {i} .\n"));
    }
    let s = store_ttl(&ttl);

    // Part 1: mixed batched (5 bound keys) + UNDEF fallback row in BIND(EXISTS / NOT EXISTS).
    for q in [
        "SELECT ?s ?min ?b { \
            VALUES (?s ?min) { \
                (ex:s0 2) (ex:s1 2) (ex:s2 2) (ex:s3 2) (ex:s4 2) \
                (UNDEF 2) \
            } \
            BIND(EXISTS { ?s ex:p ?m . ?m ex:w ?w . FILTER(?w > ?min) } AS ?b) \
        }",
        "SELECT ?s ?min ?b { \
            VALUES (?s ?min) { \
                (ex:s0 2) (ex:s1 2) (ex:s2 2) (ex:s3 2) (ex:s4 2) \
                (UNDEF 2) \
            } \
            BIND(NOT EXISTS { ?s ex:p ?m . ?m ex:w ?w . FILTER(?w > ?min) } AS ?b) \
        }",
    ] {
        let opt_on = opts_default();
        let opt_off = QueryOptions {
            no_cache: true,
            optimizations: Some(Optimizations {
                decorrelate_exists: false,
                ..Optimizations::ALL
            }),
            ..Default::default()
        };
        let (on, _, _, eb_runs, _) = run_with_mode(s.snapshot(), q, &opt_on, false);
        let (off, _, _, _, _) = run_with_mode(s.snapshot(), q, &opt_off, false);
        assert_eq!(format_rows(&on, false), format_rows(&off, false), "{q}");
        assert!(eb_runs >= 1, "expected mixed BIND EXISTS to batch: {q}");
    }

    // Part 2: non-resource Error::Invalid inside fallback `eval_exists` (a vector search
    // whose arguments are not a list) yields TypeError in `eval` and MUST produce `Id::UNDEF`
    // in `eval_column_fallback_row` (for both EXISTS and NOT EXISTS), not `false`.
    let ctx = Ctx::new(s.snapshot());
    let v_s = ctx.var("s");
    let bad_search = GraphPattern::Bgp {
        patterns: vec![spargebra::term::TriplePattern {
            subject: TermPattern::Variable(oxrdf::Variable::new_unchecked("s")),
            predicate: oxrdf::NamedNode::new_unchecked(crate::vector::VECTOR_SEARCH).into(),
            object: oxrdf::Literal::new_simple_literal("x").into(),
        }],
    };
    let spec = Arc::new(
        ExistsSpec::compile_ordinary_with_admission(
            &ctx,
            &bad_search,
            None,
            ActiveGraph::Default,
            &FxHashMap::default(),
            &FxHashSet::default(),
            None,
        )
        .unwrap(),
    );
    let mut table = Table::new(vec![v_s]);
    table.push_row(&[Id::UNDEF]);
    let var_map = table.var_map(ctx.nvars());

    let e_pos = Expr::Exists(Arc::clone(&spec));
    let e_neg = Expr::Not(Box::new(Expr::Exists(spec)));
    assert_eq!(
        eval_column_fallback_row(&ctx, &table, &e_pos, 0, &var_map).unwrap(),
        Id::UNDEF,
        "BIND(EXISTS ...) error must produce Id::UNDEF"
    );
    assert_eq!(
        eval_column_fallback_row(&ctx, &table, &e_neg, 0, &var_map).unwrap(),
        Id::UNDEF,
        "BIND(NOT EXISTS ...) error must produce Id::UNDEF"
    );
}

#[test]
fn lateral_topk_intermediate_max_rows_falls_back_cleanly() {
    // Regression (Sol P2): 50 outer groups × 10 inner rows = 500 intermediate rows >
    // max_rows(120), while each per-key group has 10 rows <= 120 and the sliced output
    // has 50 × 2 = 100 rows <= 120. Must fall back per-key and succeed (matching per-key),
    // while still refusing when `max_rows` is smaller than the actual output (50 < 100).
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for g in 0..50usize {
        ttl.push_str(&format!("ex:g{g} a ex:Grp .\n"));
        for j in 0..10usize {
            ttl.push_str(&format!(
                "ex:g{g} ex:item ex:i_{g}_{j} .\nex:i_{g}_{j} ex:v {j} .\n"
            ));
        }
    }
    let s = store_ttl(&ttl);
    let q = "SELECT ?g ?i ?v { \
        ?g a ex:Grp . \
        LATERAL { SELECT ?g ?i ?v { ?g ex:item ?i . ?i ex:v ?v } ORDER BY DESC(?v) LIMIT 2 } \
    }";

    let opts_ok = QueryOptions {
        no_cache: true,
        max_rows: Some(120),
        ..Default::default()
    };
    let (batched, _, _, _, _) = run_with_mode(s.snapshot(), q, &opts_ok, false);
    let (per_key, _, _, _, _) = run_with_mode(s.snapshot(), q, &opts_ok, true);
    assert_eq!(format_rows(&batched, false), format_rows(&per_key, false));
    assert_eq!(batched.len(), 100);

    // Output itself exceeds `max_rows(50)` -> must still fail cleanly with BudgetExceeded(Rows).
    let opts_too_small = QueryOptions {
        no_cache: true,
        max_rows: Some(50),
        ..Default::default()
    };
    let full = format!("{PREFIXES}{q}");
    let err = match query(s.snapshot(), &full, &opts_too_small) {
        Err(e) => e,
        Ok(r) => panic!("expected BudgetExceeded(Rows), got {} rows", r.len()),
    };
    assert!(
        matches!(
            err,
            crate::error::Error::BudgetExceeded(crate::error::Budget {
                kind: crate::error::BudgetKind::Rows,
                ..
            })
        ),
        "expected BudgetKind::Rows refusal, got {err:?}"
    );
}

#[test]
fn lateral_high_fanout_group_honors_cancellation() {
    // Regression (Sol P2): ensure cancellation is checked inside high-fanout pair
    // expansion and chunk pool grants return cleanly to 0 after completion/cancellation.
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for g in 0..2usize {
        for tag in 0..100usize {
            ttl.push_str(&format!("ex:g{g} ex:tag {tag} .\n"));
        }
        for item in 0..100usize {
            ttl.push_str(&format!("ex:g{g} ex:item {item} .\n"));
        }
    }
    let s = store_ttl(&ttl);
    let pool = QueryPool::new(64 << 20);
    let q = format!(
        "{PREFIXES}SELECT ?g ?tag ?item {{ \
            ?g ex:tag ?tag . \
            LATERAL {{ SELECT ?g ?item {{ ?g ex:item ?item }} ORDER BY ?item LIMIT 100 }} \
        }}"
    );
    let ok = query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            pool: Some(Arc::clone(&pool)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ok.len(), 2 * 100 * 100);
    drop(ok);
    assert_eq!(
        pool.granted(),
        0,
        "all QueryPool charges must be released cleanly after batched LATERAL finishes"
    );

    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancelled);
    let hook_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook_counter = Arc::clone(&hook_calls);

    struct ClearHook;
    impl Drop for ClearHook {
        fn drop(&mut self) {
            PAIR_EXPAND_HOOK.with(|h| *h.borrow_mut() = None);
        }
    }
    PAIR_EXPAND_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            hook_counter.fetch_add(1, Ordering::AcqRel);
            cancel_trigger.store(true, Ordering::Release);
        }));
    });
    let _clear = ClearHook;

    let err = match query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            pool: Some(Arc::clone(&pool)),
            cancel: Some(cancelled),
            ..Default::default()
        },
    ) {
        Err(e) => e,
        Ok(r) => panic!("expected Cancelled mid-expansion, got {} rows", r.len()),
    };
    assert_eq!(
        hook_calls.load(Ordering::Acquire),
        1,
        "pair-loop ctx.check()? must abort immediately after the first 4096-pair hook (fixture has 20,000 > 8,192 pairs)"
    );
    assert!(matches!(err, crate::error::Error::Cancelled), "{err:?}");
    assert_eq!(
        pool.granted(),
        0,
        "all QueryPool charges must be released cleanly on mid-expansion cancellation"
    );
}

#[test]
fn cursor_reuses_one_template_across_skewed_pulls() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..128 {
        ttl.push_str(&format!("ex:k{i} a ex:Group . ex:k{i} ex:v {i} .\n"));
    }
    for i in 1..=256 {
        ttl.push_str(&format!("ex:k0 ex:v {i} .\n"));
    }
    let store = store_ttl(&ttl);
    let q = "SELECT ?k ?v { ?k a ex:Group . LATERAL { SELECT ?k ?v { ?k ex:v ?v } ORDER BY DESC(?v) LIMIT 1 } }";
    let (reference, plans, _, _, _) = run_with_mode(store.snapshot(), q, &opts_default(), true);
    for batch_rows in [1, 8] {
        reset_counters();
        let opts = CursorOptions {
            batch_rows,
            ..Default::default()
        };
        let QueryExecution::Select(mut cur) = query_cursor(
            store.snapshot(),
            &format!("{PREFIXES}{q}"),
            &opts_default(),
            &opts,
        )
        .unwrap() else {
            panic!()
        };
        let mut rows = Vec::new();
        while let Some(batch) = cur.next_batch().unwrap() {
            for i in 0..batch.len() {
                rows.push(
                    (0..batch.width())
                        .map(|c| batch.term(i, c).unwrap().unwrap().as_term().to_string())
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
        }
        rows.sort();
        assert_eq!(rows, format_rows(&reference, false));
        let batches = LATERAL_BATCH_RUNS.get();
        assert_eq!(plans, 128);
        assert!(batches > 1);
        assert_eq!(LATERAL_PLANS.get(), 1);
    }
}

#[test]
fn volatile_lateral_evaluates_each_duplicate_and_never_batches() {
    let store = store_ttl("@prefix ex: <http://ex.org/> . ex:a ex:p 1 . ex:b ex:p 2 .");
    for func in ["UUID()", "RAND()", "NOW()"] {
        let q = format!(
            "SELECT ?k ?x {{ VALUES ?k {{ ex:a ex:a ex:b }} LATERAL {{ SELECT ?k ?x {{ ?k ex:p ?v BIND({func} AS ?x) }} LIMIT 1 }} }}"
        );
        let (res, plans, batches, _, _) =
            run_with_mode(store.snapshot(), &q, &opts_default(), false);
        assert_eq!(batches, 0, "{func}");
        assert_eq!(res.len(), 3);
        let rows = format_rows(&res, false);
        if func == "NOW()" {
            assert_eq!(rows[0], rows[1]);
        } else {
            assert_eq!(plans, 3);
            assert_ne!(rows[0], rows[1]);
        }
    }
    // Local SERVICE has no network dependency and must never enter a template.
    let q = "SELECT ?k ?v { VALUES ?k { ex:a ex:b } LATERAL { SELECT ?k ?v { SERVICE <loop:> { ?k ex:p ?v } } LIMIT 1 } }";
    let (res, _, batches, _, _) = run_with_mode(store.snapshot(), q, &opts_default(), false);
    assert_eq!(batches, 0);
    assert_eq!(res.len(), 2);
}

#[test]
fn lateral_bnode_labels_are_local_to_each_duplicate_solution() {
    let store = store_ttl("@prefix ex: <http://ex.org/> . ex:a ex:p 1 .");
    let q = r#"SELECT ?first ?again {
        VALUES ?k { ex:a ex:a }
        LATERAL { SELECT ?k ?first ?again {
            ?k ex:p ?v
            BIND(BNODE("x") AS ?first)
            BIND(BNODE("x") AS ?again)
        } LIMIT 1 }
    }"#;
    let (res, plans, batches, _, _) = run_with_mode(store.snapshot(), q, &opts_default(), false);
    assert_eq!((plans, batches), (2, 0));
    let rows = res.test_application_rows();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert!(matches!(row[0], Some(Term::BlankNode(_))));
        assert_eq!(row[0], row[1]);
    }
    assert_ne!(rows[0][0], rows[1][0]);
}

/// The shapes a per-parent window of a nested GraphQL field compiles to: an aggregate
/// that is the order, optional values that name no key, and an `EXISTS` on the body's
/// own row.
#[test]
fn lateral_topk_over_grouped_bodies() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for k in 0..12 {
        ttl.push_str(&format!("ex:k{k} a ex:K .\n"));
        for e in 0..(k * 3 % 11) {
            let child = (k * 7 + e * 5) % 23;
            ttl.push_str(&format!("ex:k{k} ex:to ex:c{child} .\n"));
        }
    }
    for c in 0..23 {
        for w in 0..(c % 4) {
            ttl.push_str(&format!("ex:c{c} ex:w {} .\n", (c * 13 + w * 17) % 31));
        }
        if c % 3 == 0 {
            ttl.push_str(&format!("ex:c{c} ex:flag true .\n"));
        }
    }
    let s = store_ttl(&ttl);
    let group = |filter: &str, agg: &str, order: &str| {
        format!(
            "SELECT ?k ?n ?m WHERE {{ ?k a ex:K . LATERAL {{ SELECT ?k ?n ({agg} AS ?m) \
             WHERE {{ ?k ex:to ?n {filter} OPTIONAL {{ ?n ex:w ?w }} }} GROUP BY ?k ?n \
             ORDER BY {order} ?n LIMIT 3 OFFSET 1 }} }} ORDER BY ?k {order} ?n"
        )
    };
    for q in [
        group("", "MIN(?w)", "?m"),
        group("", "MAX(?w)", "DESC(?m)"),
        group("FILTER EXISTS { ?n ex:flag true }", "MIN(?w)", "?m"),
        group("FILTER NOT EXISTS { ?n ex:flag true }", "COUNT(?w)", "?m"),
        group(". ?n ex:w ?x FILTER(?x > 5)", "MIN(?w)", "?m"),
    ] {
        let (rows, batched, per_key) = assert_lateral_differential(&s, &q, true, true);
        assert!(!rows.is_empty(), "{q}");
        assert_eq!(batched, 1, "one plan for every parent: {q}");
        assert!(per_key > 5, "{q}");
    }
    // a key inside the EXISTS, a key that is not grouped, and an aggregate that reads
    // the order of its input keep the per-key path
    for q in [
        group(
            "FILTER EXISTS { ?k ex:to ?x . ?x ex:flag true }",
            "MIN(?w)",
            "?m",
        ),
        group("", "GROUP_CONCAT(?w)", ""),
        "SELECT ?k ?n ?m WHERE { ?k a ex:K . LATERAL { SELECT ?n (MIN(?w) AS ?m) \
         WHERE { ?k ex:to ?n . ?n ex:w ?w } GROUP BY ?n ORDER BY ?m ?n LIMIT 2 } }"
            .to_string(),
    ] {
        assert_lateral_differential(&s, &q, false, false);
    }
}

#[test]
fn optional_without_a_key_is_not_multiplied_by_the_keys() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for k in 0..200 {
        ttl.push_str(&format!("ex:k{k} a ex:K ; ex:to ex:c{} .\n", k % 50));
    }
    for c in 0..50 {
        ttl.push_str(&format!("ex:c{c} ex:w {c} .\n"));
    }
    let s = store_ttl(&ttl);
    let q = "SELECT ?k ?n ?w WHERE { ?k a ex:K . LATERAL { SELECT ?k ?n ?w WHERE { \
             ?k ex:to ?n OPTIONAL { ?n ex:w ?w } } ORDER BY ?w LIMIT 2 } }";
    assert_lateral_differential(&s, q, false, true);
    let opts = QueryOptions {
        // 200 keys joined with 50 values would be 10,000 rows
        max_rows_produced: Some(5_000),
        ..opts_default()
    };
    assert_eq!(
        query(s.snapshot(), &format!("{PREFIXES}{q}"), &opts)
            .unwrap()
            .len(),
        200
    );
}

struct Streaming;

impl Streaming {
    fn force() -> Self {
        FORCE_STREAM.set(true);
        Self
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        FORCE_STREAM.set(false);
        FINALIZE_HOOK.with_borrow_mut(|hook| *hook = None);
        super::super::lateral::REFUSE_GROWTH.set(false);
        INNER_BATCH_HOOK.with(|h| *h.borrow_mut() = None);
    }
}

#[test]
fn streamed_windows_preserve_scope_masks_groups_and_outer_limit() {
    let _stream = Streaming::force();
    let store = store_ttl(
        "@prefix ex: <http://ex.org/> .
         ex:a ex:p 1, 2, 3 . ex:b ex:p 4, 5 .
         ex:c ex:q 6 . _:anon ex:p 7, 8 .",
    );
    for q in [
        "SELECT ?k ?v { VALUES ?k { ex:a ex:b ex:c ex:a UNDEF }
            LATERAL { OPTIONAL { SELECT ?k ?v { ?k ex:p ?v }
                ORDER BY DESC(?v) LIMIT 1 OFFSET 1 } } } ORDER BY ?k ?v",
        "SELECT ?k ?v { VALUES ?k { ex:a ex:b ex:c }
            LATERAL { SELECT ?k ?v { ?k ex:p ?v } LIMIT 1 OFFSET 1 } } LIMIT 2",
        "SELECT ?k ?v { VALUES ?k { ex:a ex:b }
            LATERAL { SELECT ?k (MAX(?x) AS ?v) { ?k ex:p ?x }
                GROUP BY ?k ORDER BY ?v LIMIT 1 } } ORDER BY ?k",
        "SELECT ?k ?v ?x { VALUES (?k ?x) { (ex:a 99) (ex:b 88) }
            LATERAL { SELECT ?k (?x + 1 AS ?v) { ?k ex:p ?x }
                ORDER BY ?x LIMIT 1 } } ORDER BY ?k",
        "SELECT ?k ?v { ?k ex:p ?unused .
            LATERAL { SELECT ?k ?v { ?k ex:p ?v } ORDER BY DESC(?v) LIMIT 2 } }
            ORDER BY ?k ?v",
    ] {
        assert_lateral_differential(&store, q, true, true);
    }
}

#[test]
fn streamed_exists_preserves_partial_graph_and_hidden_bindings() {
    let _stream = Streaming::force();
    let store = store_trig(
        "@prefix ex: <http://ex.org/> .
        ex:g { _:s ex:p 2 . ex:b ex:p 7 . ex:b ex:q 1 }
        ex:h { ex:c ex:p 12 }",
    );
    let reference = QueryOptions {
        optimizations: Some(Optimizations {
            decorrelate_exists: false,
            ..Optimizations::ALL
        }),
        ..opts_default()
    };
    for negation in ["", "NOT"] {
        for (body, batch) in [
            // The row with ?t unbound can use the existing key set. Adding
            // BIND keeps the same answers but requires the batched probe.
            ("GRAPH ?g { ?s ex:p ?x } FILTER(?x > ?t)", false),
            (
                "GRAPH ?g { ?s ex:p ?x } BIND(?x + 0 AS ?v) FILTER(?v > ?t)",
                true,
            ),
            (
                "GRAPH ?g { ?s ex:p ?x } FILTER(?x > ?t && EXISTS { GRAPH ?g { ?s ex:q ?y } })",
                false,
            ),
            (
                "{ SELECT ?x { GRAPH ?g { ?s ex:p ?x } } LIMIT 1 } FILTER(?x > ?t)",
                false,
            ),
        ] {
            let q = format!(
                "SELECT ?g ?t {{ VALUES (?g ?t) {{
                    (ex:g 0) (ex:g 7) (ex:h 11) (ex:h 12) (ex:h 11) (UNDEF 9) (ex:g UNDEF)
                }} FILTER {negation} EXISTS {{ {body} }} }}"
            );
            let (actual, _, _, runs, _) =
                run_with_mode(store.snapshot(), &q, &opts_default(), false);
            let (expected, ..) = run_with_mode(store.snapshot(), &q, &reference, true);
            assert_eq!(
                format_rows(&actual, false),
                format_rows(&expected, false),
                "{q}"
            );
            assert_eq!(runs > 0, batch, "{q}");
        }
    }
}

#[test]
fn high_fanout_inner_batches_release_on_stop_cancel_and_refusal() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..1200 {
        ttl.push_str(&format!("ex:x{i} ex:p {i} .\n"));
    }
    let store = store_ttl(&ttl);
    let pool = QueryPool::new(16 << 20);
    let _stream = Streaming::force();
    for body in [
        "LATERAL { SELECT ?t ?v { ?s ex:p ?v FILTER(?v > ?t) }
            ORDER BY DESC(?v) LIMIT 3 OFFSET 2 }",
        "LATERAL { SELECT ?t ?v { ?s ex:p ?v FILTER(?v > ?t) } LIMIT 3 OFFSET 2 }",
        "FILTER EXISTS { ?s ex:p ?v FILTER(?v > ?t) }",
        "FILTER NOT EXISTS { ?s ex:p ?v FILTER(?v > ?t) }",
    ] {
        // The unmatched key forces exhaustion. The other keys span several
        // batches and, in descending order, replace the heap winners repeatedly.
        let q = format!("SELECT * {{ VALUES ?t {{ 1 2 3 4 5 6 7 8 5000 }} {body} }}");
        let full = format!("{PREFIXES}{q}");
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..opts_default()
        };
        let (actual, _, lateral, exists, _) = run_with_mode(store.snapshot(), &q, &opts, false);
        assert!(lateral + exists > 0, "{q}");
        let (expected, ..) = run_with_mode(store.snapshot(), &q, &opts_default(), true);
        assert_eq!(
            format_rows(&actual, false),
            format_rows(&expected, false),
            "{q}"
        );
        drop(actual);
        assert_eq!(pool.granted(), 0);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let trigger = cancel.clone();
        let mut calls = 0;
        INNER_BATCH_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                calls += 1;
                if calls == 2 {
                    trigger.store(true, Ordering::Release);
                }
            }))
        });
        let cancelled = QueryOptions {
            cancel: Some(cancel),
            ..opts
        };
        let result = query(store.snapshot(), &full, &cancelled);
        assert!(matches!(result, Err(Error::Cancelled)), "{q}");
        INNER_BATCH_HOOK.with(|hook| *hook.borrow_mut() = None);
        assert_eq!(pool.granted(), 0, "{q}");
        let tight = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(2048),
            ..opts_default()
        };
        let result = query(store.snapshot(), &full, &tight);
        assert!(matches!(result, Err(Error::BudgetExceeded(_))), "{q}");
        assert_eq!(pool.granted(), 0, "{q}");
    }
}

#[test]
fn eager_result_pulls_large_correlated_outer_in_batches() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\nex:x ex:value 10000 .\n");
    let rows = DEFAULT_LATERAL_CHUNK_KEYS + 32;
    for i in 0..rows {
        ttl.push_str(&format!("ex:k{i} ex:limit {i} .\n"));
    }
    let store = store_ttl(&ttl);
    for (body, lateral) in [
        (
            "LATERAL { SELECT ?t ?v { ?s ex:value ?v FILTER(?v > ?t) } LIMIT 1 }",
            true,
        ),
        ("FILTER EXISTS { ?s ex:value ?v FILTER(?v > ?t) }", false),
    ] {
        let q = format!("SELECT ?k {{ ?k ex:limit ?t . {body} }}");
        let (result, plans, batches, probes, _) =
            run_with_mode(store.snapshot(), &q, &opts_default(), false);
        assert_eq!(result.len(), rows, "{q}");
        if lateral {
            assert!(batches > 1, "{q}");
            assert_eq!(plans, 1);
        } else {
            assert!(probes > 1, "{q}");
        }
    }
}

fn all_matching_store() -> Store {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..128 {
        ttl.push_str(&format!("ex:k{i} ex:threshold {i} .\n"));
    }
    for i in 0..1800 {
        ttl.push_str(&format!("ex:x{i} ex:value {} .\n", i + 128));
    }
    store_ttl(&ttl)
}

#[test]
fn one_inner_pull_satisfies_every_key() {
    let _stream = Streaming::force();
    let store = all_matching_store();
    for (body, rows) in [
        (
            "LATERAL { SELECT ?t ?v { ?s ex:value ?v FILTER(?v > ?t) } LIMIT 3 }",
            384,
        ),
        ("FILTER EXISTS { ?s ex:value ?v FILTER(?v > ?t) }", 128),
        ("FILTER NOT EXISTS { ?s ex:value ?v FILTER(?v > ?t) }", 0),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let pulls = calls.clone();
        INNER_BATCH_HOOK.with_borrow_mut(|hook| {
            *hook = Some(Box::new(move || {
                assert_eq!(
                    pulls.fetch_add(1, Ordering::Relaxed),
                    0,
                    "unexpected second pull for {body}"
                );
            }));
        });
        let q = format!("SELECT * {{ ?k ex:threshold ?t . {body} }}");
        let (result, _, lateral, exists, _) =
            run_with_mode(store.snapshot(), &q, &opts_default(), false);
        assert_eq!(result.len(), rows, "{q}");
        assert_eq!(lateral + exists, 1, "{q}");
        assert_eq!(calls.load(Ordering::Relaxed), 1, "{q}");
    }
}

#[test]
fn output_replacement_is_refused_after_streaming_begins() {
    use super::super::lateral::REFUSE_GROWTH;
    let _stream = Streaming::force();
    let store = all_matching_store();
    let pool = QueryPool::new(32 << 20);
    let options = QueryOptions {
        pool: Some(pool.clone()),
        max_memory_bytes: Some(16 << 20),
        ..opts_default()
    };
    let q = format!(
        "{PREFIXES} SELECT * {{ ?k ex:threshold ?t .
        LATERAL {{ SELECT ?t ?v {{ ?s ex:value ?v FILTER(?v > ?t) }} LIMIT 3 }} }}"
    );
    // Only after receiving a batch, consume the remaining budget at the
    // first replacement of a nonempty output column.
    let pulls = Arc::new(AtomicUsize::new(0));
    let seen = pulls.clone();
    INNER_BATCH_HOOK.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            seen.fetch_add(1, Ordering::Relaxed);
            REFUSE_GROWTH.set(true);
        }));
    });
    let result = query(store.snapshot(), &q, &options);
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
    assert!(pulls.load(Ordering::Relaxed) > 0);
    assert!(!REFUSE_GROWTH.get());
    assert_eq!(pool.granted(), 0);
}

#[test]
fn cancellation_during_single_large_group_finalization() {
    let _stream = Streaming::force();
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\nex:b ex:p 1 .\n");
    for i in 0..5000 {
        ttl.push_str(&format!("ex:a ex:p {i} .\n"));
    }
    let store = store_ttl(&ttl);
    let pool = QueryPool::new(64 << 20);
    for window in ["LIMIT 1 OFFSET 6000", ""] {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancel.clone();
        let mut calls = 0;
        FINALIZE_HOOK.with_borrow_mut(|hook| {
            *hook = Some(Box::new(move || {
                calls += 1;
                if calls == 2 {
                    flag.store(true, Ordering::Release);
                }
            }));
        });
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            pool: Some(pool.clone()),
            ..opts_default()
        };
        let q = format!(
            "{PREFIXES} SELECT * {{ VALUES ?k {{ ex:a ex:b }}
            LATERAL {{ SELECT ?k ?v {{ ?k ex:p ?v }} ORDER BY DESC(?v) {window} }} }}"
        );
        let result = query(store.snapshot(), &q, &opts);
        assert!(cancel.load(Ordering::Acquire), "{window}");
        assert!(matches!(result, Err(Error::Cancelled)), "{window}");
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn multiple_batches_preserve_ties_fallbacks_and_filter_errors() {
    let _stream = Streaming::force();
    let store = all_matching_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let pulls = calls.clone();
    INNER_BATCH_HOOK.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            pulls.fetch_add(1, Ordering::Relaxed);
        }));
    });
    // Equal keys on both sides of the window retain input order. Force
    // several pulls for a single group even though the result is small.
    let q = "SELECT ?t ?v { VALUES ?t { 1 2 3 4 5 6 7 8 }
        LATERAL { SELECT ?t ?v { ?s ex:value ?v FILTER(?v > ?t) }
            ORDER BY (FLOOR(?v / 100)) LIMIT 6 OFFSET 3 } } ORDER BY ?t ?v";
    let (rows, ..) = assert_lateral_differential(&store, q, true, true);
    assert_eq!(rows.len(), 48);
    assert!(calls.load(Ordering::Relaxed) > 1);
    for body in [
        "SELECT DISTINCT ?t ?v { ?s ex:value ?v FILTER(?v > ?t) } ORDER BY ?v LIMIT 2",
        "SELECT ?t ?v { ?s ex:value ?v MINUS { ?s ex:value 128 } FILTER(?v > ?t) } ORDER BY ?v LIMIT 2",
        "SELECT ?t ?v { VALUES ?v { 128 129 130 } ?s ex:value ?v FILTER(?v > ?t) } ORDER BY ?v LIMIT 2",
    ] {
        let q = format!(
            "SELECT ?t ?v {{ VALUES ?t {{ 1 2 3 4 5 6 7 8 }} LATERAL {{ {body} }} }} ORDER BY ?t ?v"
        );
        let (rows, ..) = assert_lateral_differential(&store, &q, true, false);
        assert_eq!(rows.len(), 16);
    }
    let (empty, ..) = assert_lateral_differential(
        &store,
        "SELECT * { VALUES ?t {}
        LATERAL { SELECT ?t ?v { ?s ex:value ?v FILTER(?v > ?t) } LIMIT 1 } }",
        false,
        false,
    );
    assert!(empty.is_empty());
    let reference = QueryOptions {
        optimizations: Some(Optimizations {
            decorrelate_exists: false,
            ..Optimizations::ALL
        }),
        ..opts_default()
    };
    for negation in ["", "NOT"] {
        calls.store(0, Ordering::Relaxed);
        let q = format!(
            "SELECT ?t {{ VALUES ?t {{ 1 2 3 4 5000 6000 7000 8000 }}
            FILTER {negation} EXISTS {{ ?s ex:value ?v FILTER(?v > ?t || (1 / 0 > ?t)) }} }}"
        );
        let (actual, _, _, runs, _) = run_with_mode(store.snapshot(), &q, &opts_default(), false);
        assert!(runs > 0 && calls.load(Ordering::Relaxed) > 1, "{q}");
        let (expected, ..) = run_with_mode(store.snapshot(), &q, &reference, true);
        assert_eq!(
            format_rows(&actual, false),
            format_rows(&expected, false),
            "{q}"
        );
        assert_eq!(actual.len(), 4);
    }
}

#[test]
fn integer_screen_keeps_mixed_types_and_secondary_ties() {
    let _stream = Streaming::force();
    let store = store_ttl(
        "@prefix ex: <http://ex.org/> .
        ex:a ex:p -7, -1, 0, 1, 1.0, 2.5, 4, 5, 6 .
        ex:b ex:p 2, 3, 4.0, 5, 6, 7, 8 .",
    );
    for order in ["ASC(?v)", "DESC(?v)"] {
        let q = format!(
            "SELECT ?k ?v ?x {{ VALUES ?k {{ ex:a ex:b }}
            LATERAL {{ SELECT ?k ?v ?x {{ ?k ex:p ?v . ?k ex:p ?x }}
                ORDER BY {order} DESC(?x) LIMIT 3 OFFSET 1 }} }} ORDER BY ?k ?v ?x"
        );
        let (rows, ..) = assert_lateral_differential(&store, &q, true, true);
        assert_eq!(rows.len(), 6);
    }
}

#[test]
fn duplicate_lookups_copy_each_outer_row_and_the_single_inner_match() {
    let _stream = Streaming::force();
    let store = store_ttl(
        "@prefix ex: <http://ex.org/> .
         ex:a ex:p 5, 9 . ex:b ex:p 6, 7 .",
    );
    let mut values = String::new();
    for i in 0..2500 {
        let key = if i % 2 == 0 { "ex:a" } else { "ex:b" };
        values.push_str(&format!("({key} {i}) "));
    }
    let query = format!(
        "SELECT ?k ?i ?v {{ VALUES (?k ?i) {{ {values} }}
        LATERAL {{ SELECT ?k ?v {{ ?k ex:p ?v }} ORDER BY DESC(?v) LIMIT 1 }} }} ORDER BY ?i"
    );
    let (rows, ..) = assert_lateral_differential(&store, &query, true, true);
    assert_eq!(rows.len(), 2500);
}

#[test]
fn cancellation_during_key_and_mask_rebuild_releases_both_tables() {
    use crate::algo::memory::probe;
    let store = Store::in_memory(StoreOptions::default());
    // Every row has a different key and a different binding mask, so both
    // indexes must rebuild a table larger than a polling interval.
    let mut outer = Table::new((0..12).collect());
    for mask in 0..2500 {
        for (bit, col) in outer.cols.iter_mut().enumerate() {
            col.push(if mask & (1 << bit) == 0 {
                Id::UNDEF
            } else {
                Id::from_i64(1).unwrap()
            });
        }
        outer.len += 1;
    }
    for index in ["lateral-keys", "lateral-masks"] {
        let ctx = Ctx::new(store.snapshot());
        let before = ctx.live_bytes();
        let cancel = ctx.cancel.clone();
        let _hook = probe::install(
            move |point| {
                if let probe::Point::Work(name, 1024) = point
                    && name == index
                {
                    cancel.store(true, Ordering::Release);
                }
            },
            None,
        );
        let result = group_outer(&ctx, &outer, &outer.vars, None);
        assert!(ctx.cancel.load(Ordering::Acquire), "{index}");
        assert!(matches!(result, Err(Error::Cancelled)), "{index}");
        assert_eq!(ctx.live_bytes(), before, "{index}");
    }
}

#[test]
fn serial_substitution_pays_once_for_join_pairs_and_output() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for v in 1..=256 {
        ttl.push_str(&format!("ex:a ex:p {v} .\n"));
    }
    let store = store_ttl(&ttl);
    let pool = QueryPool::new(16 << 20);
    let q = format!(
        "{PREFIXES} SELECT * {{ VALUES ?t {{ {} }}
        LATERAL {{ ex:a ex:p ?v FILTER(?v > ?t) }} }}",
        "0 ".repeat(256)
    );
    let _guard = ResetForce(FORCE_PER_KEY.replace(true));
    let run = |bytes, rows| {
        reset_counters();
        let options = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(bytes),
            max_rows: Some(rows),
            ..opts_default()
        };
        let result = query(store.snapshot(), &q, &options).map(|r| r.len());
        assert_eq!(pool.granted(), 0);
        result
    };
    // The 65,536 pairs need 512 KiB and the two output columns need
    // 1 MiB. Two tables coexist at append. Counting the join twice
    // instead would ask for 3 MiB before gathering a single column.
    let budget = 5 << 19;
    assert_eq!(run(budget, 65536).unwrap(), 65536);
    assert_eq!(LATERAL_PLANS.get(), 1);
    assert_eq!(LATERAL_BATCH_RUNS.get(), 0);
    assert!(
        matches!(run(1 << 20, 65536), Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory)
    );
    assert!(
        matches!(run(budget, 65535), Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows)
    );
}

#[test]
fn prepaid_group_joins_preserve_shared_keys_and_optional_conditions() {
    use super::super::exec::{join_tables, join_tables_prepaid, left_join};
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());
    let k = ctx.var("k");
    let v = ctx.var("v");
    let mut l = Table::new(vec![k]);
    let mut r = Table::new(vec![k, v]);
    let one = Id::from_i64(1).unwrap();
    let two = Id::from_i64(2).unwrap();
    l.push_row(&[one]);
    l.push_row(&[two]);
    l.push_row(&[Id::UNDEF]);
    let pass = Expr::Var(v);
    for rows in [0, 1, 7] {
        while r.len() < rows {
            r.push_row(&[one, Id::from_bool(r.len().is_multiple_of(2))]);
        }
        for optional in [None, Some(None), Some(Some(&pass))] {
            let want = match optional {
                None => join_tables(&ctx, &l, &r, &[], false).unwrap(),
                Some(expr) => left_join(&ctx, &l, &r, expr, &mut None).unwrap(),
            };
            let _held = ctx
                .charge(super::super::ctx::table_bytes(l.len() * r.len().max(1), 3) + 1024)
                .unwrap();
            let actual = join_tables_prepaid(&ctx, &l, &r, optional).unwrap();
            assert_eq!(actual.vars, want.vars);
            assert_eq!(actual.len(), want.len());
            assert_eq!(actual.cols, want.cols);
        }
    }
}
