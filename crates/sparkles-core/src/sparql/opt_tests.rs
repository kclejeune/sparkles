//! Executor optimizations: each test checks that the optimized operator is chosen (by its
//! EXPLAIN name) and that it returns exactly the answer of the generic operators.

use super::*;
use crate::io::{RdfFormat, Source};
use crate::store::{Store, StoreOptions};

// The test-only reference evaluator (roadmap item 512), which follows the algebra
// literally and shares nothing with the engine but the parser.
#[path = "../../tests/support/reference/mod.rs"]
mod reference;

pub(super) const PREFIXES: &str = "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> ";

pub(super) fn load(s: &Store, text: &str, format: RdfFormat) {
    s.load_base(&[Source::from_bytes(text.as_bytes().to_vec(), format, None)])
        .unwrap();
}

pub(super) fn update(s: &Store, text: &str) {
    super::update::update(s, &format!("{PREFIXES}{text}"), &QueryOptions::default()).unwrap();
}

pub(super) fn run(s: &Store, text: &str, opt: Optimizations) -> QueryResult {
    let opts = QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    };
    let text = format!("{PREFIXES}{text}");
    query(s.snapshot(), &text, &opts).unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// Sorted rows of dictionary ids, read without decoding application copies.
fn id_solutions(r: &QueryResult) -> Vec<Vec<crate::id::Id>> {
    let table = r.test_table();
    let mut rows: Vec<Vec<_>> = (0..table.len())
        .map(|row| (0..table.width()).map(|col| table.get(row, col)).collect())
        .collect();
    rows.sort();
    rows
}

/// Solutions as exact RDF terms, sorted (a multiset).
pub(super) fn solutions(r: &QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    v.sort();
    v
}

pub(super) fn has_op(p: &PlanInfo, op: &str) -> bool {
    p.operator == op || p.children.iter().any(|c| has_op(c, op))
}

pub(super) fn has_desc(p: &PlanInfo, needle: &str) -> bool {
    p.description.contains(needle) || p.children.iter().any(|c| has_desc(c, needle))
}

/// Compare `r`, an engine answer to `text`, with the reference evaluator's answer over
/// the store's quads, through the comparison that allows every answer the specification
/// allows. The reference reads no text, spatial or extension indexes, so a query that
/// uses them is one it does not evaluate, and neither is a query whose nested loops pass
/// the work limit. A query that reads a number of more than 16 digits is not compared,
/// since the test-only reference evaluator uses fixed-width `i128` and `Decimal`. Where the query meets a
/// question that the engine reads otherwise than the specification's text, such as an
/// error in MIN or MAX under the default of item 1064's setting, it is compared exactly
/// under the engine's reading.
pub(super) fn same_as_reference(s: &Store, text: &str, r: &QueryResult) {
    same_as_reference_on(&s.snapshot(), &format!("{PREFIXES}{text}"), r);
}

/// The reference evaluator over the quads of `snapshot`, kept for the last snapshot a
/// thread compared, since a test compares many queries over one snapshot and decoding
/// and indexing its quads cost more than most evaluations. The cache holds a weak
/// reference, which keeps the snapshot's allocation from being reused without keeping the
/// snapshot alive, so a test that drops a snapshot still releases it.
fn reference_of(snapshot: &Arc<crate::store::Snapshot>) -> std::rc::Rc<reference::Reference> {
    thread_local! {
        static LAST: std::cell::RefCell<
            Option<(std::sync::Weak<crate::store::Snapshot>, std::rc::Rc<reference::Reference>)>,
        > = const { std::cell::RefCell::new(None) };
    }
    if let Some(r) = LAST.with(|l| {
        l.borrow()
            .as_ref()
            .filter(|(s, _)| std::ptr::eq(s.as_ptr(), Arc::as_ptr(snapshot)))
            .map(|(_, r)| r.clone())
    }) {
        return r;
    }
    let mut quads = Vec::new();
    snapshot
        .for_each_quad(|q| {
            quads.push(snapshot.quad_to_terms(q).expect("a stored quad decodes"));
            Ok(())
        })
        .unwrap();
    let r = std::rc::Rc::new(
        reference::Reference::new(quads)
            .with_union_default(snapshot.union_default_graph)
            .with_work_limit(20_000_000),
    );
    LAST.with(|l| *l.borrow_mut() = Some((Arc::downgrade(snapshot), r.clone())));
    r
}

/// [`same_as_reference`] over a snapshot, for `text` with its prefixes.
pub(super) fn same_as_reference_on(
    snapshot: &Arc<crate::store::Snapshot>,
    text: &str,
    r: &QueryResult,
) {
    let oracle = reference_of(snapshot);
    let skip = |why: String| {
        if std::env::var_os("SPARKLES_REFERENCE_SKIPS").is_some() {
            eprintln!("reference skips ({why}): {text}");
        }
    };
    let expected = match reference::check::under_engine_readings(&oracle, text) {
        Err(reference::Error::Parse(e)) => {
            panic!("the reference does not parse a query the engine ran ({e}): {text}")
        }
        Err(e) => return skip(e.to_string()),
        Ok((expected, _)) => expected,
    };
    match expected {
        reference::check::Expected::Ask(b, notes) => {
            assert_eq!(r.kind, QueryKind::Ask, "an ASK answer: {text}");
            if notes.chose {
                return skip("an open value decides the answer".into());
            }
            assert_eq!(r.boolean, b, "ASK against the reference: {text}");
        }
        reference::check::Expected::Select(selected) => {
            match reference::check::check_select(
                &selected,
                r.variables(),
                &r.test_application_rows(),
            ) {
                Ok(reference::check::Outcome::Compared) => {}
                Ok(
                    reference::check::Outcome::Skipped(why)
                    | reference::check::Outcome::OrderUnchecked(why)
                    | reference::check::Outcome::Partial(why),
                ) => skip(why),
                Err(m) => panic!("against the reference: {m}: {text}"),
            }
        }
        reference::check::Expected::Other => skip("not a SELECT or ASK".into()),
    }
}

/// Run `text` with every optimization and with none; the answers must be equal and the
/// optimized plan must contain `op` (an operator name, or `desc:` + description text).
/// Both answers must also be the reference evaluator's where it evaluates the query.
pub(super) fn same_answer(s: &Store, text: &str, op: &str) -> Vec<String> {
    let fast = run(s, text, Optimizations::ALL);
    let slow = run(s, text, Optimizations::NONE);
    let (a, b) = (solutions(&fast), solutions(&slow));
    assert_eq!(a, b, "{text}");
    same_as_reference(s, text, &fast);
    let taken = match op.strip_prefix("desc:") {
        Some(d) => has_desc(fast.plan(), d),
        None => has_op(fast.plan(), op),
    };
    assert!(
        taken,
        "{text}: optimized plan lacks {op}: {:#?}",
        fast.plan()
    );
    let generic = match op.strip_prefix("desc:") {
        Some(d) => has_desc(slow.plan(), d),
        None => has_op(slow.plan(), op),
    };
    assert!(!generic, "{text}: generic plan uses {op}");
    a
}

/// Rows of `text` with every optimization and with none, without checking the plan, and
/// the reference evaluator's where it evaluates the query.
pub(super) fn same_rows(s: &Store, text: &str) -> Vec<String> {
    let fast = run(s, text, Optimizations::ALL);
    let a = solutions(&fast);
    assert_eq!(a, solutions(&run(s, text, Optimizations::NONE)), "{text}");
    same_as_reference(s, text, &fast);
    a
}

// ------------------------------------------------------------ range pushdown ------

/// Values of every kind, including every inline numeric encoding and its boundaries,
/// non-canonical numerals (vocabulary literals) and non-numeric terms.
fn mixed_values() -> Vec<String> {
    let mut v: Vec<String> = [
        "0",
        "-0",
        "1",
        "-1",
        "7",
        "150000",
        "149999",
        "150001",
        "-150000",
        "576460752303423487",
        "-576460752303423488",
        "576460752303423488",
        "-576460752303423489",
        "99999999999999999999999",
        "\"0012\"^^xsd:integer",
        "\"+5\"^^xsd:integer",
        "1.5",
        "-1.5",
        "150000.5",
        "149999.99",
        "150000.01",
        "0.000001",
        "-0.000001",
        "123456789012.123",
        "\"150000.50\"^^xsd:decimal",
        "\"150000.0\"^^xsd:decimal",
        "\"1.50\"^^xsd:decimal",
        "\"-2.10\"^^xsd:decimal",
        "1.5e0",
        "-2.5e3",
        "1.5e5",
        "\"NaN\"^^xsd:double",
        "\"INF\"^^xsd:double",
        "\"-INF\"^^xsd:double",
        "\"0.1\"^^xsd:double",
        "\"2.5\"^^xsd:float",
        "\"150000\"^^xsd:int",
        "\"-3\"^^xsd:short",
        "\"12\"^^xsd:nonNegativeInteger",
        "\"abc\"",
        "\"150001\"",
        "\"5\"@en",
        "true",
        "false",
        "\"2024-01-01\"^^xsd:date",
        "\"2024-01-01T00:00:00Z\"^^xsd:dateTime",
        "\"x\"^^xsd:integer",
        "ex:iri",
        "[]",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // decimals of every inline scale
    for scale in 0..16 {
        v.push(format!("{}.{}1", 150000 - scale, "0".repeat(scale)));
        v.push(format!("-{}.{}3", scale, "0".repeat(scale)));
    }
    v
}

fn build_range_store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for (i, v) in mixed_values().iter().enumerate() {
        ttl.push_str(&format!("ex:s{i} ex:v {v} .\n"));
    }
    // enough plain integers and decimals for several blocks
    for i in 0..10_000 {
        ttl.push_str(&format!(
            "ex:n{i} ex:v {} .\n",
            (i * 37) % 300_001 - 150_000
        ));
        if i % 3 == 0 {
            ttl.push_str(&format!("ex:n{i} ex:v {}.{} .\n", i * 5, i % 97 + 1));
        }
    }
    load(&s, &ttl, RdfFormat::Turtle);
    s
}

fn range_store() -> &'static Store {
    static STORE: std::sync::OnceLock<Store> = std::sync::OnceLock::new();
    STORE.get_or_init(build_range_store)
}

const THRESHOLDS: &[&str] = &[
    "150000",
    "-150000",
    "0",
    "-1",
    "150000.5",
    "150000.005",
    "1.5e5",
    "\"2.5\"^^xsd:float",
    "\"NaN\"^^xsd:double",
    "\"INF\"^^xsd:double",
    "576460752303423487",
    "-576460752303423488",
    "99999999999999999999999",
    "\"150000.50\"^^xsd:decimal",
];

/// Same answer with and without optimizations; whether the range scan was chosen (the
/// planner keeps the plain scan when the range covers most rows).
fn range_check(s: &Store, text: &str) -> bool {
    let fast = run(s, text, Optimizations::ALL);
    assert_eq!(
        solutions(&fast),
        solutions(&run(s, text, Optimizations::NONE)),
        "{text}"
    );
    has_op(fast.plan(), "IndexRangeScan")
}

#[test]
fn calendar_ranges_keep_uncertain_days_and_dictionary_values() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..500 {
        let day = if i % 2 == 0 {
            "1999-12-31"
        } else {
            "2025-01-01"
        };
        ttl.push_str(&format!(
            r#"ex:s{i} ex:v "{day}"^^xsd:date, "{day}T00:00:00Z"^^xsd:dateTime . "#
        ));
    }
    ttl.push_str(
        r#"ex:s ex:v "2000-02-28T23:30:00-14:00"^^xsd:dateTime,
        "2000-02-29T00:00:00Z"^^xsd:dateTime, "2000-02-29T00:00:00"^^xsd:dateTime,
        "2000-03-01T00:00:00+14:00"^^xsd:dateTime, "2000-02-29T00:00:00.0001Z"^^xsd:dateTime,
        "2000-02-29Z"^^xsd:date, "2000-03-01+14:00"^^xsd:date, "2000-02-28-14:00"^^xsd:date,
        "2000-02-29"^^xsd:date, 17, "invalid"^^xsd:date ."#,
    );
    load(&s, &ttl, RdfFormat::Turtle);
    update(
        &s,
        r#"INSERT DATA { ex:new ex:v "2000-02-29T00:00:00+01:03"^^xsd:dateTime }"#,
    );
    for bound in [
        r#""2000-02-29Z"^^xsd:date"#,
        r#""2000-02-29T00:00:00Z"^^xsd:dateTime"#,
    ] {
        for op in ["<", "<=", ">", ">=", "="] {
            let q = format!("SELECT ?s ?v {{ ?s ex:v ?v FILTER(?v {op} {bound}) }}");
            assert!(range_check(&s, &q), "{q}");
            assert!(has_desc(run(&s, &q, Optimizations::ALL).plan(), "POS"));
        }
    }
    assert!(range_check(
        &s,
        r#"SELECT ?s { ?s ex:v ?v FILTER("2000-02-28"^^xsd:date <= ?v && ?v < "2000-03-01"^^xsd:date) }"#
    ));
}

