use super::*;
use crate::io::{RdfFormat, Source};
use crate::store::{Store, StoreOptions};

const DATA: &str = r#"
@prefix ex: <http://ex.org/> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

ex:alice a foaf:Person ; foaf:name "Alice" ; foaf:age 30 ; foaf:knows ex:bob, ex:carol .
ex:bob   a foaf:Person ; foaf:name "Bob" ; foaf:age 25 ; foaf:knows ex:carol .
ex:carol a foaf:Person ; foaf:name "Carol"@en ; foaf:age 35 .
ex:dave  a foaf:Agent ; foaf:name "Dave" .
foaf:Person rdfs:subClassOf foaf:Agent .
foaf:Agent rdfs:subClassOf ex:Thing .
ex:alice ex:score "1.5"^^xsd:decimal .
ex:bob ex:score "2.5"^^xsd:decimal .
"#;

const TRIG: &str = r#"
@prefix ex: <http://ex.org/> .
ex:g1 { ex:a ex:p 1 . ex:b ex:p 2 . }
ex:g2 { ex:a ex:p 3 . ex:c ex:p 4 . }
ex:x ex:p 9 .
"#;

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load_base(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn q(s: &Store, text: &str) -> QueryResult {
    let prefixes = vec![
        ("ex".to_string(), "http://ex.org/".to_string()),
        ("foaf".to_string(), "http://xmlns.com/foaf/0.1/".to_string()),
        (
            "rdfs".to_string(),
            "http://www.w3.org/2000/01/rdf-schema#".to_string(),
        ),
        (
            "xsd".to_string(),
            "http://www.w3.org/2001/XMLSchema#".to_string(),
        ),
    ];
    let opts = QueryOptions {
        prefixes,
        ..Default::default()
    };
    query(s.snapshot(), text, &opts).unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// Solutions rendered as sorted strings for easy comparison.
fn strs(r: &QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| {
                    t.map_or("UNDEF".to_string(), |t| match t {
                        Term::NamedNode(n) => {
                            n.as_str().rsplit(['/', '#']).next().unwrap().to_string()
                        }
                        Term::Literal(l) => l.value().to_string(),
                        t => t.to_string(),
                    })
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    v.sort();
    v
}

fn has_op(p: &PlanInfo, op: &str) -> bool {
    p.operator == op || p.children.iter().any(|c| has_op(c, op))
}

#[test]
fn select_star_order() {
    let s = store();
    let r = q(
        &s,
        "SELECT * WHERE { ?person foaf:age ?age ; foaf:name ?name } LIMIT 1",
    );
    assert_eq!(r.variables(), ["person", "age", "name"]);
}

#[test]
fn now_is_one_value_per_query() {
    // NOW() is read from the clock on its first call; every row, every call and every
    // part of the query (BIND, FILTER, projection) sees that same value
    let s = store();
    let r = q(
        &s,
        "SELECT (COUNT(DISTINCT ?t) AS ?n) (SAMPLE(?t) = MAX(?u) AS ?same) WHERE { \
         ?p foaf:name ?name BIND(NOW() AS ?t) BIND(STR(NOW()) AS ?s) \
         FILTER(STR(?t) = ?s) BIND(NOW() AS ?u) }",
    );
    assert_eq!(strs(&r), vec!["1 true"]);
    // a query without NOW() does not need it, and a later one reads the clock again
    let a = q(&s, "SELECT (NOW() AS ?t) {}");
    std::thread::sleep(std::time::Duration::from_millis(2));
    let b = q(&s, "SELECT (NOW() AS ?t) {}");
    assert_ne!(strs(&a), strs(&b));
}

#[test]
fn rejects_rebinding_in_scope_variable() {
    let s = store();
    let r = query(
        s.snapshot(),
        "SELECT (COUNT(*) AS ?c) WHERE { ?a ?b ?c }",
        &QueryOptions::default(),
    );
    assert!(r.is_err());
    let r = query(
        s.snapshot(),
        "SELECT * WHERE { ?a ?b ?c BIND(1 AS ?c) }",
        &QueryOptions::default(),
    );
    assert!(r.is_err());
}

#[test]
fn result_cache_reuses_subtrees() {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let text = "SELECT ?t (COUNT(?p) AS ?c) WHERE { ?p a ?t . ?p foaf:name ?n } GROUP BY ?t";
    let a = q(&s, text);
    let b = q(&s, text);
    assert_eq!(strs(&a), strs(&b));
    assert!(has_cached(b.plan()), "second run should hit the cache");
    assert!(s.result_cache().hits() > 0);
    // an update invalidates (new snapshot version)
    update::update(&s, "INSERT DATA { <http://ex.org/z> a <http://xmlns.com/foaf/0.1/Person> ; <http://xmlns.com/foaf/0.1/name> \"Z\" }", &QueryOptions::default()).unwrap();
    let c = q(&s, text);
    assert!(!has_cached(c.plan()));
    assert_ne!(strs(&a), strs(&c));
}

#[test]
fn result_cache_hits_for_aggregates() {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    // spargebra names aggregate variables randomly on every parse
    let text =
        "SELECT ?t (COUNT(?p) AS ?c) (MAX(?n) AS ?m) WHERE { ?p a ?t ; foaf:name ?n } GROUP BY ?t";
    let a = q(&s, text);
    let b = q(&s, text);
    assert_eq!(strs(&a), strs(&b));
    fn op_cached(p: &PlanInfo, op: &str) -> bool {
        (p.operator == op && p.cached) || p.children.iter().any(|c| op_cached(c, op))
    }
    assert!(
        op_cached(b.plan(), "GroupBy")
            || op_cached(b.plan(), "Bind")
            || op_cached(b.plan(), "Project"),
        "the aggregation itself should come from the cache"
    );
}

#[test]
fn result_cache_keeps_hex_like_iris_apart() {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let a = "0123456789abcdef0123456789abcdef";
    let b = "fedcba9876543210fedcba9876543210";
    let data = format!(
        "<http://x/s> <http://x/p> <http://x/?{a}> .\n<http://x/t> <http://x/p> <http://x/?{b}> .\n"
    );
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    for (iri, subject) in [(a, "s"), (b, "t"), (a, "s")] {
        let r = q(
            &s,
            &format!(
                "SELECT ?s (COUNT(*) AS ?n) WHERE {{ ?s <http://x/p> <http://x/?{iri}> }} GROUP BY ?s"
            ),
        );
        assert_eq!(strs(&r), [format!("{subject} 1")]);
    }
}

fn has_cached(p: &PlanInfo) -> bool {
    p.cached || p.children.iter().any(has_cached)
}

#[test]
fn initial_bindings() {
    let s = store();
    let opts = QueryOptions {
        initial_bindings: vec![(
            "p".into(),
            Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex.org/bob")),
        )],
        ..Default::default()
    };
    let r = query(
        s.snapshot(),
        "PREFIX foaf: <http://xmlns.com/foaf/0.1/> SELECT ?p ?n WHERE { ?p foaf:name ?n }",
        &opts,
    )
    .unwrap();
    assert_eq!(strs(&r), ["bob Bob"]);
    let r = query(
        s.snapshot(),
        "ASK { ?p <http://xmlns.com/foaf/0.1/knows> <http://ex.org/alice> }",
        &opts,
    )
    .unwrap();
    assert!(!r.boolean);
}

#[test]
fn initial_bindings_size_a_join_of_graph_unions() {
    use std::fmt::Write;

    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from(
        "@prefix ex: <urn:ex:> . ex:river a ex:River . ex:places { ex:river ex:location ex:sea . ex:land ex:near ex:sea . }",
    );
    for i in 0..32_768 {
        write!(data, " ex:noise{i} a ex:Other ; ex:other ex:sea .").unwrap();
    }
    s.load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let ask = |class: &str, predicate: &str| {
        format!(
            "PREFIX ex: <urn:ex:> ASK {{
                {{ {{ ?s a {class} }} BIND(<urn:x-arq:DefaultGraph> AS ?g) }}
                UNION {{ GRAPH ?g {{ ?s a {class} }} FILTER(?g != ex:inferred) }}
                {{ {{ ?s {predicate} ?o }} BIND(<urn:x-arq:DefaultGraph> AS ?h) }}
                UNION {{ GRAPH ?h {{ ?s {predicate} ?o }} FILTER(?h != ex:inferred) }}
            }}"
        )
    };
    // This is the largest row table described by the plan, before execution's
    // accounting adds working storage. Unrelated quads must not inflate it.
    fn largest_table(plan: &PlanInfo) -> f64 {
        plan.children.iter().map(largest_table).fold(
            plan.estimated_rows * plan.columns.len().max(1) as f64 * 8.0,
            f64::max,
        )
    }
    let budget = 1 << 20;
    let inline_opts = QueryOptions {
        max_memory_bytes: Some(budget),
        ..Default::default()
    };
    let bound = ask("?class", "?predicate");
    let (_, unbound_plan) = explain(s.snapshot(), &bound, &inline_opts).unwrap();
    assert!(largest_table(&unbound_plan) > budget as f64);

    for (predicate, expected) in [("location", true), ("near", false)] {
        let bound_opts = QueryOptions {
            initial_bindings: vec![
                (
                    "?class".into(),
                    oxrdf::NamedNode::new_unchecked("urn:ex:River").into(),
                ),
                (
                    "$predicate".into(),
                    oxrdf::NamedNode::new_unchecked(format!("urn:ex:{predicate}")).into(),
                ),
            ],
            ..inline_opts.clone()
        };
        let inline = ask("ex:River", &format!("ex:{predicate}"));
        let inline_run = query(s.snapshot(), &inline, &inline_opts).unwrap();
        let bound_run = query(s.snapshot(), &bound, &bound_opts).unwrap();
        assert_eq!(inline_run.boolean, expected);
        assert_eq!(bound_run.boolean, expected);
        // Plan descriptions and variable names can account for small differences.
        assert!(
            bound_run.mem_peak_bytes.abs_diff(inline_run.mem_peak_bytes) < 4096,
            "bound and inlined execution peaks were {} and {} bytes",
            bound_run.mem_peak_bytes,
            inline_run.mem_peak_bytes
        );

        let (_, inline_plan) = explain(s.snapshot(), &inline, &inline_opts).unwrap();
        let (_, bound_plan) = explain(s.snapshot(), &bound, &bound_opts).unwrap();
        let bound_bytes = largest_table(&bound_plan);
        assert_eq!(
            bound_bytes,
            largest_table(&inline_plan),
            "largest estimated row table in bytes, with an execution peak of {} bytes",
            bound_run.mem_peak_bytes
        );
        assert!(bound_bytes <= bound_run.mem_peak_bytes as f64);
    }
}

#[test]
fn rdf12_triple_terms() {
    let data = r#"
        PREFIX : <http://ex.org/>
        PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
        :alice :says <<( :bob :age 42 )>> .
        _:r rdf:reifies <<( :bob :knows _:x )>> ; :source :census .
        _:x :name "X" .
        :t :label "hello"@en--rtl .
    "#;
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = if persistent {
            Store::open(dir.path(), StoreOptions::default()).unwrap()
        } else {
            Store::in_memory(StoreOptions::default())
        };
        s.load(&[Source::from_bytes(
            data.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        // triple pattern with variables inside a triple term
        let r = q(
            &s,
            "SELECT ?s ?o WHERE { ex:alice ex:says <<( ?s ex:age ?o )>> }",
        );
        assert_eq!(strs(&r), ["bob 42"]);
        // constant triple term
        assert!(q(&s, "ASK { ex:alice ex:says <<( ex:bob ex:age 42 )>> }").boolean);
        // reification syntax, blank node inside the triple term joined with data
        let r = q(
            &s,
            "SELECT ?src ?n WHERE { << ex:bob ex:knows ?x >> ex:source ?src . ?x ex:name ?n }",
        );
        assert_eq!(strs(&r), ["census X"]);
        // functions
        let r = q(
            &s,
            "SELECT ?p (isTRIPLE(?t) AS ?is) WHERE { ex:alice ex:says ?t BIND(PREDICATE(?t) AS ?p) }",
        );
        assert_eq!(strs(&r), ["age true"]);
        let r = q(
            &s,
            "SELECT (LANGDIR(?l) AS ?d) (hasLANGDIR(?l) AS ?h) WHERE { ex:t ex:label ?l }",
        );
        assert_eq!(strs(&r), ["rtl true"]);
        let r = q(&s, "SELECT ?t WHERE { BIND(TRIPLE(ex:a, ex:b, 1) AS ?t) }");
        assert_eq!(r.test_table().len(), 1);
        // updates with triple terms
        update::update(
            &s,
            "PREFIX : <http://ex.org/> INSERT DATA { :carol :says <<( :bob :age 43 )>> }",
            &QueryOptions::default(),
        )
        .unwrap();
        let r = q(
            &s,
            "SELECT ?who WHERE { ?who ex:says <<( ex:bob ex:age ?a )>> FILTER(?a > 42) }",
        );
        assert_eq!(strs(&r), ["carol"]);
        update::update(
            &s,
            "PREFIX : <http://ex.org/> DELETE DATA { :carol :says <<( :bob :age 43 )>> }",
            &QueryOptions::default(),
        )
        .unwrap();
        assert!(!q(&s, "ASK { ?who ex:says <<( ex:bob ex:age 43 )>> }").boolean);
        let r = q(
            &s,
            "CONSTRUCT { ?s ex:claimed <<( ?s ex:said ?t )>> } WHERE { ?s ex:says ?t }",
        );
        assert_eq!(r.triples().len(), 1);
    }
}

fn has_desc(p: &PlanInfo, needle: &str) -> bool {
    p.description.contains(needle) || p.children.iter().any(|c| has_desc(c, needle))
}

#[test]
fn limit_and_ask_stop_early() {
    let s = Store::in_memory(StoreOptions::default());
    let mut nt = String::new();
    for i in 0..5000 {
        nt.push_str(&format!("<http://ex.org/s{i}> <http://ex.org/p> {i} .\n<http://ex.org/s{i}> <http://ex.org/q> <http://ex.org/o{}> .\n", i % 7));
    }
    s.load(&[Source::from_bytes(nt.into_bytes(), RdfFormat::Turtle, None)])
        .unwrap();
    let r = q(&s, "SELECT * WHERE { ?s ?p ?o } LIMIT 10");
    assert_eq!(r.test_table().len(), 10);
    assert!(has_desc(r.plan(), "stopped early"));
    let r = q(
        &s,
        "SELECT ?s WHERE { ?s ex:p ?v FILTER(?v > 4000) } LIMIT 5 OFFSET 2",
    );
    assert_eq!(r.test_table().len(), 5);
    let r = q(&s, "SELECT ?s ?o WHERE { ?s ex:p ?v . ?s ex:q ?o } LIMIT 3");
    assert_eq!(r.test_table().len(), 3);
    assert!(q(&s, "ASK { ?s ex:q ex:o3 }").boolean);
    assert!(!q(&s, "ASK { ?s ex:q ex:o9 }").boolean);
    // a limit larger than the result returns everything
    let r = q(
        &s,
        "SELECT ?s WHERE { ?s ex:p ?v FILTER(?v < 20) } LIMIT 100",
    );
    assert_eq!(r.test_table().len(), 20);
    let r = q(&s, "SELECT DISTINCT ?o WHERE { ?s ex:q ?o } LIMIT 100");
    assert_eq!(r.test_table().len(), 7);
}

#[test]
fn bgp_join() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?n WHERE { ?p a foaf:Person ; foaf:name ?n ; foaf:knows ex:carol }",
    );
    assert_eq!(strs(&r), ["Alice", "Bob"]);
}

#[test]
fn optional_filter_order() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?n ?k WHERE { ?p foaf:name ?n OPTIONAL { ?p foaf:knows ?k } FILTER(?n != \"Dave\") } ORDER BY ?n ?k",
    );
    assert_eq!(r.test_table().len(), 4);
    let rows = strs(&r);
    assert!(rows.contains(&"Carol UNDEF".to_string()), "{rows:?}");
    // ORDER BY: Alice rows first
    let first = r.term(r.test_table().cols[0][0]).unwrap().unwrap();
    assert_eq!(first.as_term().to_string(), "\"Alice\"");
}

#[test]
fn optional_with_expr() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?p ?a WHERE { ?p a foaf:Person OPTIONAL { ?p foaf:age ?a FILTER(?a > 26) } }",
    );
    assert_eq!(strs(&r), ["alice 30", "bob UNDEF", "carol 35"]);
}

