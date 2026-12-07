//! Executor fast paths for counts and for groupings below a top-k. Each is compared with
//! the plan it replaces, switched off for the test, and with the reference evaluator.

use super::exec::{
    COUNT_JOIN_STREAM_OFF, COUNTED_BIND_OFF, DEFERRED_TOPK_OFF, REACH_COUNT_OFF, REACH_DENSE_OFF,
};
use super::opt_tests::{has_desc, has_op, load, same_as_reference_on};
use super::*;
use crate::io::RdfFormat;
use crate::store::{Store, StoreOptions};
use std::cell::Cell;
use std::thread::LocalKey;

const PREFIXES: &str = "PREFIX ex: <http://example.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

type Switch = &'static LocalKey<Cell<bool>>;

/// The answer to `text` with `switch` set to `off`, rows in order, with its plan.
fn answer(
    s: &Store,
    text: &str,
    switch: Switch,
    off: bool,
    o: &QueryOptions,
) -> Result<(Vec<String>, QueryResult)> {
    switch.with(|c| c.set(off));
    let r = query(s.snapshot(), &format!("{PREFIXES}{text}"), o);
    switch.with(|c| c.set(false));
    let r = r?;
    Ok((result_rows(&r), r))
}

/// The answer to `text` with the optimization behind `switch` and without it, which must
/// be equal row for row (`ordered`) or as multisets, and the reference evaluator's. The
/// optimized plan must mention `note` when it is given.
fn same(s: &Store, text: &str, switch: Switch, note: Option<&str>, ordered: bool) -> Vec<String> {
    let o = opts();
    let (mut on, r) = answer(s, text, switch, false, &o).unwrap_or_else(|e| panic!("{text}: {e}"));
    let (mut off, r_off) =
        answer(s, text, switch, true, &o).unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(note) = note {
        assert!(
            has_desc(r.plan(), note),
            "{text}: no {note:?} in {:#?}",
            r.plan()
        );
        assert!(
            !has_desc(r_off.plan(), note),
            "{text}: {note:?} while switched off"
        );
    }
    if !ordered {
        on.sort();
        off.sort();
    }
    assert_eq!(on, off, "{text}");
    same_as_reference_on(&s.snapshot(), &format!("{PREFIXES}{text}"), &r);
    on
}

fn opts() -> QueryOptions {
    QueryOptions {
        no_cache: true,
        ..Default::default()
    }
}

fn result_rows(r: &QueryResult) -> Vec<String> {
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

fn store_of(text: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, text, RdfFormat::TriG);
    s
}

fn apply(s: &Store, text: &str) {
    super::update::update(s, &format!("{PREFIXES}{text}"), &QueryOptions::default()).unwrap();
}

// ------------------------------------------------------------- reachability counts ----

/// A chain long enough for the visited set to move to its bitmap, which closes into a
/// cycle back to its start, with branches, a literal, a blank node and a named graph.
fn reach_store() -> Store {
    let mut t = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..6000 {
        t.push_str(&format!("ex:n{i} ex:p ex:n{} .\n", (i + 1) % 6000));
        if i % 7 == 0 {
            t.push_str(&format!("ex:n{i} ex:q ex:m{} .\n", i % 50));
            t.push_str(&format!("ex:m{} ex:p ex:n{} .\n", i % 50, (i * 3) % 6000));
        }
    }
    t.push_str("ex:x ex:p ex:x .\n");
    t.push_str("ex:n10 ex:p \"literal\" .\nex:n20 ex:p _:b .\n_:b ex:p ex:n30 .\n");
    t.push_str("ex:g { ex:a ex:p ex:b . ex:b ex:p ex:c . ex:c ex:p ex:a . ex:c ex:p ex:d }\n");
    let s = store_of(&t);
    // cut the chain, so ex:n0 reaches ex:n4999 at most through ex:p
    apply(&s, "DELETE DATA { ex:n4999 ex:p ex:n5000 }");
    s
}

const REACH_NOTE: &str = "[reached nodes counted as the walk found them]";