#[test]
fn range_filters_read_only_matching_id_ranges() {
    let s = range_store();
    let mut pushed = 0;
    let mut total = 0;
    for c in THRESHOLDS {
        for op in [">", ">=", "<", "<=", "="] {
            let text = format!("SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER(?v {op} {c}) }}");
            pushed += range_check(s, &text) as usize;
            // constant on the left
            let text = format!("SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER({c} {op} ?v) }}");
            pushed += range_check(s, &text) as usize;
            total += 2;
        }
    }
    assert!(
        pushed * 2 > total,
        "range scan chosen {pushed} of {total} times"
    );
    // selective ranges are always pushed down
    for text in [
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 150000) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v <= -149999.5) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v = 7) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(-150000 >= ?v) }",
    ] {
        same_answer(s, text, "IndexRangeScan");
    }
    // two-sided ranges, with a conjunct that is not pushed
    let rows = same_answer(
        s,
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > -2 && ?v <= 1.5 && ?v != 0) }",
        "IndexRangeScan",
    );
    assert!(!rows.is_empty());
    same_answer(
        s,
        "SELECT ?v WHERE { ?s ex:v ?v FILTER(?v >= 149999.99 && ?v < 150001) } ORDER BY DESC(?v) LIMIT 7",
        "IndexRangeScan",
    );
}

#[test]
fn range_filters_see_updates() {
    let s = build_range_store();
    update(
        &s,
        "INSERT DATA { ex:new1 ex:v 150002 . ex:new2 ex:v \"150003.0\"^^xsd:decimal . ex:new3 ex:v 2.25 . ex:new4 ex:v \"zzz\" }",
    );
    update(&s, "DELETE DATA { ex:s5 ex:v 150000 . ex:n3 ex:v 14889 }");
    for c in THRESHOLDS {
        for op in [">", "<", "="] {
            range_check(
                &s,
                &format!("SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER(?v {op} {c}) }}"),
            );
        }
    }
    let rows = same_answer(
        &s,
        "SELECT ?s WHERE { ?s ex:v ?v FILTER(?v > 150001) }",
        "IndexRangeScan",
    );
    assert!(rows.iter().any(|r| r.contains("new1")));
    assert!(rows.iter().any(|r| r.contains("new2")));
    let rows = same_answer(
        &s,
        "SELECT ?s WHERE { ?s ex:v ?v FILTER(?v = 150000) }",
        "IndexRangeScan",
    );
    assert!(!rows.iter().any(|r| r.contains("<http://ex.org/s5>")));
}

#[test]
fn range_filters_in_joins_and_graphs() {
    let s = Store::in_memory(StoreOptions::default());
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..5000 {
        trig.push_str(&format!(
            "ex:g{} {{ ex:p{i} ex:age {} ; ex:name \"n{i}\" . }}\n",
            i % 3,
            i % 90
        ));
        trig.push_str(&format!("ex:p{i} ex:age {} .\n", i % 70));
    }
    load(&s, &trig, RdfFormat::TriG);
    same_answer(
        &s,
        "SELECT ?p ?a WHERE { ?p ex:age ?a FILTER(?a >= 85) }",
        "IndexRangeScan",
    );
    same_rows(
        &s,
        "SELECT ?p ?a ?n WHERE { GRAPH ex:g1 { ?p ex:age ?a ; ex:name ?n FILTER(?a < 3) } }",
    );
    same_answer(
        &s,
        "SELECT ?p ?a WHERE { GRAPH ex:g1 { ?p ex:age ?a FILTER(?a < 3) } }",
        "IndexRangeScan",
    );
    same_rows(
        &s,
        "SELECT ?g (COUNT(*) AS ?c) WHERE { GRAPH ?g { ?p ex:age ?a } FILTER(?a > 80) } GROUP BY ?g",
    );
    same_rows(
        &s,
        "SELECT ?p WHERE { GRAPH <urn:x-arq:UnionGraph> { ?p ex:age ?a } FILTER(?a > 88) }",
    );
}

#[test]
fn range_filters_distinguish_strings_from_dates() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..10 {
        ttl.push_str(&format!("ex:s{i} ex:v \"val{i}\" .\n"));
        ttl.push_str(&format!(
            "ex:d{i} ex:v \"202{}-01-01\"^^xsd:date .\n",
            i % 10
        ));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    let r = run(
        &s,
        "SELECT ?s WHERE { ?s ex:v ?v FILTER(?v > \"abc\") }",
        Optimizations::ALL,
    );
    assert!(!has_op(r.plan(), "IndexRangeScan"));
    assert!(range_check(
        &s,
        r#"SELECT ?s WHERE { ?s ex:v ?v FILTER(?v > "2020-01-01"^^xsd:date) }"#
    ));
}

/// Pseudo-random ranges over pseudo-random mixed values.
#[test]
fn range_filters_match_the_generic_filter_on_random_data() {
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..20_000 {
        let r = next();
        let v = match r % 6 {
            0 => format!("{}", (r >> 8) as i64 % 1000),
            1 => format!("{}.{}", (r >> 8) as i64 % 1000, (r >> 40) % 1000),
            2 => format!("\"{}.{}0\"^^xsd:decimal", (r >> 8) % 1000, (r >> 40) % 10),
            3 => format!("{}e-1", (r >> 8) as i64 % 10_000),
            4 => format!("\"{}\"^^xsd:long", (r >> 8) as i64 % 1000),
            _ => format!("\"{}\"", (r >> 8) % 1000),
        };
        ttl.push_str(&format!("ex:s{i} ex:v {v} .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    for _ in 0..25 {
        let (a, b) = ((next() % 2000) as i64 - 1000, (next() % 2000) as i64 - 1000);
        let text = format!(
            "SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER(?v >= {}.{} && ?v < {b}) }}",
            a.min(b),
            next() % 100
        );
        same_answer(&s, &text, "IndexRangeScan");
    }
}

// ------------------------------------------------------ incremental grouping ------

fn group_store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..20_000 {
        ttl.push_str(&format!("ex:p{i} ex:org ex:o{} .\n", i % 37));
        match i % 11 {
            0 => {} // no age: unbound under OPTIONAL
            1 => ttl.push_str(&format!("ex:p{i} ex:age {}.5 .\n", i % 60)),
            2 => ttl.push_str(&format!("ex:p{i} ex:age \"{}\"^^xsd:double .\n", i % 60)),
            3 => ttl.push_str(&format!("ex:p{i} ex:age \"0{}\"^^xsd:integer .\n", i % 60)),
            _ => ttl.push_str(&format!("ex:p{i} ex:age {} .\n", i % 60)),
        }
        // a few non-numeric values in some groups (SUM / AVG become errors there)
        if i % 1000 == 7 {
            ttl.push_str(&format!("ex:p{i} ex:age \"old\" .\n"));
        }
        // large integers: sums overflow i64 in their group
        if i % 37 == 5 && i < 3000 {
            ttl.push_str(&format!("ex:p{i} ex:big 576460752303423000 .\n"));
        }
        if i % 37 == 6 {
            ttl.push_str(&format!("ex:p{i} ex:big {} .\n", i));
        }
    }
    load(&s, &ttl, RdfFormat::Turtle);
    s
}

#[test]
fn incremental_grouping_matches_the_generic_aggregates() {
    let s = group_store();
    for q in [
        "SELECT ?o (AVG(?a) AS ?avg) (COUNT(?p) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o",
        "SELECT ?o (SUM(?a) AS ?s) (COUNT(?a) AS ?c) (COUNT(*) AS ?n) (MIN(?a) AS ?lo) (MAX(?a) AS ?hi) WHERE { ?p ex:org ?o OPTIONAL { ?p ex:age ?a } } GROUP BY ?o",
        "SELECT ?o (SUM(?b) AS ?s) (AVG(?b) AS ?m) WHERE { ?p ex:org ?o ; ex:big ?b } GROUP BY ?o",
        "SELECT (SUM(?a) AS ?s) (AVG(?a) AS ?m) (COUNT(*) AS ?n) (MAX(?a) AS ?hi) WHERE { ?p ex:age ?a }",
        "SELECT (SUM(?a) AS ?s) (AVG(?a) AS ?m) (COUNT(*) AS ?n) (MIN(?a) AS ?lo) WHERE { ?p ex:age ?a FILTER(?a > 1000) }",
        "SELECT ?a (COUNT(?p) AS ?n) (MAX(?p) AS ?m) WHERE { ?p ex:age ?a } GROUP BY ?a",
        "SELECT ?o (AVG(?a) AS ?avg) WHERE { ?p ex:org ?o OPTIONAL { ?p ex:age ?a } } GROUP BY ?o HAVING (COUNT(?a) > 400)",
        "SELECT ?o (STDEV(?a) AS ?sd) (VAR_POP(?a) AS ?v) (COUNT(*) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a FILTER(isNumeric(?a)) } GROUP BY ?o",
        "SELECT ?o (STDEV_POP(?b) AS ?sd) (VARIANCE(?b) AS ?v) WHERE { ?p ex:org ?o OPTIONAL { ?p ex:big ?b } } GROUP BY ?o",
        "SELECT (STDEV_SAMP(?a) AS ?sd) (VAR_SAMP(?a) AS ?v) WHERE { ?p ex:age ?a FILTER(?a > 1000) }",
    ] {
        same_answer(&s, q, "desc:[incremental]");
    }
    // SAMPLE takes a row that depends on the input's order, which other operators
    // change (a merge left join keeps the left side's order, a hash left join puts the
    // unmatched rows last): compared with only the incremental grouping off
    let q = "SELECT ?o (COUNT(*) AS ?n) (SAMPLE(?p) AS ?x) (SAMPLE(?a) AS ?y) \
             WHERE { ?p ex:org ?o OPTIONAL { ?p ex:age ?a } } GROUP BY ?o";
    let fast = run(&s, q, Optimizations::ALL);
    let slow = Optimizations {
        incremental_group: false,
        ..Optimizations::ALL
    };
    let slow = run(&s, q, slow);
    assert_eq!(solutions(&fast), solutions(&slow), "{q}");
    assert!(has_desc(fast.plan(), "[incremental]") && !has_desc(slow.plan(), "[incremental]"));
    // DISTINCT, expressions, GROUP_CONCAT and several keys keep running state as well
    for q in [
        "SELECT ?o (COUNT(DISTINCT ?a) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o",
        "SELECT ?o (SUM(?a * 2) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o",
        "SELECT ?o (GROUP_CONCAT(?a) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o",
        "SELECT ?o (STDEV(DISTINCT ?a) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o",
        "SELECT ?o ?a (COUNT(*) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o ?a",
        "SELECT ?o (COUNT(DISTINCT *) AS ?n) (GROUP_CONCAT(DISTINCT ?a; separator=\",\") AS ?g) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o HAVING (COUNT(*) > 1)",
    ] {
        same_answer(&s, q, "desc:[incremental]");
    }
    // a custom aggregate other than ARQ's statistics reads its group's rows
    let q = "SELECT ?o (MEDIAN(?a) AS ?n) WHERE { ?p ex:org ?o ; ex:age ?a } GROUP BY ?o";
    let r = run(&s, q, Optimizations::ALL);
    assert!(!has_desc(r.plan(), "[incremental]"), "{q}");
    same_rows(&s, q);
}

// --------------------------------------------------------- count join runs ------

#[test]
fn count_joins_from_key_runs() {
    let s = Store::in_memory(StoreOptions::default());
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..3000 {
        trig.push_str(&format!(
            "ex:a{i} ex:knows ex:a{} , ex:a{} .\n",
            (i * 7) % 3000,
            (i + 1) % 3000
        ));
        if i % 5 == 0 {
            // the same triple in two named graphs and the default graph
            trig.push_str(&format!(
                "ex:g1 {{ ex:a{i} ex:knows ex:a{} . }}\n",
                (i + 1) % 3000
            ));
            trig.push_str(&format!(
                "ex:g2 {{ ex:a{i} ex:knows ex:a{} . }}\n",
                (i + 1) % 3000
            ));
        }
        if i % 97 == 0 {
            trig.push_str(&format!("ex:a{i} ex:knows ex:a{i} .\n"));
        }
    }
    load(&s, &trig, RdfFormat::TriG);
    let two_hop = "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:knows ?b . ?b ex:knows ?c }";
    let n = same_answer(&s, two_hop, "CountJoinFromRuns");
    assert_eq!(n.len(), 1);
    for q in [
        "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:knows ?b . ?c ex:knows ?b }",
        "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:knows ?a . ?a ex:knows ?c }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:x-arq:UnionGraph> { ?a ex:knows ?b . ?b ex:knows ?c } }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ex:g1 { ?a ex:knows ?b . ?b ex:knows ?c } }",
    ] {
        same_answer(&s, q, "CountJoinFromRuns");
    }
    // a join on two variables, or with a third shared variable, is not admitted
    let q = "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:knows ?b . ?b ex:knows ?a }";
    assert!(!has_op(
        run(&s, q, Optimizations::ALL).plan(),
        "CountJoinFromRuns"
    ));
    same_rows(&s, q);
    // an ASK answer, true and false, compares with the reference's
    for (q, expected) in [
        ("ASK { ?a ex:knows ?b }", true),
        ("ASK { ?a ex:knows ex:nobody }", false),
    ] {
        let r = run(&s, q, Optimizations::ALL);
        assert_eq!(r.boolean, expected, "{q}");
        same_as_reference(&s, q, &r);
    }
    // updates are visible
    update(
        &s,
        "INSERT DATA { ex:x ex:knows ex:a1 . ex:a2 ex:knows ex:y }",
    );
    update(&s, "DELETE DATA { ex:a3 ex:knows ex:a4 }");
    same_answer(&s, two_hop, "CountJoinFromRuns");
}

// ---------------------------------------------------------------- anti-join ------

#[test]
fn minus_on_one_bound_variable_is_an_anti_join() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..4000 {
        ttl.push_str(&format!("ex:s{i} a ex:C{} .\n", i % 3));
        if i % 5 != 0 {
            ttl.push_str(&format!("ex:s{i} ex:wrote ex:d{} .\n", i % 50));
        }
        if i % 7 == 0 {
            ttl.push_str(&format!("ex:s{i} ex:age {} .\n", i % 90));
        }
        if i % 7 == 0 && i < 140 {
            ttl.push_str(&format!("ex:d{} ex:by ex:s{i} .\n", i % 50));
        }
        ttl.push_str(&format!("ex:s{i} ex:v {} .\n", i % 11 * 10));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    for q in [
        // both sides sorted on ?p: merge
        "SELECT ?p WHERE { ?p a ex:C1 MINUS { ?p ex:wrote ?d } }",
        "SELECT (COUNT(*) AS ?c) WHERE { ?p a ex:C0 MINUS { ?p ex:wrote ?d } }",
        // the right side sorted on another variable: a compact set of its keys
        "SELECT ?p ?d WHERE { ?p ex:wrote ?d MINUS { ?d ex:by ?q } }",
        "SELECT ?d WHERE { ?p ex:wrote ?d MINUS { ?x ex:by ?p } }",
        // literals and duplicates on the left
        "SELECT ?v WHERE { ?p ex:v ?v MINUS { ?q ex:age ?v } }",
    ] {
        let a = same_answer(&s, q, "desc:anti-join on");
        assert!(!a.is_empty(), "{q}");
        let r = run(&s, q, Optimizations::ALL);
        let mut stack = vec![r.plan()];
        while let Some(p) = stack.pop() {
            if p.operator == "Minus" {
                let how = if q.contains("ex:by") || q.contains("ex:age") {
                    "compact key set"
                } else {
                    "merge"
                };
                assert!(p.description.contains(how), "{q}: {}", p.description);
            }
            stack.extend(&p.children);
        }
    }
    // unbound shared variables, several shared variables, none: the generic MINUS
    for q in [
        "SELECT ?p ?a WHERE { ?p a ex:C2 OPTIONAL { ?p ex:age ?a } MINUS { ?q ex:age ?a } }",
        "SELECT ?p WHERE { ?p a ex:C2 MINUS { { ?p ex:age ?a } UNION { ?x ex:by ?y } } }",
        "SELECT ?p ?d WHERE { ?p ex:wrote ?d MINUS { ?d ex:by ?p } }",
        "SELECT ?p WHERE { ?p a ex:C2 MINUS { ?x ex:by ?y } }",
    ] {
        let r = run(&s, q, Optimizations::ALL);
        assert!(!has_desc(r.plan(), "anti-join on"), "{q}");
        same_rows(&s, q);
    }
}

#[test]
fn optimizations_can_be_disabled_by_name() {
    let o = Optimizations::ALL
        .disable("range_pushdown, metadata_counts")
        .unwrap();
    assert!(!o.range_pushdown && !o.metadata_counts && o.incremental_group);
    let o = Optimizations::ALL.disable("ordered_topk").unwrap();
    assert!(!o.ordered_topk && o.topk_prefilter);
    assert_eq!(
        Optimizations::ALL.disable("all").unwrap(),
        Optimizations::NONE
    );
    assert!(Optimizations::ALL.disable("nope").is_err());
    for name in [
        "prefetch_blocks",
        "prefetch_constants",
        "prefetch_terms",
        "prefetch_first_scan",
        "parallel_decode",
        "decode_ahead",
    ] {
        assert!(!Optimizations::NAMES.contains(&name), "{name}");
        assert!(Optimizations::ALL.disable(name).is_err(), "{name}");
    }
    let generic = Optimizations::NONE;
    assert!(
        generic.prefetch_blocks
            && generic.prefetch_constants
            && generic.prefetch_terms
            && generic.prefetch_first_scan
            && generic.parallel_decode
            && generic.decode_ahead
    );
}

#[test]
fn disabled_optimizations_from_env_survive_unrecognized_names() {
    const CHILD: &str = "SPARKLES_DISABLE_OPTIMIZATIONS_TEST_CHILD";
    if let Ok(expected) = std::env::var(CHILD) {
        assert_eq!(
            Optimizations::default(),
            Optimizations::ALL.disable(&expected).unwrap()
        );
        return;
    }

    for (configured, expected) in [
        (
            "decode_ahead, text_subject_pushdown, typo, range_pushdown, prefetch_blocks",
            "text_subject_pushdown, range_pushdown",
        ),
        ("typo, all, decode_ahead", "all"),
    ] {
        // Each process reads the environment once.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sparql::opt_tests::disabled_optimizations_from_env_survive_unrecognized_names",
                "--nocapture",
            ])
            .env("SPARKLES_DISABLE_OPTIMIZATIONS", configured)
            .env(CHILD, expected)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{configured}: {stdout}\n{stderr}"
        );
    }
}

