//! Two parts of a group that share no variable and are linked only by a FILTER
//! equality `?a = ?b` must be joined by that equality, not by their product, and the
//! answers must be the filtered product's. BSBM BI q2 counts the features a product
//! shares with each other product this way.
use oxrdf::{NamedNode, Term};
use oxrdfio::RdfFormat;
use sparkles_core::io::Source;
use sparkles_core::sparql::extensions::{
    ExtensionRegistry, ScalarContext, ScalarDescriptor, ScalarResult,
};
use sparkles_core::sparql::{
    CursorOptions, ExecutionMode, FallbackPolicy, Optimizations, PlanInfo, QueryExecution,
    QueryOptions, query, query_execution, select_cursor,
};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const PRODUCTS: usize = 60;
const FEATURES: usize = 40;

fn load(store: &Store, data: String) {
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
}

/// The features of product `p`: a few of a shared pool, so products overlap.
fn features(p: usize) -> Vec<usize> {
    (0..FEATURES)
        .filter(|f| (p * 7 + f * 3).is_multiple_of(5) || (p + f).is_multiple_of(11))
        .collect()
}

fn products() -> Store {
    let store = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let mut data = String::from(
        "@prefix bsbm: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/> .\n\
         @prefix ex: <http://example.org/> .\n",
    );
    for p in 0..PRODUCTS {
        data += &format!("ex:p{p} a bsbm:Product .\n");
        for f in features(p) {
            data += &format!("ex:p{p} bsbm:productFeature ex:f{f} .\n");
        }
    }
    load(&store, data);
    store
}