const REACH_QUERIES: &[&str] = &[
    "SELECT (COUNT(*) AS ?c) WHERE { ex:n0 ex:p* ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:n0 ex:p+ ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:n5000 ex:p+ ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:n4000 ex:p+ ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ?x ex:p* ex:n3000 }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:n3000 ^ex:p+ ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:n0 (ex:p|ex:q)* ?x }",
    "SELECT (COUNT(?x) AS ?c) WHERE { ex:n0 ex:p* ?x }",
    "SELECT (COUNT(DISTINCT ?x) AS ?c) WHERE { ex:n0 ex:p+ ?x }",
    // a cycle of one: the start is reached once, after one step
    "SELECT (COUNT(*) AS ?c) WHERE { ex:x ex:p+ ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:x ex:p* ?x }",
    // zero steps from a node without edges, and none from a node not in the data
    "SELECT (COUNT(*) AS ?c) WHERE { ex:d ex:p* ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:nowhere ex:p* ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { ex:nowhere ex:p+ ?x }",
    "SELECT (COUNT(*) AS ?c) WHERE { GRAPH ex:g { ex:a ex:p+ ?x } }",
    "SELECT (COUNT(*) AS ?c) WHERE { GRAPH ex:g { ex:a ex:p* ?x } }",
];

/// The fused count gives the count of the path's rows from either end, through cycles,
/// alternatives, inverse steps, zero-length paths, literals, blank nodes and a named
/// graph, with and without the bitmap.
#[test]
fn reach_count_equals_counted_rows() {
    let s = reach_store();
    let mut counts = Vec::new();
    for q in REACH_QUERIES {
        let rows = same(&s, q, &REACH_COUNT_OFF, Some(REACH_NOTE), true);
        REACH_DENSE_OFF.with(|c| c.set(true));
        let sparse = same(&s, q, &REACH_COUNT_OFF, Some(REACH_NOTE), true);
        REACH_DENSE_OFF.with(|c| c.set(false));
        assert_eq!(rows, sparse, "{q}");
        counts.push(rows[0].clone());
    }
    let int = |n: usize| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
    // ex:n0 to ex:n4999, the literal and the blank node, where the cut chain no longer
    // leads back to ex:n0 after one step or more
    assert_eq!(counts[0], int(5002));
    assert_eq!(counts[1], int(5001));
    assert_eq!(counts[9], int(1));
    assert_eq!(counts[10], int(1));
    assert_eq!(counts[11], int(1));
    assert_eq!(counts[12], int(1));
    assert_eq!(counts[13], int(0));
    assert_eq!(counts[14], int(4));
    assert_eq!(counts[15], int(4));
}

/// Shapes the fused count does not take still answer as before: a path between two
/// variables, a grouped count, a count with another aggregate and a range path.
#[test]
fn reach_count_leaves_other_shapes() {
    let s = reach_store();
    for q in [
        "SELECT (COUNT(*) AS ?c) WHERE { ?a ex:p ?x . ex:n0 ex:p* ?x }",
        "SELECT ?x (COUNT(*) AS ?c) WHERE { ex:n0 ex:p* ?x } GROUP BY ?x LIMIT 3",
        "SELECT (COUNT(*) AS ?c) (SAMPLE(?x) AS ?s) WHERE { ex:a ex:p* ?x FILTER(?x = ex:a) }",
        "SELECT (SUM(1) AS ?c) WHERE { ex:n0 ex:p* ?x }",
        "SELECT (COUNT(*) AS ?c) WHERE { ex:n0 ex:p? ?x }",
    ] {
        let (rows, r) = answer(&s, q, &REACH_COUNT_OFF, false, &opts()).unwrap();
        assert!(!has_desc(r.plan(), REACH_NOTE), "{q}");
        let (off, _) = answer(&s, q, &REACH_COUNT_OFF, true, &opts()).unwrap();
        assert_eq!(rows, off, "{q}");
    }
}

/// Nodes added by an update carry delta ids, which stay in the hash set beside the
/// bitmap of the base vocabulary.
#[test]
fn reach_count_reads_delta_nodes() {
    let s = reach_store();
    apply(
        &s,
        "INSERT DATA { ex:n4999 ex:p ex:new1 . ex:new1 ex:p ex:new2 . ex:new2 ex:p ex:n2 . \
         ex:new2 ex:p ex:new3 . ex:n100 ex:p ex:new3 }",
    );
    apply(&s, "DELETE DATA { ex:n2000 ex:p ex:n2001 }");
    for q in REACH_QUERIES {
        let rows = same(&s, q, &REACH_COUNT_OFF, Some(REACH_NOTE), true);
        REACH_DENSE_OFF.with(|c| c.set(true));
        assert_eq!(rows, same(&s, q, &REACH_COUNT_OFF, None, true), "{q}");
        REACH_DENSE_OFF.with(|c| c.set(false));
    }
}