// ------------------------------------------------------------ top-k prefilter ------

#[test]
fn numeric_top_k_prefilter_keeps_the_exact_order() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..20_000 {
        // many ties, equal values of different types and lexical forms, huge integers
        let v = match i % 7 {
            0 => format!("{}", i % 500),
            1 => format!("{}.0e0", i % 500),
            2 => format!("\"{}.50\"^^xsd:decimal", i % 500),
            3 => format!("{}.5", i % 500),
            4 => format!("\"{}\"^^xsd:int", i % 500),
            5 => format!("9007199254740{}", 990 + i % 9),
            _ => format!("\"0{}\"^^xsd:integer", i % 500),
        };
        ttl.push_str(&format!("ex:s{i} ex:v {v} .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    for q in [
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 10",
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ?v LIMIT 25",
        "SELECT ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 1",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v < 3) } ORDER BY DESC(?v) LIMIT 5",
    ] {
        // row order matters here, not just the multiset; ties keep their input order, so
        // compare with the same plan minus the prefilter
        let with = Optimizations {
            ordered_topk: false,
            topk_heap: false,
            ..Optimizations::ALL
        };
        let fast = run(&s, q, with);
        let without = Optimizations {
            topk_prefilter: false,
            ..with
        };
        let slow = run(&s, q, without);
        assert_eq!(
            fast.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        assert!(has_desc(fast.plan(), "numeric prefilter"), "{q}");
        let heap = run(
            &s,
            q,
            Optimizations {
                topk_heap: true,
                ..with
            },
        );
        assert_eq!(
            heap.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        assert!(has_desc(heap.plan(), "top-k heap"), "{q}");
    }
    // a non-numeric value disables it
    update(&s, "INSERT DATA { ex:x ex:v \"text\" }");
    let q = "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 10";
    let fast = run(
        &s,
        q,
        Optimizations {
            topk_heap: false,
            ..Optimizations::ALL
        },
    );
    assert!(!has_desc(fast.plan(), "numeric prefilter"));
    assert_eq!(
        solutions(&fast),
        solutions(&run(&s, q, Optimizations::NONE))
    );
}

// ------------------------------------------------------- ordered scan top-k ------

fn without_ordered_topk() -> Optimizations {
    Optimizations {
        ordered_topk: false,
        ..Optimizations::ALL
    }
}

/// Run `q` with the ordered top-k scan (chosen whenever it applies) and without it: the
/// rows must be equal in order, ties included. Returns the optimized result.
fn topk_check(s: &Store, q: &str) -> QueryResult {
    super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(true));
    let fast = run(s, q, Optimizations::ALL);
    super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(false));
    let slow = run(s, q, without_ordered_topk());
    assert_eq!(
        fast.test_application_rows(),
        slow.test_application_rows(),
        "{q}"
    );
    assert!(!has_op(slow.plan(), "IndexTopK"), "{q}");
    fast
}

/// A pseudo-random object of every kind: inline integers, decimals of several scales
/// and doubles of both signs (with their boundaries), non-canonical numerals and other
/// numeric types from the vocabulary, strings, IRIs, blank nodes and booleans; small
/// ranges, so that many values tie.
fn topk_value(r: u64) -> String {
    let small = (r >> 8) as i64 % 40 - 20;
    let frac = (r >> 20) % 1000;
    match r % 17 {
        0 | 1 => format!("{small}"),
        2 => format!("{small}.{}", frac % 10),
        3 => format!("{small}.{frac:03}"),
        4 => format!("\"{small}.{}0\"^^xsd:decimal", frac % 10),
        5 => format!("{small}.5e0"),
        6 => [
            "0.0e0",
            "-0.0e0",
            "\"INF\"^^xsd:double",
            "\"-INF\"^^xsd:double",
            "1.0e300",
        ][(r >> 8) as usize % 5]
            .to_string(),
        7 => format!("\"0{}\"^^xsd:integer", small.abs()),
        8 => format!("\"{small}\"^^xsd:int"),
        9 => format!("\"{small}.25\"^^xsd:float"),
        10 => format!("\"s{}\"", small.abs()),
        11 => format!("\"l{}\"@en", small.abs() % 5),
        12 => format!("ex:o{}", small.abs() % 7),
        13 => format!("_:b{}", small.abs() % 4),
        14 => ["true", "false"][(r >> 8) as usize % 2].to_string(),
        15 => [
            "576460752303423487",
            "-576460752303423488",
            "576460752303423488",
            "99999999999999999999",
            "-0.000000000000001",
            "123456789.123456789",
        ][(r >> 8) as usize % 6]
            .to_string(),
        _ => format!("{}", small * 1000),
    }
}

/// `n` pseudo-random values of `ex:v`, some subjects with several, in the default graph
/// and two named graphs (some triples in several graphs); `ex:w` holds integers only.
fn topk_store(seed: u64, n: usize, opts: StoreOptions) -> Store {
    let mut x = seed;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let s = Store::in_memory(opts);
    let mut trig = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..n {
        let r = next();
        let subj = format!("ex:s{}", i % (n / 2 + 1));
        let triple = format!("{subj} ex:v {} .", topk_value(r));
        match (r >> 40) % 10 {
            0..=5 => trig.push_str(&format!("{triple}\n")),
            6 | 7 => trig.push_str(&format!("ex:g1 {{ {triple} }}\n")),
            8 => trig.push_str(&format!("ex:g2 {{ {triple} }}\n")),
            _ => trig.push_str(&format!(
                "{triple}\nex:g1 {{ {triple} }}\nex:g2 {{ {triple} }}\n"
            )),
        }
        trig.push_str(&format!("{subj} ex:w {} .\n", (r >> 16) as i64 % 500 - 250));
    }
    load(&s, &trig, RdfFormat::TriG);
    s
}

/// ORDER BY + LIMIT queries the ordered scan applies to.
fn topk_queries() -> Vec<String> {
    let mut out = Vec::new();
    let patterns = [
        "SELECT ?s ?v WHERE { ?s ex:v ?v }",
        "SELECT ?v ?s WHERE { ?s ex:v ?v FILTER(?v > 0) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v >= -10 && ?v < 12.5) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v <= 3 && ?s != ex:s3) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(isNumeric(?v)) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(!isNumeric(?v)) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/s1\")) }",
        "SELECT ?s ?v ?g WHERE { GRAPH ?g { ?s ex:v ?v } }",
        "SELECT ?s ?v WHERE { GRAPH ex:g1 { ?s ex:v ?v } }",
        "SELECT ?s ?v WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ex:v ?v } }",
        "SELECT ?s ?v WHERE { ?s ex:w ?v }",
        "SELECT * WHERE { ?s ex:w ?v FILTER(?v > 100) }",
        "SELECT * WHERE { ?s ?p ?v }",
    ];
    for (i, p) in patterns.iter().enumerate() {
        for (dir, k, off) in [
            ("DESC", 10, 0),
            ("ASC", 10, 0),
            ("DESC", 1, 0),
            ("ASC", 3, 7),
            ("DESC", 37, 5),
            ("ASC", 250, 0),
        ] {
            let limit = k + i;
            out.push(format!("{p} ORDER BY {dir}(?v) LIMIT {limit} OFFSET {off}"));
        }
    }
    // other order variables: the scan is re-targeted to a permutation sorted on them
    out.push("SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?s) LIMIT 7".into());
    out.push("SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 3) } ORDER BY ?s LIMIT 4".into());
    out.push("SELECT ?s ?v ?g WHERE { GRAPH ?g { ?s ex:v ?v } } ORDER BY ?s LIMIT 9".into());
    out
}