#[test]
fn union_minus_values() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?x WHERE { { ?x a foaf:Person } UNION { ?x a foaf:Agent } MINUS { ?x foaf:age 25 } }",
    );
    assert_eq!(strs(&r), ["alice", "carol", "dave"]);
    let r = q(
        &s,
        "SELECT ?x ?n WHERE { VALUES ?x { ex:alice ex:dave ex:nobody } ?x foaf:name ?n }",
    );
    assert_eq!(strs(&r), ["alice Alice", "dave Dave"]);
}

/// `+ -` and `* /` are left-associative (SPARQL 1.1 §17.3); spargebra 0.4.7 parsed them
/// right-associatively (patched in `vendor/spargebra`).
#[test]
fn arithmetic_is_left_associative() {
    let s = store();
    let r = q(
        &s,
        "SELECT (1 - 2 - 3 AS ?a) (10 - 2 + 3 AS ?b) (12 / 2 * 3 AS ?c) (8 / 4 / 2 AS ?d)
                (1 + 2 * 3 - 4 AS ?e) (1 - (2 - 3) AS ?f) (-2 - -3 AS ?g) (2*3-1 AS ?h) {}",
    );
    assert_eq!(strs(&r), ["-4 11 18 1 3 2 1 5"]);
    // variables and a negative literal without a space (`?x -1` is `?x - 1`)
    let r = q(&s, "SELECT ?v { BIND(10 AS ?x) BIND(?x -1 -2 AS ?v) }");
    assert_eq!(strs(&r), ["7"]);
}

/// YEAR, MONTH, DAY, HOURS and MINUTES of an inline date or dateTime read its packed
/// components. They agree with the same functions over the parsed literal, which a
/// nested argument takes, for every kind of temporal and non-temporal input.
#[test]
fn temporal_components_of_inline_terms_match_parsed_literals() {
    use rand::{RngExt, SeedableRng};
    let mut rng = rand::rngs::StdRng::seed_from_u64(5);
    let mut values = vec![
        r#""1999-12-31T24:00:00"^^xsd:dateTime"#.to_string(),
        r#""2000-01-01T00:00:00.123+05:07"^^xsd:dateTime"#.to_string(),
        r#""20000-01-01"^^xsd:date"#.to_string(),
        r#""-0044-03-15"^^xsd:date"#.to_string(),
        r#""0000-01-01Z"^^xsd:date"#.to_string(),
        r#""1950"^^xsd:gYear"#.to_string(),
        r#""10:30:00"^^xsd:time"#.to_string(),
        r#""bad"^^xsd:date"#.to_string(),
        r#""1950-01-01""#.to_string(),
        "1950".to_string(),
    ];
    for _ in 0..400 {
        let year = rng.random_range(-9000i64..9000);
        let sign = if year < 0 { "-" } else { "" };
        let date = format!(
            "{sign}{:04}-{:02}-{:02}",
            year.abs(),
            rng.random_range(1..13),
            rng.random_range(1..29)
        );
        let tz = match rng.random_range(0..4) {
            0 => String::new(),
            1 => "Z".to_string(),
            2 => format!(
                "+{:02}:{:02}",
                rng.random_range(0..14),
                15 * rng.random_range(0..4)
            ),
            _ => format!(
                "-{:02}:{:02}",
                rng.random_range(0..14),
                15 * rng.random_range(0..4)
            ),
        };
        values.push(format!(r#""{date}{tz}"^^xsd:date"#));
        values.push(format!(
            r#""{date}T{:02}:{:02}:{:02}{tz}"^^xsd:dateTime"#,
            rng.random_range(0..24),
            rng.random_range(0..60),
            rng.random_range(0..60)
        ));
    }
    let s = store();
    let inline = values
        .iter()
        .filter(|v| {
            let r = q(&s, &format!("SELECT ?d {{ VALUES ?d {{ {v} }} }}"));
            r.test_application_rows().into_iter().flatten().flatten().any(|t| {
                matches!(&t, Term::Literal(l) if crate::id::inline_literal(l.value(), l.datatype().as_str()).is_some())
            })
        })
        .count();
    assert!(inline > 700, "most inputs are inline ids: {inline}");
    let functions = ["YEAR", "MONTH", "DAY", "HOURS", "MINUTES"];
    let fast: Vec<String> = functions
        .iter()
        .map(|f| format!("({f}(?d) AS ?{f})"))
        .collect();
    let slow: Vec<String> = functions
        .iter()
        .map(|f| format!("({f}(STRDT(STR(?d), DATATYPE(?d))) AS ?{f})"))
        .collect();
    let body = format!(
        "{{ VALUES ?d {{ {} }} }} ORDER BY STR(?d)",
        values.join(" ")
    );
    let fast = q(&s, &format!("SELECT ?d {} {body}", fast.join(" ")));
    let slow = q(&s, &format!("SELECT ?d {} {body}", slow.join(" ")));
    assert_eq!(fast.test_application_rows(), slow.test_application_rows());
    assert_eq!(fast.test_application_rows().len(), values.len());
}

/// Decades of birth dates grouped and counted, the shape of DBpedia's
/// `births-by-decade`, over dates and dateTimes with and without timezones, years
/// before zero, a normalized midnight and inputs whose YEAR is an error.
#[test]
fn decades_of_mixed_temporal_values_group_exactly() {
    let data = r#"
@prefix ex: <http://ex.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:a ex:born "1950-01-01"^^xsd:date .
ex:b ex:born "1959-12-31+14:00"^^xsd:date .
ex:c ex:born "1960-01-01T00:00:00Z"^^xsd:dateTime .
ex:d ex:born "1999-12-31T24:00:00"^^xsd:dateTime .
ex:e ex:born "-0044-03-15"^^xsd:date .
ex:f ex:born "0005-06-01-05:00"^^xsd:date .
ex:g ex:born "1950"^^xsd:gYear .
ex:h ex:born "bad"^^xsd:date .
ex:i ex:born "1950-01-01" .
ex:j ex:born "1955-05-05T12:00:00.5+05:07"^^xsd:dateTime .
ex:k ex:born "12345-01-01"^^xsd:date .
"#;
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        data.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let mut extra = String::new();
    for i in 0..3000 {
        let year = 1900 + i % 120;
        extra.push_str(&format!(
            "<http://ex.org/p{i}> <http://ex.org/born> \"{year}-{:02}-{:02}\"^^<http://www.w3.org/2001/XMLSchema#date> .\n",
            1 + i % 12,
            1 + i % 28
        ));
    }
    s.load(&[Source::from_bytes(
        extra.into_bytes(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    let text = "SELECT ?decade (COUNT(?p) AS ?n) WHERE { ?p ex:born ?d \
                BIND(FLOOR(YEAR(?d) / 10) * 10 AS ?decade) } GROUP BY ?decade ORDER BY ?decade";
    let mut want: std::collections::BTreeMap<i64, usize> = Default::default();
    for i in 0..3000 {
        *want.entry((1900 + i % 120) / 10 * 10).or_default() += 1;
    }
    for year in [1950, 1959, 1960, 2000, 1955, 12345] {
        *want.entry(year / 10 * 10).or_default() += 1;
    }
    *want.entry(-50).or_default() += 1;
    *want.entry(0).or_default() += 1;
    let mut want: Vec<String> = want.iter().map(|(d, n)| format!("{d} {n}")).collect();
    want.push("UNDEF 3".to_string());
    want.sort();
    assert_eq!(strs(&q(&s, text)), want);
    let r = q(&s, text);
    for row in r.test_application_rows() {
        if let Some(Term::Literal(l)) = &row[0] {
            assert_eq!(l.datatype(), oxrdf::vocab::xsd::DECIMAL, "{l}");
        }
    }
}

/// Whether the query is rejected (with the test prefixes, so only its syntax is at fault).
fn rejected(s: &Store, text: &str) -> bool {
    let prefixes = vec![
        ("ex".to_string(), "http://ex.org/".to_string()),
        ("foaf".to_string(), "http://xmlns.com/foaf/0.1/".to_string()),
    ];
    let opts = QueryOptions {
        prefixes,
        ..Default::default()
    };
    query(s.snapshot(), text, &opts).is_err()
}

#[test]
fn boolean_keywords_are_case_insensitive() {
    let s = store();
    let r = q(
        &s,
        "SELECT (TRUE AS ?t) (False AS ?f) (tRuE && true AS ?a) (DATATYPE(FALSE) = xsd:boolean AS ?d) {}",
    );
    assert_eq!(strs(&r), ["true false true true"]);
    let r = q(&s, "SELECT ?x { VALUES ?x { TRUE } }");
    assert_eq!(strs(&r), ["true"]);
    // a prefix spelled like the keyword is still a prefixed name
    let r = q(
        &s,
        "PREFIX TRUE: <http://ex.org/> SELECT ?a { TRUE:alice foaf:age ?a }",
    );
    assert_eq!(strs(&r), ["30"]);
}

#[test]
fn less_than_yields_to_a_longer_iriref_token() {
    let s = store();
    // `<?a&&?b>` and `<2&&3>` are IRIREF tokens (longest match), not `<` ... `>`
    assert!(rejected(&s, "SELECT * { FILTER(?x<?a&&?b>?y) }"));
    assert!(rejected(&s, "SELECT (1<2&&3>2 AS ?v) {}"));
    assert!(rejected(&s, "SELECT (1<=2&&3>2 AS ?v) {}"));
    // whitespace ends an IRIREF, and without a closing `>` there is none
    let r = q(
        &s,
        "SELECT (1<2 && 3>2 AS ?a) (1<2 AS ?b) (2<=2 AS ?c) (1 < 2&&3>2 AS ?d) {}",
    );
    assert_eq!(strs(&r), ["true true true true"]);
    let r = q(
        &s,
        "SELECT ?n { ?p foaf:age ?a ; foaf:name ?n FILTER(?a<30) }",
    );
    assert_eq!(strs(&r), ["Bob"]);
}

#[test]
fn optional_nested_group_filter_keeps_its_scope() {
    let s = store();
    // FILTER directly in the OPTIONAL group: the LeftJoin condition, sees ?n
    let r = q(
        &s,
        "SELECT ?n ?a { ?p foaf:name ?n OPTIONAL { ?p foaf:age ?a FILTER(?n = \"Alice\") } }",
    );
    assert_eq!(
        strs(&r),
        ["Alice 30", "Bob UNDEF", "Carol UNDEF", "Dave UNDEF"]
    );
    // FILTER in a nested group: scoped to that group, where ?n is unbound
    let r = q(
        &s,
        "SELECT ?n ?a { ?p foaf:name ?n OPTIONAL { { ?p foaf:age ?a FILTER(?n = \"Alice\") } } }",
    );
    assert_eq!(
        strs(&r),
        ["Alice UNDEF", "Bob UNDEF", "Carol UNDEF", "Dave UNDEF"]
    );
    // a nested-group filter that only uses the group's own variables still applies
    let r = q(
        &s,
        "SELECT ?n ?a { ?p foaf:name ?n OPTIONAL { { ?p foaf:age ?a FILTER(?a > 26) } } }",
    );
    assert_eq!(
        strs(&r),
        ["Alice 30", "Bob UNDEF", "Carol 35", "Dave UNDEF"]
    );
}

#[test]
fn optional_filter_algebra_and_round_trip() {
    use spargebra::algebra::GraphPattern as GP;
    fn left_join(p: &GP) -> Option<(&GP, Option<&spargebra::algebra::Expression>)> {
        match p {
            GP::LeftJoin {
                right, expression, ..
            } => Some((right, expression.as_ref())),
            GP::Project { inner, .. } | GP::Filter { inner, .. } => left_join(inner),
            _ => None,
        }
    }
    let parse = |text: &str| SparqlParser::new().parse_query(text).unwrap();
    let pattern = |q: &Query| match q {
        Query::Select { pattern, .. } => pattern.clone(),
        _ => unreachable!(),
    };
    let direct =
        parse("SELECT * { ?s <http://e/p> ?o OPTIONAL { ?o <http://e/q> ?x FILTER(?s = ?x) } }");
    let p = pattern(&direct);
    let (right, expr) = left_join(&p).unwrap();
    assert!(matches!(right, GP::Bgp { .. }) && expr.is_some());
    let nested = parse(
        "SELECT * { ?s <http://e/p> ?o OPTIONAL { { ?o <http://e/q> ?x FILTER(?s = ?x) } } }",
    );
    let p = pattern(&nested);
    let (right, expr) = left_join(&p).unwrap();
    assert!(matches!(right, GP::Filter { .. }) && expr.is_none());
    let both = parse(
        "SELECT * { ?s <http://e/p> ?o
                    OPTIONAL { { ?o <http://e/q> ?x FILTER(?s = ?x) } FILTER(?o != ?x) } }",
    );
    let p = pattern(&both);
    let (right, expr) = left_join(&p).unwrap();
    assert!(matches!(right, GP::Filter { .. }) && expr.is_some());
    // serializing and re-parsing keeps each filter where it was
    for query in [direct, nested, both] {
        assert_eq!(parse(&query.to_string()), query, "{query}");
    }
}

#[test]
fn select_expressions_see_earlier_aliases() {
    let s = store();
    let r = q(
        &s,
        "SELECT (COUNT(?a) AS ?c) (?c + 1 AS ?d) { ?p foaf:age ?a }",
    );
    assert_eq!(strs(&r), ["3 4"]);
    let r = q(
        &s,
        "SELECT ?t (COUNT(?p) AS ?c) (?c * 10 AS ?d) { ?p a ?t } GROUP BY ?t",
    );
    assert_eq!(strs(&r), ["Agent 1 10", "Person 3 30"]);
    let r = q(&s, "SELECT (1 AS ?x) (?x + 1 AS ?y) {}");
    assert_eq!(strs(&r), ["1 2"]);
    // an alias is not visible before it is defined, and cannot be assigned twice
    assert!(rejected(
        &s,
        "SELECT (?c + 1 AS ?d) (COUNT(?a) AS ?c) { ?p foaf:age ?a }"
    ));
    assert!(rejected(&s, "SELECT (1 AS ?x) (2 AS ?x) {}"));
    assert!(rejected(
        &s,
        "SELECT (COUNT(?a) AS ?c) (?c AS ?c) { ?p foaf:age ?a }"
    ));
    // ungrouped variables are still rejected
    assert!(rejected(
        &s,
        "SELECT (COUNT(?a) AS ?c) (?a + ?c AS ?d) { ?p foaf:age ?a }"
    ));
}

#[test]
fn nested_aggregates_are_rejected() {
    let s = store();
    assert!(rejected(&s, "SELECT (COUNT(COUNT(*)) AS ?c) {}"));
    assert!(rejected(
        &s,
        "SELECT (SUM(MAX(?a) + 1) AS ?x) { ?p foaf:age ?a }"
    ));
    // the inner aggregate also appears on its own
    assert!(rejected(
        &s,
        "SELECT (MAX(?a) AS ?m) (COUNT(MAX(?a)) AS ?c) { ?p foaf:age ?a }"
    ));
    assert!(rejected(
        &s,
        "SELECT (GROUP_CONCAT(DISTINCT STR(MIN(?a)); SEPARATOR=\",\") AS ?g) { ?p foaf:age ?a }"
    ));
    assert!(rejected(
        &s,
        "SELECT ?t { ?p a ?t } GROUP BY ?t HAVING (SUM(COUNT(?p)) > 1)"
    ));
    assert!(rejected(
        &s,
        "SELECT ?t { ?p a ?t } GROUP BY ?t ORDER BY AVG(COUNT(?p))"
    ));
    // aggregates side by side, repeated, or in a subquery are fine
    let r = q(
        &s,
        "SELECT (COUNT(?a) + MAX(?a) AS ?x) (MAX(?a) AS ?m) (MAX(?a) + 1 AS ?n) { ?p foaf:age ?a }",
    );
    assert_eq!(strs(&r), ["38 35 36"]);
    let r = q(
        &s,
        "SELECT (SUM(?c) AS ?s) { { SELECT ?t (COUNT(?p) AS ?c) { ?p a ?t } GROUP BY ?t } }",
    );
    assert_eq!(strs(&r), ["4"]);
}

#[test]
fn triple_term_subjects_follow_the_grammar() {
    let s = store();
    // SPARQL 1.2 [138] ExprTripleTermSubject ::= iri | Var
    assert!(rejected(
        &s,
        "SELECT * { BIND(<<( \"l\" ex:q ex:z )>> AS ?x) }"
    ));
    assert!(rejected(&s, "SELECT * { BIND(<<( 1 ex:q ex:z )>> AS ?x) }"));
    assert!(rejected(
        &s,
        "SELECT * { BIND(<<( <<( ex:s ex:p ex:o )>> ex:q ex:z )>> AS ?x) }"
    ));
    // [123] TripleTermDataSubject ::= iri
    assert!(rejected(
        &s,
        "SELECT * { VALUES ?x { <<( \"l\" ex:q ex:z )>> } }"
    ));
    assert!(rejected(
        &s,
        "SELECT * { VALUES ?x { <<( <<( ex:s ex:p ex:o )>> ex:q ex:z )>> } }"
    ));
    let r = q(
        &s,
        "SELECT ?x ?y ?z { BIND(ex:a AS ?s) BIND(<<( ?s ex:p \"l\" )>> AS ?x)
                            BIND(<<( ex:s ex:p <<( ex:a ex:b 1 )>> )>> AS ?y)
                            VALUES ?z { <<( ex:s a <<( ex:a ex:b true )>> )>> } }",
    );
    assert_eq!(r.len(), 1);
    assert!(
        r.test_application_rows()[0]
            .iter()
            .all(|t| matches!(t, Some(Term::Triple(_))))
    );
}

#[test]
fn aggregates() {
    let s = store();
    let r = q(
        &s,
        "SELECT (COUNT(*) AS ?c) (SUM(?a) AS ?s) (AVG(?a) AS ?avg) (MIN(?a) AS ?mn) (MAX(?a) AS ?mx) WHERE { ?p foaf:age ?a }",
    );
    assert_eq!(strs(&r), ["3 90 30 25 35"]);
    let r = q(
        &s,
        "SELECT ?t (COUNT(?p) AS ?c) WHERE { ?p a ?t } GROUP BY ?t HAVING (COUNT(?p) > 1)",
    );
    assert_eq!(strs(&r), ["Person 3"]);
    // exact per-class counts come from the statistics (no delta, default graph only)
    assert!(has_op(r.plan(), "GroupCountFromMetadata"));
    let r = q(
        &s,
        "SELECT ?t (COUNT(*) AS ?c) WHERE { ?p a ?t } GROUP BY ?t",
    );
    assert_eq!(strs(&r), ["Agent 1", "Person 3"]);
    let r = q(
        &s,
        "SELECT (GROUP_CONCAT(?n; SEPARATOR=\",\") AS ?g) WHERE { SELECT ?n WHERE { ?p foaf:age ?a ; foaf:name ?n } ORDER BY ?a }",
    );
    assert_eq!(strs(&r), ["Bob,Alice,Carol"]);
    let r = q(&s, "SELECT (SUM(?x) AS ?s) WHERE { ?p ex:score ?x }");
    assert_eq!(strs(&r), ["4"]);
    // COUNT over a full scan comes from index metadata
    let r = q(&s, "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }");
    assert_eq!(strs(&r), ["18"]);
    assert!(has_op(r.plan(), "CountFromIndex"));
    let r = q(
        &s,
        "SELECT (COUNT(*) AS ?n) WHERE { ?a foaf:knows ?b . ?b foaf:knows ?c }",
    );
    assert_eq!(strs(&r), ["1"]);
    // two scans joined on one variable: counted from per-key runs
    assert!(has_op(r.plan(), "CountJoinFromRuns"));
    let r = q(
        &s,
        "SELECT (COUNT(*) AS ?c) WHERE { ?a foaf:knows ?b . ?b foaf:name ?n }",
    );
    assert_eq!(strs(&r), ["3"]);
    let r = q(
        &s,
        "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o FILTER(false) }",
    );
    assert_eq!(strs(&r), ["0"]);
}

#[test]
fn bind_functions() {
    let s = store();
    let r = q(
        &s,
        r#"SELECT ?u ?l ?len ?c ?sub ?h WHERE {
            ex:carol foaf:name ?n
            BIND(UCASE(?n) AS ?u) BIND(LANG(?n) AS ?l) BIND(STRLEN(?n) AS ?len)
            BIND(CONCAT(?n, "!") AS ?c) BIND(SUBSTR(?n, 2, 3) AS ?sub) BIND(MD5("abc") AS ?h)
        }"#,
    );
    assert_eq!(
        strs(&r),
        ["CAROL en 5 Carol! aro 900150983cd24fb0d6963f7d28e17f72"]
    );
    let r = q(
        &s,
        r#"SELECT ?x WHERE { BIND(xsd:integer("42") + 1 AS ?x) }"#,
    );
    assert_eq!(strs(&r), ["43"]);
    let r = q(
        &s,
        r#"SELECT ?x WHERE { BIND(REPLACE("abcabc", "b(c)", "[$1]") AS ?x) }"#,
    );
    assert_eq!(strs(&r), ["a[c]a[c]"]);
    let r = q(
        &s,
        r#"SELECT ?x WHERE { BIND(IF(1/0 > 1, "a", "b") AS ?x) }"#,
    );
    assert_eq!(strs(&r), ["UNDEF"]);
    let r = q(
        &s,
        r#"SELECT ?y WHERE { BIND(YEAR("2020-03-04T10:00:00Z"^^xsd:dateTime) AS ?y) }"#,
    );
    assert_eq!(strs(&r), ["2020"]);
}

#[test]
fn filters_and_regex() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?n WHERE { ?p foaf:name ?n FILTER(REGEX(?n, \"^a|^b\", \"i\")) }",
    );
    assert_eq!(strs(&r), ["Alice", "Bob"]);
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:age ?a FILTER(?a >= 30 && ?a < 35) }",
    );
    assert_eq!(strs(&r), ["alice"]);
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:name ?n FILTER(isLiteral(?n) && LANGMATCHES(LANG(?n), \"EN\")) }",
    );
    assert_eq!(strs(&r), ["carol"]);
    // filter equality substitution
    let r = q(
        &s,
        "SELECT ?n WHERE { ?p foaf:name ?n FILTER(?p = ex:bob) }",
    );
    assert_eq!(strs(&r), ["Bob"]);
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:age ?a FILTER(?a IN (25, 35)) }",
    );
    assert_eq!(strs(&r), ["bob", "carol"]);
}

#[test]
fn exists() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p a foaf:Person FILTER NOT EXISTS { ?p foaf:knows ?x } }",
    );
    assert_eq!(strs(&r), ["carol"]);
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p a foaf:Person FILTER EXISTS { ?x foaf:knows ?p } }",
    );
    assert_eq!(strs(&r), ["bob", "carol"]);
}