/// Under a memory budget too small for the walk, the fused count fails as the budget
/// says, and never answers differently; a cancelled query stops.
#[test]
fn reach_count_respects_budget_and_cancellation() {
    let s = reach_store();
    let q = "SELECT (COUNT(*) AS ?c) WHERE { ex:n0 ex:p* ?x }";
    let (expected, _) = answer(&s, q, &REACH_COUNT_OFF, true, &opts()).unwrap();
    for limit in [16 << 10, 64 << 10, 256 << 10, 1 << 20, 16 << 20] {
        let o = QueryOptions {
            max_memory_bytes: Some(limit),
            ..opts()
        };
        match answer(&s, q, &REACH_COUNT_OFF, false, &o) {
            Ok((rows, _)) => assert_eq!(rows, expected, "{limit}"),
            Err(crate::Error::BudgetExceeded(_)) => {}
            Err(e) => panic!("{limit}: {e}"),
        }
    }
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let o = QueryOptions {
        cancellation: Some(crate::task::Cancellation::from_flags([cancelled])),
        ..opts()
    };
    assert!(answer(&s, q, &REACH_COUNT_OFF, false, &o).is_err());
}

// ------------------------------------------------------------ count join runs ----

/// Runs longer than a parallel piece of a scan on both sides of the join (a hub with
/// 10,000 objects and a sink with 10,000 subjects), with named graphs, the union graph
/// and updates, and few enough pairs for the reference evaluator.
#[test]
fn streamed_count_join_matches_collected_runs() {
    let mut t = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..10_000 {
        t.push_str(&format!(
            "ex:h ex:knows ex:a{i} .\nex:a{i} ex:knows ex:z .\n"
        ));
        if i % 50 == 0 {
            t.push_str(&format!(
                "ex:g{} {{ ex:a{i} ex:knows ex:a{} }}\n",
                i % 2,
                i + 1
            ));
        }
        // the same long runs in two graphs, whose merge drops the repeats row by row
        if i < 3_000 {
            t.push_str(&format!("ex:g0 {{ ex:k ex:knows ex:a{i} }}\n"));
            t.push_str(&format!("ex:g1 {{ ex:k ex:knows ex:a{i} }}\n"));
        }
        if i < 5 {
            t.push_str(&format!("ex:g{} {{ ex:a{i} ex:knows ex:k }}\n", i % 2));
        }
    }
    t.push_str(
        "ex:z ex:knows ex:h , ex:y .\nex:x ex:knows ex:h .\nex:g0 { ex:h ex:knows ex:a1 }\n",
    );
    let s = store_of(&t);
    let qs = [
        "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:knows ?b . ?b ex:knows ?c }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:x-arq:UnionGraph> { ?a ex:knows ?b . ?b ex:knows ?c } }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ex:g0 { ?a ex:knows ?b . ?b ex:knows ?c } }",
        "SELECT (COUNT(*) AS ?n) FROM ex:g0 FROM ex:g1 WHERE { ?a ex:knows ?b . ?b ex:knows ?c }",
    ];
    let check = |s: &Store| {
        for q in qs {
            same(s, q, &COUNT_JOIN_STREAM_OFF, None, true);
            let (_, r) = answer(s, q, &COUNT_JOIN_STREAM_OFF, false, &opts()).unwrap();
            assert!(has_op(r.plan(), "CountJoinFromRuns"), "{q}");
        }
    };
    check(&s);
    apply(
        &s,
        "INSERT DATA { ex:x ex:knows ex:h2 . ex:h2 ex:knows ex:y . ex:y ex:knows ex:x . ex:z ex:knows ex:a5 }",
    );
    apply(
        &s,
        "DELETE DATA { ex:a12 ex:knows ex:z . ex:h ex:knows ex:a7000 }",
    );
    check(&s);
}

// ------------------------------------------------- grouped BIND counted per value ----

/// Documents with repeating years of several types, some unbound, and some that the
/// expression cannot compute.
fn year_store(docs: usize) -> Store {
    let mut t = String::from(
        "@prefix ex: <http://example.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..docs {
        t.push_str(&format!("ex:d{i} a ex:Doc .\n"));
        let y = match i % 97 {
            0 => continue,
            1 => "\"unknown\"".to_string(),
            2 => format!("\"{}.5\"^^xsd:decimal", 1900 + i % 77),
            3 => format!("\"{}\"^^xsd:double", 1900 + i % 77),
            4 => "\"NaN\"^^xsd:double".to_string(),
            _ => format!("{}", 1900 + (i * 13) % 77),
        };
        t.push_str(&format!("ex:d{i} ex:year {y} .\n"));
    }
    store_of(&t)
}

const BIND_NOTE: &str = "[groups counted once per distinct BIND input]";