#[test]
fn first_key_prefilter_keeps_the_exact_order() {
    let s = topk_store(0x5851_f42d_4c95_7f2d, 6000, StoreOptions::default());
    let with = Optimizations {
        topk_heap: false,
        ..Optimizations::ALL
    };
    let without = Optimizations {
        topk_first_key: false,
        ..with
    };
    let mut kept = 0;
    let queries = [
        "SELECT ?s ?w WHERE { ?s ex:w ?w } ORDER BY DESC(ABS(?w - 50)) ?s LIMIT 10",
        "SELECT ?s ?w WHERE { ?s ex:w ?w } ORDER BY (?w / 50) DESC(?s) LIMIT 37 OFFSET 5",
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ?v ?s LIMIT 10",
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) DESC(?s) LIMIT 3",
        // errors and unbound keys sort first
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ABS(?v) ?s LIMIT 20",
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(ABS(?v)) ?s LIMIT 20",
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(STR(?v)) ?s ?v LIMIT 5",
        "SELECT ?s ?v ?w WHERE { ?s ex:v ?v OPTIONAL { ?s ex:w ?w FILTER(?w > 200) } } ORDER BY ?w ?v ?s LIMIT 12",
        "SELECT ?s ?v ?w WHERE { ?s ex:v ?v OPTIONAL { ?s ex:w ?w FILTER(?w > 200) } } ORDER BY DESC(?w) ?v ?s LIMIT 12",
        // the first key ties on every row: nothing to drop
        "SELECT ?s ?w WHERE { ?s ex:w ?w } ORDER BY STRLEN(\"x\") ?w ?s LIMIT 10",
    ];
    for q in queries {
        let fast = run(&s, q, with);
        let slow = run(&s, q, without);
        assert_eq!(
            fast.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        assert!(!has_desc(slow.plan(), "first-key prefilter"), "{q}");
        let heap = run(&s, q, Optimizations::ALL);
        assert_eq!(
            heap.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        assert!(has_desc(heap.plan(), "top-k heap"), "{q}");
        assert_eq!(
            solutions(&fast),
            solutions(&run(&s, q, Optimizations::NONE)),
            "{q}"
        );
        kept += has_desc(fast.plan(), "first-key prefilter") as usize;
    }
    // The two queries ordered first by ?v itself meet dates with and without a
    // timezone, which are only partially ordered, so the prefilter leaves them to the
    // full sort; the tied first key has nothing to drop.
    assert!(kept >= queries.len() - 3, "{kept} of {}", queries.len());
}

#[test]
fn top_k_heap_matches_the_full_sort_on_random_data() {
    let s = topk_store(0x6a09_e667_f3bc_c908, 6000, StoreOptions::default());
    let heap = Optimizations {
        ordered_topk: false,
        ..Optimizations::ALL
    };
    // the full sort and selection, without any top-k shortcut
    let sort = Optimizations {
        topk_heap: false,
        topk_prefilter: false,
        topk_first_key: false,
        ..heap
    };
    let mut queries = topk_queries();
    queries.extend(
        [
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) ?s LIMIT 10",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY STR(?v) DESC(?s) LIMIT 25 OFFSET 3",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ABS(?v) LIMIT 40",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(LANG(?v)) DATATYPE(?v) ?v ?s LIMIT 30",
            "SELECT ?s ?w WHERE { ?s ex:w ?w } ORDER BY DESC(?w * 0) ?s LIMIT 15",
            "SELECT ?s ?v ?w WHERE { ?s ex:v ?v OPTIONAL { ?s ex:w ?w FILTER(?w > 200) } } ORDER BY DESC(?w) ?v LIMIT 12",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ?v LIMIT 5999",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ?v LIMIT 1 OFFSET 5998",
        ]
        .map(String::from),
    );
    let mut used = 0;
    for q in &queries {
        let fast = run(&s, q, heap);
        let slow = run(&s, q, sort);
        assert_eq!(
            fast.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        used += has_desc(fast.plan(), "top-k heap") as usize;
    }
    assert!(
        used * 10 >= queries.len() * 8,
        "{used} of {}",
        queries.len()
    );
}

#[test]
fn ordered_top_k_matches_the_sort_on_random_data() {
    for (seed, union) in [
        (0x2545_f491_4f6c_dd1d, false),
        (0x9e37_79b9_7f4a_7c15, true),
    ] {
        let s = topk_store(
            seed,
            6000,
            StoreOptions {
                union_default_graph: union,
                ..Default::default()
            },
        );
        let before = s.snapshot();
        let queries = topk_queries();
        let mut chosen = 0;
        let mut answers = Vec::new();
        for q in &queries {
            let r = topk_check(&s, q);
            chosen += has_op(r.plan(), "IndexTopK") as usize;
            answers.push(r.test_application_rows());
        }
        assert!(
            chosen * 10 >= queries.len() * 9,
            "{chosen} of {}",
            queries.len()
        );
        // updates after the base build: inserts at both ends and in the middle (new
        // inline values and new vocabulary terms), deletes of extreme rows
        update(
            &s,
            "INSERT DATA { ex:n1 ex:v 99 . ex:n2 ex:v -99.5 . ex:n3 ex:v \"0099\"^^xsd:integer . \
             ex:n4 ex:v \"zz\" . ex:n5 ex:v 1.5e10 . ex:n6 ex:v ex:new . ex:n7 ex:v 3 . \
             ex:n8 ex:v \"-7.70\"^^xsd:decimal . ex:n9 ex:w 1000 . \
             GRAPH ex:g1 { ex:n1 ex:v 99 . ex:n10 ex:v -1000 } }",
        );
        update(
            &s,
            "DELETE WHERE { ?s ex:v 1.0e300 } ; DELETE WHERE { ?s ex:v \"INF\"^^xsd:double } ; \
             DELETE WHERE { ?s ex:w 249 }",
        );
        update(&s, "DELETE DATA { ex:n7 ex:v 3 }");
        for q in &queries {
            topk_check(&s, q);
        }
        // the snapshot taken before the updates still answers as before
        let opts = QueryOptions {
            optimizations: Some(Optimizations::ALL),
            no_cache: true,
            ..Default::default()
        };
        for (q, rows) in queries.iter().zip(&answers) {
            super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(true));
            let r = query(before.clone(), &format!("{PREFIXES}{q}"), &opts).unwrap();
            super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(false));
            assert_eq!(&r.test_application_rows(), rows, "{q}");
        }
    }
}

/// Many small random stores, random directions, limits and offsets.
#[test]
fn ordered_top_k_matches_the_sort_on_random_limits() {
    let mut x: u64 = 0x5851_f42d_4c95_7f2d;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let patterns = [
        "SELECT ?s ?v WHERE { ?s ex:v ?v }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v < 5) }",
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > -3 && ?s != ex:s1) }",
        "SELECT ?s ?v ?g WHERE { GRAPH ?g { ?s ex:v ?v } }",
        "SELECT ?s ?v WHERE { ?s ex:w ?v FILTER(STRENDS(STR(?s), \"7\")) }",
    ];
    for round in 0..8 {
        let opts = StoreOptions {
            union_default_graph: round % 2 == 1,
            ..Default::default()
        };
        let s = topk_store(next(), 300 + (next() % 1500) as usize, opts);
        if round % 3 == 2 {
            update(
                &s,
                "INSERT DATA { ex:d1 ex:v 7 . ex:d2 ex:v \"07\"^^xsd:integer . ex:d3 ex:v 7.0 } ; \
                 DELETE WHERE { ?s ex:v 0 }",
            );
        }
        for p in patterns {
            let dir = ["ASC", "DESC"][(next() % 2) as usize];
            let (limit, offset) = (1 + next() % 60, next() % 20);
            topk_check(
                &s,
                &format!("{p} ORDER BY {dir}(?v) LIMIT {limit} OFFSET {offset}"),
            );
        }
    }
}

#[test]
fn ordered_top_k_falls_back_on_values_that_are_not_totally_ordered() {
    let s = topk_store(0x1234_5678_9abc_def1, 2000, StoreOptions::default());
    update(
        &s,
        "INSERT DATA { ex:x1 ex:v \"NaN\"^^xsd:double . ex:x2 ex:w \"2024-01-01\"^^xsd:date }",
    );
    for q in [
        "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 5",
        "SELECT ?s ?v WHERE { ?s ex:w ?v } ORDER BY ?v LIMIT 5",
    ] {
        let r = topk_check(&s, q);
        assert!(has_desc(r.plan(), "ran the generic plan"), "{q}");
    }
    // NaN fails the range filter: the ordered scan decides
    let r = topk_check(
        &s,
        "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 2) } ORDER BY DESC(?v) LIMIT 5",
    );
    assert!(has_desc(r.plan(), "[read "), "{:#?}", r.plan());
}