/// A variable replaced by a constant before the EXISTS is evaluated (filter equality,
/// initial binding, the row of an enclosing EXISTS) is no column of the outer table,
/// but it is still bound in the outer solution that EXISTS substitutes.
#[test]
fn exists_sees_substituted_variables() {
    let s = store();
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:name ?n FILTER(?p = ex:carol) FILTER NOT EXISTS { ?p foaf:knows ?x } }",
    );
    assert_eq!(strs(&r), ["carol"]);
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:knows ?q FILTER EXISTS { ?q foaf:name ?n FILTER NOT EXISTS { ?q foaf:knows ?z } } }",
    );
    assert_eq!(strs(&r), ["alice", "bob"]);
    let opts = QueryOptions {
        initial_bindings: vec![(
            "p".into(),
            Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex.org/carol")),
        )],
        ..Default::default()
    };
    let r = query(
        s.snapshot(),
        "PREFIX foaf: <http://xmlns.com/foaf/0.1/> SELECT ?n WHERE { ?p foaf:name ?n FILTER NOT EXISTS { ?p foaf:knows ?x } }",
        &opts,
    )
    .unwrap();
    assert_eq!(strs(&r), ["Carol"]);
}

#[test]
fn property_paths() {
    let s = store();
    let r = q(&s, "SELECT ?c WHERE { foaf:Person rdfs:subClassOf* ?c }");
    assert_eq!(strs(&r), ["Agent", "Person", "Thing"]);
    let r = q(&s, "SELECT ?c WHERE { foaf:Person rdfs:subClassOf+ ?c }");
    assert_eq!(strs(&r), ["Agent", "Thing"]);
    let r = q(&s, "SELECT ?x WHERE { ?x a/rdfs:subClassOf* ex:Thing }");
    assert_eq!(strs(&r), ["alice", "bob", "carol", "dave"]);
    let r = q(&s, "SELECT ?x WHERE { ex:alice foaf:knows/foaf:knows ?x }");
    assert_eq!(strs(&r), ["carol"]);
    let r = q(&s, "SELECT ?x WHERE { ex:carol ^foaf:knows ?x }");
    assert_eq!(strs(&r), ["alice", "bob"]);
    let r = q(&s, "SELECT ?x WHERE { ex:alice (foaf:knows|foaf:name) ?x }");
    assert_eq!(strs(&r), ["Alice", "bob", "carol"]);
    let r = q(&s, "SELECT ?x ?y WHERE { ?x foaf:knows+ ?y }");
    assert_eq!(r.test_table().len(), 3);
    // bound from the left: join with a transitive path
    let r = q(
        &s,
        "SELECT ?p ?c WHERE { ?p foaf:age 25 . ?p a ?t . ?t rdfs:subClassOf* ?c }",
    );
    assert_eq!(strs(&r), ["bob Agent", "bob Person", "bob Thing"]);
    let r = q(&s, "ASK { ex:alice !foaf:name ex:bob }");
    assert!(r.boolean);
}

#[test]
fn subquery_limit_distinct() {
    let s = store();
    let r = q(&s, "SELECT DISTINCT ?t WHERE { ?x a ?t }");
    assert_eq!(strs(&r), ["Agent", "Person"]);
    let r = q(
        &s,
        "SELECT ?n WHERE { ?p foaf:age ?a ; foaf:name ?n } ORDER BY DESC(?a) LIMIT 2",
    );
    assert_eq!(r.test_table().len(), 2);
    assert_eq!(
        r.term(r.test_table().cols[0][0])
            .unwrap()
            .unwrap()
            .as_term()
            .to_string(),
        "\"Carol\"@en"
    );
    let r = q(
        &s,
        "SELECT ?n WHERE { ?p foaf:age ?a ; foaf:name ?n } ORDER BY ?a OFFSET 1 LIMIT 1",
    );
    assert_eq!(strs(&r), ["Alice"]);
    let r = q(
        &s,
        "SELECT ?p ?max WHERE { { SELECT (MAX(?a) AS ?max) WHERE { ?x foaf:age ?a } } ?p foaf:age ?max }",
    );
    assert_eq!(strs(&r), ["carol 35"]);
}

#[test]
fn ask_construct_describe() {
    let s = store();
    assert!(q(&s, "ASK { ex:alice foaf:knows ex:bob }").boolean);
    assert!(!q(&s, "ASK { ex:bob foaf:knows ex:alice }").boolean);
    let r = q(
        &s,
        "CONSTRUCT { ?b ex:knownBy ?a } WHERE { ?a foaf:knows ?b }",
    );
    assert_eq!(r.triples().len(), 3);
    let r = q(&s, "DESCRIBE ex:dave");
    assert_eq!(r.triples().len(), 2);
}

#[test]
fn named_graphs() {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        TRIG.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let r = q(&s, "SELECT ?o WHERE { ?s ex:p ?o }");
    assert_eq!(strs(&r), ["9"]);
    let r = q(&s, "SELECT ?g ?o WHERE { GRAPH ?g { ex:a ex:p ?o } }");
    assert_eq!(strs(&r), ["g1 1", "g2 3"]);
    let r = q(&s, "SELECT ?o WHERE { GRAPH ex:g2 { ?s ex:p ?o } }");
    assert_eq!(strs(&r), ["3", "4"]);
    let r = q(&s, "SELECT ?o FROM ex:g1 FROM ex:g2 WHERE { ?s ex:p ?o }");
    assert_eq!(strs(&r), ["1", "2", "3", "4"]);
    let r = q(&s, "SELECT ?s FROM ex:g1 FROM ex:g2 WHERE { ?s ex:p ?o }");
    assert_eq!(strs(&r), ["a", "a", "b", "c"]);
    let r = q(
        &s,
        "SELECT ?s (COUNT(*) AS ?c) FROM ex:g1 FROM ex:g2 WHERE { ?s ex:p ?o } GROUP BY ?s",
    );
    assert_eq!(strs(&r), ["a 2", "b 1", "c 1"]);
    assert!(has_op(r.plan(), "GroupCountFromIndex"));
    let r = q(
        &s,
        "SELECT ?g (COUNT(*) AS ?c) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g",
    );
    assert_eq!(strs(&r), ["g1 2", "g2 2"]);
    let r = q(&s, "SELECT DISTINCT ?g WHERE { GRAPH ?g { ?s ?p ?o } }");
    assert_eq!(strs(&r), ["g1", "g2"]);
    let r = q(
        &s,
        "SELECT ?o WHERE { GRAPH <urn:x-arq:DefaultGraph> { ?s ex:p ?o } }",
    );
    assert_eq!(strs(&r), ["9"]);
    let r = q(
        &s,
        "SELECT ?o WHERE { GRAPH <urn:x-arq:UnionGraph> { ex:a ex:p ?o } }",
    );
    assert_eq!(strs(&r), ["1", "3"]);
    let opts = QueryOptions {
        default_graph_extra: vec!["http://ex.org/g1".into()],
        ..Default::default()
    };
    let r = query(
        s.snapshot(),
        "SELECT ?o WHERE { ?s <http://ex.org/p> ?o }",
        &opts,
    )
    .unwrap();
    assert_eq!(strs(&r), ["1", "2", "9"]);
    let opts = QueryOptions {
        default_graph_uris: vec!["urn:x-arq:DefaultGraph".into()],
        ..Default::default()
    };
    let r = query(s.snapshot(), "SELECT ?o WHERE { { ?s <http://ex.org/p> ?o } UNION { GRAPH ?g { ?s <http://ex.org/p> ?o } } }", &opts).unwrap();
    assert_eq!(strs(&r), ["9"]);
    let r = q(&s, "SELECT ?g ?x WHERE { GRAPH ?g { ex:a ex:p* ?x } }");
    assert_eq!(r.test_table().len(), 4);
}

