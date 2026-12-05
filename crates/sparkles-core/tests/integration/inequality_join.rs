//! Differential correctness, fallback, budget, callback, and work-reduction tests for
//! R2-P1 inequality range/band joins (`Kind::RangeJoin` and `Kind::RangeLeftJoin`).
use oxrdf::Term;
use oxrdfio::RdfFormat;
use sparkles_core::io::Source;
use sparkles_core::sparql::extensions::{
    ExtensionRegistry, ScalarContext, ScalarDescriptor, ScalarResult,
};
use sparkles_core::sparql::{
    CursorOptions, FallbackPolicy, Optimizations, PlanInfo, QueryOptions, query, select_cursor,
};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn load(store: &Store, data: String) {
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
}

fn opts_inner(max_rows: usize, enabled: bool) -> QueryOptions {
    QueryOptions {
        max_rows: Some(max_rows),
        no_cache: true,
        optimizations: Some(Optimizations {
            keyed_join: enabled,
            ..Optimizations::ALL
        }),
        ..Default::default()
    }
}

fn opts_optional(max_rows: usize, enabled: bool) -> QueryOptions {
    QueryOptions {
        max_rows: Some(max_rows),
        no_cache: true,
        optimizations: Some(Optimizations {
            keyed_left_join: enabled,
            ..Optimizations::ALL
        }),
        ..Default::default()
    }
}

fn bag(rows: impl IntoIterator<Item = impl std::fmt::Debug>) -> Vec<String> {
    let mut out: Vec<String> = rows.into_iter().map(|r| format!("{r:?}")).collect();
    out.sort();
    out
}

fn operators(p: &PlanInfo, name: &str) -> Vec<String> {
    let mut todo = vec![p];
    let mut found = Vec::new();
    while let Some(p) = todo.pop() {
        if p.operator == name {
            found.push(p.description.clone());
        }
        todo.extend(&p.children);
    }
    found
}

fn range_candidate_pairs(p: &PlanInfo) -> Option<u64> {
    let mut todo = vec![p];
    while let Some(p) = todo.pop() {
        if let Some(rest) = p.description.split("[range on ").nth(1)
            && let Some(after_colon) = rest.split(": ").nth(1)
            && let Some(num) = after_colon.split(" candidate pairs]").next()
        {
            return num.parse::<u64>().ok();
        }
        todo.extend(&p.children);
    }
    None
}

fn strict_cursor_rows(
    store: &Store,
    text: &str,
    options: &QueryOptions,
    batch_rows: usize,
) -> Vec<String> {
    let mut cursor = select_cursor(
        store.snapshot(),
        text,
        options,
        &CursorOptions {
            batch_rows,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        },
    )
    .unwrap();
    let mut rows = Vec::new();
    while let Some(batch) = cursor.next_batch().unwrap() {
        for i in 0..batch.len() {
            rows.push(batch.row(i).unwrap().values().to_vec());
        }
    }
    bag(rows)
}

/// Fixture with negative, zero, positive, and duplicate integers on both sides, plus tags
/// for residual filters and intervals `[?lo, ?hi]`.
fn integer_fixture() -> Store {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let mut data = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    // Left values with duplicates (bag semantics), negative values, zero, and gaps.
    let left_vals: &[(i64, &str)] = &[
        (-5, "a"),
        (-5, "b"),
        (0, "a"),
        (2, "a"),
        (2, "b"),
        (2, "c"),
        (5, "a"),
        (10, "b"),
        (100, "a"),
    ];
    for (i, (v, tag)) in left_vals.iter().enumerate() {
        data += &format!(
            "ex:l{i} ex:lv \"{v}\"^^xsd:integer ; ex:ltag \"{tag}\" ; ex:hi \"{}\"^^xsd:integer .\n",
            v + 3
        );
    }
    // Right values with duplicates and boundary hits.
    let right_vals: &[(i64, &str)] = &[
        (-8, "a"),
        (-5, "a"),
        (-5, "c"),
        (-4, "b"),
        (0, "b"),
        (2, "a"),
        (2, "b"),
        (3, "c"),
        (5, "b"),
        (6, "a"),
        (10, "a"),
        (13, "b"),
        (50, "a"),
    ];
    for (j, (v, tag)) in right_vals.iter().enumerate() {
        data += &format!("ex:r{j} ex:rv \"{v}\"^^xsd:integer ; ex:rtag \"{tag}\" .\n");
    }
    load(&store, data);
    store
}