/// A piece whose best rows mostly fail the filter is read on, step by step, while its
/// unread values can still beat the k-th candidate from the other pieces; ties at the
/// cut stay.
#[test]
fn ordered_top_k_reads_a_piece_until_it_cannot_win() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 1..=3000 {
        // integers and negative doubles: only every 50th subject passes the filter
        let tag = if i % 50 == 0 { "keep" } else { "drop" };
        ttl.push_str(&format!("ex:{tag}{i} ex:u {i} , -{i}.0e0 .\n"));
        // decimals below the kept integers, and a tie run on 2000
        ttl.push_str(&format!("ex:keep_d{i} ex:u {}.5 .\n", i % 1500));
        if i % 7 == 0 {
            ttl.push_str(&format!("ex:keep_t{i} ex:u 2000 , -2000.0e0 .\n"));
        }
    }
    // the second row is an inline 12 that ties with a vocabulary "012" read earlier and
    // comes first in the scan: the piece must be read up to and including 12
    ttl.push_str("ex:keep_a ex:t 12 . ex:keep_b ex:t \"012\"^^xsd:integer . ex:keep_c ex:t 50 .\n");
    for i in 51..=100 {
        ttl.push_str(&format!("ex:drop_t{i} ex:t {i} .\n"));
    }
    for i in 0..1000 {
        ttl.push_str(&format!("ex:drop_u{i} ex:t 13 .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    let r = topk_check(
        &s,
        "SELECT ?s WHERE { ?s ex:t ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/keep\")) } ORDER BY DESC(?v) LIMIT 2",
    );
    assert!(has_op(r.plan(), "IndexTopK"));
    assert_eq!(
        solutions(&r),
        ["<http://ex.org/keep_a>", "<http://ex.org/keep_c>"]
    );
    for q in [
        "SELECT ?s ?v WHERE { ?s ex:u ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/keep\")) } ORDER BY DESC(?v) LIMIT 30",
        "SELECT ?s ?v WHERE { ?s ex:u ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/keep\")) } ORDER BY ?v LIMIT 30 OFFSET 4",
        "SELECT ?s ?v WHERE { ?s ex:u ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/keep\") && ?v > 10) } ORDER BY DESC(?v) LIMIT 50",
        "SELECT ?s ?v WHERE { ?s ex:u ?v } ORDER BY DESC(?v) LIMIT 300",
        "SELECT ?s ?v WHERE { ?s ex:u ?v } ORDER BY ?v LIMIT 320",
    ] {
        let r = topk_check(&s, q);
        assert!(has_op(r.plan(), "IndexTopK"), "{q}");
    }
}

/// `OFFSET n LIMIT u64::MAX` saturates instead of overflowing, through the plain slice,
/// the limited execution of a slice, the top-k sort and the ordered top-k scan.
#[test]
fn the_largest_limit_and_offset_saturate() {
    const MAX: u64 = u64::MAX;
    let s = Store::in_memory(StoreOptions::default());
    load(
        &s,
        "@prefix ex: <http://ex.org/> . ex:a ex:v 1 . ex:b ex:v 2 . ex:c ex:v 3 .",
        RdfFormat::Turtle,
    );
    for opt in [Optimizations::ALL, Optimizations::NONE] {
        let rows = |q: &str| solutions(&run(&s, q, opt));
        // the plain slice
        assert_eq!(
            rows(&format!(
                "SELECT ?x {{ VALUES ?x {{ 1 2 }} }} OFFSET 1 LIMIT {MAX}"
            )),
            ["\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
        );
        // top-k: ORDER BY with a LIMIT
        assert_eq!(
            rows(&format!(
                "SELECT ?x {{ VALUES ?x {{ 2 1 }} }} ORDER BY ?x OFFSET 1 LIMIT {MAX}"
            )),
            ["\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
        );
        // a slice over a scan, executed with a row budget
        assert_eq!(
            rows(&format!("SELECT ?s {{ ?s ex:v ?v }} OFFSET 2 LIMIT {MAX}")).len(),
            1
        );
        assert!(
            rows(&format!(
                "SELECT ?s {{ ?s ex:v ?v }} OFFSET {MAX} LIMIT {MAX}"
            ))
            .is_empty()
        );
        assert!(
            rows(&format!(
                "SELECT ?x {{ VALUES ?x {{ 1 2 }} }} ORDER BY ?x OFFSET {MAX} LIMIT {MAX}"
            ))
            .is_empty()
        );
    }
    // the ordered top-k scan
    let r = topk_check(
        &s,
        &format!("SELECT ?s ?v {{ ?s ex:v ?v }} ORDER BY DESC(?v) OFFSET 1 LIMIT {MAX}"),
    );
    assert!(has_op(r.plan(), "IndexTopK"), "{:#?}", r.plan());
    assert_eq!(
        solutions(&r),
        [
            "<http://ex.org/a> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            "<http://ex.org/b> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"
        ]
    );
}

/// The `[read N rows]` note of the ordered scan in an executed plan.
fn topk_rows_read(p: &PlanInfo) -> Option<u64> {
    if p.operator == "IndexTopK" {
        let n = p.description.split("[read ").nth(1)?;
        return n[..n.find(' ')?].parse().ok();
    }
    p.children.iter().find_map(topk_rows_read)
}

/// Salaries as in the benchmark: inline decimals, a tenth of them non-canonical
/// (vocabulary literals). The planner picks the ordered scan on its own, and it reads
/// far fewer rows than the plain scan.
#[test]
fn ordered_top_k_is_chosen_when_it_reads_less() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..120_000u64 {
        let cents = (i * 7919) % 10_000_000;
        let v = if i % 10 == 0 {
            format!("\"{}.{:02}0\"^^xsd:decimal", cents / 100, cents % 100)
        } else {
            format!("{}.{:02}", cents / 100, cents % 100)
        };
        ttl.push_str(&format!("ex:p{i} ex:salary {v} .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    for q in [
        "SELECT ?p ?s WHERE { ?p ex:salary ?s FILTER(?s > 15000) } ORDER BY DESC(?s) LIMIT 10",
        "SELECT ?p ?s WHERE { ?p ex:salary ?s } ORDER BY ?s LIMIT 10 OFFSET 3",
    ] {
        let fast = run(&s, q, Optimizations::ALL);
        let slow = run(&s, q, without_ordered_topk());
        assert_eq!(
            fast.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        assert_eq!(fast.test_application_rows().len(), 10);
        let read = topk_rows_read(fast.plan());
        assert!(read.is_some_and(|n| n < 60_000), "{q}: {:#?}", fast.plan());
    }
    // the IRIs of the base vocabulary are in value order too, so ordering by the
    // subjects reads only the best end of their piece
    for q in [
        "SELECT ?p ?s WHERE { ?p ex:salary ?s } ORDER BY DESC(?p) LIMIT 10",
        "SELECT ?p ?s WHERE { ?p ex:salary ?s } ORDER BY ?p LIMIT 10 OFFSET 50",
    ] {
        let fast = run(&s, q, Optimizations::ALL);
        let slow = run(&s, q, without_ordered_topk());
        assert_eq!(
            fast.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        let read = topk_rows_read(fast.plan());
        assert!(read.is_some_and(|n| n < 60_000), "{q}: {:#?}", fast.plan());
    }
}

/// Literals read in ascending order from the low end of the base vocabulary, where a
/// lexical form sorts after the forms it is a proper prefix of: the empty string, chains
/// of prefixes, multi-byte characters, and plain strings mixed with language-tagged
/// strings, other datatypes, numbers, IRIs and blank nodes, before and after updates
/// that add strings with delta ids. Every answer is the full sort's, and a column of
/// plain strings is read from its low end, not whole.
#[test]
fn ordered_top_k_reads_strings_from_the_low_end() {
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let stems = [
        "", "a", "ab", "abc", "abd", "ab c", "b", "ba", "é", "e\u{301}", "日", "日本", "~",
        "a\u{7f}",
    ];
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..4000u64 {
        let r = next();
        let stem = stems[(r % stems.len() as u64) as usize];
        let lex = if (r >> 8) & 3 == 0 {
            stem.to_string()
        } else {
            format!("{stem}{}", (r >> 10) % 50)
        };
        let o = match (r >> 20) % 9 {
            0 => format!("\"{lex}\"@en"),
            1 => format!("\"{lex}\"^^ex:dt"),
            2 => format!("\"0{}\"^^xsd:integer", (r >> 30) % 20),
            3 => format!("{}", (r >> 30) % 20),
            4 => format!("<http://ex.org/{}>", (r >> 30) % 30),
            5 => format!("_:b{}", (r >> 30) % 5),
            _ => format!("\"{lex}\""),
        };
        let tag = ["en", "de"][(r >> 40) as usize % 2];
        ttl.push_str(&format!(
            "ex:s{i} ex:str \"{lex}\" ; ex:mix {o} ; ex:lang \"{lex}\"@{tag} .\n"
        ));
        // ex:big holds enough plain strings for the planner to prefer the ordered scan,
        // and ex:labels as many language-tagged strings
        for j in 0..5 {
            let tail = if j == 0 { String::new() } else { j.to_string() };
            ttl.push_str(&format!(
                "ex:s{i} ex:big \"{lex}{tail}\" ; ex:labels \"{lex}{tail}\"@{tag} .\n"
            ));
        }
    }
    load(&s, &ttl, RdfFormat::Turtle);
    let plain = |s: &Store| -> Vec<String> {
        let r = run(s, "SELECT ?v WHERE { ?s ex:str ?v }", Optimizations::NONE);
        let mut v: Vec<String> = r
            .test_application_rows()
            .into_iter()
            .map(|row| match &row[0] {
                Some(oxrdf::Term::Literal(l)) => l.value().to_string(),
                other => panic!("{other:?}"),
            })
            .collect();
        v.sort();
        v
    };
    for round in 0..2 {
        let strings = plain(&s);
        for p in ["str", "mix", "lang"] {
            for (dir, limit, offset) in [
                ("", 10, 0),
                ("", 10, 50),
                ("", 1, 0),
                ("", 37, 300),
                ("", 60, 2000),
                ("DESC", 10, 5),
                ("", 500, 3600),
            ] {
                let q = format!(
                    "SELECT ?v ?s WHERE {{ ?s ex:{p} ?v }} ORDER BY {dir}(?v) LIMIT {limit} OFFSET {offset}"
                );
                let r = topk_check(&s, &q);
                assert!(has_op(r.plan(), "IndexTopK"), "{q}");
                if p == "str" && dir.is_empty() {
                    let got: Vec<String> = r
                        .test_application_rows()
                        .into_iter()
                        .map(|row| match &row[0] {
                            Some(oxrdf::Term::Literal(l)) => l.value().to_string(),
                            other => panic!("{other:?}"),
                        })
                        .collect();
                    let end = (offset + limit).min(strings.len());
                    assert_eq!(got, strings[offset.min(end)..end], "round {round}: {q}");
                }
            }
        }
        // the planner picks the ordered scan for a column of plain strings on its own,
        // and it reads the low end and the prefixes of the last string read
        for (limit, offset) in [(10, 50), (1, 0), (20, 100)] {
            let q = format!(
                "SELECT ?v WHERE {{ ?s ex:big ?v }} ORDER BY ?v LIMIT {limit} OFFSET {offset}"
            );
            let fast = run(&s, &q, Optimizations::ALL);
            let slow = run(&s, &q, without_ordered_topk());
            assert_eq!(
                fast.test_application_rows(),
                slow.test_application_rows(),
                "{q}"
            );
            let read = topk_rows_read(fast.plan());
            assert!(read.is_some_and(|n| n < 1500), "{q}: {read:?}");
            // labels do not start with plain strings: the plain sort stays
            let q = q.replace("ex:big", "ex:labels");
            let r = run(&s, &q, Optimizations::ALL);
            assert!(!has_op(r.plan(), "IndexTopK"), "{q}");
            assert_eq!(
                r.test_application_rows(),
                run(&s, &q, without_ordered_topk()).test_application_rows(),
                "{q}"
            );
        }
        // plain strings with delta ids, among them prefixes of base strings and the
        // smallest string of all
        update(
            &s,
            "INSERT DATA { ex:n1 ex:str \"\" , \"a\" , \"ab1\" , \"!\" , \"zz\" . \
             ex:n2 ex:mix \"!\" , \"!\"@en , \"\" . ex:n3 ex:lang \"!\"@en } ; \
             DELETE WHERE { ?s ex:str \"a1\" }",
        );
    }
}

/// Load `body` (Turtle without prefixes) and compare `q` with the generic plan, with the
/// planner's own choice and with the ordered read forced.
fn lexical_case(body: &str, q: &str) -> QueryResult {
    let s = Store::in_memory(StoreOptions::default());
    let ttl = format!(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n{body}"
    );
    load(&s, &ttl, RdfFormat::Turtle);
    let slow = run(&s, q, without_ordered_topk());
    let fast = run(&s, q, Optimizations::ALL);
    assert_eq!(
        fast.test_application_rows(),
        slow.test_application_rows(),
        "{q}"
    );
    topk_check(&s, q);
    fast
}

#[test]
fn ordered_top_k_whole_piece_cuts_ties_in_generic_scan_order() {
    let store = Store::in_memory(StoreOptions::default());
    load(
        &store,
        r#"@prefix ex: <http://ex.org/> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        ex:a ex:p "01"^^xsd:int .
        ex:z ex:p "001"^^xsd:int ."#,
        RdfFormat::Turtle,
    );
    let q = "SELECT ?s WHERE { ?s ex:p ?v } ORDER BY DESC(?v) LIMIT 1";
    let fast = topk_check(&store, q);
    assert!(has_op(fast.plan(), "IndexTopK"));
    let expected = solutions(&fast);
    assert_eq!(expected, ["<http://ex.org/a>"]);
    super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(true));
    let got = streamed(&store, q);
    super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(false));
    assert_eq!(got, expected);
}

/// Equal values with different ids (non-canonical integers) at the cut: the generic
/// plan breaks their tie by its own row order, which the ordered read must keep.
#[test]
fn ordered_top_k_lexical_reads_keep_the_generic_tie_order() {
    let mut ttl = String::new();
    for i in 0..32 {
        ttl.push_str(&format!("ex:drop{i} ex:p \"!{i}\" .\n"));
    }
    for i in 0..128 {
        ttl.push_str(&format!("ex:keep_x{i} ex:p \"0001\"^^xsd:int .\n"));
    }
    ttl.push_str("ex:keep_m ex:p \"001\"^^xsd:int .\nex:keep_a ex:p \"01\"^^xsd:int .\n");
    for i in 0..10_000 {
        ttl.push_str(&format!("ex:keep_u{i} ex:p \"u{i}\"^^ex:unknown .\n"));
    }
    let r = lexical_case(
        &ttl,
        "SELECT ?s WHERE { ?s ex:p ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/keep\")) } ORDER BY ?v LIMIT 1",
    );
    assert_eq!(solutions(&r), ["<http://ex.org/keep_a>"]);
}

/// Plain strings that a FILTER drops start the column, so the ordered read is planned,
/// and its steps then read dateTimes with and without a timezone, which are only
/// partially ordered. The generic plan must decide.
#[test]
fn ordered_top_k_lexical_steps_fall_back_on_partially_ordered_values() {
    let mut ttl = String::new();
    for i in 0..32 {
        ttl.push_str(&format!("ex:drop{i} ex:p \"!{i}\" .\n"));
    }
    // four fractional digits keep them out of the inline dateTimes, in the vocabulary
    for (i, d) in [
        "2024-01-01T01:00:00.0001+10:00",
        "2024-01-01T00:00:00.0001Z",
        "2024-01-01T00:30:00.0001",
    ]
    .iter()
    .enumerate()
    {
        ttl.push_str(&format!("ex:keep_d{i} ex:p \"{d}\"^^xsd:dateTime .\n"));
    }
    for i in 0..10_000 {
        ttl.push_str(&format!("ex:keep_u{i} ex:p \"u{i}\"^^ex:unknown .\n"));
    }
    let r = lexical_case(
        &ttl,
        "SELECT ?s ?v WHERE { ?s ex:p ?v FILTER(STRSTARTS(STR(?s), \"http://ex.org/keep\")) } ORDER BY ?v LIMIT 10",
    );
    assert!(
        has_desc(r.plan(), "ran the generic plan"),
        "{:#?}",
        r.plan()
    );
}

/// A long plain string at the low end ties with the k-th candidate, so each of its
/// prefixes could still win. Looking them all up is quadratic in its length, so the
/// ordered read gives the query to the generic plan instead.
#[test]
fn ordered_top_k_bounds_the_prefix_lookups_of_long_strings() {
    let long = "a".repeat(4096);
    let mut ttl = String::new();
    for i in 0..32 {
        ttl.push_str(&format!("ex:l{i} ex:p \"{long}\" .\n"));
    }
    for i in 0..20_000 {
        ttl.push_str(&format!("ex:s{i} ex:p \"b{i}\" .\n"));
    }
    let r = lexical_case(
        &ttl,
        "SELECT ?s ?v WHERE { ?s ex:p ?v } ORDER BY ?v LIMIT 10",
    );
    assert!(
        has_desc(r.plan(), "ran the generic plan"),
        "{:#?}",
        r.plan()
    );
}

/// IRIs whose order differs from the order of their keys' bytes under other encodings
/// (a prefix of another IRI, `/`, `#` and `-` against `>`, case, multi-byte characters),
/// mixed with blank nodes, literals and numbers, and IRIs that updates add with delta ids
/// before, between and after the base vocabulary's. Every ORDER BY on them, ascending
/// and descending with offsets, gives the rows of the full sort, which orders IRIs by
/// their code points after blank nodes and before literals.
#[test]
fn ordered_top_k_reads_iris_in_value_order() {
    let names = [
        "a", "a/", "a#", "a-b", "a/b", "ab", "A", "Z", "_", "~", "é", "e\u{301}", "日本", "a%20",
        "0", "9z", "zz", "a.b",
    ];
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..4000 {
        let o = match i % 23 {
            0 => format!("_:b{}", i % 5),
            1 => format!("\"lit{}\"", i % 9),
            2 => format!("{}", i % 11),
            _ => format!("<http://ex.org/{}{}>", names[i % names.len()], i % 37),
        };
        ttl.push_str(&format!("ex:s{i} ex:see {o} .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    let queries = |s: &Store| {
        let mut out = Vec::new();
        for (dir, limit, offset) in [
            ("", 10, 200),
            ("DESC", 10, 400),
            ("", 1, 0),
            ("DESC", 3, 0),
            ("", 40, 3900),
            ("DESC", 200, 7),
            ("", 15, 1000),
            ("DESC", 15, 2000),
        ] {
            let q = format!(
                "SELECT ?e ?s WHERE {{ ?s ex:see ?e }} ORDER BY {dir}(?e) LIMIT {limit} OFFSET {offset}"
            );
            let r = topk_check(s, &q);
            assert!(has_op(r.plan(), "IndexTopK"), "{q}");
            if limit + offset <= 1100 {
                // the IRIs are read from their best end, in steps of twice the rows
                // wanted and more, and the about 520 other rows whole
                let bound = 2 * (limit + offset) as u64 + 600;
                let read = topk_rows_read(r.plan());
                assert!(read.is_some_and(|n| n <= bound), "{q}: {read:?}");
            }
            out.push((dir, limit, offset, r));
        }
        out
    };
    let expect = |s: &Store| {
        // the IRIs in code point order, after the blank nodes and before the literals
        let r = run(
            s,
            "SELECT ?e ?s WHERE { ?s ex:see ?e }",
            Optimizations::NONE,
        );
        let mut rows = r.test_application_rows();
        let rank = |t: &Option<oxrdf::Term>| match t {
            Some(oxrdf::Term::BlankNode(_)) => 0,
            Some(oxrdf::Term::NamedNode(_)) => 1,
            _ => 2,
        };
        rows.retain(|row| rank(&row[0]) == 1);
        let mut iris: Vec<String> = rows
            .into_iter()
            .map(|row| match &row[0] {
                Some(oxrdf::Term::NamedNode(n)) => n.as_str().to_string(),
                _ => unreachable!(),
            })
            .collect();
        iris.sort();
        iris
    };
    let count = |s: &Store, filter: &str| -> usize {
        let r = run(
            s,
            &format!("SELECT (COUNT(*) AS ?n) WHERE {{ ?s ex:see ?e FILTER({filter}(?e)) }}"),
            Optimizations::NONE,
        );
        match &r.test_application_rows()[0][0] {
            Some(oxrdf::Term::Literal(l)) => l.value().parse().unwrap(),
            other => panic!("{other:?}"),
        }
    };
    for round in 0..2 {
        let iris = expect(&s);
        let (blanks, literals) = (count(&s, "isBlank"), count(&s, "isLiteral"));
        let mut checked = 0;
        for (dir, limit, offset, r) in queries(&s) {
            let got: Vec<String> = r
                .test_application_rows()
                .into_iter()
                .filter_map(|row| match &row[0] {
                    Some(oxrdf::Term::NamedNode(n)) => Some(n.as_str().to_string()),
                    _ => None,
                })
                .collect();
            // ascending, the blank nodes come first, and descending, the literals
            let (before, mut want) = if dir.is_empty() {
                (blanks, iris.clone())
            } else {
                (literals, iris.iter().rev().cloned().collect())
            };
            if offset >= before {
                let at = (offset - before).min(want.len());
                want = want[at..(at + limit).min(want.len())].to_vec();
                assert_eq!(got, want, "round {round}: {dir} {limit} {offset}");
                checked += 1;
            }
        }
        assert!(checked >= 4, "round {round}: {checked}");
        // IRIs with delta ids at both ends and in the middle of the base IRIs, and
        // deletes of base rows at the best ends
        update(
            &s,
            "INSERT DATA { ex:n1 ex:see <http://ex.org/> . ex:n2 ex:see <http://ex.org/ÿ> . \
             ex:n3 ex:see <http://ex.org/a/0x> . ex:n4 ex:see <http://a> . ex:n5 ex:see <zzz:z> . \
             ex:n6 ex:see <http://ex.org/a0> . ex:n7 ex:see _:fresh . ex:n8 ex:see \"new\" } ; \
             DELETE WHERE { ?s ex:see <http://ex.org/00> } ; DELETE WHERE { ?s ex:see <http://ex.org/~36> }",
        );
    }
}

// ---------------------------------------------------------- batched frontiers ------

#[test]
fn a_wide_walk_reads_its_predicate_blocks_whole() {
    // 150,000 filler edges fill several blocks of the predicate's rows in a segmented
    // generation, and a chain of 11 nodes whose subjects sort between the fillers puts a
    // few seeks of one walk into each block, fewer than the segments a block may have read
    // one by one before readers read it whole
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let mut nt = String::new();
    for i in 0..150_000u64 {
        nt.push_str(&format!(
            "<http://ex.org/a{i:06}> <http://ex.org/k> <http://ex.org/z> .\n"
        ));
    }
    let chain = 11u64;
    for j in 0..chain {
        nt.push_str(&format!(
            "<http://ex.org/a{:06}c> <http://ex.org/k> <http://ex.org/a{:06}c> .\n",
            j * 13_000,
            (j + 1) * 13_000
        ));
    }
    load(&s, &nt, RdfFormat::NTriples);
    let snap = s.snapshot();
    let pso = snap.perm(crate::index::Perm::Pso);
    let blocks = pso.blocks.len();
    assert!(pso.segmented() && blocks >= 4, "{blocks} blocks");
    assert!((chain as usize) >= 2 * blocks);
    let r = run(
        &s,
        "SELECT (COUNT(*) AS ?c) WHERE { ex:a000000c ex:k* ?x }",
        Optimizations::ALL,
    );
    assert_eq!(
        solutions(&r),
        vec![format!(
            "\"{}\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            chain + 1
        )]
    );
    // the walk reached two nodes per block and had every block read whole
    let dense = (0..blocks).filter(|&b| pso.is_dense(b)).count();
    assert_eq!(dense, blocks);
}

#[test]
fn transitive_paths_expand_large_frontiers_by_sweeps() {
    let s = Store::in_memory(StoreOptions::default());
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\n");
    let n = 60_000;
    for i in 0..n {
        // a sparse random-ish graph with average out-degree 2
        trig.push_str(&format!(
            "ex:n{i} ex:k ex:n{} , ex:n{} .\n",
            (i * 7 + 3) % n,
            (i * 13 + 11) % n
        ));
    }
    // hubs with runs longer than an index block (32k rows): runs span chunk boundaries
    for i in 0..40_000 {
        trig.push_str(&format!(
            "ex:n1 ex:k ex:h{i} .\nex:h{i} ex:k ex:n{} .\n",
            (i * 31) % n
        ));
    }
    // edges only in a named graph
    for i in 0..500 {
        trig.push_str(&format!(
            "ex:g {{ ex:n{i} ex:k ex:x{i} . ex:x{i} ex:k ex:y{i} . }}\n"
        ));
    }
    load(&s, &trig, RdfFormat::TriG);
    let queries = [
        "SELECT ?x WHERE { ex:n0 ex:k* ?x }",
        "SELECT ?x WHERE { ex:n5 ex:k+ ?x }",
        "SELECT ?x WHERE { ?x ex:k* ex:n9 }",
        "SELECT ?x WHERE { ?x ex:k+ ex:n1 }",
        "SELECT ?x WHERE { ex:n0 ^ex:k* ?x }",
    ];
    // the named graph alone only has short chains
    same_rows(
        &s,
        "SELECT ?x WHERE { GRAPH <urn:x-arq:UnionGraph> { ex:n0 ex:k* ?x } }",
    );
    for q in queries {
        let rows = same_answer(&s, q, "desc:frontier levels expanded by index sweeps");
        assert!(rows.len() > 1000, "{q}: {}", rows.len());
    }
    // the delta: inserted edges (rows between base rows of a run) and deleted ones
    update(
        &s,
        "INSERT DATA { ex:n1 ex:k ex:new1 . ex:new1 ex:k ex:new2 . ex:h7 ex:k ex:new3 } ; DELETE DATA { ex:h8 ex:k ex:n248 . ex:n3 ex:k ex:n24 }",
    );
    for q in queries {
        same_answer(&s, q, "desc:frontier levels expanded by index sweeps");
    }
    // small frontiers keep per-node seeks
    let r = run(&s, "SELECT ?x WHERE { ex:y3 ex:k* ?x }", Optimizations::ALL);
    assert!(!has_desc(r.plan(), "index sweeps"));
}

// ------------------------------------------------------- selective decoding ------

#[test]
fn scans_decode_only_the_columns_they_read() {
    let build = || {
        let s = Store::in_memory(StoreOptions::default());
        let mut trig = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..80_000 {
            trig.push_str(&format!(
                "ex:s{i} ex:p {} ; ex:q ex:o{} .\n",
                i % 1000,
                i % 77
            ));
            if i % 10 == 0 {
                trig.push_str(&format!("ex:g {{ ex:s{i} ex:p {} }}\n", i % 5));
            }
        }
        load(&s, &trig, RdfFormat::TriG);
        s
    };
    let queries = [
        ("SELECT ?s ?o WHERE { ?s ex:p ?o }", "[decodes SOG]"),
        (
            "SELECT ?s ?o WHERE { GRAPH ?g { ?s ex:p ?o } }",
            "[decodes SOG]",
        ),
        (
            "SELECT ?s WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ex:q ex:o3 } }",
            "[decodes SG]",
        ),
        ("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 70000", ""),
        (
            "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:q ?b . ?c ex:q ?b }",
            "",
        ),
        ("SELECT (COUNT(DISTINCT ?o) AS ?n) WHERE { ?s ex:p ?o }", ""),
        (
            "SELECT ?o (COUNT(?s) AS ?n) WHERE { ?s ex:q ?o } GROUP BY ?o",
            "",
        ),
    ];
    let a = build();
    for (q, note) in queries {
        let fast = run(&a, q, Optimizations::ALL);
        if !note.is_empty() {
            assert!(has_desc(fast.plan(), note), "{q}: {:#?}", fast.plan());
        }
    }
    for (q, _) in queries {
        assert_eq!(
            solutions(&run(&a, q, Optimizations::ALL)),
            solutions(&run(&a, q, Optimizations::NONE)),
            "{q}"
        );
    }
    // updates: the delta forces full-key merges in the touched ranges
    update(
        &a,
        "INSERT DATA { ex:s5 ex:p 7 . ex:new ex:q ex:o3 } ; DELETE DATA { ex:s9 ex:p 9 }",
    );
    for (q, _) in queries {
        assert_eq!(
            solutions(&run(&a, q, Optimizations::ALL)),
            solutions(&run(&a, q, Optimizations::NONE)),
            "{q}"
        );
    }
}

// ------------------------------------------------------------ memory budget ------

/// Every optimized operator checks the memory budget: a query needs exactly its
/// reported peak (it runs under a budget of the peak and fails one byte below it), and
/// the optimized operator is the one that ran.
#[test]
fn optimized_operators_obey_the_memory_budget() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..4000 {
        ttl.push_str(&format!(
            "ex:p{i} ex:v {} ; ex:org ex:o{} ; ex:knows ex:p{} .\n",
            (i * 37) % 4001,
            i % 23,
            (i * 7 + 1) % 4000
        ));
    }
    // a wide frontier for the path sweep
    for i in 0..200 {
        ttl.push_str(&format!("ex:root ex:k ex:h{i} . ex:h{i} ex:k ex:m{i} .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    let budget = |limit: Option<u64>| QueryOptions {
        max_memory_bytes: limit,
        no_cache: true,
        ..Default::default()
    };
    for (q, op) in [
        (
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 3900) }",
            "IndexRangeScan",
        ),
        (
            "SELECT ?o (COUNT(*) AS ?n) (MAX(?v) AS ?m) WHERE { ?p ex:org ?o ; ex:v ?v } GROUP BY ?o",
            "desc:[incremental]",
        ),
        (
            "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:knows ?b . ?b ex:knows ?c }",
            "CountJoinFromRuns",
        ),
        (
            "SELECT ?x WHERE { ex:root ex:k* ?x }",
            "desc:frontier levels expanded by index sweeps",
        ),
        (
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 5",
            "desc:numeric prefilter",
        ),
        (
            "SELECT * WHERE { ?a ex:org ?o . ?b ex:org ?o }",
            "MergeJoin",
        ),
        (
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 100) } ORDER BY ?v LIMIT 5",
            "IndexTopK",
        ),
    ] {
        // the data is too small for the ordered scan to pay off
        super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(op == "IndexTopK"));
        let text = format!("{PREFIXES}{q}");
        let full = query(s.snapshot(), &text, &budget(None)).unwrap();
        let taken = match op.strip_prefix("desc:") {
            Some(d) => has_desc(full.plan(), d),
            None => has_op(full.plan(), op),
        };
        assert!(taken, "{q}: plan lacks {op}: {:#?}", full.plan());
        let peak = full.mem_peak_bytes;
        assert!(peak > 0, "{q}");
        let exact =
            query(s.snapshot(), &text, &budget(Some(peak))).unwrap_or_else(|e| panic!("{q}: {e}"));
        // Decoding application copies is charged under the result's own memory
        // limit, so the run at exactly its execution peak is compared by its ids.
        assert_eq!(id_solutions(&exact), id_solutions(&full), "{q}");
        assert_eq!(exact.mem_peak_bytes, peak, "{q}");
        match query(s.snapshot(), &text, &budget(Some(peak - 1))) {
            Err(crate::Error::BudgetExceeded(b)) => {
                assert_eq!(b.kind, crate::BudgetKind::Memory, "{q}");
                assert_eq!(b.limit, peak - 1, "{q}");
                assert!(b.requested >= peak, "{q}");
            }
            r => panic!("{q}: {:?}", r.map(|r| r.len())),
        }
    }
    super::plan::FORCE_ORDERED_TOPK.with(|f| f.set(false));
}

// ------------------------------------------------------------ numeric column ------

/// Rows as exact RDF terms, in result order.
fn ordered(r: &QueryResult) -> Vec<String> {
    r.test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// The rows of `q` read through a streaming cursor with small batches, in order.
fn streamed(s: &Store, q: &str) -> Vec<String> {
    let mut c = super::cursor::select_cursor(
        s.snapshot(),
        &format!("{PREFIXES}{q}"),
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
        &super::cursor::CursorOptions {
            batch_rows: 97,
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("{q}: {e}"));
    let mut out = Vec::new();
    while let Some(b) = c.next_batch().unwrap() {
        for i in 0..b.len() {
            out.push(
                b.row(i)
                    .unwrap()
                    .values()
                    .to_vec()
                    .into_iter()
                    .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    }
    out
}

fn numeric_column_queries() -> Vec<String> {
    let mut q = Vec::new();
    let thresholds = THRESHOLDS.iter().copied().chain([
        "48",
        "48.5",
        "\"48.5\"^^xsd:float",
        "\"48.50\"^^xsd:float",
        "\"0048.5\"^^xsd:float",
        "\"-0\"^^xsd:float",
        "\"-INF\"^^xsd:float",
        "9007199254740993",
        "\"9007199254740993\"^^xsd:long",
        "\"288230376151711744\"^^xsd:decimal",
        "1e400",
    ]);
    for c in thresholds {
        for op in [">", ">=", "<", "<=", "="] {
            q.push(format!(
                "SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER(?v {op} {c}) }}"
            ));
            q.push(format!(
                "SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER({c} {op} ?v) }}"
            ));
        }
    }
    q.extend(
        [
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 48 && ?v < 49) }",
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > -1 && ?v <= 1.5 && ?v != 0) }",
            "SELECT ?s WHERE { ?s ex:lat ?a ; ex:long ?b FILTER(?a > 48 && ?a < 49 && ?b > 2 && ?b < 3) }",
            "SELECT (COUNT(*) AS ?n) WHERE { ?s ex:lat ?a ; ex:long ?b FILTER(?a > 48.0 && ?a < 49.0 && ?b > 2.0 && ?b < 3.0) }",
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(isNumeric(?v)) } ORDER BY ?v ?s",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) ?s",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY ?v LIMIT 25",
            "SELECT ?s ?v WHERE { ?s ex:v ?v } ORDER BY DESC(?v) LIMIT 25",
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(?v > 10) } ORDER BY ?v LIMIT 25",
            "SELECT ?s ?a WHERE { ?s ex:lat ?a } ORDER BY DESC(?a) ?s LIMIT 30",
            "SELECT (SUM(?v) AS ?x) (MIN(?v) AS ?y) (MAX(?v) AS ?z) (COUNT(?v) AS ?n) WHERE { ?s ex:v ?v FILTER(isNumeric(?v) && ?v > -1000 && ?v < 1000) }",
            "SELECT (AVG(?a) AS ?x) (SUM(?b) AS ?y) WHERE { ?s ex:lat ?a ; ex:long ?b }",
            "SELECT ?s ?w WHERE { ?s ex:v ?v BIND(?v * 2 AS ?w) FILTER(?w > 3) }",
            "SELECT ?s WHERE { ?s ex:v ?v FILTER(?v + 1 > 10 || ?v = 0) }",
            "SELECT ?s WHERE { ?s ex:v ?v FILTER(?v IN (48.5, 7, \"NaN\"^^xsd:double)) }",
            "SELECT ?s WHERE { ?s ex:v ?v FILTER(!(?v < 5)) }",
            "SELECT ?v (COUNT(?s) AS ?n) WHERE { ?s ex:v ?v FILTER(?v >= 0) } GROUP BY ?v",
            "SELECT ?s (STR(?v) AS ?t) (DATATYPE(?v) AS ?d) WHERE { ?s ex:v ?v FILTER(?v > 100) }",
        ]
        .map(String::from),
    );
    q
}