#[test]
fn updates() {
    let s = store();
    let opts = QueryOptions::default();
    let st = update::update(
        &s,
        "PREFIX ex: <http://ex.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/>
         INSERT DATA { ex:erin a foaf:Person ; foaf:name \"Erin\" ; foaf:age 41 . GRAPH ex:g { ex:erin ex:tag \"x\" } } ;
         DELETE { ?p foaf:age ?a } INSERT { ?p foaf:age ?b } WHERE { ?p foaf:age ?a BIND(?a + 1 AS ?b) } ;
         DELETE WHERE { ex:dave ?p ?o }",
        &opts,
    )
    .unwrap();
    assert!(st.inserted >= 8, "{st:?}");
    let r = q(&s, "SELECT ?p ?a WHERE { ?p foaf:age ?a }");
    assert_eq!(strs(&r), ["alice 31", "bob 26", "carol 36", "erin 42"]);
    assert!(!q(&s, "ASK { ex:dave ?p ?o }").boolean);
    assert!(q(&s, "ASK { GRAPH ex:g { ex:erin ex:tag \"x\" } }").boolean);
    update::update(&s, "CLEAR GRAPH <http://ex.org/g>", &opts).unwrap();
    assert!(!q(&s, "ASK { GRAPH ?g { ?s ?p ?o } }").boolean);
    update::update(&s, "INSERT DATA { _:b <http://ex.org/p> _:b }", &opts).unwrap();
    let r = q(&s, "SELECT ?x WHERE { ?x ex:p ?x }");
    assert_eq!(r.test_table().len(), 1);
    update::update(&s, "DROP ALL", &opts).unwrap();
    assert!(s.snapshot().is_empty());
}

#[test]
fn native_json_writer_matches_document_values_for_all_result_kinds() {
    fn document(r: &QueryResult, send: Option<usize>) -> serde_json::Value {
        // Compare both encodings after the same JSON parser: without the
        // float_roundtrip feature, parsing a serialized f64 can differ by 1 ULP
        // from the directly constructed Value's number.
        serde_json::from_slice(
            &serde_json::to_vec(&results::sparkles_json(r, send).unwrap()).unwrap(),
        )
        .unwrap()
    }
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"
        <urn:s> <urn:p> _:b, "quote \" slash \\ newline \n", "right"@en--rtl,
            "left"@fr--ltr, "42"^^<urn:datatype>,
            <<( _:b <urn:p> <<( <urn:n> <urn:p> "nested" )>> )>> .
        "#
        .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    for text in [
        "SELECT ?s ?p ?o ?unbound WHERE { ?s ?p ?o }",
        "SELECT * WHERE {}",
        "SELECT ?s WHERE { ?s ?p ?o FILTER(false) }",
        "ASK { ?s ?p ?o }",
        "ASK { <urn:absent> ?p ?o }",
        "CONSTRUCT { ?s <urn:copy> ?o . GRAPH <urn:g> { ?s <urn:copy> ?o } } WHERE { ?s <urn:p> ?o }",
        "DESCRIBE <urn:s>",
    ] {
        let r = q(&s, text);
        for send in [None, Some(0), Some(1), Some(3), Some(usize::MAX)] {
            let mut out = Vec::new();
            results::write_native_json(&r, &mut out, send, None).unwrap();
            let got: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(got, document(&r, send), "{text}, {send:?}");
        }
    }
    // Cover all graph-name representations, including the null default graph
    // accepted by the explicit native document interface.
    let parsed = parse_query(
        "CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o }",
        None,
        &[],
    )
    .unwrap();
    let options = QueryOptions::default();
    let prepared = super::prepare_query(s.snapshot(), &parsed, &options, None).unwrap();
    let mut parts = super::execute_prepared_parts(&parsed, &options, 0.0, 0.0, prepared).unwrap();
    let context = parts.ctx.clone();
    let t = &parts.triples[0];
    let bytes = graph_triple_bytes(t)
        .checked_mul(3)
        .unwrap()
        .checked_add((3 * std::mem::size_of::<Quad>()) as u64)
        .unwrap()
        .checked_add(256)
        .unwrap();
    let copy_credit = context.charge(bytes).unwrap();
    let mut quads = Vec::new();
    quads.try_reserve_exact(3).unwrap();
    assert_eq!(quads.capacity(), 3);
    for graph in [
        GraphName::DefaultGraph,
        GraphName::NamedNode(oxrdf::NamedNode::new("urn:g").unwrap()),
        GraphName::BlankNode(BlankNode::new("graph").unwrap()),
    ] {
        quads.push(t.clone().in_graph(graph));
    }
    parts.quads = quads;
    // This synthetic result now has a named-graph template's output shape.
    parts.named_graphs = true;
    parts
        ._graph_credit
        .as_mut()
        .unwrap()
        .absorb_charge(&mut Some(copy_credit))
        .unwrap();
    let r = parts.freeze().unwrap();
    for send in [None, Some(r.triples().len()), Some(r.triples().len() + 2)] {
        let mut out = Vec::new();
        results::write_native_json(&r, &mut out, send, None).unwrap();
        let got: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(got, document(&r, send));
        let rows = got["quads"].as_array().unwrap();
        assert!(rows.iter().all(|row| row.as_array().unwrap().len() == 4));
        if send.is_none() {
            let graphs = &rows[r.triples().len()..];
            assert!(graphs[0][3].is_null());
            assert!(!graphs[1][3].is_null());
            assert!(!graphs[2][3].is_null());
        }
    }
    let mut out = Vec::new();
    let receipt = crate::read_receipt::ReadReceiptV1::new(
        "ds",
        "main",
        7,
        crate::read_receipt::EvidenceSource::Asserted,
        crate::read_receipt::EffectiveReasoning::none(),
        crate::read_receipt::CompletionStatus::Complete,
    );
    results::write_native_json(
        &r,
        &mut out,
        Some(1),
        Some(results::NativeJsonMetadata {
            commit: 7,
            dataset_id: "dataset",
            io: None,
            read_receipt: Some(&receipt),
        }),
    )
    .unwrap();
    let got: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let mut want = document(&r, Some(1));
    want["meta"]["commit"] = 7.into();
    want["meta"]["datasetId"] = "dataset".into();
    let cut = r.len() > 1;
    want["meta"]["readReceipt"] = serde_json::to_value(receipt.settled(cut, false)).unwrap();
    want["meta"]["timing"] = got["meta"]["timing"].clone();
    assert_eq!(got, want);
    let timing = &got["meta"]["timing"];
    let serialize_ms = timing["serializeMs"].as_f64().unwrap();
    assert!(serialize_ms >= 0.0);
    assert!((timing["totalMs"].as_f64().unwrap() - r.timing.total_ms - serialize_ms).abs() < 1e-9);
}

#[test]
fn native_json_streaming_stops_on_writer_error_and_cancel() {
    use crate::error::Error;
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Sink {
        bytes: Vec<u8>,
        fail_after: Option<usize>,
        cancel: Option<Arc<AtomicBool>>,
    }
    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let left = self.fail_after.map_or(usize::MAX, |n| n - self.bytes.len());
            if left == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "receiver dropped",
                ));
            }
            let n = buf.len().min(2).min(left);
            self.bytes.extend_from_slice(&buf[..n]);
            if self.bytes.len() >= 1024
                && let Some(cancel) = &self.cancel
            {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let s = Store::in_memory(StoreOptions::default());
    let literal = serde_json::to_string(&"\n".repeat(40_000)).unwrap();
    let parsed = parse_query(
        &format!("SELECT ?o WHERE {{ VALUES ?o {{ {literal} }} }}"),
        None,
        &[],
    )
    .unwrap();
    let options = QueryOptions::default();
    let prepared = super::prepare_query(s.snapshot(), &parsed, &options, None).unwrap();
    let mut parts = super::execute_prepared_parts(&parsed, &options, 0.0, 0.0, prepared).unwrap();
    // The inaccessible second row remains the exact first-I/O/cancel sentinel.
    // Only the private test builder can create this deliberately malformed shape.
    parts.table.len = 2;
    let r = parts.freeze().unwrap();
    let mut sink = Sink {
        bytes: Vec::new(),
        fail_after: Some(128),
        cancel: None,
    };
    let error = results::write_native_json(&r, &mut sink, None, None).unwrap_err();
    assert!(matches!(error, Error::Io(e) if e.kind() == io::ErrorKind::BrokenPipe));
    assert_eq!(sink.bytes.len(), 128);

    // A row reaches the writer whole, so a cancellation is seen at the first write after
    // the row in which it arrived. Rows below the buffer's size keep that within the
    // buffer, where the malformed answer above would decode its sentinel after a whole row.
    let values: String = (0..400)
        .map(|i| format!("\"{i}{}\" ", "x".repeat(500)))
        .collect();
    let many = parse_query(
        &format!("SELECT ?o WHERE {{ VALUES ?o {{ {values} }} }}"),
        None,
        &[],
    )
    .unwrap();
    let prepared = super::prepare_query(s.snapshot(), &many, &options, None).unwrap();
    let r = super::execute_prepared_parts(&many, &options, 0.0, 0.0, prepared)
        .unwrap()
        .freeze()
        .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let sink = Sink {
        bytes: Vec::new(),
        fail_after: None,
        cancel: Some(cancel.clone()),
    };
    let mut w = results::LimitedWriter::new(sink, None, Some(cancel));
    let error =
        results::write_solutions(&r, results::SolutionsFormat::Sparkles, &mut w, None).unwrap_err();
    assert!(matches!(w.classify(error), Error::Cancelled));
    assert!((1024..=65_536).contains(&w.written()));
}

#[test]
fn result_formats() {
    let s = store();
    let r = q(&s, "SELECT ?n WHERE { ex:carol foaf:name ?n }");
    let mut buf = Vec::new();
    results::write_solutions(&r, results::SolutionsFormat::Json, &mut buf, None).unwrap();
    let j: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(j["results"]["bindings"][0]["n"]["xml:lang"], "en");
    let mut buf = Vec::new();
    results::write_solutions(&r, results::SolutionsFormat::Sparkles, &mut buf, None).unwrap();
    let j: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(j["meta"]["totalRows"], 1);
    assert!(j["meta"]["plan"]["operator"].is_string());
    let (sse, plan) = explain(
        s.snapshot(),
        "SELECT * WHERE { ?s ?p ?o }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(sse.contains("bgp"));
    assert_eq!(plan.actual_rows, -1);
}

#[test]
fn persistent_query_after_update_and_compact() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    update::update(
        &s,
        "INSERT DATA { <http://ex.org/zed> <http://xmlns.com/foaf/0.1/age> 99 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:age ?a FILTER(?a > 30) } ORDER BY ?a",
    );
    assert_eq!(strs(&r), ["carol", "zed"]);
    s.compact().unwrap();
    let r = q(
        &s,
        "SELECT ?p WHERE { ?p foaf:age ?a FILTER(?a > 30) } ORDER BY ?a",
    );
    assert_eq!(strs(&r), ["carol", "zed"]);
}

/// Enough rows for the per-distinct-value filter paths (≥ 4096): labels of every term
/// kind that repeat, `ex:knows` edges with repeated objects, and a named graph.
fn mixed_store() -> Store {
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..6000 {
        let o = match i % 6 {
            0 => format!("\"label {}\"", i % 7),
            1 => format!("\"label {}\"@en", i % 7),
            2 => format!("\"Label {}\"@de-CH", i % 11),
            3 => format!("<http://ex.org/label/{}>", i % 13),
            4 => format!("{}", i % 17),
            _ => format!("\"label {}\"^^ex:dt", i % 5),
        };
        trig.push_str(&format!(
            "ex:s{i} ex:label {o} ; ex:knows ex:s{} .\n",
            (i * 7) % 900
        ));
    }
    trig.push_str("ex:s4 ex:knows ex:s4 . ex:g { ex:s1 ex:label \"label 3 in g\" . ex:x ex:knows ex:only-in-g , ex:s1 . }\n");
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    s
}