#[test]
fn inner_range_join_matches_product_oracle_eager_and_cursor() {
    let store = integer_fixture();
    let queries = [
        // All four single inequalities
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?a < ?b) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?a <= ?b) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?a > ?b) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?a >= ?b) }",
        // Two-sided bands with offsets (combined && and split FILTERs)
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b >= ?a && ?b <= ?a + 2) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b >= ?a) FILTER(?b <= ?a + 2) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b > ?a - 2 && ?b < ?a + 2) }",
        // Difference forms
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b - ?a >= 0 && ?b - ?a <= 3) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(3 >= ?b - ?a && ?b - ?a >= 1) }",
        // Point-in-interval with two probe variables
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?b WHERE { ?l ex:lv ?lo ; ex:hi ?hi . ?r ex:rv ?b . FILTER(?b >= ?lo && ?b <= ?hi) }",
        // Band + residual filter
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a ; ex:ltag ?lt . ?r ex:rv ?b ; ex:rtag ?rt . FILTER(?b >= ?a && ?b <= ?a + 3 && ?lt != ?rt) }",
        // Contradictory empty integer bands
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b >= ?a && ?b <= ?a - 1) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b > ?a && ?b < ?a + 1) }",
        // Exact boundary equality via two-sided <= and >=
        "PREFIX ex: <http://example.org/> SELECT ?l ?r ?a ?b WHERE { ?l ex:lv ?a . ?r ex:rv ?b . FILTER(?b >= ?a && ?b <= ?a) }",
    ];

    for q in queries {
        let oracle = query(store.snapshot(), q, &opts_inner(1_000_000, false)).unwrap();
        let expected = bag(oracle.rows().unwrap());
        assert_eq!(
            operators(oracle.plan(), "CartesianProduct").len(),
            1,
            "oracle should use CartesianProduct for {q}"
        );

        let fast = query(store.snapshot(), q, &opts_inner(1_000_000, true)).unwrap();
        assert_eq!(
            bag(fast.rows().unwrap()),
            expected,
            "eager mismatch for {q}"
        );
        assert_eq!(
            operators(fast.plan(), "RangeJoin").len(),
            1,
            "fast path should plan RangeJoin for {q}: {:#?}",
            fast.plan()
        );
        assert!(
            operators(fast.plan(), "CartesianProduct").is_empty(),
            "fast path must not plan CartesianProduct for {q}"
        );

        for batch_rows in [1, 3, 7] {
            let streamed = strict_cursor_rows(&store, q, &opts_inner(1_000_000, true), batch_rows);
            assert_eq!(
                streamed, expected,
                "cursor mismatch (batch={batch_rows}) for {q}"
            );
        }
    }
}