/// FILTERs, ORDER BY, aggregates and expressions over numeric literals give the same
/// answers, in the same order, with the numeric column and without it (decoding every
/// key), eager and streamed, on edge values: NaN, infinities, signed zeros, huge
/// decimals, integers past 2^53 and past `i64`, ill-typed numbers, mixed datatypes and
/// strings that look like numbers.
#[test]
fn the_numeric_column_answers_as_decoding_does() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    let mut values = mixed_values();
    values.extend(
        crate::vocab::numeric::tests::edge_literals()
            .iter()
            .map(|t| t.to_string()),
    );
    for (i, v) in values.iter().enumerate() {
        ttl.push_str(&format!("ex:s{i} ex:v {v} .\n"));
    }
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for i in 0..6000 {
        let (a, b) = (next(), next());
        // non-canonical floats like DBpedia's coordinates
        let lat = format!("{}.{:04}0", 40 + a % 15, a % 10_000);
        let long = format!("{}.{:04}", (b % 12) as i64 - 4, b % 10_000);
        ttl.push_str(&format!(
            "ex:p{i} ex:lat \"{lat}\"^^xsd:float ; ex:long \"{long}\"^^xsd:float .\n"
        ));
        let v = match a % 5 {
            0 => format!("\"{}\"^^xsd:int", (b % 2000) as i64 - 1000),
            1 => format!("\"{}.{}0\"^^xsd:decimal", b % 100, a % 1000),
            2 => format!("\"0{}\"^^xsd:integer", b % 500),
            3 => format!("\"{}e-1\"^^xsd:double", b % 1000),
            _ => format!("\"{}.{}\"^^xsd:float", b % 100, a % 100),
        };
        ttl.push_str(&format!("ex:n{i} ex:v {v} .\n"));
    }
    let queries = numeric_column_queries();
    let answers = |s: &Store| -> Vec<(Vec<String>, Vec<String>)> {
        queries
            .iter()
            .map(|q| {
                let eager = run(s, q, Optimizations::ALL);
                let streamed = streamed(s, q);
                let mut eager = ordered(&eager);
                let mut streamed = streamed;
                if !q.contains("ORDER BY") {
                    eager.sort();
                    streamed.sort();
                }
                (eager, streamed)
            })
            .collect()
    };
    let with = {
        let s = Store::open(&root, crate::store::flat_options()).unwrap();
        load(&s, &ttl, RdfFormat::Turtle);
        // numbers added by an update are delta terms, decoded from `delta.vocab`
        update(
            &s,
            "INSERT DATA { ex:d1 ex:v \"48.25\"^^xsd:float . ex:d2 ex:v \"0049\"^^xsd:int . \
             ex:d3 ex:v \"48.5\"^^xsd:decimal . ex:d4 ex:v \"NaN\"^^xsd:float . \
             ex:d5 ex:v \"48.75x\"^^xsd:float . ex:d6 ex:lat \"48.5\"^^xsd:float ; \
             ex:long \"2.50\"^^xsd:float }",
        );
        let snap = s.snapshot();
        let num = snap.generation.vocab.numeric().expect("a numeric column");
        assert!(num.count() > 10_000, "{}", num.count());
        answers(&s)
    };
    // the same store without its column decodes every number from its key
    let mut removed = 0;
    for e in std::fs::read_dir(&root).unwrap() {
        let p = e.unwrap().path().join(crate::vocab::numeric::FILE);
        if p.exists() {
            std::fs::remove_file(p).unwrap();
            removed += 1;
        }
    }
    assert_eq!(removed, 1);
    let s = Store::open(&root, crate::store::flat_options()).unwrap();
    assert!(s.snapshot().generation.vocab.numeric().is_none());
    let without = answers(&s);
    let mut nonempty = 0;
    for ((q, a), b) in queries.iter().zip(&with).zip(&without) {
        assert_eq!(a.0, b.0, "eager: {q}");
        assert_eq!(a.1, b.1, "streamed: {q}");
        assert_eq!(a.0.len(), a.1.len(), "eager and streamed: {q}");
        nonempty += !a.0.is_empty() as usize;
    }
    assert!(
        nonempty * 4 > queries.len() * 3,
        "{nonempty} of {}",
        queries.len()
    );
    // the column, added back
    assert!(s.add_numeric_column().unwrap().unwrap() > 10_000);
    drop(s);
    let s = Store::open(&root, crate::store::flat_options()).unwrap();
    assert!(s.snapshot().generation.vocab.numeric().is_some());
    assert_eq!(answers(&s), with);
}