fn count(s: &Store, text: &str) -> String {
    strs(&q(s, text)).join(",")
}
#[test]
fn count_distinct_from_index() {
    let s = mixed_store();
    let cases = [
        ("?s ex:knows ?o", "?o"),
        ("?s ex:knows ?o", "?s"),
        ("?s ex:label ?o", "?o"),
        ("?s ?p ?o", "?p"),
        ("?s ex:knows ?s", "?s"),
        ("GRAPH ?g { ?s ex:knows ?o }", "?o"),
        ("GRAPH ex:g { ?s ex:knows ?o }", "?o"),
        ("GRAPH <urn:x-arq:UnionGraph> { ?s ex:knows ?o }", "?o"),
    ];
    let check = |s: &Store| {
        for (pattern, v) in cases {
            let r = q(
                s,
                &format!("SELECT (COUNT(DISTINCT {v}) AS ?c) WHERE {{ {pattern} }}"),
            );
            // a graph variable keeps the general plan (the scan is not the group's input);
            // the others count runs or read the statistics
            assert_eq!(
                has_op(r.plan(), "CountDistinctFromIndex")
                    || has_op(r.plan(), "CountDistinctFromMetadata"),
                !pattern.contains("?g"),
                "{pattern} {v}"
            );
            let expected = count(
                s,
                &format!(
                    "SELECT (COUNT(*) AS ?c) WHERE {{ SELECT DISTINCT {v} WHERE {{ {pattern} }} }}"
                ),
            );
            assert_eq!(strs(&r).join(","), expected, "{pattern} {v}");
        }
    };
    check(&s);
    assert_eq!(
        count(
            &s,
            "SELECT (COUNT(DISTINCT ?o) AS ?c) WHERE { ?s ex:knows ?o }"
        ),
        "900"
    );
    update::update(
        &s,
        "PREFIX ex: <http://ex.org/>
         DELETE WHERE { ?s ex:knows ex:s0 } ;
         INSERT DATA { ex:new ex:knows ex:s0, ex:fresh1, ex:fresh2 . GRAPH ex:g { ex:y ex:knows ex:fresh3 } }",
        &QueryOptions::default(),
    )
    .unwrap();
    check(&s);
    assert_eq!(
        count(
            &s,
            "SELECT (COUNT(DISTINCT ?o) AS ?c) WHERE { ?s ex:knows ?o }"
        ),
        "902"
    );
}
#[test]
fn filters_on_keys_match_row_evaluation() {
    let s = mixed_store();
    let filters = [
        r#"CONTAINS(?o, "label 3")"#,
        r#"CONTAINS(?o, "label"@en)"#,
        r#"STRSTARTS(STR(?o), "http://ex.org/label/1")"#,
        r#"STRENDS(STR(?o), "3")"#,
        r#"REGEX(?o, "^label [0-4]$", "i")"#,
        r#"REGEX(STR(?o), "label")"#,
        r#"LANGMATCHES(LANG(?o), "en")"#,
        r#"LANGMATCHES(LANG(?o), "de") && CONTAINS(?o, "1")"#,
        r#"LANGMATCHES(LANG(?o), "*")"#,
        r#"LANG(?o) = """#,
        r#"!CONTAINS(?o, "label")"#,
    ];
    let check = |s: &Store| {
        for f in filters {
            let fast = count(
                s,
                &format!("SELECT (COUNT(*) AS ?c) WHERE {{ ?s ex:label ?o FILTER({f}) }}"),
            );
            // RAND() keeps the filter on the row-by-row evaluator
            let rows = count(
                s,
                &format!(
                    "SELECT (COUNT(*) AS ?c) WHERE {{ ?s ex:label ?o FILTER(RAND() < 2 && ({f})) }}"
                ),
            );
            assert_eq!(fast, rows, "{f}");
            assert_ne!(fast, "0", "{f}");
        }
    };
    check(&s);
    // terms added by updates live in the delta vocabulary
    update::update(
        &s,
        r#"PREFIX ex: <http://ex.org/>
           INSERT DATA { ex:n1 ex:label "label 3, new"@en-US . ex:n2 ex:label "brand new label 3" .
                         ex:n3 ex:label <http://ex.org/label/1new> }"#,
        &QueryOptions::default(),
    )
    .unwrap();
    check(&s);
}

// ---------------------------------------------------------------------------------------
// regressions from the implementation review
// ---------------------------------------------------------------------------------------

fn cached_store(data: &str, format: RdfFormat) -> Store {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    s.load(&[Source::from_bytes(data.as_bytes().to_vec(), format, None)])
        .unwrap();
    s
}

const PREFIXES: &str = "PREFIX ex: <http://ex.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/> ";

#[test]
fn update_operations_do_not_share_cached_where_results() {
    let s = cached_store(DATA, RdfFormat::Turtle);
    let pattern = "?s foaf:knows ?o . ?s a foaf:Person";
    // warm the committed cache with the join both WHERE clauses use
    q(&s, &format!("SELECT ?s WHERE {{ {pattern} }}"));
    update::update(
        &s,
        &format!(
            "{PREFIXES} INSERT {{ ?s ex:first 1 }} WHERE {{ {pattern} }} ;
             DELETE DATA {{ ex:bob foaf:knows ex:carol }} ;
             INSERT {{ ?s ex:second 1 }} WHERE {{ {pattern} }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        strs(&q(&s, "SELECT ?s WHERE { ?s ex:first 1 }")),
        ["alice", "bob"]
    );
    // the second WHERE runs after the delete: bob no longer knows anyone
    assert_eq!(
        strs(&q(&s, "SELECT ?s WHERE { ?s ex:second 1 }")),
        ["alice"]
    );
    // and the committed state is what later queries see
    assert_eq!(
        strs(&q(&s, &format!("SELECT DISTINCT ?s WHERE {{ {pattern} }}"))),
        ["alice"]
    );
}

#[test]
fn cached_paths_respect_the_graph() {
    let s = cached_store(
        "@prefix ex: <http://ex.org/> .
         ex:g1 { ex:a ex:next ex:b . }
         ex:g2 { ex:a ex:next ex:c . }",
        RdfFormat::TriG,
    );
    for _ in 0..2 {
        for (g, end) in [("g1", "b"), ("g2", "c")] {
            let r = q(
                &s,
                &format!("SELECT ?x WHERE {{ GRAPH ex:{g} {{ ex:a ex:next+ ?x }} }}"),
            );
            assert_eq!(strs(&r), [end], "GRAPH ex:{g}");
        }
        let r = q(&s, "SELECT ?g ?x WHERE { GRAPH ?g { ex:a ex:next+ ?x } }");
        assert_eq!(strs(&r), ["g1 b", "g2 c"]);
    }
}

#[test]
fn replace_is_atomic_and_leaves_data_on_parse_errors() {
    use crate::store::ReplaceTarget;
    // the in-place path, then the bulk rebuild path of large replaces
    for bulk_threshold in [StoreOptions::default().bulk_threshold, 0] {
        let s = Store::in_memory(StoreOptions {
            bulk_threshold,
            ..Default::default()
        });
        s.load(&[Source::from_bytes(
            TRIG.as_bytes().to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
        // a comment long enough for the size estimate to count as large
        let pad = format!("# {}\n", "x".repeat(200));
        let g1 = oxrdf::NamedNode::new_unchecked("http://ex.org/g1");
        let bad = Source::from_bytes(
            format!("{pad}<http://ex.org/n> <http://ex.org/p> 7 . this is not turtle").into_bytes(),
            RdfFormat::Turtle,
            Some(g1.clone()),
        );
        let head = s.head_commit().seq;
        assert!(s.replace(ReplaceTarget::Named(g1.clone()), &[bad]).is_err());
        assert_eq!(s.head_commit().seq, head, "{bulk_threshold}");
        assert_eq!(
            strs(&q(&s, "SELECT ?o WHERE { GRAPH ex:g1 { ?s ex:p ?o } }")),
            ["1", "2"],
            "{bulk_threshold}"
        );
        let good = Source::from_bytes(
            format!("{pad}<http://ex.org/n> <http://ex.org/p> 7 .").into_bytes(),
            RdfFormat::Turtle,
            Some(g1.clone()),
        );
        assert_eq!(
            s.replace(ReplaceTarget::Named(g1), &[good]).unwrap(),
            1,
            "{bulk_threshold}"
        );
        assert_eq!(
            strs(&q(&s, "SELECT ?o WHERE { GRAPH ex:g1 { ?s ex:p ?o } }")),
            ["7"]
        );
        // other graphs are untouched
        assert_eq!(
            strs(&q(&s, "SELECT ?o WHERE { GRAPH ex:g2 { ?s ex:p ?o } }")),
            ["3", "4"]
        );
        assert_eq!(strs(&q(&s, "SELECT ?o WHERE { ?s ex:p ?o }")), ["9"]);
        // the commit counts the replacement
        let c = s.head_commit();
        assert_eq!((c.inserted, c.deleted), (1, 2), "{bulk_threshold}");
        // replacing everything
        let all = Source::from_bytes(
            format!("{pad}<http://ex.org/z> <http://ex.org/p> 0 .").into_bytes(),
            RdfFormat::Turtle,
            None,
        );
        assert_eq!(s.replace(ReplaceTarget::All, &[all]).unwrap(), 1);
        assert_eq!(s.snapshot().len(), 1, "{bulk_threshold}");
    }
}

#[test]
fn join_expansion_respects_the_row_budget() {
    // 300 subjects share one object: the self-join on ?o is a 90,000-pair run
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..300 {
        ttl.push_str(&format!("ex:s{i} ex:p ex:x .\n"));
    }
    let s = cached_store(&ttl, RdfFormat::Turtle);
    let opts = QueryOptions {
        max_rows: Some(1000),
        ..Default::default()
    };
    let r = query(
        s.snapshot(),
        "SELECT * WHERE { ?a <http://ex.org/p> ?o . ?b <http://ex.org/p> ?o }",
        &opts,
    );
    assert!(
        matches!(
            r,
            Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                kind: crate::error::BudgetKind::Rows,
                ..
            }))
        ),
        "{:?}",
        r.err()
    );
}

#[test]
fn updates_store_only_valid_rdf() {
    let s = store();
    let opts = QueryOptions::default();
    for u in [
        // literal predicate, new to the store (delta vocabulary)
        r#"INSERT { <urn:z> ?p <urn:o> } WHERE { VALUES ?p { "invalid predicate" } }"#,
        // literal subject
        r#"INSERT { ?s <urn:p> <urn:o> } WHERE { BIND("not a subject" AS ?s) }"#,
        // triple term as subject
        r#"INSERT { ?t <urn:p> <urn:o> } WHERE { BIND(<<( <urn:a> <urn:b> <urn:c> )>> AS ?t) }"#,
        // literal graph name
        r#"INSERT { GRAPH ?g { <urn:a> <urn:p> 1 } } WHERE { BIND("g" AS ?g) }"#,
    ] {
        let st = update::update(&s, u, &opts).unwrap();
        assert_eq!(st.inserted, 0, "{u}");
    }
    let st = update::update(
        &s,
        "INSERT { <urn:z> ?p ?t } WHERE { VALUES ?p { <urn:p> } BIND(<<( <urn:a> <urn:b> <urn:c> )>> AS ?t) }",
        &opts,
    )
    .unwrap();
    assert_eq!(st.inserted, 1);
    // everything stored can be exported
    let mut buf = Vec::new();
    let n = s.dump_nquads(&mut buf).unwrap();
    assert_eq!(n, s.snapshot().len());
}

#[test]
fn filters_beyond_the_planner_mask_are_kept() {
    let s = store();
    for n in [63, 64, 65, 80] {
        let mut text = String::from("SELECT ?p WHERE { ?p foaf:name ?n . ?p foaf:age ?a ");
        for _ in 0..n - 1 {
            text.push_str("FILTER(?a > 0) ");
        }
        // the last, restrictive filter must survive planning
        text.push_str("FILTER(?a > 30) }");
        assert_eq!(strs(&q(&s, &text)), ["carol"], "{n} filters");
    }
}

#[test]
fn initial_bindings_restrict_values() {
    let s = store();
    let one = Term::Literal(oxrdf::Literal::from(1i64));
    let opts = QueryOptions {
        initial_bindings: vec![("x".into(), one)],
        ..Default::default()
    };
    let run = |text: &str| strs(&query(s.snapshot(), text, &opts).unwrap());
    assert_eq!(run("SELECT ?x WHERE { VALUES ?x { 1 2 } }"), ["1"]);
    assert_eq!(
        run("SELECT ?x WHERE { VALUES ?x { 2 3 } }"),
        Vec::<String>::new()
    );
    // UNDEF cells take the bound value; correlated columns keep their rows
    assert_eq!(
        run(
            "SELECT ?x ?y WHERE { VALUES (?x ?y) { (1 \"a\") (2 \"b\") (UNDEF \"c\") (1 \"a\") } }"
        ),
        ["1 a", "1 a", "1 c"]
    );
}

#[test]
fn named_only_protocol_dataset_has_an_empty_default_graph() {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        TRIG.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let opts = QueryOptions {
        named_graph_uris: vec!["http://ex.org/g1".into()],
        ..Default::default()
    };
    let run = |text: &str| strs(&query(s.snapshot(), text, &opts).unwrap());
    assert_eq!(
        run("SELECT ?o WHERE { ?s <http://ex.org/p> ?o }"),
        Vec::<String>::new()
    );
    assert_eq!(
        run("SELECT ?g ?o WHERE { GRAPH ?g { ?s <http://ex.org/p> ?o } }"),
        ["g1 1", "g1 2"]
    );
    let opts = QueryOptions {
        default_graph_uris: vec!["http://ex.org/g2".into()],
        ..Default::default()
    };
    let r = query(
        s.snapshot(),
        "SELECT ?o WHERE { ?s <http://ex.org/p> ?o }",
        &opts,
    )
    .unwrap();
    assert_eq!(strs(&r), ["3", "4"]);
}

#[test]
fn cancelled_or_expired_updates_publish_nothing() {
    let s = store();
    let before = s.snapshot().len();
    let cancelled = QueryOptions {
        cancel: Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        ))),
        ..Default::default()
    };
    let r = update::update(&s, "INSERT DATA { <urn:a> <urn:b> <urn:c> }", &cancelled);
    assert!(
        matches!(r, Err(crate::error::Error::Cancelled)),
        "{:?}",
        r.err()
    );
    let expired = QueryOptions {
        timeout: Some(std::time::Duration::ZERO),
        ..Default::default()
    };
    let r = update::update(
        &s,
        "INSERT { ?s <urn:seen> 1 } WHERE { ?s ?p ?o }",
        &expired,
    );
    assert!(
        matches!(r, Err(crate::error::Error::Timeout)),
        "{:?}",
        r.err()
    );
    assert_eq!(s.snapshot().len(), before);
}

#[test]
fn update_where_clauses_resolve_against_base() {
    let s = store();
    update::update(
        &s,
        r#"BASE <http://example.org/> INSERT { <urn:s> <urn:p> ?x } WHERE { BIND(IRI("relative") AS ?x) }"#,
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(q(&s, "ASK { <urn:s> <urn:p> <http://example.org/relative> }").boolean);
}

#[test]
fn cached_results_obey_the_row_budget() {
    let s = cached_store(DATA, RdfFormat::Turtle);
    let text = "SELECT ?p ?n WHERE { ?p foaf:knows ?o . ?o foaf:name ?n }";
    let full = strs(&q(&s, text));
    assert_eq!(full.len(), 3);
    // the next run is served from the cache
    assert!(has_cached(q(&s, text).plan()));
    let limited = QueryOptions {
        max_rows: Some(2),
        prefixes: vec![("foaf".into(), "http://xmlns.com/foaf/0.1/".into())],
        ..Default::default()
    };
    let r = query(s.snapshot(), text, &limited);
    assert!(
        matches!(
            r,
            Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                kind: crate::error::BudgetKind::Rows,
                ..
            }))
        ),
        "{:?}",
        r.err()
    );
}