#[test]
fn optional_range_left_join_emits_exact_single_unmatched_row_even_when_residual_fails() {
    let store = integer_fixture();
    let queries = [
        // Basic one-sided and two-sided OPTIONALs (some left rows match 0, some match many)
        "PREFIX ex: <http://example.org/> SELECT ?l ?a ?r ?b WHERE { ?l ex:lv ?a . OPTIONAL { ?r ex:rv ?b . FILTER(?b >= ?a && ?b <= ?a + 2) } }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?a ?r ?b WHERE { ?l ex:lv ?a . OPTIONAL { ?r ex:rv ?b . FILTER(?b > ?a) } }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?a ?r ?b WHERE { ?l ex:lv ?a . OPTIONAL { ?r ex:rv ?b . FILTER(?b < ?a) } }",
        // Critical Astra invariant: candidates exist in [?a, ?a + 5], but ALL fail residual filter
        // (?rt = "never-matches" or ?lt = ?rt mismatch). Must emit EXACTLY ONE unmatched left row.
        "PREFIX ex: <http://example.org/> SELECT ?l ?a ?lt ?r ?b WHERE { ?l ex:lv ?a ; ex:ltag ?lt . OPTIONAL { ?r ex:rv ?b ; ex:rtag ?rt . FILTER(?b >= ?a && ?b <= ?a + 5 && ?rt = \"never\") } }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?a ?lt ?r ?b ?rt WHERE { ?l ex:lv ?a ; ex:ltag ?lt . OPTIONAL { ?r ex:rv ?b ; ex:rtag ?rt . FILTER(?b >= ?a && ?b <= ?a + 4 && STR(?lt) = STR(?rt)) } }",
        // Point-in-interval OPTIONAL with residual filter across multiple chunks
        "PREFIX ex: <http://example.org/> SELECT ?l ?lo ?r ?b WHERE { ?l ex:lv ?lo ; ex:hi ?hi ; ex:ltag ?lt . OPTIONAL { ?r ex:rv ?b ; ex:rtag ?rt . FILTER(?b >= ?lo && ?b <= ?hi && ?lt != ?rt) } }",
        // Empty right input: every left row emitted once unmatched
        "PREFIX ex: <http://example.org/> SELECT ?l ?a ?r ?b WHERE { ?l ex:lv ?a . OPTIONAL { ?r ex:missing ?b . FILTER(?b >= ?a && ?b <= ?a + 10) } }",
    ];

    for q in queries {
        let oracle = query(store.snapshot(), q, &opts_optional(1_000_000, false)).unwrap();
        let expected = bag(oracle.rows().unwrap());

        let fast = query(store.snapshot(), q, &opts_optional(1_000_000, true)).unwrap();
        assert_eq!(
            bag(fast.rows().unwrap()),
            expected,
            "eager OPTIONAL mismatch for {q}"
        );
        assert!(
            range_candidate_pairs(fast.plan()).is_some(),
            "expected range optional note for {q}: {:#?}",
            fast.plan()
        );

        // batch_rows = 1 and 2 force multi-chunk splitting of a single left row's candidates!
        for batch_rows in [1, 2, 7] {
            let streamed =
                strict_cursor_rows(&store, q, &opts_optional(1_000_000, true), batch_rows);
            assert_eq!(
                streamed, expected,
                "cursor OPTIONAL mismatch (batch={batch_rows}) for {q}"
            );
        }
    }
}