mod cold_reads {
    use super::*;

    fn people(n: usize) -> String {
        let mut t = String::new();
        for i in 0..n {
            t.push_str(&format!(
                "<http://ex.org/p{i}> <http://ex.org/worksFor> <http://ex.org/org{}> .\n\
                 <http://ex.org/p{i}> <http://ex.org/name> \"person {i}\" .\n\
                 <http://ex.org/p{i}> <http://ex.org/age> \"{}\"^^<http://www.w3.org/2001/XMLSchema#int> .\n",
                i % 5,
                20 + i % 40
            ));
        }
        t
    }

    /// The read-path switches change how a cold server reads, never what a query answers.
    #[test]
    fn the_read_ahead_switches_leave_answers_alone() {
        let s = Store::in_memory(StoreOptions::default());
        load(&s, &people(3000), RdfFormat::NTriples);
        let q = "SELECT ?p ?n ?a WHERE { ?p ex:worksFor <http://ex.org/org3> ; ex:name ?n ; ex:age ?a } \
                 ORDER BY ?p";
        let on = run(&s, q, Optimizations::ALL);
        let off = run(
            &s,
            q,
            Optimizations {
                prefetch_constants: false,
                prefetch_terms: false,
                prefetch_first_scan: false,
                parallel_decode: false,
                ..Optimizations::ALL
            },
        );
        assert_eq!(solutions(&on), solutions(&off));
        assert_eq!(on.len(), 600);
    }

    /// A FILTER over a small table asks for the numeric column's pages without reading
    /// the values or building a result (spec X07 §9, gate 4).
    #[test]
    fn a_small_filter_hints_numeric_pages_without_reading_values() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut ttl = String::from(
            "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
        );
        for i in 0..100 {
            ttl.push_str(&format!("ex:n{i} ex:w \"{i}.25\"^^xsd:float .\n"));
        }
        load(&s, &ttl, RdfFormat::Turtle);
        assert!(s.snapshot().generation.vocab.numeric().is_some());
        let q = "SELECT ?s WHERE { ?s ex:w ?v FILTER(?v * 2 > 100) }";
        let calls = || crate::vocab::numeric::GET_MANY_CALLS.with(|n| n.get());
        // the expression itself reads the values (once, then from its cache), prefetch or not
        let off = Optimizations {
            prefetch_terms: false,
            ..Optimizations::ALL
        };
        let before = calls();
        assert_eq!(run(&s, q, off).len(), 50);
        let without = calls() - before;
        for _ in 0..2 {
            let before = calls();
            assert_eq!(run(&s, q, Optimizations::ALL).len(), 50);
            assert!(calls() - before <= without, "the prefetch read the values");
        }
    }

    /// A query's reads are counted: the columns it decoded. The counters are process-wide
    /// and `io_stats` starts from them only under a profile, so the check runs alone in a
    /// child process with a profile alive.
    #[test]
    fn a_query_counts_the_columns_it_decodes() {
        const CHILD: &str = "SPARKLES_IO_COUNT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sparql::opt_tests::cold_reads::a_query_counts_the_columns_it_decodes",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let s = Store::in_memory(StoreOptions::default());
        load(&s, &people(2000), RdfFormat::NTriples);
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let q = format!("{PREFIXES}SELECT ?p WHERE {{ ?p ex:worksFor <http://ex.org/org1> }}");
        let _profile = crate::ioacct::Profile::start();
        let before = crate::ioacct::IoSnapshot::now();
        let r = query(s.snapshot(), &q, &opts).unwrap();
        assert_eq!(r.len(), 400);
        let io = r.test_context().io_stats();
        assert!(io.columns_decoded() > 0, "{io:?}");
        assert_eq!(
            io.columns_decoded(),
            crate::ioacct::IoSnapshot::now()
                .since(&before)
                .columns_decoded()
        );
    }
}

// ------------------------------------------------------------ probed OPTIONAL ------

/// 8,000 reviews with optional ratings, a few of them for one product.
fn review_store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..8_000 {
        ttl.push_str(&format!("ex:r{i} ex:for ex:p{} .\n", i % 2_000));
        if i % 3 != 0 {
            ttl.push_str(&format!("ex:r{i} ex:rating {} .\n", i % 10));
        }
        if i % 4 == 0 {
            // a review with two values of one rating
            ttl.push_str(&format!("ex:r{i} ex:rating {} .\n", i % 7 + 100));
        }
        ttl.push_str(&format!("ex:r{i} ex:title \"t{i}\" .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    s
}

#[test]
fn optional_probes_the_pattern_for_a_small_left_side() {
    let s = review_store();
    for text in [
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 OPTIONAL { ?r ex:rating ?x } }",
        "SELECT ?r ?t ?x WHERE { ?r ex:for ex:p7 ; ex:title ?t OPTIONAL { ?r ex:rating ?x } }",
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 OPTIONAL { ?r ex:rating ?x FILTER(?x > 3) } }",
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 OPTIONAL { ?r ex:rating ?x } FILTER(!BOUND(?x) || ?x < 100) }",
        "SELECT ?r ?x ?y WHERE { ?r ex:for ex:p7 OPTIONAL { ?r ex:rating ?x } OPTIONAL { ?r ex:rating ?y } }",
        "SELECT ?r ?x WHERE { ?r ex:for ?p VALUES ?p { ex:p7 ex:p8 ex:p1999 } OPTIONAL { ?r ex:rating ?x } }",
    ] {
        same_answer(&s, text, "desc:probed for the left side's keys");
    }
}