#[test]
fn construct_budgets_count_decoded_literals_and_template_fanout() {
    use crate::error::{BudgetKind, Error};
    let s = Store::in_memory(StoreOptions::default());
    let literal = "x".repeat(4096);
    let where_clause = format!("WHERE {{ VALUES ?o {{ \"{literal}\" }} }}");
    // The query literal is a query-local term charged to the query, about 4.2 KB.
    let opts = QueryOptions {
        max_memory_bytes: Some(8192),
        ..Default::default()
    };
    // The literal and the one-row ID table fit; retaining two decoded graph copies does
    // not.
    assert_eq!(
        query(s.snapshot(), &format!("SELECT ?o {where_clause}"), &opts)
            .unwrap()
            .len(),
        1
    );
    for template in ["<urn:s> <urn:p> ?o", "GRAPH <urn:g> { <urn:s> <urn:p> ?o }"] {
        let text = format!("CONSTRUCT {{ {template} }} {where_clause}");
        assert!(matches!(
            query(s.snapshot(), &text, &opts),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        let full = query(s.snapshot(), &text, &QueryOptions::default()).unwrap();
        assert_eq!(full.len(), 1);
        assert!(full.mem_peak_bytes > literal.len() as u64 * 2);
    }

    // One input solution can emit many distinct rows, across both graph kinds.
    let triples: String = (0..20).map(|i| format!("?s <urn:p{i}> 1 . ")).collect();
    for template in [triples.clone(), format!("GRAPH <urn:g> {{ {triples} }}")] {
        let text = format!("CONSTRUCT {{ {template} }} WHERE {{ VALUES ?s {{ <urn:s> }} }}");
        let full = query(s.snapshot(), &text, &QueryOptions::default()).unwrap();
        assert_eq!(full.len(), 20);
        for (opts, kind) in [
            (
                QueryOptions {
                    max_rows: Some(8),
                    ..Default::default()
                },
                BudgetKind::Rows,
            ),
            (
                QueryOptions {
                    max_rows_produced: Some(8),
                    ..Default::default()
                },
                BudgetKind::RowsProduced,
            ),
        ] {
            assert!(matches!(
                query(s.snapshot(), &text, &opts),
                Err(Error::BudgetExceeded(b)) if b.kind == kind
            ));
        }
    }
    // Failed graph assembly does not leak its charges into another query.
    assert_eq!(
        query(
            s.snapshot(),
            "CONSTRUCT { <urn:s> <urn:p> 1 } WHERE {}",
            &opts
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn construct_checks_cancellation_after_where_execution() {
    use crate::error::Error;
    use std::sync::atomic::Ordering;
    let s = Store::in_memory(StoreOptions::default());
    let r = query(
        s.snapshot(),
        "SELECT ?s WHERE { VALUES ?s { <urn:s> } }",
        &QueryOptions::default(),
    )
    .unwrap();
    let Query::Construct { template, .. } = parse_query(
        "CONSTRUCT { ?s <urn:p> 1 } WHERE { VALUES ?s { <urn:s> } }",
        None,
        &[],
    )
    .unwrap() else {
        unreachable!()
    };
    r.test_context().cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        construct(r.test_context(), r.test_table(), &template, &[]),
        Err(Error::Cancelled)
    ));
    let mut ctx = Ctx::new(s.snapshot());
    ctx.deadline = Some(Instant::now() - Duration::from_secs(1));
    assert!(matches!(
        construct(&Arc::new(ctx), &Table::unit(), &template, &[]),
        Err(Error::Timeout)
    ));
}

#[test]
fn memory_budget_fails_the_query_and_releases_its_charges() {
    use crate::error::{BudgetKind, Error};
    let s = store();
    let snap = s.snapshot();
    // The retained result's own backing, its variables and its final table are
    // charged, so even a one-row answer needs more than 1 KiB.
    let o = QueryOptions {
        max_memory_bytes: Some(4096),
        ..Default::default()
    };
    match query(snap.clone(), "SELECT * { ?a ?b ?c . ?d ?e ?f }", &o) {
        Err(Error::BudgetExceeded(b)) => {
            assert_eq!((b.kind, b.limit), (BudgetKind::Memory, 4096));
            assert!(b.requested > 4096);
            let msg = Error::BudgetExceeded(b).to_string();
            assert!(
                msg.starts_with("query exceeds its memory budget: needs about "),
                "{msg}"
            );
            assert!(msg.ends_with("limit 4.0 KiB"), "{msg}");
        }
        r => panic!("{:?}", r.map(|r| r.len())),
    }
    // a small query under the same budget runs
    let r = query(snap.clone(), "SELECT * { ?s ?p ?o } LIMIT 1", &o).unwrap();
    assert_eq!(r.len(), 1);
    // charges are per context: nothing leaked into later queries
    let r = query(snap, "SELECT * { ?s ?p ?o }", &QueryOptions::default()).unwrap();
    let n = r.len() as u64;
    assert!(
        r.mem_peak_bytes >= n * 3 * 8,
        "{} for {n} rows",
        r.mem_peak_bytes
    );
}

#[test]
fn memory_budget_applies_to_cached_results_and_updates() {
    use crate::error::{BudgetKind, Error};
    let s = cached_store(DATA, RdfFormat::Turtle);
    let text = "SELECT * WHERE { ?a ?b ?c . ?d ?e ?f }";
    let full = q(&s, text);
    assert!(has_cached(q(&s, text).plan()));
    let o = QueryOptions {
        max_memory_bytes: Some(full.mem_peak_bytes / 2),
        ..Default::default()
    };
    assert!(matches!(
        query(s.snapshot(), text, &o),
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
    ));
    // the WHERE clause of an update fails before anything is written
    let before = s.snapshot().len();
    let o = QueryOptions {
        max_memory_bytes: Some(1024),
        ..Default::default()
    };
    let r = update::update(
        &s,
        "INSERT { ?a <urn:x> ?d } WHERE { ?a ?b ?c . ?d ?e ?f }",
        &o,
    );
    assert!(
        matches!(r, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        r.map(|s| s.inserted)
    );
    assert_eq!(s.snapshot().len(), before);
    let st = update::update(
        &s,
        "INSERT { ?a <urn:x> 1 } WHERE { ?a a <http://xmlns.com/foaf/0.1/Person> }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(st.inserted, 3);
    assert!(st.mem_peak_bytes >= 3 * 8);
}

/// Results serialized from chunks of rows decoded in id order (with blank nodes, inline
/// literals, unbound values and terms added by updates) match the terms decoded one by
/// one, across chunk boundaries, with a row limit and for a result of one chunk.
#[test]
fn serialized_terms_match_terms_decoded_one_by_one() {
    use results::SolutionsFormat;
    let mut nt = String::new();
    for i in 0..70_000 {
        nt.push_str(&format!(
            "<http://ex.org/s{}> <http://ex.org/p{}> \"v{}\"@en .\n",
            i,
            i % 7,
            i % 50_000
        ));
        if i % 1000 == 0 {
            nt.push_str(&format!(
                "_:b{i} <http://ex.org/q> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
    }
    let s = Store::in_memory(Default::default());
    s.load(&[crate::io::Source::from_bytes(
        nt.into_bytes(),
        crate::io::RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    update::update(
        &s,
        "INSERT DATA { <http://ex.org/new> <http://ex.org/p1> \"fresh\" }",
        &QueryOptions::default(),
    )
    .unwrap();
    let r = q(
        &s,
        "SELECT ?s ?o ?x { ?s ?p ?o OPTIONAL { ?s <http://ex.org/q> ?x } }",
    );
    assert!(r.test_table().len() > 70_000);
    for send in [None, Some(66_000), Some(1_000)] {
        let mut got = Vec::new();
        results::write_solutions(&r, SolutionsFormat::Tsv, &mut got, send).unwrap();
        let vars: Vec<oxrdf::Variable> = r
            .variables()
            .iter()
            .map(|v| oxrdf::Variable::new_unchecked(v.clone()))
            .collect();
        let mut ser =
            sparesults::QueryResultsSerializer::from_format(sparesults::QueryResultsFormat::Tsv)
                .serialize_solutions_to_writer(Vec::new(), vars.clone())
                .unwrap();
        let n = send.unwrap_or(r.test_table().len());
        for row in r.test_application_rows().into_iter().take(n) {
            ser.serialize(
                row.iter()
                    .zip(&vars)
                    .filter_map(|(t, v)| t.as_ref().map(|t| (v.as_ref(), t.as_ref()))),
            )
            .unwrap();
        }
        let want = ser.finish().unwrap();
        assert_eq!(got.len(), want.len());
        assert!(got == want);
    }
}

#[test]
fn limited_writer_enforces_the_result_size() {
    use crate::error::{BudgetKind, Error};
    use results::{LimitedWriter, SolutionsFormat};
    let s = store();
    let r = q(&s, "SELECT * { ?s ?p ?o }");
    let mut buf = Vec::new();
    results::write_solutions(&r, SolutionsFormat::Tsv, &mut buf, None).unwrap();
    let size = buf.len() as u64;
    // exactly the size fits
    let mut w = LimitedWriter::new(Vec::new(), Some(size), None);
    results::write_solutions(&r, SolutionsFormat::Tsv, &mut w, None).unwrap();
    assert_eq!(w.written(), size);
    // one byte less does not
    let mut w = LimitedWriter::new(Vec::new(), Some(size - 1), None);
    let e = results::write_solutions(&r, SolutionsFormat::Tsv, &mut w, None).unwrap_err();
    match w.classify(e) {
        Error::BudgetExceeded(b) => {
            assert_eq!((b.kind, b.limit), (BudgetKind::ResultBytes, size - 1));
            assert!(b.requested > size - 1);
        }
        e => panic!("{e}"),
    }
    // a cancelled request stops writing
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut w = LimitedWriter::new(Vec::new(), None, Some(cancel));
    let big = vec![b'x'; 128 << 10];
    let e = std::io::Write::write_all(&mut w, &big).unwrap_err();
    assert!(matches!(w.classify(Error::Io(e)), Error::Cancelled));
}

#[test]
fn exports_read_through_the_block_cache() {
    let s = store();
    let before = s.cache().bytes();
    let mut out = Vec::new();
    let n = s.dump_nquads(&mut out).unwrap();
    assert!(n > 0);
    // a full export decodes every block but keeps none of them
    assert_eq!(s.cache().bytes(), before);
    // a query still fills the cache, and the export can use what it holds
    q(&s, "SELECT * { ?s ?p ?o }");
    let warm = s.cache().bytes();
    assert!(warm > before);
    let mut again = Vec::new();
    assert_eq!(s.dump_nquads(&mut again).unwrap(), n);
    assert_eq!(s.cache().bytes(), warm);
    assert_eq!(out, again);
}

/// The rows of every executed operator in a plan, summed.
fn plan_rows(p: &PlanInfo) -> u64 {
    p.actual_rows.max(0) as u64 + p.children.iter().map(plan_rows).sum::<u64>()
}

#[test]
fn rows_produced_sums_every_operator_and_is_a_budget() {
    use crate::error::{BudgetKind, Error};
    let s = store();
    let snap = s.snapshot();
    let text = "SELECT * { ?a ?b ?c . ?d ?e ?f }";
    let free = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let r = query(snap.clone(), text, &free).unwrap();
    let n = query(snap.clone(), "SELECT * { ?s ?p ?o }", &free)
        .unwrap()
        .len() as u64;
    // two scans of n rows and their n² cross product
    assert_eq!(r.len() as u64, n * n);
    assert_eq!(r.rows_produced, plan_rows(r.plan()));
    assert!(r.rows_produced >= n * n + 2 * n, "{}", r.rows_produced);
    // a budget above the largest intermediate result but below the total still fails:
    // it counts the work of all operators, not one table
    let limit = n * n + n;
    let o = QueryOptions {
        max_rows_produced: Some(limit),
        no_cache: true,
        ..Default::default()
    };
    match query(snap.clone(), text, &o) {
        Err(Error::BudgetExceeded(b)) => {
            assert_eq!((b.kind, b.limit), (BudgetKind::RowsProduced, limit));
            assert!(b.requested > limit);
            assert_eq!(BudgetKind::RowsProduced.as_str(), "rows-produced");
            let msg = Error::BudgetExceeded(b).to_string();
            assert!(msg.starts_with("query exceeds its work budget"), "{msg}");
        }
        r => panic!("{:?}", r.map(|r| r.len())),
    }
    // exactly the total fits
    let o = QueryOptions {
        max_rows_produced: Some(r.rows_produced),
        no_cache: true,
        ..Default::default()
    };
    assert_eq!(query(snap.clone(), text, &o).unwrap().len() as u64, n * n);
    // a cached result counts as produced too
    let c = cached_store(DATA, RdfFormat::Turtle);
    q(&c, text);
    let hit = q(&c, text);
    assert!(has_cached(hit.plan()));
    assert!(hit.rows_produced >= n * n, "{}", hit.rows_produced);
    let o = QueryOptions {
        max_rows_produced: Some(n * n - 1),
        ..Default::default()
    };
    assert!(matches!(
        query(c.snapshot(), text, &o),
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::RowsProduced
    ));
}

#[test]
fn rows_produced_is_shared_by_the_operations_of_an_update() {
    use crate::error::{BudgetKind, Error};
    let s = store();
    let before = s.snapshot().len();
    let free = QueryOptions::default();
    let one = "INSERT { ?a <urn:x> ?d } WHERE { ?a a <http://xmlns.com/foaf/0.1/Person> . ?d a <http://xmlns.com/foaf/0.1/Person> }";
    let undo = "DELETE WHERE { ?a <urn:x> ?d }";
    let single = update::update(&s, one, &free).unwrap();
    assert!(single.rows_produced > 0);
    update::update(&s, undo, &free).unwrap();
    assert_eq!(s.snapshot().len(), before);
    // one operation fits the budget, two of them together do not; nothing is written
    let o = QueryOptions {
        max_rows_produced: Some(single.rows_produced),
        ..Default::default()
    };
    update::update(&s, one, &o).unwrap();
    update::update(&s, undo, &free).unwrap();
    let r = update::update(&s, &format!("{one} ; {one}"), &o);
    assert!(
        matches!(r, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::RowsProduced),
        "{:?}",
        r.map(|s| s.inserted)
    );
    assert_eq!(s.snapshot().len(), before);
}

#[test]
fn union_default_graph_per_request() {
    let count = |s: &Store, text: &str, u: Option<bool>| -> usize {
        let opts = QueryOptions {
            union_default_graph: u,
            ..Default::default()
        };
        query(s.snapshot(), text, &opts).unwrap().test_table().len()
    };
    for store_union in [false, true] {
        let s = Store::in_memory(StoreOptions {
            union_default_graph: store_union,
            ..Default::default()
        });
        s.load(&[Source::from_bytes(
            TRIG.as_bytes().to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
        let all = "SELECT * { ?s ?p ?o }";
        let named = "SELECT * { GRAPH ?g { ?s ?p ?o } }";
        // the store's setting, then each override; the cache keeps them apart
        for _ in 0..2 {
            assert_eq!(count(&s, all, None), if store_union { 4 } else { 1 });
            assert_eq!(count(&s, all, Some(true)), 4);
            assert_eq!(count(&s, all, Some(false)), 1);
            // the named graphs stay as they are
            assert_eq!(count(&s, named, Some(true)), 4);
            assert_eq!(count(&s, named, Some(false)), 4);
        }
        // an update's WHERE sees the same default graph
        let opts = QueryOptions {
            union_default_graph: Some(true),
            ..Default::default()
        };
        let st = update::update(
            &s,
            "INSERT { <http://ex.org/copy> <http://ex.org/p> ?o } WHERE { ?s ?p ?o }",
            &opts,
        )
        .unwrap();
        assert_eq!(st.inserted, 4);
    }
}

/// Planning a pattern that binds only its predicate takes the predicate's count from the
/// statistics, so it decodes no block on a cold cache (spec X07, the remaining cold
/// gaps). Before, the count decoded both end blocks of the predicate's range.
#[test]
fn planning_a_predicate_pattern_decodes_no_block() {
    let s = store();
    let snap = s.snapshot();
    let before = snap.cache.misses();
    let (_, plan) = explain(
        snap.clone(),
        "SELECT ?s ?n WHERE { ?s <http://xmlns.com/foaf/0.1/name> ?n }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(plan.estimated_rows, 4.0, "{plan:?}");
    assert_eq!(snap.cache.misses(), before, "planning decoded a block");
}

/// Counting every triple, or the triples of each predicate, needs no term of the
/// vocabulary, so planning looks none up: on a cold file that read is the whole wait.
#[test]
fn planning_a_count_of_all_triples_looks_up_no_term() {
    let s = store();
    let snap = s.snapshot();
    let misses = snap.cache.misses();
    let run = |text: &str| {
        crate::sparql::query(snap.clone(), text, &QueryOptions::default())
            .unwrap()
            .test_application_rows()
            .len()
    };
    let finds = crate::vocab::finds_on_this_thread;
    let before = finds();
    assert_eq!(run("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }"), 1);
    assert_eq!(finds(), before, "the count of all triples looked a term up");
    assert_eq!(
        run("SELECT ?p (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?p"),
        6
    );
    assert_eq!(finds(), before, "the counts by predicate looked a term up");
    assert!(snap.generation.charsets.get().is_none());
    assert_eq!(snap.cache.misses(), misses, "a count decoded a block");
    // a constant predicate still finds the class predicate for its star items
    run("SELECT ?s WHERE { ?s <http://xmlns.com/foaf/0.1/name> ?n }");
    assert!(snap.generation.charsets.get().is_some());
    // and the lookups of a plan are counted on this thread
    assert!(finds() > before);
}

/// The counts that answer without reading the index follow commits, a compaction and a
/// reopen.
#[test]
fn counts_from_metadata_stay_exact_across_commits_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let all = "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }";
    let classes = "SELECT ?c (COUNT(?s) AS ?n) WHERE { ?s a ?c } GROUP BY ?c ORDER BY ?c";
    let check = |s: &Store, total: usize, persons: usize| {
        let rows = q(s, "SELECT * WHERE { ?s ?p ?o }")
            .test_application_rows()
            .len();
        assert_eq!(rows, total);
        // the count comes from memory in every state of the store: it looks no term up
        // and reads no block, so an idle drive has nothing to wake up for
        let snap = s.snapshot();
        let before = (crate::vocab::finds_on_this_thread(), snap.cache.misses());
        assert_eq!(count(s, all), total.to_string());
        assert_eq!(
            (crate::vocab::finds_on_this_thread(), snap.cache.misses()),
            before,
            "the count read the store"
        );
        let of_classes = count(s, classes);
        assert!(
            of_classes.contains(&format!("Person {persons}")),
            "{of_classes}"
        );
    };
    let update = |s: &Store, text: &str| {
        crate::sparql::update::update(s, text, &QueryOptions::default()).unwrap();
    };
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    check(&s, 18, 3);
    s.compact().unwrap();
    check(&s, 18, 3);
    update(
        &s,
        "INSERT DATA { <urn:a> a <http://xmlns.com/foaf/0.1/Person> . <urn:a> <urn:p> 1, 2 }",
    );
    check(&s, 21, 4);
    update(
        &s,
        "DELETE DATA { <http://ex.org/bob> a <http://xmlns.com/foaf/0.1/Person> }",
    );
    check(&s, 20, 3);
    drop(s);
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    check(&s, 20, 3);
    s.compact().unwrap();
    drop(s);
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let misses = s.snapshot().cache.misses();
    assert_eq!(count(&s, all), "20");
    assert_eq!(
        s.snapshot().cache.misses(),
        misses,
        "the count read a block"
    );
    check(&s, 20, 3);
}

/// The graph column that the block cache fills in follows the graphs of each generation:
/// a store of one graph, one that gained a named graph in a commit and in a compaction,
/// and one that lost it again.
#[test]
fn rows_keep_their_graph_across_generations() {
    let dir = tempfile::tempdir().unwrap();
    let quads: String = (0..20_000)
        .map(|i| format!("<urn:s{i:05}> <urn:p> <urn:o{}> .\n", i % 7))
        .collect();
    let check = |s: &Store, named: usize| {
        let of_default = "SELECT (COUNT(?o) AS ?n) WHERE { VALUES ?s { <urn:s00003> \
            <urn:s09999> <urn:s19999> <urn:x> } ?s <urn:p> ?o }";
        assert_eq!(count(s, of_default), "3");
        assert_eq!(
            count(
                s,
                "SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE { ?s <urn:p> ?o }"
            ),
            "20000"
        );
        assert_eq!(
            count(
                s,
                "SELECT (COUNT(?s) AS ?n) WHERE { GRAPH <urn:g> { ?s <urn:p> ?o } }"
            ),
            named.to_string()
        );
        assert_eq!(
            count(s, "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }"),
            named.to_string()
        );
    };
    let update = |s: &Store, text: &str| {
        crate::sparql::update::update(s, text, &QueryOptions::default()).unwrap();
    };
    let reopen = |s: Store| {
        drop(s);
        Store::open(dir.path(), StoreOptions::default()).unwrap()
    };
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    s.load(&[Source::from_bytes(
        quads.into_bytes(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    s.compact().unwrap();
    check(&s, 0);
    let s = reopen(s);
    check(&s, 0);
    update(
        &s,
        "INSERT DATA { GRAPH <urn:g> { <urn:s00003> <urn:p> <urn:o9> . <urn:x> <urn:p> 1 } }",
    );
    check(&s, 2);
    let s = reopen(s);
    check(&s, 2);
    s.compact().unwrap();
    check(&s, 2);
    let s = reopen(s);
    check(&s, 2);
    update(&s, "DROP GRAPH <urn:g>");
    check(&s, 0);
    s.compact().unwrap();
    let s = reopen(s);
    check(&s, 0);
}

/// A damaged fence of a `flat` `gspo`, which opening does not verify, must not make rows of
/// several graphs look like rows of one.
#[test]
fn a_damaged_fence_does_not_give_every_row_one_graph() {
    let open = |named: bool| {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), crate::store::flat_options()).unwrap();
        let nq = if named {
            "<urn:a> <urn:p> <urn:o> .\n<urn:b> <urn:p> <urn:o> <urn:g> .\n"
        } else {
            "<urn:a> <urn:p> <urn:o> .\n"
        };
        s.load_base(&[Source::from_bytes(
            nq.as_bytes().to_vec(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
        (dir, s)
    };
    let (_dir, s) = open(true);
    let generation = s.snapshot().generation.clone();
    let mut perms = generation.perms.clone();
    let gspo = &mut perms[crate::index::Perm::Gspo.index()];
    let mut blocks = gspo.blocks.to_vec();
    let first = blocks[0].first[0];
    let last = blocks.last_mut().unwrap();
    assert_ne!(last.last[0], first);
    last.last[0] = first;
    gspo.blocks = Arc::new(blocks);
    let (graphs, quads) = (&generation.stats.graphs, generation.meta.quads);
    crate::index::share_graph(&mut perms, graphs, quads);
    assert!(perms.iter().all(|p| p.shared_graph().is_none()));
    // nor does a count of the fences' graph that leaves quads out
    crate::index::share_graph(&mut perms, &[(first, quads - 1)], quads);
    assert!(perms.iter().all(|p| p.shared_graph().is_none()));

    let (_dir, s) = open(false);
    let generation = s.snapshot().generation.clone();
    for p in &generation.perms {
        assert_eq!(p.shared_graph(), Some(crate::id::Id::DEFAULT_GRAPH.0));
    }
}

/// Regression tests for two rows the engine dropped that SPARQL 1.1 produces (roadmap
/// items 433 and 434). The F13 differential generator found both. Each expectation is
/// derived from the algebra in the comments and matches Apache Jena's reference engine.
mod generator_divergences {
    use super::*;

    fn store_with(ttl: &str) -> Store {
        let s = Store::in_memory(StoreOptions::default());
        let data = format!("@prefix : <http://ex/> .\n{ttl}");
        s.load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        s
    }

    fn rows(s: &Store, text: &str) -> Vec<String> {
        let r = query(
            s.snapshot(),
            &format!("PREFIX : <http://ex/> {text}"),
            &QueryOptions::default(),
        )
        .unwrap_or_else(|e| panic!("{text}: {e}"));
        strs(&r)
    }

    /// Every query whose rows differ from its expectation, so that one run names them all.
    fn check(s: &Store, cases: &[(String, Vec<&str>)]) {
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(text, want)| {
                let got = rows(s, text);
                (got != *want).then(|| format!("{text}\n  got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn nan_is_not_equal_to_itself() {
        for dt in ["double", "float"] {
            let nan = format!("\"NaN\"^^<http://www.w3.org/2001/XMLSchema#{dt}>");
            let s = store_with(&format!(":a :p {nan} . :b :p {nan} ."));
            let all = vec!["a", "b"];
            let cases: Vec<(String, Vec<&str>)> = [
                ("?v = ?v".to_string(), false),
                ("?v != ?v".into(), true),
                (format!("?v = {nan}"), false),
                (format!("{nan} != ?v"), true),
                (format!("?v IN ({nan})"), false),
                (format!("?v NOT IN ({nan}, 1)"), true),
                (format!("{nan} = {nan}"), false),
                (format!("?v >= {nan} || ?v <= {nan}"), false),
                ("sameTerm(?v, ?v)".into(), true),
                (format!("sameTerm(?v, {nan})"), true),
            ]
            .into_iter()
            .map(|(f, holds)| {
                (
                    format!("SELECT (STRAFTER(STR(?s), 'ex/') AS ?n) {{ ?s :p ?v FILTER({f}) }} ORDER BY ?n"),
                    if holds { all.clone() } else { vec![] },
                )
            })
            .chain([
                // two inputs linked by the equality alone
                (
                    "SELECT ?s { ?s :p ?v . ?t :p ?w FILTER(?v = ?w) }".to_string(),
                    vec![],
                ),
                (
                    "SELECT (COUNT(*) AS ?n) { ?s :p ?v . ?t :p ?w FILTER(?v != ?w) }".into(),
                    vec!["4"],
                ),
                // a join and DISTINCT compare terms
                (
                    "SELECT (COUNT(*) AS ?n) { ?s :p ?v . ?t :p ?v }".into(),
                    vec!["4"],
                ),
                (
                    "SELECT (COUNT(DISTINCT ?v) AS ?n) { ?s :p ?v }".into(),
                    vec!["1"],
                ),
            ])
            .collect();
            check(&s, &cases);
        }
    }

    // Item 433. With `:a :p 1 . :a :q 1 . :c :r :a`, the UNION yields {x=a} and {y=a}.
    // Joined with `?z :r ?x` ({z=c, x=a}) these give {x=a, z=c} and {x=a, y=a, z=c}, since
    // the second branch shares no variable with the pattern. The filter is an error on
    // the first row, where ?y is unbound, and true on the second, so one row survives.
    const UNION_DATA: &str = ":a :p 1 . :a :q 1 . :c :r :a .";

    #[test]
    fn a_filter_across_union_branches_keeps_the_row_the_join_completes() {
        let s = store_with(UNION_DATA);
        let mut cases: Vec<(String, Vec<&str>)> = [
            "sameTerm(?x, ?y)",
            "?x = ?y",
            "?y = ?x",
            "sameTerm(?y, ?x)",
            "!(?x != ?y)",
            "STR(?x) = STR(?y)",
            "BOUND(?x) && BOUND(?y)",
            "BOUND(?y)",
        ]
        .into_iter()
        .map(|f| {
            (
                format!(
                    "SELECT ?x ?y ?z WHERE {{ {{ ?x :p 1 }} UNION {{ ?y :q 1 }} ?z :r ?x \
                     FILTER({f}) }}"
                ),
                vec!["a a c"],
            )
        })
        .collect();
        // the pattern first, with the UNION after it
        cases.push((
            "SELECT ?x ?y ?z WHERE { ?z :r ?x { ?x :p 1 } UNION { ?y :q 1 } \
             FILTER(sameTerm(?x, ?y)) }"
                .into(),
            vec!["a a c"],
        ));
        check(&s, &cases);
    }

    // OPTIONAL in place of UNION. `?z :r ?x OPTIONAL { ?y :q 1 }` gives {z=c, x=a, y=a},
    // and the filter keeps it. In the braced form the OPTIONAL group gives {z=c, x=a}
    // with ?y unbound, the join with `?y :q 1` adds y=a, and the filter keeps the row.
    #[test]
    fn a_filter_across_an_optional_keeps_the_joined_row() {
        let s = store_with(UNION_DATA);
        let mut cases: Vec<(String, Vec<&str>)> = [
            "SELECT ?x ?y ?z WHERE { ?z :r ?x OPTIONAL { ?y :q 1 } FILTER(sameTerm(?x, ?y)) }",
            "SELECT ?x ?y ?z WHERE { ?z :r ?x OPTIONAL { ?y :q 1 } FILTER(?x = ?y) }",
            "SELECT ?x ?y ?z WHERE { OPTIONAL { ?y :q 1 } ?z :r ?x FILTER(?x = ?y) }",
        ]
        .into_iter()
        .map(|t| (t.to_string(), vec!["a a c"]))
        .collect();
        for f in ["sameTerm(?x, ?y)", "?x = ?y", "BOUND(?y)"] {
            cases.push((
                format!(
                    "SELECT ?x ?y ?z WHERE {{ {{ ?z :r ?x OPTIONAL {{ ?x :nope ?y }} }} \
                     ?y :q 1 FILTER({f}) }}"
                ),
                vec!["a a c"],
            ));
        }
        check(&s, &cases);
    }

    // A BIND whose expression fails leaves its variable unbound. `?x :p ?o` with the BIND
    // gives {x=a, o=1}, the join with `?y :q 1` adds y=a, and the filter keeps the row.
    #[test]
    fn a_filter_after_a_failed_bind_keeps_the_joined_row() {
        let s = store_with(UNION_DATA);
        let cases: Vec<(String, Vec<&str>)> = ["BOUND(?y)", "?x = ?y"]
            .into_iter()
            .map(|f| {
                (
                    format!(
                        "SELECT ?x ?y WHERE {{ ?x :p ?o BIND(?nope AS ?y) ?y :q 1 FILTER({f}) }}"
                    ),
                    vec!["a a"],
                )
            })
            .collect();
        check(&s, &cases);
    }

    // Item 434. VALUES ?x { UNDEF } is one solution with no bindings, the identity of
    // join, so the group equals the path alone: {x=c, y=e}. BOUND(?x) holds on it. The
    // `*` and `?` forms also match the zero-length path from every term of the graph to
    // itself, here :c and :e.
    #[test]
    fn an_undef_values_row_leaves_a_path_subject_free() {
        let s = store_with(":c :knows :e .");
        let ce = vec!["c e"];
        let star = vec!["c c", "c e", "e e"];
        let cases: Vec<(String, Vec<&str>)> = [
            ("VALUES ?x { UNDEF } ?x :knows+ ?y FILTER(BOUND(?x))", &ce),
            ("VALUES ?x { UNDEF } ?x :knows+ ?y FILTER(?x = :c)", &ce),
            ("VALUES ?x { UNDEF } ?x :knows ?y FILTER(BOUND(?x))", &ce),
            ("VALUES ?x { UNDEF } ?x :knows+ ?y", &ce),
            ("?x :knows+ ?y VALUES ?x { UNDEF } FILTER(BOUND(?x))", &ce),
            ("VALUES ?y { UNDEF } ?x :knows+ ?y FILTER(BOUND(?y))", &ce),
            (
                "VALUES (?x ?y) { (UNDEF UNDEF) } ?x :knows+ ?y FILTER(BOUND(?x))",
                &ce,
            ),
            (
                "VALUES ?x { UNDEF } ?x :knows/:knows* ?y FILTER(BOUND(?x))",
                &ce,
            ),
            (
                "VALUES ?x { UNDEF } ?x :knows|:likes ?y FILTER(BOUND(?x))",
                &ce,
            ),
            ("VALUES ?x { UNDEF } ?x :knows* ?y FILTER(BOUND(?x))", &star),
            ("VALUES ?x { UNDEF } ?x :knows? ?y FILTER(BOUND(?x))", &star),
            (
                "VALUES ?x { UNDEF } ?x ^:knows ?y FILTER(?x = :e)",
                &vec!["e c"],
            ),
        ]
        .into_iter()
        .map(|(body, want)| (format!("SELECT ?x ?y WHERE {{ {body} }}"), want.clone()))
        .collect();
        check(&s, &cases);
    }

    // Mixed rows. The UNDEF row joins every path row, and the bound row joins the rows
    // that start at :c, so {x=c, y=e} comes back twice. A bound row that starts no path
    // adds nothing.
    #[test]
    fn mixed_undef_and_bound_values_rows_each_join_the_path() {
        let s = store_with(":c :knows :e . :d :knows :f .");
        let twice = vec!["c e", "c e", "d f"];
        let cases: Vec<(String, Vec<&str>)> = [
            ("VALUES ?x { UNDEF :c } ?x :knows+ ?y", &twice),
            ("VALUES ?x { :c UNDEF } ?x :knows+ ?y", &twice),
            (
                "VALUES ?x { UNDEF :c } ?x :knows+ ?y FILTER(BOUND(?x))",
                &twice,
            ),
            (
                "VALUES ?x { :c UNDEF } ?x :knows* ?y FILTER(?y != ?x)",
                &twice,
            ),
            (
                "VALUES ?x { UNDEF :zz } ?x :knows+ ?y FILTER(BOUND(?x))",
                &vec!["c e", "d f"],
            ),
        ]
        .into_iter()
        .map(|(body, want)| (format!("SELECT ?x ?y WHERE {{ {body} }}"), want.clone()))
        .collect();
        check(&s, &cases);
    }

    // `:b :r :g` binds ?y=g in every row, and `:g :q :n` gives the one path {x=n, y=g}.
    // The other side leaves ?x unbound in a row, which joins that path. A row with ?x=n
    // joins it too, and a row with ?x=zz does not. The walk has to start at ?y, since
    // starts taken from the ?x column miss the paths of the unbound rows.
    #[test]
    fn a_path_from_a_partly_unbound_subject_starts_at_the_bound_object() {
        let s = store_with(":b :r :g . :g :q :n .");
        let once = vec!["n g"];
        let twice = vec!["n g", "n g"];
        let mut cases: Vec<(String, Vec<&str>)> = Vec::new();
        for path in ["(^:q)+", "(:nope|^:q)+", "(^:q/:nope?)+", "(^:q)*"] {
            for (other, want) in [
                ("{ {} OPTIONAL { ?a :nope ?x } }", &once),
                ("{ VALUES ?x { UNDEF } }", &once),
                ("{ VALUES ?x { UNDEF :n :zz } }", &twice),
                ("{ VALUES ?x { :n UNDEF } }", &twice),
            ] {
                // a `*` path also matches :g to itself
                let filter = if path.ends_with('*') {
                    "FILTER(?x != ?y)"
                } else {
                    ""
                };
                cases.push((
                    format!(
                        "SELECT ?x ?y WHERE {{ {other} {{ ?b :r ?y . ?x {path} ?y }} {filter} }}"
                    ),
                    want.clone(),
                ));
            }
        }
        check(&s, &cases);
    }

    // The ?x of the sub-select is not the outer ?x, since it is not projected, also when
    // the rest of the EXISTS group reads the outer one. `:a :p :b` gives {x=a, y=b}, and
    // the sub-select has the solution {z=a} whatever ?x is outside.
    #[test]
    fn exists_does_not_substitute_into_the_hidden_variables_of_a_sub_select() {
        let s = store_with(":a :p :b .");
        let cases: Vec<(String, Vec<&str>)> = [
            ("{ SELECT ?z { ?z :p ?x } } BIND(?x AS ?w)", vec!["a"]),
            ("{ SELECT ?z { ?z :p ?x } } FILTER(?x = :a)", vec!["a"]),
            ("{ SELECT DISTINCT ?z { ?z :p ?x } } ?x :p ?w", vec!["a"]),
            (
                "{ SELECT (COUNT(*) AS ?n) { ?z :p ?x } } FILTER(?n = 1 && ?x = :a)",
                vec!["a"],
            ),
            // a projected variable is the outer one
            ("{ SELECT ?x { ?z :p ?x } } BIND(?x AS ?w)", vec![]),
            ("{ SELECT ?x { ?x :p ?z } } BIND(?x AS ?w)", vec!["a"]),
        ]
        .into_iter()
        .map(|(group, want)| {
            (
                format!("SELECT ?x WHERE {{ ?x :p ?y FILTER EXISTS {{ {group} }} }}"),
                want,
            )
        })
        .collect();
        check(&s, &cases);
    }

    // An initial binding replaces its variable everywhere, so it reaches the ?x that the
    // sub-select hides from an outer solution. `:none` has no `:p`, and `:b` has one.
    #[test]
    fn an_initial_binding_reaches_the_hidden_variables_of_a_sub_select() {
        let many: String = (0..40).map(|i| format!(":s{i} :p :b . ")).collect();
        for data in [":a :p :b .".to_string(), many] {
            let s = store_with(&format!("{data} :c :q :c ."));
            let all = rows(&s, "SELECT ?s { ?s :p ?o }");
            let with = |body: &str, x: &str| {
                let opts = QueryOptions::default().with_initial_bindings(vec![(
                    "x".into(),
                    oxrdf::NamedNode::new_unchecked(format!("http://ex/{x}")).into(),
                )]);
                let text = format!("PREFIX : <http://ex/> SELECT ?s {{ {body} }}");
                strs(&query(s.snapshot(), &text, &opts).unwrap())
            };
            let hidden = "{ SELECT ?z { ?z :p ?x } }";
            let nested = "?q :p ?r FILTER EXISTS { { SELECT ?z { ?z :p ?x } } }";
            for group in [
                hidden.to_string(),
                format!("{hidden} BIND(?s AS ?w)"),
                format!("{hidden} FILTER(?s = ?s)"),
                format!("{hidden} FILTER(BOUND(?x))"),
                nested.to_string(),
                format!("{nested} BIND(?s AS ?w)"),
            ] {
                // the binding decides whether the sub-select has a solution
                let body = format!("?s :p ?o FILTER EXISTS {{ {group} }}");
                assert_eq!(with(&body, "b"), all, "{body}");
                assert_eq!(with(&body, "none"), Vec::<String>::new(), "{body}");
                // the same ?x bound by each outer solution does not
                let outer = format!("?s :p ?o BIND(:none AS ?x) FILTER EXISTS {{ {group} }}");
                assert_eq!(
                    rows(&s, &format!("SELECT ?s {{ {outer} }}")),
                    all,
                    "{outer}"
                );
                let equal = format!(
                    "?s :p ?o . VALUES ?x {{ :none :c }} FILTER(?x = :none) FILTER EXISTS {{ {group} }}"
                );
                assert_eq!(
                    rows(&s, &format!("SELECT ?s {{ {equal} }}")),
                    all,
                    "{equal}"
                );
            }
            // ?x is also a variable of the group itself, which a key set could correlate on
            let both = "?s :p ?o FILTER EXISTS { ?s :p ?x { SELECT ?z { ?z :q ?x } } }";
            assert_eq!(with(both, "b"), Vec::<String>::new());
            let outer = both.replacen("?o", "?x", 1);
            assert_eq!(rows(&s, &format!("SELECT ?s {{ {outer} }}")), all);
        }
    }

    // The join of the FILTER's group with the UNION is planned in each branch, where the
    // path is one input of two patterns. The planner estimates its join on ?c from the
    // pair of patterns that the path's middle links, and has to reach the same estimate
    // for the plan as for the search that chose it.
    #[test]
    fn a_path_in_a_union_branch_is_estimated_as_its_plan_is() {
        let s = store_with(":a :p false, :b . :b :q :a . :c :q :c .");
        s.compact().unwrap();
        let union = "{ { ?d :p false . ?b :p/:q ?x } UNION { ?b :p 0 } }";
        let cases: Vec<(String, Vec<&str>)> = [
            ("FILTER(EXISTS {})", vec!["a b", "a false"]),
            ("FILTER(?y != :b)", vec!["a false"]),
        ]
        .into_iter()
        .map(|(filter, want)| {
            (
                format!("SELECT ?x ?y WHERE {{ {{ ?x :p ?y {filter} }} {union} }}"),
                want,
            )
        })
        .collect();
        check(&s, &cases);
    }

    // A pattern whose terms the store does not have is planned as an empty node without a
    // graph column, under the BIND too.
    #[test]
    fn a_bind_over_an_impossible_pattern_in_each_graph_has_no_solution() {
        let s = store_with("");
        crate::sparql::update::update(
            &s,
            "PREFIX : <http://ex/> INSERT DATA { GRAPH :g { :a :p :a } GRAPH :h { :a :p :a } }",
            &Default::default(),
        )
        .unwrap();
        let cases: Vec<(String, Vec<&str>)> = [
            "{ :none :p ?g } UNION { ?g :none ?g } BIND(?g AS ?x)",
            ":none :p ?y BIND(?y AS ?x)",
            "{ SELECT ?x { :none :p ?y BIND(?y AS ?x) } }",
            "{ { :none :p ?y } UNION { ?y :none :b } BIND(?y AS ?x) } UNION \
             { { :none :q ?y } UNION { ?y :none :c } BIND(?y AS ?x) }",
            "{ { :none :p ?g } UNION { ?g :none :b } BIND(?g AS ?x) } UNION \
             { { :none :q ?y } UNION { ?y :none :c } BIND(?y AS ?x) }",
            "{ :none :p ?y BIND(?y AS ?x) } UNION { { SELECT ?x { ?x :none :c } } }",
            "{ :none :p ?y BIND(1 AS ?x) } { :none :q ?y BIND(1 AS ?x) }",
        ]
        .into_iter()
        .map(|group| {
            (
                format!("SELECT ?x WHERE {{ GRAPH ?g {{ {group} }} }}"),
                vec![],
            )
        })
        .collect();
        check(&s, &cases);
    }

    // A dataset of FROM NAMED clauses has an empty default graph, where a zero-length path
    // still joins a term to itself, whether or not the store has it. The graph has no
    // nodes, so a path between two variables has no solution, and neither has a graph
    // that the dataset does not have.
    #[test]
    fn a_zero_length_path_matches_a_term_in_an_empty_default_graph() {
        let s = store_with(":a :q :b .");
        crate::sparql::update::update(
            &s,
            "PREFIX : <http://ex/> INSERT DATA { GRAPH :g { :a :q :c } }",
            &Default::default(),
        )
        .unwrap();
        let cases: Vec<(String, Vec<&str>)> = [
            (":a :q* ?x", vec!["a"]),
            (":a :q? ?x", vec!["a"]),
            (":a :none* ?x", vec!["a"]),
            (":a (:q/:q)* ?x", vec!["a"]),
            (":a (:q|:none)* ?x", vec!["a"]),
            ("?x :q* :new", vec!["new"]),
            (":a :q* :a VALUES ?x { :v }", vec!["v"]),
            (":a :q* :b VALUES ?x { :v }", vec![]),
            (":a :q+ ?x", vec![]),
            ("?x :q* ?y", vec![]),
            ("VALUES ?x { :a } ?x :q* ?y", vec![]),
            ("GRAPH :none { :a :q* ?x }", vec![]),
            ("GRAPH :g { :a :q* ?x }", vec!["a", "c"]),
        ]
        .into_iter()
        .map(|(body, want)| (format!("SELECT ?x FROM NAMED :g WHERE {{ {body} }}"), want))
        .collect();
        check(&s, &cases);
    }

    // A FILTER on an object that a VALUES table leaves UNDEF in one row. Subject i has
    // the object i mod 7. The row 2 joins the subjects whose object is 2, the UNDEF row
    // joins every subject with its own object, and the row 1 joins those whose object is
    // 1. `?o > 1` keeps the first set and the part of the second whose object exceeds 1,
    // 34 rows in all. Run on the VALUES rows first, it drops the UNDEF row and keeps the
    // 6 rows of object 2. A store of a few triples plans the scan first and hides this.
    #[test]
    fn a_filter_on_an_undef_values_object_tests_the_joined_value() {
        let ttl: String = (0..40)
            .map(|i| format!(":s{i} <urn:x-p> {} .\n", i % 7))
            .collect();
        let s = store_with(&ttl);
        let rows_of = |keep: fn(u32) -> bool| {
            (0..40u32)
                .filter(move |i| keep(i % 7))
                .map(|i| format!("s{i} {}", i % 7))
        };
        let mut want: Vec<String> = rows_of(|o| o == 2).chain(rows_of(|o| o > 1)).collect();
        want.sort();
        assert_eq!(want.len(), 34);
        let want: Vec<&str> = want.iter().map(String::as_str).collect();
        let cases: Vec<(String, Vec<&str>)> = [
            // the FILTER outside the group of the VALUES
            "{ VALUES ?o { 1 2 UNDEF } ?s <urn:x-p> ?o } FILTER(?o > 1)",
            // the FILTER in the same group as the VALUES
            "VALUES ?o { 1 2 UNDEF } ?s <urn:x-p> ?o FILTER(?o > 1)",
            "?s <urn:x-p> ?o VALUES ?o { 1 2 UNDEF } FILTER(?o > 1)",
        ]
        .into_iter()
        .map(|body| (format!("SELECT ?s ?o WHERE {{ {body} }}"), want.clone()))
        .collect();
        check(&s, &cases);
    }

    // A deferred FILTER still links two components that share no variable. Every
    // element that binds ?x is in the first component, so once the components meet ?x
    // has its final value and the equality can key their join. The UNDEF row joins all
    // n `?s :p ?x` rows and the row :o0 one of them, and each ?x meets the one ?y equal
    // to it, so n + 1 rows come back without the n² product.
    #[test]
    fn a_deferred_equality_still_keys_the_join_of_two_components() {
        let n = 200;
        let ttl: String = (0..n)
            .map(|i| format!(":a{i} :p :o{i} . :o{i} :q {i} .\n"))
            .collect();
        let s = store_with(&ttl);
        let text = "PREFIX : <http://ex/> SELECT * WHERE { VALUES (?x ?k) { (UNDEF 1) (:o0 2) } \
                    ?s :p ?x . ?y :q ?v FILTER(?x = ?y) }";
        let r = query(s.snapshot(), text, &QueryOptions::default()).unwrap();
        assert_eq!(r.test_application_rows().len(), n + 1);
        assert!(has_op(r.plan(), "KeyedJoin"), "{:#?}", r.plan());
    }
}

/// A cursor batch maps an expensive expression on several threads and a cheap one on
/// the calling thread, in row order either way (item 449).
#[test]
fn cursor_batches_spread_expensive_rows_over_the_pool() {
    use std::collections::HashSet;
    let s = store();
    let mut ctx = Ctx::new(s.snapshot());
    ctx.enable_cursor_accounting().unwrap();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    // about 20 µs a row: a batch of 4096 rows costs 80 ms on one thread
    let slow = |i: usize| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_micros(20) {
            std::hint::spin_loop();
        }
        (i, std::thread::current().id())
    };
    let rows = pool
        .install(|| exec::map_batch(&ctx, 4096, true, slow))
        .unwrap();
    assert_eq!(
        rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        (0..4096).collect::<Vec<_>>()
    );
    let threads: HashSet<_> = rows.iter().map(|r| r.1).collect();
    assert!(threads.len() > 1, "an expensive batch ran on one thread");
    // a batch that may not run in parallel, and a cheap one, stay on the calling thread
    let caller = |par: bool, f: &(dyn Fn(usize) -> (usize, std::thread::ThreadId) + Sync)| {
        pool.install(|| {
            let me = std::thread::current().id();
            let rows = exec::map_batch(&ctx, 4096, par, f).unwrap();
            assert_eq!(
                rows.iter().map(|r| r.0).collect::<Vec<_>>(),
                (0..4096).collect::<Vec<_>>()
            );
            rows.iter().all(|r| r.1 == me)
        })
    };
    assert!(caller(false, &slow));
    // a cheap row costs a few nanoseconds, far below the cost that pays for the pool
    let cheap = pool.install(|| {
        let me = rayon::current_thread_index();
        let rows =
            exec::map_batch(&ctx, 1024, true, |i| (i, rayon::current_thread_index())).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            (0..1024).collect::<Vec<_>>()
        );
        rows.iter().all(|r| r.1 == me)
    });
    assert!(cheap, "a cheap batch left the calling thread");
    // a short batch is mapped whole, without the pool
    let short = pool
        .install(|| exec::map_batch(&ctx, 300, true, slow))
        .unwrap();
    assert_eq!(short.len(), 300);
    // a budget without room for the parallel pieces keeps the batch on the calling
    // thread, and with room the pieces are charged
    let mut tight = Ctx::new(s.snapshot());
    tight.enable_cursor_accounting().unwrap();
    tight.mem_limit = 1024;
    assert!(caller_in(&pool, &tight, &slow));
    let before = tight.mem_peak();
    tight.mem_limit = u64::MAX;
    assert!(!caller_in(&pool, &tight, &slow));
    assert!(
        tight.mem_peak() >= before + 3840 * 16,
        "the pieces were charged"
    );
}

/// Whether every row of a 4096-row batch of `f` ran on the thread that called
/// [`exec::map_batch`] under `ctx`.
fn caller_in(
    pool: &rayon::ThreadPool,
    ctx: &Ctx,
    f: &(dyn Fn(usize) -> (usize, std::thread::ThreadId) + Sync),
) -> bool {
    pool.install(|| {
        let me = std::thread::current().id();
        let rows = exec::map_batch(ctx, 4096, true, f).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            (0..4096).collect::<Vec<_>>()
        );
        rows.iter().all(|r| r.1 == me)
    })
}

/// Cursor BIND and FILTER over date functions and decimal arithmetic, which the cursor
/// maps in parallel within a batch, give the eager answers.
#[test]
fn cursor_bind_and_filter_in_parallel_match_eager() {
    let s = Store::in_memory(StoreOptions::default());
    let data = (0..20_000)
        .map(|i| {
            format!(
                "<urn:p:{i}> <urn:born> \"{:04}-{:02}-{:02}\"^^<http://www.w3.org/2001/XMLSchema#date> .\n",
                1500 + i % 500,
                1 + i % 12,
                1 + i % 28
            )
        })
        .collect::<String>();
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    for q in [
        "SELECT ?decade (COUNT(?p) AS ?n) WHERE { ?p <urn:born> ?d \
         BIND(FLOOR(YEAR(?d) / 10) * 10 AS ?decade) } GROUP BY ?decade",
        "SELECT ?p ?d WHERE { ?p <urn:born> ?d FILTER(MONTH(?d) * 31 + DAY(?d) > 200) }",
    ] {
        let eager = query(s.snapshot(), q, &QueryOptions::default()).unwrap();
        let mut want: Vec<String> = eager
            .test_application_rows()
            .iter()
            .map(|r| format!("{r:?}"))
            .collect();
        want.sort();
        let options = CursorOptions {
            batch_rows: 4096,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let got = pool.install(|| {
            let mut c = select_cursor(s.snapshot(), q, &QueryOptions::default(), &options).unwrap();
            let mut got = Vec::new();
            while let Some(b) = c.next_batch().unwrap() {
                for row in 0..b.len() {
                    got.push(format!("{:?}", b.row(row).unwrap()));
                }
            }
            got
        });
        let mut got = got;
        got.sort();
        assert_eq!(got.len(), want.len(), "{q}");
        assert!(!got.is_empty(), "{q}");
        assert_eq!(got, want, "{q}");
    }
}