#[test]
fn mixed_numeric_rounding_non_integer_and_unbound_fallback_have_zero_false_negatives() {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let data = r#"
        @prefix ex: <http://example.org/> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

        # Mixed left side: inline ints, near-2^53 ints, doubles, decimals, derived ints,
        # non-canonical ints, BigInt, strings, NaN/INF, IRI.
        ex:l1 ex:v 5 .
        ex:l2 ex:v 6 .
        ex:l3 ex:v "05"^^xsd:integer .
        ex:l4 ex:v "5"^^xsd:int .
        ex:l5 ex:v "5.5"^^xsd:decimal .
        ex:l6 ex:v "5.5e0"^^xsd:double .
        ex:l7 ex:v "9007199254740992"^^xsd:integer .
        ex:l8 ex:v "9007199254740993"^^xsd:integer .
        ex:l9 ex:v "9007199254740992.0e0"^^xsd:double .
        ex:l10 ex:v "99999999999999999999999999"^^xsd:integer .
        ex:l11 ex:v "-99999999999999999999999999"^^xsd:integer .
        ex:l12 ex:v "NaN"^^xsd:double .
        ex:l13 ex:v "INF"^^xsd:double .
        ex:l14 ex:v "apple" .
        ex:l15 ex:v ex:iri1 .

        # Mixed right side
        ex:r1 ex:w 5 .
        ex:r2 ex:w 6 .
        ex:r3 ex:w "06"^^xsd:integer .
        ex:r4 ex:w "5"^^xsd:long .
        ex:r5 ex:w "5.5"^^xsd:decimal .
        ex:r6 ex:w "5.25e0"^^xsd:double .
        ex:r7 ex:w "9007199254740992"^^xsd:integer .
        ex:r8 ex:w "9007199254740993"^^xsd:integer .
        ex:r9 ex:w "9007199254740994"^^xsd:integer .
        ex:r10 ex:w "9007199254740992.0e0"^^xsd:double .
        ex:r11 ex:w "100000000000000000000000000"^^xsd:integer .
        ex:r12 ex:w "-INF"^^xsd:double .
        ex:r13 ex:w "NaN"^^xsd:double .
        ex:r14 ex:w "banana" .
        ex:r15 ex:w ex:iri2 .

        # Pure string columns (exercises FallbackAll)
        ex:s1 ex:sn "alpha" .
        ex:s2 ex:sn "beta" .
        ex:s3 ex:sn "gamma" .
        ex:t1 ex:tn "alpha" .
        ex:t2 ex:tn "beta" .
        ex:t3 ex:tn "delta" .
    "#;
    load(&store, data.to_string());

    let queries = [
        // Mixed numeric & non-numeric inner joins
        "PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE { ?l ex:v ?a . ?r ex:w ?b . FILTER(?a < ?b) }",
        "PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE { ?l ex:v ?a . ?r ex:w ?b . FILTER(?a <= ?b) }",
        // Empty integer band [6, 5] MUST still return (5, 5.5) and (5, 5.25e0) via loose fallback!
        "PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE { ?l ex:v ?a . ?r ex:w ?b . FILTER(?b > ?a && ?b < ?a + 1) }",
        // Near-2^53 precision test
        "PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE { ?l ex:v ?a . ?r ex:w ?b . FILTER(?b >= ?a && ?b <= ?a + 1) }",
        // All-string columns (FallbackAll path)
        "PREFIX ex: <http://example.org/> SELECT ?s ?t WHERE { ?s ex:sn ?a . ?t ex:tn ?b . FILTER(?a < ?b) }",
        // Unbound VALUES must fall back cleanly
        "SELECT ?a ?b WHERE { VALUES ?a { 1 5 UNDEF } VALUES ?b { 2 5 7 UNDEF } FILTER(?a <= ?b) }",
    ];

    for q in queries {
        let oracle = query(store.snapshot(), q, &opts_inner(1_000_000, false)).unwrap();
        let expected = bag(oracle.rows().unwrap());
        let fast = query(store.snapshot(), q, &opts_inner(1_000_000, true)).unwrap();
        assert_eq!(bag(fast.rows().unwrap()), expected, "eager mismatch: {q}");
        let streamed = strict_cursor_rows(&store, q, &opts_inner(1_000_000, true), 5);
        assert_eq!(streamed, expected, "cursor mismatch: {q}");
    }

    // Verify (5, 5.5) and (5, 5.25e0) are indeed returned for `?b > ?a && ?b < ?a + 1`!
    let frac_q = "PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE { ?l ex:v ?a . ?r ex:w ?b . FILTER(?b > ?a && ?b < ?a + 1) }";
    let frac_res = query(store.snapshot(), frac_q, &opts_inner(1_000_000, true)).unwrap();
    assert!(
        frac_res.rows().unwrap().len() >= 2,
        "must not lose fractional loose matches in empty integer band"
    );

    // Mixed OPTIONAL parity
    let opt_q = "PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE { ?l ex:v ?a . OPTIONAL { ?r ex:w ?b . FILTER(?b > ?a && ?b < ?a + 1) } }";
    let opt_oracle = query(store.snapshot(), opt_q, &opts_optional(1_000_000, false)).unwrap();
    let opt_fast = query(store.snapshot(), opt_q, &opts_optional(1_000_000, true)).unwrap();
    assert_eq!(
        bag(opt_fast.rows().unwrap()),
        bag(opt_oracle.rows().unwrap())
    );
    assert_eq!(
        strict_cursor_rows(&store, opt_q, &opts_optional(1_000_000, true), 3),
        bag(opt_oracle.rows().unwrap())
    );

    // Uncertain VALUES variable must NOT plan RangeJoin
    let undef_q =
        "SELECT ?a ?b WHERE { VALUES ?a { 1 5 UNDEF } VALUES ?b { 2 5 7 } FILTER(?a <= ?b) }";
    let undef_res = query(store.snapshot(), undef_q, &opts_inner(1_000_000, true)).unwrap();
    assert!(
        operators(undef_res.plan(), "RangeJoin").is_empty(),
        "uncertain variable must not plan RangeJoin"
    );
}

#[test]
fn observable_extension_callbacks_bypass_range_join_and_preserve_call_count() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let tick = move |_: &ScalarContext<'_>, _: &[Term]| -> ScalarResult {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(oxrdf::Literal::from(true).into())
    };
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_scalar(ScalarDescriptor::new("urn:test:tick", 0..=0, tick).unwrap())
        .unwrap();
    let options = QueryOptions {
        extensions: Some(registry.build()),
        no_cache: true,
        ..Default::default()
    };
    let store = Store::in_memory(StoreOptions::default());

    // Inner join: 3 x 4 = 12 pairs must all be seen by callback.
    let q_inner = "SELECT ?a ?b WHERE { VALUES ?a { 1 2 3 } VALUES ?b { 1 2 3 4 } \
                   FILTER(<urn:test:tick>() && ?a < ?b) }";
    let r = query(store.snapshot(), q_inner, &options).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 12);
    assert!(operators(r.plan(), "RangeJoin").is_empty());

    // OPTIONAL left join: 3 x 4 = 12 pairs must all be seen by callback.
    calls.store(0, Ordering::SeqCst);
    let q_opt = "SELECT ?a ?b WHERE { VALUES ?a { 1 2 3 } OPTIONAL { VALUES ?b { 1 2 3 4 } \
                 FILTER(<urn:test:tick>() && ?a < ?b) } }";
    let r_opt = query(store.snapshot(), q_opt, &options).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 12);
    assert!(range_candidate_pairs(r_opt.plan()).is_none());
}