/// BSBM BI q2's text for product `p`.
fn q2(p: usize) -> String {
    format!(
        "prefix bsbm: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/>
         SELECT ?otherProduct ?sameFeatures {{
           ?otherProduct a bsbm:Product .
           FILTER(?otherProduct != <http://example.org/p{p}>)
           {{ SELECT ?otherProduct (count(?otherFeature) As ?sameFeatures) {{
               <http://example.org/p{p}> bsbm:productFeature ?feature .
               ?otherProduct bsbm:productFeature ?otherFeature .
               FILTER(?feature=?otherFeature)
             }} Group By ?otherProduct }}
         }} Order By desc(?sameFeatures) ?otherProduct Limit 10"
    )
}

/// The ten products that share most features with `p`, from the fixture's description.
fn q2_oracle(p: usize) -> Vec<(String, usize)> {
    let mine = features(p);
    let mut rows: Vec<(String, usize)> = (0..PRODUCTS)
        .filter(|&o| o != p)
        .map(|o| {
            let shared = features(o).iter().filter(|f| mine.contains(f)).count();
            (format!("http://example.org/p{o}"), shared)
        })
        .filter(|(_, n)| *n > 0)
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(10);
    rows
}

fn options(max_rows: usize, keyed: bool) -> QueryOptions {
    QueryOptions {
        max_rows: Some(max_rows),
        no_cache: true,
        optimizations: Some(Optimizations {
            keyed_join: keyed,
            ..Optimizations::ALL
        }),
        ..Default::default()
    }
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

fn bag(rows: impl IntoIterator<Item = impl std::fmt::Debug>) -> Vec<String> {
    let mut result = rows
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect::<Vec<_>>();
    result.sort();
    result
}

/// The rows of a cursor that may not materialize any operator.
fn strict_rows(store: &Store, text: &str, options: &QueryOptions) -> Vec<String> {
    let mut cursor = select_cursor(
        store.snapshot(),
        text,
        options,
        &CursorOptions {
            batch_rows: 7,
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

#[test]
fn bsbm_bi_q2_matches_an_oracle_through_a_keyed_join() {
    let store = products();
    for p in [0, 7, 33] {
        let expected = q2_oracle(p);
        assert!(!expected.is_empty());
        for keyed in [true, false] {
            let r = query(store.snapshot(), &q2(p), &options(1_000_000, keyed)).unwrap();
            let got: Vec<(String, usize)> = r
                .rows()
                .unwrap()
                .into_iter()
                .map(|row| {
                    let Some(Term::NamedNode(n)) = &row.values()[0] else {
                        panic!("{row:?}")
                    };
                    let Some(Term::Literal(c)) = &row.values()[1] else {
                        panic!("{row:?}")
                    };
                    (n.as_str().to_string(), c.value().parse().unwrap())
                })
                .collect();
            assert_eq!(got, expected, "product {p}, keyed {keyed}");
            let keyed_ops = operators(r.plan(), "KeyedJoin");
            assert_eq!(keyed_ops.len(), usize::from(keyed), "{keyed_ops:?}");
            assert_eq!(
                operators(r.plan(), "CartesianProduct").len(),
                usize::from(!keyed)
            );
        }
    }
}

#[test]
fn keyed_join_avoids_a_product_over_the_row_limit() {
    let store = products();
    // The product of a product's features and all feature triples exceeds this limit,
    // while the candidate pairs do not.
    let text = "prefix bsbm: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/>
        SELECT ?other WHERE { <http://example.org/p3> bsbm:productFeature ?f .
          ?other bsbm:productFeature ?g FILTER(?f = ?g) }";
    let limit = 2000;
    let r = query(store.snapshot(), text, &options(limit, true)).unwrap();
    assert!(!r.is_empty());
    assert!(query(store.snapshot(), text, &options(limit, false)).is_err());
}

/// Values of ?x and ?y that mix IRIs, blank nodes, numbers equal by value with
/// different ids, dates in different time zones, booleans, strings, language strings
/// whose tags differ in case, literals of an unknown datatype, and unbound values.
fn mixed() -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let data = r#"
        @prefix ex: <http://example.org/> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        ex:l1 ex:v ex:a .
        ex:l2 ex:v _:b .
        ex:l3 ex:v "1"^^xsd:integer .
        ex:l4 ex:v "01"^^xsd:integer .
        ex:l5 ex:v "1.0"^^xsd:decimal .
        ex:l6 ex:v "a" .
        ex:l7 ex:v "a"@en .
        ex:l8 ex:v "x"^^ex:unknown .
        ex:l9 ex:v "2001-01-01T10:00:00Z"^^xsd:dateTime .
        ex:l10 ex:v "1"^^xsd:boolean .
        ex:l11 ex:v "a"^^xsd:string .
        ex:l12 ex:v "chat"@en-GB .
        ex:l13 ex:v "1"^^xsd:int .
        ex:l14 ex:other ex:a .
        ex:r1 ex:w ex:a .
        ex:r2 ex:w _:b .
        ex:r3 ex:w "1"^^xsd:integer .
        ex:r4 ex:w "1"^^xsd:double .
        ex:r5 ex:w "a" .
        ex:r6 ex:w "a"@EN .
        ex:r7 ex:w "x"^^ex:unknown .
        ex:r8 ex:w "y"^^ex:unknown .
        ex:r9 ex:w ex:a .
        ex:r10 ex:w "2001-01-01T11:00:00+01:00"^^xsd:dateTime .
        ex:r11 ex:w true .
        ex:r12 ex:w "chat"@en-gb .
        ex:r13 ex:w "1e0"^^xsd:float .
    "#;
    load(&store, data.to_string());
    store
}

#[test]
fn keyed_join_keeps_value_equality_errors_and_unbound_values() {
    let store = mixed();
    for (pattern, keyed_expected) in [
        ("?l ex:v ?x . ?r ex:w ?y FILTER(?x = ?y)", true),
        ("?l ex:v ?x . ?r ex:w ?y FILTER(?y = ?x)", true),
        (
            "?l ex:v ?x . ?r ex:w ?y FILTER(?x = ?y && !sameTerm(?l, ex:l3))",
            true,
        ),
        (
            "?l ex:v ?x . ?r ex:w ?y FILTER(?x = ?y) FILTER(?r != ex:r9)",
            true,
        ),
        // ?x is unbound on the rows without ex:v
        (
            "?l ?p ?any OPTIONAL { ?l ex:v ?x } ?r ex:w ?y FILTER(?x = ?y)",
            true,
        ),
        (
            "?l ex:v ?x . ?r ex:w ?y FILTER(?x = ?y || ?r = ex:r8)",
            false,
        ),
    ] {
        let text = format!("PREFIX ex: <http://example.org/> SELECT ?l ?r WHERE {{ {pattern} }}");
        let run = |keyed| {
            let r = query(store.snapshot(), &text, &options(1_000_000, keyed)).unwrap();
            (
                bag(r.rows().unwrap()),
                operators(r.plan(), "KeyedJoin").len(),
            )
        };
        let (on, used) = run(true);
        let (off, unused) = run(false);
        assert!(!off.is_empty(), "{pattern}");
        assert_eq!(on, off, "{pattern}");
        assert_eq!(unused, 0, "{pattern}");
        assert_eq!(used, usize::from(keyed_expected), "{pattern}");
        assert_eq!(
            strict_rows(&store, &text, &options(1_000_000, true)),
            off,
            "cursor: {pattern}"
        );
    }
}

#[test]
fn keyed_join_answers_ask_in_a_cursor_and_eagerly() {
    let store = mixed();
    for (condition, expected) in [("?x = ?y", true), ("?x = ?y && ?x = ex:zzz", false)] {
        let text = format!(
            "PREFIX ex: <http://example.org/> ASK {{ ?l ex:v ?x . ?r ex:w ?y FILTER({condition}) }}"
        );
        for keyed in [true, false] {
            let r = query(store.snapshot(), &text, &options(1_000_000, keyed)).unwrap();
            assert_eq!(r.boolean, expected, "{condition}, keyed {keyed}");
        }
    }
}

#[test]
fn keyed_ask_limits_the_large_input_when_a_small_prefix_already_matches() {
    // two inputs within a cursor batch whose held input exceeds the row limit still
    // read both a few rows at a time (review round 5)
    for (left, right) in [(1, 2048), (2048, 1), (2048, 2048)] {
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::new();
        for (rows, predicate) in [(left, "left"), (right, "right")] {
            for i in 0..rows {
                data += &format!("<urn:{predicate}{i}> <urn:{predicate}> \"same\" .\n");
            }
        }
        load(&store, data);
        let text = "ASK { ?l <urn:left> ?x . ?r <urn:right> ?y FILTER(?x = ?y) }";
        let opts = options(1024, true);
        let eager = query(store.snapshot(), text, &opts).unwrap();
        assert!(eager.boolean);
        assert_eq!(operators(eager.plan(), "KeyedJoin").len(), 1);
        let auto = query_execution(
            store.snapshot(),
            text,
            &opts,
            &Default::default(),
            ExecutionMode::Auto,
        )
        .unwrap();
        // every ASK pulls through the cursor under automatic execution (item 827)
        let QueryExecution::Ask(auto) = auto else {
            panic!("automatic execution streams every ASK")
        };
        assert!(auto.result().boolean);
        let select = text.replacen("ASK", "SELECT * WHERE", 1) + " LIMIT 1";
        assert_eq!(query(store.snapshot(), &select, &opts).unwrap().len(), 1);
    }
}

#[test]
fn keyed_ask_admits_small_inputs_when_the_matching_prefix_exceeds_its_budget() {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for side in ["left", "right"] {
        for i in 0..64 {
            data += &format!("<urn:{side}{i}> <urn:{side}> \"same\" .\n");
        }
    }
    load(&store, data);
    let text = "ASK { ?l <urn:left> ?x . ?r <urn:right> ?y FILTER(?x = ?y) }";
    let opts = options(1024, true);
    let execution = query_execution(
        store.snapshot(),
        text,
        &opts,
        &Default::default(),
        ExecutionMode::Auto,
    )
    .unwrap();
    let QueryExecution::Ask(answer) = execution else {
        panic!("the matching eager prefix exceeds its row budget")
    };
    assert!(answer.result().boolean);
    assert!(answer.result().rows_produced < 1024);
    for (values, expected) in [("UNDEF 1", true), ("UNDEF", false)] {
        let text =
            format!("ASK {{ VALUES ?x {{ {values} }} VALUES ?y {{ UNDEF 1 }} FILTER(?x = ?y) }}");
        let execution = query_execution(
            store.snapshot(),
            &text,
            &opts,
            &Default::default(),
            ExecutionMode::Streaming,
        )
        .unwrap();
        let QueryExecution::Ask(answer) = execution else {
            panic!("forced native ASK")
        };
        assert_eq!(answer.result().boolean, expected);
    }
}

#[test]
fn keyed_ask_discards_history_after_eof_and_keeps_late_matches() {
    for expected in [false, true] {
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::new();
        for (side, rows) in [("left", 1000), ("right", 20_000)] {
            for i in 0..rows {
                if i == rows - 1 {
                    let key = if expected { "shared" } else { side };
                    data += &format!("<urn:{side}zz-last> <urn:{side}> <urn:zz-{key}> .\n");
                } else {
                    data += &format!("<urn:{side}{i}> <urn:{side}> <urn:{side}-key{i}> .\n");
                }
            }
        }
        load(&store, data);
        for equality in ["?x = ?y", "?y = ?x"] {
            let text = format!("ASK {{ ?l <urn:left> ?x . ?r <urn:right> ?y FILTER({equality}) }}");
            let opts = QueryOptions {
                max_memory_bytes: Some(512 << 10),
                ..options(100_000, true)
            };
            let execution = query_execution(
                store.snapshot(),
                &text,
                &opts,
                &CursorOptions {
                    batch_rows: 64,
                    ..Default::default()
                },
                ExecutionMode::Auto,
            )
            .unwrap();
            let QueryExecution::Ask(answer) = execution else {
                panic!("native keyed ASK")
            };
            assert_eq!(answer.result().boolean, expected, "{equality}");
            assert!(answer.result().mem_peak_bytes <= 512 << 10);
        }
    }
}

/// An application callback in the FILTER sees every pair the product tests, so its
/// calls and their order decide the answer as before.
#[test]
fn application_callbacks_in_the_filter_keep_the_product() {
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
    let text = "SELECT ?y WHERE { VALUES ?x { <urn:b> } VALUES ?y { <urn:a> <urn:b> } \
                FILTER(<urn:test:tick>() && ?x = ?y) }";
    let r = query(store.snapshot(), text, &options).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        bag(r.rows().unwrap()),
        bag(vec![vec![Some(Term::NamedNode(
            NamedNode::new("urn:b").unwrap()
        ))]])
    );
    assert!(operators(r.plan(), "KeyedJoin").is_empty());
}

/// SP2Bench q12a's shape: two large parts linked by an equality of names. A cursor
/// reads both alternately and stops at the first matching pair. The answers agree
/// with the product's, whether a pair exists or not.
#[test]
fn ask_over_a_large_keyed_join_reads_both_sides_alternately() {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..3000 {
        data += &format!("ex:a{i} ex:creator ex:p{i} . ex:p{i} ex:name \"Person {i}\" .\n");
        // the inproceedings' authors are other people, except one shared name
        let j = i + 5000;
        data += &format!("ex:b{i} ex:author ex:q{j} . ex:q{j} ex:label \"Person {j}\" .\n");
    }
    data += "ex:q9 ex:label \"Person 2999\" . ex:bq ex:author ex:q9 .\n";
    load(&store, data);
    for (extra, expected) in [("", true), ("&& ?n1 != \"Person 2999\"", false)] {
        let text = format!(
            "PREFIX ex: <http://example.org/> ASK {{ ?a ex:creator ?p1 . ?p1 ex:name ?n1 . \
             ?b ex:author ?p2 . ?p2 ex:label ?n2 FILTER(?n1 = ?n2 {extra}) }}"
        );
        for keyed in [true, false] {
            let r = query(store.snapshot(), &text, &options(100_000_000, keyed)).unwrap();
            assert_eq!(r.boolean, expected, "{extra}, keyed {keyed}");
        }
        let r = query(store.snapshot(), &text, &options(100_000_000, true)).unwrap();
        let keyed_ops = operators(r.plan(), "KeyedJoin");
        assert_eq!(keyed_ops.len(), 1, "{extra}");
        for batch_rows in [1, 7, 4096] {
            let execution = query_execution(
                store.snapshot(),
                &text,
                &options(100_000_000, true),
                &CursorOptions {
                    batch_rows,
                    ..Default::default()
                },
                ExecutionMode::Auto,
            )
            .unwrap();
            let QueryExecution::Ask(answer) = execution else {
                panic!("the large keyed ASK must exercise its native cursor");
            };
            assert_eq!(
                answer.result().boolean,
                expected,
                "{extra}, batch {batch_rows}"
            );
        }
    }
}

#[test]
fn native_keyed_ask_preserves_empty_inputs_value_errors_and_budgets() {
    use sparkles_core::{BudgetKind, Error};
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..3000 {
        data += &format!(
            "<urn:l{i}> <urn:left> \"left {i}\" . <urn:r{i}> <urn:right> \"right {i}\" .\n"
        );
    }
    // The only equal values have distinct RDF terms, and the invalid literal's
    // comparison raises a FILTER error rather than yielding a matching pair.
    data += "<urn:ln> <urn:left> 1 . <urn:rn> <urn:right> 1.0 .\n";
    data += "<urn:le> <urn:left> \"invalid\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n";
    load(&store, data);
    let run = |condition: &str, opts: &QueryOptions, mode| {
        let extra = if condition == "true" {
            String::new()
        } else {
            format!(" && {condition}")
        };
        let text = format!("ASK {{ ?l <urn:left> ?x . ?r <urn:right> ?y FILTER(?x = ?y{extra}) }}");
        query_execution(store.snapshot(), &text, opts, &Default::default(), mode)
    };
    for (condition, expected) in [
        ("true", true),
        ("!isNumeric(?x)", false),
        ("STRLEN(STR(?x)) > 1000", false),
        ("STRLEN(STR(?y)) > 1000", false),
        ("?l = ?r", false),
    ] {
        let execution = run(condition, &options(100_000, true), ExecutionMode::Streaming).unwrap();
        let QueryExecution::Ask(answer) = execution else {
            panic!("must use native ASK: {condition}");
        };
        assert_eq!(answer.result().boolean, expected, "{condition}");
    }
    for (opts, kind) in [
        (
            QueryOptions {
                max_rows: Some(100),
                ..options(100_000, true)
            },
            BudgetKind::Rows,
        ),
        (
            QueryOptions {
                max_rows_produced: Some(1),
                ..options(100_000, true)
            },
            BudgetKind::RowsProduced,
        ),
        (
            QueryOptions {
                max_memory_bytes: Some(1),
                ..options(100_000, true)
            },
            BudgetKind::Memory,
        ),
    ] {
        assert!(
            matches!(run("true", &opts, ExecutionMode::Auto), Err(Error::BudgetExceeded(b)) if b.kind == kind),
            "{kind:?}"
        );
    }
    let retained_limit = QueryOptions {
        max_memory_bytes: Some(64 << 10),
        ..options(100_000, true)
    };
    assert!(matches!(
        run("?l = ?r", &retained_limit, ExecutionMode::Streaming),
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
    ));
    let cancelled = QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..options(100_000, true)
    };
    assert!(matches!(
        run("true", &cancelled, ExecutionMode::Auto),
        Err(Error::Cancelled)
    ));
    let expired = QueryOptions {
        deadline: Some(Instant::now()),
        ..options(100_000, true)
    };
    assert!(matches!(
        run("true", &expired, ExecutionMode::Auto),
        Err(Error::Timeout)
    ));
}

#[test]
fn graph_discounted_scan_estimates_do_not_make_a_keyed_ask_eager() {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for (side, rows) in [("left", 160), ("right", 800)] {
        for i in 0..rows {
            data += &format!("<urn:{side}{i}> <urn:{side}> <urn:shared> .\n");
        }
    }
    data += "<urn:noisegraph> {\n";
    for i in 0..8640 {
        data += &format!("<urn:noise{i}> <urn:noise> <urn:noise{i}> .\n");
    }
    data += "}\n";
    store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let text = "ASK { ?l <urn:left> ?x . ?r <urn:right> ?y FILTER(?x = ?y) }";
    let execution = query_execution(
        store.snapshot(),
        text,
        &options(1024, true),
        &Default::default(),
        ExecutionMode::Auto,
    )
    .unwrap();
    let QueryExecution::Ask(answer) = execution else {
        panic!("discounted counts cannot prove that the eager prefix fits")
    };
    assert!(answer.result().boolean);
}

#[test]
fn forced_ask_probes_preserve_a_bounded_hash_cursor_for_repeated_keys() {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..1000 {
        data.push_str(&format!(
            "<urn:key> <urn:p> {i} . <urn:r{i}> <urn:q> {i} .\n"
        ));
    }
    load(&store, data);
    let values = (0..2000)
        .map(|i| {
            if i % 7 == 0 {
                "<urn:missing>"
            } else {
                "<urn:key>"
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let text =
        format!("ASK {{ VALUES ?x {{ {values} }} ?x <urn:p> ?a . ?r <urn:q> ?b FILTER(?a = ?b) }}");
    for batch_rows in [4096, 64, 7, 1] {
        for produced in [None, Some(5000)] {
            let execution = query_execution(
                store.snapshot(),
                &text,
                &QueryOptions {
                    no_cache: true,
                    max_rows: Some(10_000),
                    max_rows_produced: produced,
                    ..Default::default()
                },
                &CursorOptions {
                    batch_rows,
                    ..Default::default()
                },
                ExecutionMode::Auto,
            )
            .unwrap();
            let QueryExecution::Ask(answer) = execution else {
                panic!("the regression must execute the native ASK cursor");
            };
            assert!(answer.result().boolean);
            if batch_rows > 1 || produced.is_some() {
                assert!(
                    !operators(answer.result().plan(), "HashJoin").is_empty(),
                    "the bounded streaming hash input must remain available"
                );
            }
        }
    }
}

/// A keyed ASK answers from the first rows of its inputs although keying a large literal
/// at the end of an input needs more scratch than the memory budget allows (review
/// round 6).
#[test]
fn keyed_ask_answers_when_keying_the_held_input_would_exceed_its_budget() {
    let store = Store::in_memory(StoreOptions::default());
    let large = "z".repeat(1 << 20);
    let mut data = String::new();
    for side in ["left", "right"] {
        data += &format!("<urn:{side}-first> <urn:{side}> \"a\" .\n");
        for i in 1..2047 {
            data += &format!("<urn:{side}{i}> <urn:{side}> \"x-{side}-{i:05}\" .\n");
        }
        data += &format!("<urn:{side}~last> <urn:{side}> \"{large}{side}\" .\n");
    }
    load(&store, data);
    store.compact().unwrap();
    let text = "ASK { ?l <urn:left> ?x . ?r <urn:right> ?y FILTER(?x = ?y) }";
    let opts = QueryOptions {
        max_memory_bytes: Some(512 << 10),
        ..options(4096, true)
    };
    let eager = query(store.snapshot(), text, &opts).unwrap();
    assert!(eager.boolean);
    let auto = query_execution(
        store.snapshot(),
        text,
        &opts,
        &Default::default(),
        ExecutionMode::Auto,
    )
    .unwrap();
    let QueryExecution::Ask(auto) = auto else {
        panic!("automatic execution streams every ASK")
    };
    assert!(auto.result().boolean);
    let select = text.replacen("ASK", "SELECT * WHERE", 1) + " LIMIT 1";
    assert_eq!(query(store.snapshot(), &select, &opts).unwrap().len(), 1);
}

/// Once one input of a keyed ASK has ended, the other input's rows are keyed as the
/// probe reaches them, so a long literal after the first matching row is never keyed
/// (review round 8).
#[test]
fn a_probe_only_batch_keys_no_row_past_the_first_match() {
    let store = Store::in_memory(StoreOptions::default());
    let large = "z".repeat(1 << 20);
    let data = format!(
        "<urn:left-first> <urn:left> \"a\" .\n<urn:left~last> <urn:left> \"{large}\" .\n\
         <urn:right-only> <urn:right> \"a\" .\n"
    );
    load(&store, data);
    store.compact().unwrap();
    let text = "ASK { ?l <urn:left> ?x . ?r <urn:right> ?y FILTER(?x = ?y) }";
    let opts = QueryOptions {
        max_memory_bytes: Some(512 << 10),
        ..options(4096, true)
    };
    assert!(query(store.snapshot(), text, &opts).unwrap().boolean);
}

/// Runs `text` with the DISTINCT rewrite on and off and with the plain product, eagerly
/// and through cursors of several batch sizes. All answers must be the product's bag.
/// Returns that bag and the number of semi-joins in the rewritten plan.
fn semi_join_answers(store: &Store, text: &str) -> (Vec<String>, usize) {
    let with = |keyed, semi| {
        let mut o = options(10_000_000, keyed);
        o.optimizations.as_mut().unwrap().distinct_semi_join = semi;
        o
    };
    let run = |o: &QueryOptions| {
        let r = query(store.snapshot(), text, o).unwrap();
        let semi = operators(r.plan(), "KeyedSemiJoin").len();
        (bag(r.rows().unwrap()), semi)
    };
    let (expected, none) = run(&with(false, false));
    assert_eq!(none, 0, "{text}");
    assert_eq!(run(&with(true, false)), (expected.clone(), 0), "{text}");
    let (actual, semi) = run(&with(true, true));
    assert_eq!(actual, expected, "{text}");
    for batch_rows in [1, 7, 4096] {
        let mut cursor = select_cursor(
            store.snapshot(),
            text,
            &with(true, true),
            &CursorOptions {
                batch_rows,
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .unwrap();
        let mut rows = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            rows.extend((0..batch.len()).map(|i| batch.row(i).unwrap().values().to_vec()));
        }
        assert_eq!(bag(rows), expected, "batches of {batch_rows}: {text}");
    }
    (expected, semi)
}

/// Below a DISTINCT that reads one input, the other input only has to hold a witness.
/// The semi-join must accept exactly the pairs that `=` accepts.
#[test]
fn distinct_over_one_input_keeps_value_equality_as_a_semi_join() {
    let store = mixed();
    let e = "PREFIX ex: <http://example.org/>";
    let both = "?l ex:v ?x . ?r ex:w ?y";
    for (select, pattern, semi) in [
        ("?l", format!("{both} FILTER(?x = ?y)"), 1),
        ("?l ?x", format!("{both} FILTER(?y = ?x)"), 1),
        // the DISTINCT reads the other input
        ("?r", format!("{both} FILTER(?x = ?y)"), 1),
        ("?y", format!("{both} FILTER(?x = ?y)"), 1),
        // the first equal witness may be the one that the rest of the condition rejects
        (
            "?l",
            format!("{both} FILTER(?x = ?y && ?r != ex:r1 && ?r != ex:r3)"),
            1,
        ),
        (
            "?l",
            "VALUES (?l ?x) { (ex:a 1) } VALUES (?r ?y) { (ex:a 1) (ex:b 1.0) } FILTER(?x = ?y && ?l != ?r)".into(),
            1,
        ),
        // A separate filter can still read the witness row above the keyed join.
        (
            "?l",
            format!("{both} FILTER(?x = ?y) FILTER(?r = ex:r9)"),
            0,
        ),
        (
            "?l",
            format!("{both} FILTER(?x = ?y && !sameTerm(?x, ?y))"),
            1,
        ),
        // unbound on some rows of either side
        (
            "?l ?x",
            "?l ?p ?any OPTIONAL { ?l ex:v ?x } ?r ex:w ?y FILTER(?x = ?y)".into(),
            1,
        ),
        (
            "?l ?x",
            "?l ex:v ?x . { ?r ?p ?any OPTIONAL { ?r ex:w ?y } } FILTER(?x = ?y)".into(),
            1,
        ),
        // both inputs are read, or the condition gives another value on each call
        ("?l ?r", format!("{both} FILTER(?x = ?y)"), 0),
        ("?l", format!("{both} FILTER(?x = ?y && RAND() < 2)"), 0),
    ] {
        let text = format!("{e} SELECT DISTINCT {select} WHERE {{ {pattern} }}");
        let (rows, used) = semi_join_answers(&store, &text);
        assert!(!rows.is_empty(), "{text}");
        assert_eq!(used, semi, "{text}");
    }
    // Without DISTINCT every witness counts.
    let (rows, used) = semi_join_answers(
        &store,
        &format!("{e} SELECT ?l WHERE {{ {both} FILTER(?x = ?y) }}"),
    );
    assert_eq!(used, 0);
    let mut distinct = rows.clone();
    distinct.dedup();
    assert!(distinct.len() < rows.len());
}

/// The pairs of terms that `=` accepts, stated term by term.
#[test]
fn distinct_semi_join_accepts_each_equal_term_and_no_other() {
    let store = Store::in_memory(StoreOptions::default());
    let t = |o: &str| format!("<<( <urn:s> <urn:p> {o} )>>");
    for (left, right, expected) in [
        ("-0.0e0", "0.0e0", 1),
        ("-0.0", "0", 1),
        ("1", "\"1.0\"^^xsd:decimal", 1),
        ("1 \"01\"^^xsd:integer 1.0 1e0", "1", 4),
        ("1", "\"1\"^^xsd:string true \"1\"^^<urn:unknown>", 0),
        ("\"a\"", "\"a\"@en", 0),
        ("\"a\"@en \"a\"", "\"a\"@EN", 1),
        ("\"a\"@en", "\"a\"@en-GB \"b\"@en", 0),
        ("\"a\"^^<urn:t> \"b\"^^<urn:t>", "\"a\"^^<urn:t>", 1),
        ("\"a\"^^<urn:t>", "\"a\"^^<urn:u> \"a\"", 0),
        ("\"NaN\"^^xsd:double 1", "\"NaN\"^^xsd:double 1", 1),
        ("<urn:a> <urn:b>", "<urn:a> <urn:a> \"urn:b\"", 1),
        ("UNDEF \"a\"", "\"a\" \"a\"", 1),
        ("\"a\" 1", "UNDEF UNDEF", 0),
        ("UNDEF", "UNDEF", 0),
        ("\"a\" \"a\" \"b\"", "\"a\" UNDEF \"a\"", 1),
        (
            "\"2001-01-01T10:00:00Z\"^^xsd:dateTime",
            "\"2001-01-01T11:00:00+01:00\"^^xsd:dateTime \"x\"",
            1,
        ),
        // triple terms compare their literals by value
        (&t("1"), &t("\"1.0\"^^xsd:decimal"), 1),
        (&t("\"a\"@en"), &t("\"a\"@EN"), 1),
        (
            &t("<urn:o>"),
            &format!("{} {}", t("<urn:o>"), t("<urn:o>")),
            1,
        ),
        (&t("\"a\""), &t("\"a\"@en"), 0),
        (&t("1"), "1 <urn:s>", 0),
    ] {
        for equality in ["?x = ?y", "?y = ?x"] {
            let text = format!(
                "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> SELECT DISTINCT ?x WHERE {{ \
                 VALUES ?x {{ {left} }} VALUES ?y {{ {right} }} FILTER({equality}) }}"
            );
            let (rows, semi) = semi_join_answers(&store, &text);
            assert_eq!(rows.len(), expected, "{text}");
            assert_eq!(semi, 1, "{text}");
        }
    }
}

/// Many rows on both sides share few values. The semi-join gives one row for each left
/// row, where the keyed join gives every pair.
#[test]
fn distinct_semi_join_does_not_multiply_repeated_witnesses() {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..600 {
        let (name, tagged) = (i % 3, i % 2);
        data += &format!(
            "<urn:l{i}> <urn:v> \"n{name}\" ; <urn:n> {name} ; <urn:t> \"t{tagged}\"@en .\n\
             <urn:r{i}> <urn:w> \"n{name}\" ; <urn:m> {name}.0 ; <urn:u> \"t{tagged}\"@EN .\n"
        );
    }
    load(&store, data);
    for (left, right, per_witness) in [("v", "w", 200), ("n", "m", 200), ("t", "u", 300)] {
        let text = format!(
            "SELECT DISTINCT ?l WHERE {{ ?l <urn:{left}> ?x . ?r <urn:{right}> ?y FILTER(?x = ?y) }}"
        );
        let (rows, semi) = semi_join_answers(&store, &text);
        assert_eq!((rows.len(), semi), (600, 1), "{text}");
        let produced = |semi| {
            let mut o = options(1_000_000, true);
            o.optimizations.as_mut().unwrap().distinct_semi_join = semi;
            query(store.snapshot(), &text, &o).unwrap().rows_produced
        };
        assert!(produced(false) > 600 * per_witness, "{text}");
        assert!(produced(true) < 10_000, "{text}: {}", produced(true));
    }
}

/// A semi-join in a result cache never answers the join that keeps every pair.
#[test]
fn a_cached_semi_join_does_not_answer_the_full_join() {
    let store = products();
    let pattern = "?a a ?t . ?a ?p ?x . ?b ?q ?y FILTER(?x = ?y)";
    let run = |text: &str, no_cache| {
        let o = QueryOptions {
            no_cache,
            ..Default::default()
        };
        bag(query(store.snapshot(), text, &o).unwrap().rows().unwrap())
    };
    let distinct = format!("SELECT DISTINCT ?a WHERE {{ {pattern} }}");
    let all = format!("SELECT ?a WHERE {{ {pattern} }}");
    let expected = [run(&distinct, true), run(&all, true)];
    for _ in 0..2 {
        assert_eq!(run(&distinct, false), expected[0]);
        assert_eq!(run(&all, false), expected[1]);
    }
}

#[test]
fn q5a_matches_names_across_creators_without_losing_person_identity() {
    const Q5A: &str = include_str!("../fixtures/sp2b-q5a.rq");
    let store = Store::in_memory(StoreOptions::default());
    load(
        &store,
        r#"
        @prefix foaf: <http://xmlns.com/foaf/0.1/> .
        @prefix bench: <http://localhost/vocabulary/bench/> .
        @prefix dc: <http://purl.org/dc/elements/1.1/> .
        <urn:a> a bench:Article ; dc:creator _:p, _:q, <urn:other> .
        <urn:b> a bench:Article ; dc:creator _:p .
        <urn:c> a bench:Inproceedings ; dc:creator <urn:w>, <urn:z> .
        <urn:d> a bench:Inproceedings ; dc:creator <urn:w> .
        _:p foaf:name "Lee" .
        _:q foaf:name "Lee" .
        <urn:other> foaf:name "Smith" .
        <urn:w> foaf:name "Lee" .
        <urn:z> foaf:name "Lee" .
    "#
        .into(),
    );
    let (distinct, semi) = semi_join_answers(&store, Q5A);
    assert_eq!((distinct.len(), semi), (2, 1));
    let (all, semi) = semi_join_answers(&store, &Q5A.replace("SELECT DISTINCT", "SELECT"));
    assert_eq!((all.len(), semi), (9, 0));
    for person in distinct {
        assert!(person.contains("Lee"));
        assert!([3, 6].contains(&all.iter().filter(|row| **row == person).count()));
    }
}