/// Groups of a BIND counted per distinct input are those of the bound rows, in the same
/// order of first appearance, with errors and unbound inputs in the unbound group.
#[test]
fn counted_bind_groups_match_bound_rows() {
    let s = year_store(6000);
    for (q, note) in [
        (
            "SELECT ?decade (COUNT(*) AS ?c) WHERE { ?d ex:year ?y BIND(FLOOR(?y / 10) * 10 AS ?decade) } GROUP BY ?decade ORDER BY ?decade",
            true,
        ),
        (
            "SELECT ?decade (COUNT(*) AS ?c) WHERE { ?d ex:year ?y BIND(FLOOR(?y / 10) * 10 AS ?decade) } GROUP BY ?decade",
            true,
        ),
        (
            "SELECT ?k (COUNT(*) AS ?c) (COUNT(*) AS ?c2) WHERE { ?d ex:year ?y BIND(STR(?y) AS ?k) } GROUP BY ?k",
            true,
        ),
        (
            "SELECT ?k (COUNT(*) AS ?c) WHERE { ?d a ex:Doc OPTIONAL { ?d ex:year ?y } BIND(?y + 1 AS ?k) } GROUP BY ?k",
            true,
        ),
        (
            "SELECT ?k (COUNT(*) AS ?c) WHERE { ?d ex:year ?y BIND(?y > 1950 AS ?k) } GROUP BY ?k HAVING (COUNT(*) > 1)",
            true,
        ),
        // not taken: a counted variable, a DISTINCT count, a constant expression and an
        // input whose values hardly repeat
        (
            "SELECT ?decade (COUNT(?y) AS ?c) WHERE { ?d ex:year ?y BIND(FLOOR(?y / 10) AS ?decade) } GROUP BY ?decade",
            false,
        ),
        (
            "SELECT ?decade (COUNT(DISTINCT ?d) AS ?c) WHERE { ?d ex:year ?y BIND(FLOOR(?y / 10) AS ?decade) } GROUP BY ?decade",
            false,
        ),
        (
            "SELECT ?k (COUNT(*) AS ?c) WHERE { ?d ex:year ?y BIND(STR(?d) AS ?k) } GROUP BY ?k ORDER BY ?k LIMIT 5",
            false,
        ),
    ] {
        same(&s, q, &COUNTED_BIND_OFF, note.then_some(BIND_NOTE), true);
        if !note {
            let (_, r) = answer(&s, q, &COUNTED_BIND_OFF, false, &opts()).unwrap();
            assert!(!has_desc(r.plan(), BIND_NOTE), "{q}");
        }
    }
    // an input too small for the expression cache is bound row by row, as before
    let small = year_store(200);
    let q = "SELECT ?decade (COUNT(*) AS ?c) WHERE { ?d ex:year ?y BIND(FLOOR(?y / 10) * 10 AS ?decade) } GROUP BY ?decade";
    same(&small, q, &COUNTED_BIND_OFF, None, true);
}

/// A memory budget too small for the counts leaves the rows to be bound one by one, and
/// a cancelled query stops.
#[test]
fn counted_bind_respects_budget_and_cancellation() {
    let s = year_store(6000);
    let q = "SELECT ?decade (COUNT(*) AS ?c) WHERE { ?d ex:year ?y BIND(FLOOR(?y / 10) * 10 AS ?decade) } GROUP BY ?decade ORDER BY ?decade";
    let (expected, _) = answer(&s, q, &COUNTED_BIND_OFF, true, &opts()).unwrap();
    for limit in [64 << 10, 256 << 10, 1 << 20, 4 << 20, 64 << 20] {
        let o = QueryOptions {
            max_memory_bytes: Some(limit),
            ..opts()
        };
        match answer(&s, q, &COUNTED_BIND_OFF, false, &o) {
            Ok((rows, _)) => assert_eq!(rows, expected, "{limit}"),
            Err(crate::Error::BudgetExceeded(_)) => {}
            Err(e) => panic!("{limit}: {e}"),
        }
    }
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let o = QueryOptions {
        cancellation: Some(crate::task::Cancellation::from_flags([cancelled])),
        ..opts()
    };
    assert!(answer(&s, q, &COUNTED_BIND_OFF, false, &o).is_err());
}

// ---------------------------------------------------------- deferred SUM and AVG ----