#[test]
fn selective_2000x2000_band_join_reduces_candidate_pairs_from_cartesian_to_linear() {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    const N: usize = 2000;
    let mut data = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..N {
        data += &format!(
            "ex:l{i} ex:t1 \"{i}\"^^xsd:integer ; ex:hi \"{}\"^^xsd:integer .\n\
             ex:r{i} ex:t2 \"{i}\"^^xsd:integer .\n",
            i + 2
        );
    }
    load(&store, data);

    // Expected matches for t2 in [t1, t1 + 2] on 0..2000:
    // i = 0..1997 -> 3 matches each (1998 * 3 = 5994)
    // i = 1998 -> 2 matches (1998, 1999)
    // i = 1999 -> 1 match (1999)
    // Total = 5997 rows, vs 2000 * 2000 = 4,000,000 Cartesian pairs!
    let expected_rows = (N - 2) * 3 + 2 + 1;

    // 1) Offset band inner join under max_rows = 20_000 (Cartesian product 4M would fail!)
    let q_band = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          ?l ex:t1 ?a .
          ?r ex:t2 ?b .
          FILTER(?b >= ?a && ?b <= ?a + 2)
        }";
    let r_band = query(store.snapshot(), q_band, &opts_inner(20_000, true)).unwrap();
    assert_eq!(r_band.rows().unwrap().len(), expected_rows);
    assert_eq!(operators(r_band.plan(), "RangeJoin").len(), 1);
    let pairs = range_candidate_pairs(r_band.plan()).expect("range join candidate pair note");
    assert_eq!(
        pairs, expected_rows as u64,
        "must visit only exact O(output) range candidates ({expected_rows}), not 4,000,000 Cartesian pairs"
    );
    // Confirm the unoptimized Cartesian product indeed fails under the same 20,000 row limit.
    assert!(
        query(store.snapshot(), q_band, &opts_inner(20_000, false)).is_err(),
        "Cartesian product of 4M rows should exceed max_rows=20_000"
    );

    // 2) Point-in-interval inner join (?b >= ?a && ?b <= ?hi)
    let q_interval = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          ?l ex:t1 ?a ; ex:hi ?hi .
          ?r ex:t2 ?b .
          FILTER(?b >= ?a && ?b <= ?hi)
        }";
    let r_interval = query(store.snapshot(), q_interval, &opts_inner(20_000, true)).unwrap();
    assert_eq!(r_interval.rows().unwrap().len(), expected_rows);
    assert_eq!(
        range_candidate_pairs(r_interval.plan()),
        Some(expected_rows as u64)
    );

    // 3) Selective OPTIONAL band join
    let q_opt = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          ?l ex:t1 ?a .
          OPTIONAL {
            ?r ex:t2 ?b .
            FILTER(?b >= ?a && ?b <= ?a + 2)
          }
        }";
    let r_opt = query(store.snapshot(), q_opt, &opts_optional(20_000, true)).unwrap();
    assert_eq!(r_opt.rows().unwrap().len(), expected_rows);
    assert_eq!(
        range_candidate_pairs(r_opt.plan()),
        Some(expected_rows as u64)
    );
}