#[test]
fn optional_reads_the_pattern_for_a_large_left_side() {
    let s = review_store();
    let r = run(
        &s,
        "SELECT ?r ?x WHERE { ?r ex:for ?p OPTIONAL { ?r ex:rating ?x } }",
        Optimizations::ALL,
    );
    assert!(!has_desc(r.plan(), "probed for the left side's keys"));
    same_rows(
        &s,
        "SELECT ?r ?x WHERE { ?r ex:for ?p OPTIONAL { ?r ex:rating ?x } }",
    );
}

#[test]
fn optional_probe_reads_changed_rows() {
    let s = review_store();
    update(
        &s,
        "DELETE DATA { ex:r7 ex:rating 7 } ; INSERT DATA { ex:r7 ex:rating 42 . ex:r2007 ex:rating 43 . ex:new ex:for ex:p7 . ex:new ex:rating 44 }",
    );
    let rows = same_answer(
        &s,
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 OPTIONAL { ?r ex:rating ?x } }",
        "desc:probed for the left side's keys",
    );
    assert!(rows.iter().any(|r| r.contains("\"42\"")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("\"43\"")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("\"44\"")), "{rows:?}");
    assert!(
        !rows
            .iter()
            .any(|r| r.starts_with("<http://ex.org/r7>") && r.contains("\"7\"")),
        "{rows:?}"
    );
}

/// A left side that leaves the key unbound in a row reads the whole pattern.
#[test]
fn optional_with_an_unbound_left_key_reads_the_pattern() {
    let s = review_store();
    let text = "SELECT ?r ?x WHERE { { ?r ex:for ex:p7 } UNION { BIND(1 AS ?one) } OPTIONAL { ?r ex:rating ?x } }";
    let r = run(&s, text, Optimizations::ALL);
    assert!(!has_desc(r.plan(), "probed for the left side's keys"));
    same_rows(&s, text);
}

/// An empty left side, sorted on the key, still decides whether to probe.
#[test]
fn optional_with_an_empty_sorted_left_side() {
    let s = review_store();
    for text in [
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 FILTER(?r = ex:none) OPTIONAL { ?r ex:rating ?x } }",
        "SELECT ?r ?x WHERE { ?r ex:for ex:none OPTIONAL { ?r ex:rating ?x } }",
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 . ?r ex:for ex:p8 OPTIONAL { ?r ex:rating ?x } }",
        "SELECT ?r ?x WHERE { ?r ex:for ex:p7 FILTER(STRLEN(STR(?r)) > 100) OPTIONAL { ?r ex:rating ?x } }",
    ] {
        assert!(same_rows(&s, text).is_empty(), "{text}");
    }
}

// ---------------------------------------------------- comparisons decided on ids ------

/// Dates and dateTimes with and without timezones, non-canonical and invalid forms, and
/// other kinds of value, in an object column that the filters do not scan in order.
#[test]
fn calendar_comparisons_match_the_generic_filter() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    let tzs = ["", "Z", "+14:00", "-14:00", "+05:30", "-09:00"];
    for i in 0..6_000i64 {
        let day = i % 120;
        let (m, d) = (1 + day / 28, 1 + day % 28);
        let tz = tzs[(i % 6) as usize];
        let v = match i % 9 {
            0..=3 => format!("\"2008-{m:02}-{d:02}{tz}\"^^xsd:date"),
            4 | 5 => format!(
                "\"2008-{m:02}-{d:02}T{:02}:30:00{tz}\"^^xsd:dateTime",
                i % 24
            ),
            6 => format!("\"2008-{m}-{d}\"^^xsd:date"),
            7 => format!("{}", 20080000 + day),
            _ => format!("\"2008-{m:02}-{d:02}\""),
        };
        ttl.push_str(&format!("ex:s{i} ex:d {v} .\n"));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    for (lo, hi) in [
        ("\"2008-02-29\"^^xsd:date", "\"2008-03-28\"^^xsd:date"),
        (
            "\"2008-02-01Z\"^^xsd:date",
            "\"2008-02-03+14:00\"^^xsd:date",
        ),
        (
            "\"2008-01-10T00:00:00\"^^xsd:dateTime",
            "\"2008-04-01T12:00:00-05:00\"^^xsd:dateTime",
        ),
    ] {
        for text in [
            format!(
                "SELECT ?s ?d WHERE {{ ?s ex:d ?d BIND(?d AS ?e) FILTER(?e >= {lo} && ?e < {hi}) }}"
            ),
            format!(
                "SELECT ?s ?d WHERE {{ ?s ex:d ?d BIND(?d AS ?e) FILTER(?e > {lo}) FILTER(?e <= {hi}) }}"
            ),
            format!("SELECT ?s ?d WHERE {{ ?s ex:d ?d BIND(?d AS ?e) FILTER({lo} < ?e) }}"),
            format!("SELECT ?s ?d WHERE {{ ?s ex:d ?d BIND(?d AS ?e) FILTER(?e = {lo}) }}"),
            format!(
                "SELECT ?s ?d WHERE {{ ?s ex:d ?d BIND(?d AS ?e) FILTER(?e < {hi} && STRLEN(STR(?e)) > 10) }}"
            ),
        ] {
            same_answer(&s, &text, "desc:decided on ids");
        }
        // a date and a number: no rule decides both
        same_rows(
            &s,
            &format!(
                "SELECT ?s ?d WHERE {{ ?s ex:d ?d BIND(?d AS ?e) FILTER(?e >= {lo} && ?e < 20080050) }}"
            ),
        );
    }
    let r = run(
        &s,
        "SELECT ?s WHERE { ?s ex:d ?d FILTER(?d >= \"2008-02-29\"^^xsd:date) }",
        Optimizations::ALL,
    );
    assert!(!r.test_application_rows().is_empty());
}

#[test]
fn numeric_comparisons_on_an_unordered_column_match_the_generic_filter() {
    let s = range_store();
    for t in THRESHOLDS {
        same_rows(
            s,
            &format!(
                "SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER(STRSTARTS(STR(?s), \"http\") && ?v >= {t} && ?v != 3) }} ORDER BY ?s"
            ),
        );
        same_rows(
            s,
            &format!("SELECT ?s ?w WHERE {{ ?s ex:v ?v BIND(?v * 2 AS ?w) FILTER(?w < {t}) }}"),
        );
    }
}

// ------------------------------------------------------------ bound ORDER BY keys ------

#[test]
fn order_keys_equal_to_a_select_expression_order_by_its_variable() {
    let s = range_store();
    for text in [
        "SELECT ?s (?v * 2 AS ?w) WHERE { ?s ex:v ?v } ORDER BY DESC(?v * 2) ?s LIMIT 7",
        "SELECT ?s ?w WHERE { ?s ex:v ?v BIND(xsd:float(?v) / 3 AS ?w) } ORDER BY ?s DESC(xsd:float(?v) / 3) LIMIT 7",
        "SELECT ?s (STR(?v) AS ?w) WHERE { ?s ex:v ?v } ORDER BY STR(?v) ?s OFFSET 3 LIMIT 5",
        "SELECT ?s (?v * 2 AS ?w) WHERE { ?s ex:v ?v FILTER(?v < 10) } ORDER BY (?v * 2) ?s",
    ] {
        let a = run(s, text, Optimizations::ALL);
        let b = run(s, text, Optimizations::NONE);
        // ordered results: the rows must also come in the same order
        let rows = |r: &QueryResult| -> Vec<String> {
            r.test_application_rows()
                .into_iter()
                .map(|row| format!("{row:?}"))
                .collect()
        };
        assert_eq!(rows(&a), rows(&b), "{text}");
        assert!(has_desc(a.plan(), "(?w)"), "{text}: {:#?}", a.plan());
        assert!(!has_desc(b.plan(), "(?w)"), "{text}");
    }
    // a random value is evaluated again
    let r = run(
        s,
        "SELECT ?s (RAND() * ?v AS ?w) WHERE { ?s ex:v ?v } ORDER BY (RAND() * ?v) LIMIT 2",
        Optimizations::ALL,
    );
    assert!(!has_desc(r.plan(), "(?w)"));
}

/// A later BIND gives a variable of the expression another value at the ORDER BY.
#[test]
fn order_keys_reading_a_later_binding_are_evaluated_again() {
    let s = Store::in_memory(StoreOptions::default());
    for text in [
        "SELECT ?i WHERE { VALUES ?i { 1 2 } BIND(COALESCE(?x, ?i) AS ?sort) BIND(-?i AS ?x) } ORDER BY COALESCE(?x, ?i)",
        "SELECT ?i WHERE { VALUES ?i { 1 2 } BIND(COALESCE(?x, ?i) AS ?sort) BIND(-?i AS ?x) } ORDER BY COALESCE(?x, ?i) LIMIT 1",
    ] {
        let a = run(&s, text, Optimizations::ALL);
        let rows: Vec<String> = a
            .test_application_rows()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect();
        assert!(rows[0].contains("\"2\""), "{text}: {rows:?}");
        assert!(!has_desc(a.plan(), "(?sort)"), "{text}");
    }
}

/// An initial binding of a BIND's variable substitutes a constant for it, so the ORDER
/// BY key keeps its expression.
#[test]
fn order_keys_skip_a_bind_whose_variable_is_initially_bound() {
    let s = Store::in_memory(StoreOptions::default());
    let text = format!(
        "{PREFIXES}SELECT ?i WHERE {{ VALUES ?i {{ 1 2 }} BIND(-?i AS ?sort) }} ORDER BY (-?i) LIMIT 1"
    );
    let opts = |opt| QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        initial_bindings: vec![("sort".into(), oxrdf::Literal::from(0).into())],
        ..Default::default()
    };
    let a = query(s.snapshot(), &text, &opts(Optimizations::ALL)).unwrap();
    let b = query(s.snapshot(), &text, &opts(Optimizations::NONE)).unwrap();
    let rows = |r: &QueryResult| -> Vec<String> {
        r.test_application_rows()
            .into_iter()
            .map(|row| format!("{row:?}"))
            .collect()
    };
    assert_eq!(rows(&a), rows(&b));
    assert!(rows(&a)[0].contains("\"2\""), "{:?}", rows(&a));
}

#[test]
fn numeric_top_k_prefilter_keeps_the_exact_decimal_winner() {
    let with = Optimizations {
        ordered_topk: false,
        topk_heap: false,
        ..Optimizations::ALL
    };
    let without = Optimizations {
        topk_prefilter: false,
        ..with
    };
    for (sign, order) in [("", "DESC(?v)"), ("-", "ASC(?v)")] {
        let s = Store::in_memory(StoreOptions::default());
        update(
            &s,
            &format!(
                "INSERT DATA {{ ex:double ex:v \"{sign}26772049.014582634\"^^<http://www.w3.org/2001/XMLSchema#double> .
                 ex:decimal ex:v {sign}26772049.014582634 .
                 ex:z1 ex:v 0 . ex:z2 ex:v 0 . ex:z3 ex:v 0 .
                 ex:z4 ex:v 0 . ex:z5 ex:v 0 . ex:z6 ex:v 0 }}"
            ),
        );
        let q = format!("SELECT ?s WHERE {{ ?s ex:v ?v }} ORDER BY {order} LIMIT 1");
        let fast = run(&s, &q, with);
        let slow = run(&s, &q, without);
        assert!(has_desc(fast.plan(), "numeric prefilter"), "{q}");
        assert_eq!(
            fast.test_application_rows(),
            slow.test_application_rows(),
            "{q}"
        );
        assert_eq!(solutions(&fast), ["<http://ex.org/decimal>"]);
    }
}

/// Only switch the group implementation. SAMPLE and GROUP_CONCAT must see
/// the same sequence, and the Rows arm must remain an independent oracle.
#[test]
fn aggregate_error_policies_match_the_rows_oracle() {
    let store = Store::in_memory(StoreOptions::default());
    for policy in [
        AggregateErrors::Jena,
        AggregateErrors::Sparkles,
        AggregateErrors::Spec,
    ] {
        for values in [
            "(UNDEF 0) (1 0) (3 1) (3 1) (3 2) (1 1) (8 1) (UNDEF 1)",
            "(UNDEF 1) (4 0) (4 0)",
            "",
        ] {
            let q = format!(
                r#"SELECT (COUNT(*) AS ?n) (COUNT(DISTINCT *) AS ?rows)
                (COUNT(DISTINCT ?x / ?d) AS ?c)
                (MIN(?x / ?d) AS ?lo) (MAX(DISTINCT ?x / ?d) AS ?hi)
                (SAMPLE(?x / ?d) AS ?first) (SAMPLE(DISTINCT ?x) AS ?sample)
                (GROUP_CONCAT(?x ; SEPARATOR="::") AS ?all)
                (GROUP_CONCAT(DISTINCT STR(?x / ?d) ; SEPARATOR="::") AS ?unique)
                WHERE {{ VALUES (?x ?d) {{ {values} }} }}"#
            );
            let execute = |incremental_group| {
                let options = QueryOptions {
                    aggregate_errors: Some(policy),
                    optimizations: Some(Optimizations {
                        incremental_group,
                        ..Optimizations::ALL
                    }),
                    no_cache: true,
                    ..Default::default()
                };
                let result = query(store.snapshot(), &q, &options).unwrap();
                assert_eq!(
                    has_desc(result.plan(), "[incremental]"),
                    incremental_group,
                    "{policy:?} {q}"
                );
                assert_eq!(result.len(), 1);
                result.test_application_rows()
            };
            assert_eq!(execute(true), execute(false), "{policy:?} {q}");
        }
    }
}