/// Many groups of people with ages whose averages repeat without end, ties in the
/// counts, and groups whose ages are a string, NaN, infinities, decimals or missing.
fn avg_store() -> Store {
    let mut t = String::from(
        "@prefix ex: <http://example.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..4000 {
        let o = (i * 7) % 600;
        t.push_str(&format!(
            "ex:p{i} ex:worksFor ex:o{o} ; ex:dept ex:d{} .\n",
            i % 3
        ));
        let age = match o {
            0 => "\"old\"".to_string(),
            1 => "\"NaN\"^^xsd:double".to_string(),
            2 => "\"INF\"^^xsd:double".to_string(),
            3 if i % 2 == 0 => "\"-INF\"^^xsd:double".to_string(),
            4 => format!("{}.25", 20 + i % 13),
            5 => format!("\"{}\"^^xsd:float", 20 + i % 13),
            6 if i % 3 == 0 => continue,
            _ => format!("{}", 20 + (i * 13) % 47),
        };
        t.push_str(&format!("ex:p{i} ex:age {age} .\n"));
    }
    // a few large groups, so the counts are not all tied
    for i in 0..300 {
        t.push_str(&format!(
            "ex:q{i} ex:worksFor ex:o{} ; ex:age {} .\n",
            i % 4,
            30 + i % 11
        ));
    }
    store_of(&t)
}

const DEFER_NOTE: &str = "groups the sort kept]";

/// The kept groups' SUM and AVG are those of the full grouping, in the same rows and
/// order, whatever their numeric types, errors and ties.
#[test]
fn deferred_aggregates_match_full_grouping() {
    let s = avg_store();
    for q in [
        "SELECT ?o (AVG(?a) AS ?avg) (COUNT(?p) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY DESC(?n) ?o LIMIT 10",
        "SELECT ?o (AVG(?a) AS ?avg) (COUNT(?p) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY ?o LIMIT 12",
        "SELECT ?o (AVG(?a) AS ?avg) (SUM(?a) AS ?sum) (COUNT(?p) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY DESC(?n) ?o LIMIT 7 OFFSET 3",
        "SELECT ?o (AVG(DISTINCT ?a) AS ?avg) (COUNT(?p) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY ?n DESC(?o) LIMIT 9",
        "SELECT ?o (SUM(?a) AS ?sum) WHERE { ?p ex:worksFor ?o OPTIONAL { ?p ex:age ?a } } GROUP BY ?o ORDER BY DESC(?o) LIMIT 8",
        "SELECT ?o ?d (AVG(?a) AS ?avg) (COUNT(*) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:dept ?d ; ex:age ?a } GROUP BY ?o ?d ORDER BY DESC(?n) ?d ?o LIMIT 10",
        "SELECT ?o (AVG(?a) AS ?avg) (COUNT(?p) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY DESC(?n * 2) ?o LIMIT 10",
        "SELECT ?o (AVG(?a) AS ?avg) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY DESC(COUNT(?p)) ?o LIMIT 5",
        "SELECT ?o (AVG(?a) AS ?avg) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY ?o LIMIT 0",
    ] {
        let rows = same(&s, q, &DEFERRED_TOPK_OFF, None, true);
        assert!(!rows.is_empty() || q.ends_with("LIMIT 0"), "{q}");
    }
    // the benchmark's shape takes the deferral, and an error leaves its AVG unbound
    let q = "SELECT ?o (AVG(?a) AS ?avg) (COUNT(?p) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY DESC(?n) ?o LIMIT 10";
    let rows = same(&s, q, &DEFERRED_TOPK_OFF, Some(DEFER_NOTE), true);
    assert!(rows.iter().any(|r| r.contains("/o0> UNDEF")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("NaN")), "{rows:?}");
}

/// A sort on an aggregate's value finishes that aggregate for every group, and still
/// defers the others.
#[test]
fn deferred_aggregates_keep_sorted_values() {
    let s = avg_store();
    for (q, deferred) in [
        (
            "SELECT ?o (AVG(?a) AS ?avg) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY DESC(?avg) ?o LIMIT 6",
            false,
        ),
        (
            "SELECT ?o (AVG(?a) AS ?avg) (SUM(?a) AS ?s) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o ORDER BY ?avg ?o LIMIT 6",
            true,
        ),
        (
            "SELECT ?o (SUM(?a) AS ?s) (COUNT(*) AS ?n) WHERE { ?p ex:worksFor ?o ; ex:age ?a } GROUP BY ?o HAVING (COUNT(*) > 5) ORDER BY ?n ?o LIMIT 6",
            false,
        ),
    ] {
        let rows = same(&s, q, &DEFERRED_TOPK_OFF, None, true);
        assert!(!rows.is_empty(), "{q}");
        let (_, r) = answer(&s, q, &DEFERRED_TOPK_OFF, false, &opts()).unwrap();
        assert_eq!(
            has_desc(r.plan(), DEFER_NOTE),
            deferred,
            "{q}: {:#?}",
            r.plan()
        );
    }
}