#[test]
fn tight_memory_budget_refuses_skewed_range_build_cleanly() {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let mut data = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    // Skewed build: 4,000 rows on BOTH sides sharing the same integer key, so whichever
    // side is chosen as the build side has 4,000 rows (~112 KiB RangeIndex peak).
    for i in 0..4000 {
        data += &format!(
            "ex:l{i} ex:t1 \"42\"^^xsd:integer .\n\
             ex:r{i} ex:t2 \"42\"^^xsd:integer .\n"
        );
    }
    load(&store, data);

    let q = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          ?l ex:t1 ?a .
          ?r ex:t2 ?b .
          FILTER(?b >= ?a && ?b <= ?a)
        }";
    let tight = QueryOptions {
        max_memory_bytes: Some(32 << 10),
        no_cache: true,
        ..Default::default()
    };
    let err = query(store.snapshot(), q, &tight)
        .err()
        .expect("tight 32 KiB budget must refuse 4,000-row range index/output");
    let msg = err.to_string().to_ascii_lowercase();
    assert!(
        msg.contains("memory") || msg.contains("budget") || msg.contains("limit"),
        "expected memory/budget refusal, got: {err}"
    );

    // Cursor mode with tight budget must also refuse cleanly without uncharged allocation.
    let cursor_err = select_cursor(
        store.snapshot(),
        q,
        &tight,
        &CursorOptions {
            batch_rows: 64,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        },
    )
    .and_then(|mut c| {
        while c.next_batch()?.is_some() {}
        Ok(())
    })
    .expect_err("tight budget must refuse range join in cursor mode");
    let cmsg = cursor_err.to_string().to_ascii_lowercase();
    assert!(
        cmsg.contains("memory") || cmsg.contains("budget") || cmsg.contains("limit"),
        "expected cursor memory/budget refusal, got: {cursor_err}"
    );

    // Pre-cancelled query must abort cleanly with a cancellation error.
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let cancelled = QueryOptions {
        cancellation: Some(sparkles_core::task::Cancellation::from_flags([flag])),
        no_cache: true,
        ..Default::default()
    };
    let cancel_err = query(store.snapshot(), q, &cancelled)
        .err()
        .expect("cancelled query must fail cleanly");
    assert!(
        cancel_err
            .to_string()
            .to_ascii_lowercase()
            .contains("cancel"),
        "expected cancellation error, got: {cancel_err}"
    );
}

#[test]
fn observable_builtin_functions_bypass_range_join_and_range_left_join() {
    let store = integer_fixture();
    let opts = QueryOptions {
        no_cache: true,
        service_cache_mgmt: true,
        ..Default::default()
    };

    // Both zero-variable (`se:cacheRm() >= 0`) and variable-referencing
    // (`se:cacheRm() + ?a + ?b >= -1000`) observable built-ins must bypass RangeJoin.
    for extra in ["(se:cacheRm() >= 0)", "(se:cacheRm() + ?a + ?b >= -1000)"] {
        let q_inner_cache_rm = format!(
            "PREFIX ex: <http://example.org/>
             PREFIX se: <http://jena.apache.org/service-enhancer#>
             SELECT ?l ?r WHERE {{
               ?l ex:lv ?a .
               ?r ex:rv ?b .
               FILTER(?b >= ?a && ?b <= ?a + 2 && {extra})
             }}"
        );
        let r = query(store.snapshot(), &q_inner_cache_rm, &opts).unwrap();
        assert!(
            operators(r.plan(), "RangeJoin").is_empty(),
            "se:cacheRm() ({extra}) must bypass RangeJoin: {:#?}",
            r.plan()
        );
    }

    let q_opt_cache_rm = "PREFIX ex: <http://example.org/>
        PREFIX se: <http://jena.apache.org/service-enhancer#>
        SELECT ?l ?r WHERE {
          ?l ex:lv ?a .
          OPTIONAL {
            ?r ex:rv ?b .
            FILTER(?b >= ?a && ?b <= ?a + 2 && (se:cacheRm() >= 0))
          }
        }";
    let r_opt = query(store.snapshot(), q_opt_cache_rm, &opts).unwrap();
    assert!(
        range_candidate_pairs(r_opt.plan()).is_none(),
        "se:cacheRm() must bypass RangeLeftJoin: {:#?}",
        r_opt.plan()
    );

    // Non-deterministic RAND() must also bypass RangeJoin and RangeLeftJoin.
    let q_inner_rand = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          ?l ex:lv ?a .
          ?r ex:rv ?b .
          FILTER(?b >= ?a && ?b <= ?a + 2 && RAND() >= 0)
        }";
    let r_rand = query(store.snapshot(), q_inner_rand, &opts).unwrap();
    assert!(
        operators(r_rand.plan(), "RangeJoin").is_empty(),
        "RAND() must bypass RangeJoin: {:#?}",
        r_rand.plan()
    );

    let q_opt_rand = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          ?l ex:lv ?a .
          OPTIONAL {
            ?r ex:rv ?b .
            FILTER(?b >= ?a && ?b <= ?a + 2 && RAND() >= 0)
          }
        }";
    let r_opt_rand = query(store.snapshot(), q_opt_rand, &opts).unwrap();
    assert!(
        range_candidate_pairs(r_opt_rand.plan()).is_none(),
        "RAND() must bypass RangeLeftJoin: {:#?}",
        r_opt_rand.plan()
    );
}

#[test]
fn dense_eager_range_join_charges_accumulated_pairs_within_budget() {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let mut data = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    // Small inputs (250 rows each, ~12 KiB inputs + RangeIndex) that produce a dense
    // 62,500-row output (~500 KiB for pair vectors + ~1 MiB for output table).
    for i in 0..250 {
        data += &format!(
            "ex:l{i} ex:t1 \"7\"^^xsd:integer .\n\
             ex:r{i} ex:t2 \"7\"^^xsd:integer .\n"
        );
    }
    load(&store, data);

    // Use COUNT(*) so result Term decoding does not dominate memory over the join peak.
    let q = "PREFIX ex: <http://example.org/>
        SELECT (COUNT(*) AS ?n) WHERE {
          ?l ex:t1 ?a .
          ?r ex:t2 ?b .
          FILTER(?b >= ?a && ?b <= ?a)
        }";
    // 62,500 rows x 4 join cols (?l, ?a, ?r, ?b) = 2,000,000 bytes for output IDs alone,
    // and hash_condition's 5-slot check_output estimates 62,500 * 5 * 8 = 2,500,000 bytes.
    // Setting max_memory_bytes = 2,700,000 sits strictly ABOVE that 5-slot estimate (2.5 MB)
    // and strictly BELOW the live pair-lease + materialization peak (~3.05 MB), proving the
    // pair-lease ceiling itself enforces the limit.
    let tight = QueryOptions {
        max_memory_bytes: Some(2_700_000),
        no_cache: true,
        ..Default::default()
    };
    let err = query(store.snapshot(), q, &tight)
        .err()
        .expect("dense eager output + pair lease peak must exceed 2.7 MB budget");
    let msg = err.to_string().to_ascii_lowercase();
    assert!(
        msg.contains("memory") || msg.contains("budget") || msg.contains("limit"),
        "expected memory/budget refusal, got: {err}"
    );

    // With room for both output IDs and the pair lease (3.5 MB), the same query succeeds
    // and records a peak strictly above the 2,500,000-byte 5-slot estimate.
    let roomy = QueryOptions {
        max_memory_bytes: Some(3_500_000),
        no_cache: true,
        ..Default::default()
    };
    let ok = query(store.snapshot(), q, &roomy).unwrap();
    let rows = ok.rows().unwrap();
    assert_eq!(rows.len(), 1);
    let first = rows.into_iter().next().unwrap();
    assert!(
        format!("{:?}", first.values()[0]).contains("62500"),
        "expected COUNT(*) = 62500, got {:?}",
        first.values()
    );
    assert!(
        ok.mem_peak_bytes > 2_700_000,
        "expected peak > 2,700,000 bytes (above 5-slot estimate due to pair lease), got {}",
        ok.mem_peak_bytes
    );
}

#[test]
fn empty_probe_short_circuits_build_side_in_eager_and_cursor() {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let mut data = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..500 {
        data += &format!(
            "ex:l{i} ex:t1 \"{i}\"^^xsd:integer ; ex:hi \"{}\"^^xsd:integer .\n\
             ex:r{i} ex:t2 \"{i}\"^^xsd:integer .\n",
            i + 2
        );
    }
    load(&store, data);

    // Point-in-interval probe [?lo, ?hi] is forced to child 0 (probe) because it yields a
    // two-sided band on ?b, and returns 0 rows at runtime via `FILTER(?lo < 0)` while the
    // right side has 500 rows.
    let q_inner = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          { SELECT ?l ?lo ?hi WHERE { ?l ex:t1 ?lo ; ex:hi ?hi . FILTER(?lo < 0) } }
          ?r ex:t2 ?b .
          FILTER(?b >= ?lo && ?b <= ?hi)
        }";
    let r = query(store.snapshot(), q_inner, &opts_inner(100_000, true)).unwrap();
    assert!(r.rows().unwrap().is_empty());
    // Verify the RangeJoin skipped its build child rather than scanning/indexing 500 rows.
    let mut found_range = false;
    let mut todo = vec![r.plan()];
    while let Some(p) = todo.pop() {
        if p.operator == "RangeJoin" {
            found_range = true;
            assert_eq!(p.children.len(), 2);
            assert!(
                p.children[1]
                    .fidelity
                    .as_ref()
                    .and_then(|f| f.skipped.as_deref())
                    .is_some(),
                "build child must be skipped on empty probe: {:#?}",
                p.children[1]
            );
            assert_eq!(p.children[1].actual_rows, -1);
        }
        todo.extend(&p.children);
    }
    assert!(found_range, "expected RangeJoin in plan: {:#?}", r.plan());
    assert!(strict_cursor_rows(&store, q_inner, &opts_inner(100_000, true), 16).is_empty());

    // OPTIONAL with runtime-empty left side must also skip its build child.
    let q_opt = "PREFIX ex: <http://example.org/>
        SELECT ?l ?r WHERE {
          { SELECT ?l ?a WHERE { ?l ex:t1 ?a . FILTER(?a < 0) } }
          OPTIONAL {
            ?r ex:t2 ?b .
            FILTER(?b >= ?a && ?b <= ?a + 2)
          }
        }";
    let r_opt = query(store.snapshot(), q_opt, &opts_optional(100_000, true)).unwrap();
    assert!(r_opt.rows().unwrap().is_empty());
    let mut found_opt = false;
    let mut todo = vec![r_opt.plan()];
    while let Some(p) = todo.pop() {
        if p.operator == "OptionalJoin" {
            found_opt = true;
            assert_eq!(p.children.len(), 2);
            assert!(
                p.children[1]
                    .fidelity
                    .as_ref()
                    .and_then(|f| f.skipped.as_deref())
                    .is_some(),
                "optional build child must be skipped on empty probe: {:#?}",
                p.children[1]
            );
            assert_eq!(p.children[1].actual_rows, -1);
        }
        todo.extend(&p.children);
    }
    assert!(
        found_opt,
        "expected OptionalJoin in plan: {:#?}",
        r_opt.plan()
    );
    assert!(strict_cursor_rows(&store, q_opt, &opts_optional(100_000, true), 16).is_empty());
}

#[test]
fn empty_left_optional_still_evaluates_observable_right_subtree() {
    let store = integer_fixture();
    let q = "PREFIX ex: <http://example.org/>
        PREFIX se: <http://jena.apache.org/service-enhancer#>
        SELECT ?l ?r ?removed WHERE {
          { SELECT ?l ?a WHERE { ?l ex:lv ?a . FILTER(?a < -1000) } }
          OPTIONAL {
            ?r ex:rv ?b .
            BIND(se:cacheRm() AS ?removed)
            FILTER(?b >= ?a && ?b <= ?a + 2)
          }
        }";

    // Without service_cache_mgmt, evaluating se:cacheRm() on the right side MUST fail with
    // NotPermitted (if the empty left side had skipped child 1, this would silently return 0 rows).
    let no_mgmt = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let err = query(store.snapshot(), q, &no_mgmt)
        .err()
        .expect("observable right subtree must not be skipped on empty left OPTIONAL");
    assert!(
        err.to_string().contains("se:cacheRm"),
        "expected se:cacheRm permission error proving right subtree ran, got: {err}"
    );

    // With service_cache_mgmt enabled, the right subtree evaluates (not skipped) and yields 0 rows.
    let with_mgmt = QueryOptions {
        no_cache: true,
        service_cache_mgmt: true,
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &with_mgmt).unwrap();
    assert!(r.rows().unwrap().is_empty());
    let mut todo = vec![r.plan()];
    let mut saw_opt = false;
    while let Some(p) = todo.pop() {
        if p.operator == "OptionalJoin" {
            saw_opt = true;
            assert!(
                p.children[1]
                    .fidelity
                    .as_ref()
                    .and_then(|f| f.skipped.as_deref())
                    .is_none(),
                "observable right subtree must not be skipped: {:#?}",
                p.children[1]
            );
            assert!(p.children[1].actual_rows > 0);
        }
        todo.extend(&p.children);
    }
    assert!(saw_opt, "expected OptionalJoin in plan: {:#?}", r.plan());
}
