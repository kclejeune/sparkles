//! Deeply nested queries, updates and documents fail with an error, never with a stack
//! overflow (which aborts the process). Everything runs on a thread with a 2 MiB stack,
//! what a spawned thread, a tokio thread and a rayon thread get by default.

use spargebra::nesting::{MAX_DEPTH, MAX_NESTING, measure, scan};
use sparkles::Dataset;
use sparkles::io::RdfFormat;
use sparkles::sparql::depth::{
    MAX_PLAN_DEPTH, check_query, check_update, checked_query, checked_update, query_depth,
    with_stack,
};

/// Run `f` on a thread with a 2 MiB stack.
fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

fn dataset() -> Dataset {
    let ds = Dataset::memory();
    ds.load_str(
        "<urn:s> <urn:p> <urn:o> . <urn:s> <urn:p> <urn:s> .",
        RdfFormat::Turtle,
    )
    .unwrap();
    ds
}

fn rep(s: &str, n: usize) -> String {
    s.repeat(n)
}

/// Queries whose brackets (or `!`s) nest `n` levels, for `n` of at least 3.
fn nested_queries(n: usize) -> Vec<(&'static str, String)> {
    let r = rep;
    vec![
        (
            "groups",
            format!("SELECT * {} ?s ?p ?o {}", r("{", n), r("}", n)),
        ),
        (
            "parentheses",
            format!("SELECT * {{ FILTER({}1{}) }}", r("(", n - 2), r(")", n - 2)),
        ),
        (
            "function calls",
            format!(
                "SELECT * {{ FILTER({}1{}) }}",
                r("STR(", n - 2),
                r(")", n - 2)
            ),
        ),
        (
            "unary not",
            format!("SELECT * {{ FILTER({}true) }}", r("!", n - 2)),
        ),
        (
            "blank nodes",
            format!(
                "SELECT * {{ ?s ?p {}?o{} }}",
                r("[ <urn:p> ", n - 1),
                r(" ]", n - 1)
            ),
        ),
        (
            "collections",
            format!("SELECT * {{ ?s ?p {}1{} }}", r("(", n - 1), r(")", n - 1)),
        ),
        (
            "triple terms",
            format!(
                "SELECT * {{ ?s ?p {}<urn:o>{} }}",
                r("<<( <urn:s> <urn:p> ", n - 1),
                r(" )>>", n - 1)
            ),
        ),
        (
            "property paths",
            format!(
                "SELECT * {{ ?s {}<urn:p>{} ?o }}",
                r("(", n - 1),
                r(")", n - 1)
            ),
        ),
        (
            "not exists",
            format!(
                "SELECT * {{ {}?s ?p ?o{} }}",
                r("FILTER NOT EXISTS { ", n - 1),
                r(" }", n - 1)
            ),
        ),
        (
            "optional",
            format!(
                "SELECT * {{ {}?s ?p ?o{} }}",
                r("?s ?p ?o OPTIONAL { ", n - 1),
                r(" }", n - 1)
            ),
        ),
    ]
}

/// Queries that chain `k` operators or group elements at one level.
fn chained_queries(k: usize) -> Vec<(&'static str, String)> {
    let r = rep;
    vec![
        (
            "or",
            format!(
                "SELECT * {{ ?s ?p ?o FILTER(?o = ?o{}) }}",
                r(" || ?o = ?o", k)
            ),
        ),
        (
            "sum",
            format!("SELECT * {{ BIND(1{} AS ?x) }}", r(" + 1", k)),
        ),
        (
            "optional",
            format!("SELECT * {{ ?s ?p ?o {} }}", r("OPTIONAL { ?s ?p ?o } ", k)),
        ),
        (
            "union",
            format!(
                "SELECT * {{ {{ ?s ?p ?o }}{} }}",
                r(" UNION { ?s ?p ?o }", k)
            ),
        ),
        (
            "minus",
            format!(
                "SELECT * {{ ?s ?p ?o {} }}",
                r("MINUS { ?s ?p <urn:x> } ", k)
            ),
        ),
        (
            "path",
            format!("SELECT * {{ ?s <urn:p>{} ?o }}", r("/<urn:p>", k)),
        ),
        (
            "inverse steps in parentheses",
            format!("SELECT * {{ ?s (<urn:p>{}) ?o }}", r("^<urn:p>", k)),
        ),
        (
            "path triples",
            format!("SELECT * {{ ?s ?p ?o . {} }}", r("?s <urn:p>* ?o . ", k)),
        ),
        (
            "filters",
            format!("SELECT * {{ ?s ?p ?o {} }}", r("FILTER(true) ", k)),
        ),
        (
            "describe",
            format!("DESCRIBE <urn:s>{} WHERE {{ ?s ?p ?o }}", r(" <urn:s>", k)),
        ),
    ]
}

fn binds(k: usize) -> String {
    let mut q = String::from("SELECT * { ?s ?p ?o ");
    for i in 0..k {
        q.push_str(&format!("BIND({i} AS ?v{i}) "));
    }
    q.push('}');
    q
}

fn refused<T>(r: sparkles::Result<T>, what: &str, limit: usize) {
    match r {
        Err(e) => assert!(
            e.to_string()
                .contains(&format!("nested deeper than {limit} levels")),
            "{what}: {e}"
        ),
        Ok(_) => panic!("{what}: not refused"),
    }
}

#[test]
fn nesting_is_counted_as_the_parser_recurses() {
    for (what, q) in nested_queries(MAX_NESTING) {
        assert_eq!(measure(&q).brackets, MAX_NESTING, "{what}");
    }
}

#[test]
fn nested_queries_run_up_to_the_limit() {
    on_small_stack(|| {
        let ds = dataset();
        for (what, q) in nested_queries(100) {
            ds.query(&q).unwrap_or_else(|e| panic!("{what}: {e}"));
        }
        // at the limit: the parser takes most stack on this thread
        for (what, q) in &nested_queries(MAX_NESTING)[..4] {
            ds.query(q).unwrap_or_else(|e| panic!("{what}: {e}"));
        }
    });
}

/// Automatic execution parses without measuring the text first when the thread has at
/// least 2 MiB of stack left, as the thread of a server worker has. This is the 8 MiB
/// case, and the 2 MiB thread of the test above takes the measuring branch.
#[test]
fn nested_queries_run_up_to_the_limit_automatically() {
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let ds = dataset();
            for (what, q) in &nested_queries(MAX_NESTING)[..4] {
                ds.query_execution(q)
                    .unwrap_or_else(|e| panic!("{what}: {e}"));
            }
            for (what, q) in nested_queries(MAX_NESTING + 1) {
                refused(ds.query_execution(&q), what, MAX_NESTING);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn nested_blank_node_plan_runs_on_a_small_stack() {
    on_small_stack(|| {
        let ds = dataset();
        let (_, query) = nested_queries(100)
            .into_iter()
            .find(|(shape, _)| *shape == "blank nodes")
            .unwrap();
        let result = ds.query(&query).unwrap();
        assert_eq!(result.len(), 2);
    });
}

#[test]
fn nested_queries_are_refused_past_the_limit() {
    on_small_stack(|| {
        let ds = dataset();
        for n in [MAX_NESTING + 1, 10_000, 100_000] {
            for (what, q) in nested_queries(n) {
                refused(ds.query(&q), what, MAX_NESTING);
            }
        }
        // a subquery nests twice per level
        let sub = |k| {
            format!(
                "SELECT * {{ {}?s ?p ?o{} }}",
                rep("{ SELECT * { ", k),
                rep(" } }", k)
            )
        };
        ds.query(&sub(50)).unwrap();
        refused(ds.query(&sub(5_000)), "subqueries", MAX_NESTING);
    });
}

#[test]
fn chains_are_refused_past_the_limit() {
    on_small_stack(|| {
        let ds = dataset();
        for (i, (what, q)) in chained_queries(100).into_iter().enumerate() {
            ds.query(&q).unwrap_or_else(|e| panic!("{what}: {e}"));
            // the longest chain whose count is at the limit
            let depth = |k: usize| measure(&chained_queries(k)[i].1).depth;
            let ks: Vec<usize> = (0..MAX_DEPTH).collect();
            let k = ks.partition_point(|&k| depth(k) <= MAX_DEPTH) - 1;
            assert!(k > MAX_DEPTH - 8, "{what}: {k}");
            let (_, ok) = &chained_queries(k)[i];
            if !what.starts_with("path") && what != "describe" {
                // (evaluating a path of a thousand steps, a thousand path patterns or the
                // description of a thousand resources takes minutes in a debug build)
                ds.query(ok).unwrap_or_else(|e| panic!("{what}: {e}"));
            }
            refused(ds.query(&chained_queries(k + 1)[i].1), what, MAX_DEPTH);
            refused(ds.query(&chained_queries(100_000)[i].1), what, MAX_DEPTH);
        }
        ds.query(&binds(1000)).unwrap();
        refused(ds.query(&binds(2000)), "binds", MAX_DEPTH);
    });
}

#[test]
fn inverse_steps_in_parentheses_are_refused_not_overflowed() {
    // the parser builds `a^b^c` as a sequence nested once per step, and it overflowed
    // an 8 MiB stack at 20,000 steps
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let ds = dataset();
            let step = "^<urn:p>";
            for k in [20_000, 300_000] {
                let bare = format!("SELECT * {{ ?s (<urn:p>{}) ?o }}", rep(step, k));
                let optional = format!(
                    "SELECT * {{ ?s ?p ?o OPTIONAL {{ ?s (<urn:p>{}) ?o }} }}",
                    rep(step, k)
                );
                for q in [bare, optional] {
                    assert!(measure(&q).depth > MAX_DEPTH, "{k}");
                    refused(ds.query(&q), "inverse steps", MAX_DEPTH);
                }
            }
            // a few steps still run
            ds.query("SELECT * { ?s (<urn:p>^<urn:p>^<urn:p>) ?o }")
                .unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Each object of a property path is a path pattern of its own, joined to the others, so
/// an object list nests the algebra although the path is written once.
#[test]
fn objects_of_a_property_path_are_refused_not_overflowed() {
    let objects = |predicate: &str, object: &str, k: usize| {
        format!(
            "ASK {{ ?s {predicate} {object}{} }}",
            rep(&format!(",{object}"), k - 1)
        )
    };
    on_small_stack(move || {
        let ds = dataset();
        let paths = [
            "<urn:p>*",
            "<urn:p>+",
            "<urn:p>?",
            "(<urn:p>*)",
            "^<urn:p>*",
            "<urn:p>|<urn:q>",
            "!<urn:p>",
            "!(<urn:p>|^a)",
            "a*",
            "<urn:p>{2}",
            "<urn:p> {1,2}",
            "distinct(<urn:p>)",
            "MULTI (<urn:p>)",
            "<urn:p>/<urn:q>*",
            "(<urn:q>*/(<urn:p>))",
        ];
        for p in paths {
            for object in ["1", "?o", "<urn:o>", "\"a\"@en", "[]", "(1)", "-1"] {
                refused(ds.query(&objects(p, object, 100_000)), p, MAX_DEPTH);
            }
            assert!(measure(&objects(p, "1", 300)).depth <= MAX_DEPTH, "{p}");
        }
        refused(
            ds.query(&objects("<urn:p>*", "1", 500_000)),
            "500,000",
            MAX_DEPTH,
        );
        // two path patterns per object
        refused(
            ds.query(&objects("<urn:p>*/<urn:q>*", "1", 600)),
            "steps",
            MAX_DEPTH,
        );
        // wherever the object list is: `@` is a triple with one and `$` the list itself
        for (what, q) in [
            ("after a filter", "ASK { FILTER(?s = 1) @ }"),
            ("after a function filter", "ASK { FILTER <urn:f>(?s) @ }"),
            ("after a triple", "ASK { ?a ?b (1 2), 3 . @ }"),
            (
                "after a predicate",
                "ASK { ?a ?b ?c ; <urn:q> 1, 2 ; <urn:p>* $ }",
            ),
            ("after a group", "ASK { { ?a ?b ?c } @ }"),
            ("after VALUES", "ASK { VALUES (?a ?b) { (1 2) } @ }"),
            ("after BIND", "ASK { BIND(1 AS ?x) @ }"),
            ("in OPTIONAL", "ASK { ?a ?b ?c OPTIONAL { @ } }"),
            ("in GRAPH", "ASK { GRAPH ?g { @ } }"),
            ("in a subquery", "ASK { { SELECT (1 AS ?x) ?s { @ } } }"),
            ("in a blank node", "ASK { ?a ?b [ <urn:p>* $ ] }"),
            ("in a collection", "ASK { ?a ?b (1 [ <urn:p>* $ ]) }"),
            ("with a blank node subject", "ASK { [ ?a ?b ] <urn:p>* $ }"),
            ("with a collection subject", "ASK { (1 2) <urn:p>* $ }"),
            ("with a typed subject", "ASK { \"x\"^^<urn:t> <urn:p>* $ }"),
            ("with a tagged subject", "ASK { \"x\"@en <urn:p>* $ }"),
            ("with a comment", "ASK { ?s <urn:p># , . ;\n* $ }"),
        ] {
            let list = format!("1{}", rep(" , 1", 100_000));
            let q = q.replace(" @ ", " ?s <urn:p>* $ ").replace('$', &list);
            refused(ds.query(&q), what, MAX_DEPTH);
        }
        // parenthesized sequences add up over the property list
        let steps = format!("; (<urn:p>*{}) ?o ", rep("/<urn:p>*", 9));
        refused(
            ds.query(&format!("ASK {{ ?s ?p ?o {} }}", rep(&steps, 200))),
            "sequences",
            MAX_DEPTH,
        );
        assert!(ds.query(&objects("<urn:p>*", "<urn:o>", 20)).is_ok());
    });
}

/// The scan counts the tokens that the parser copies for lists and reifiers.
#[test]
fn repeated_parts_of_triples_are_counted() {
    for (triples, repeated) in [
        ("?s <p> 1 . ?s <q> 2", 0),
        // two further objects repeat the subject and a predicate of one or three tokens
        ("?s <p> 1, 2, 3", 4),
        ("?s ?p 1, 2, 3", 4),
        ("?s <p>|<q> 1, 2, 3", 8),
        ("?s (<p>|<q>)+ 1, 2", 7),
        ("?s <p>/^<q> 1, 2", 5),
        // a further predicate repeats the subject
        ("?s <p> 1 ; <q> 2, 3", 3),
        // `[` and `(` stand for one node, and a triple term is copied whole
        ("[ <p> 1, 2 ] <q> 3, 4", 4),
        ("(1 2 3) <q> 3, 4", 2),
        ("<<( <s> <p> <o> )>> <q> 1, 2", 6),
        // a datatype or a language tag belongs to the literal before it
        ("\"x\"^^<t> <p>|<q> 1, 2, 3", 12),
        ("'x' ^^ x:t <p>|<q> 1, 2, 3", 12),
        ("\"\"\"x\"\"\"@en-GB <p>|<q> 1, 2, 3", 10),
        ("'x' @en--ltr <p>|<q> 1, 2, 3", 10),
        ("\"x\"^^<t> <p> 1 ; <q> 2, 3", 7),
        ("?s <p>|<q> \"x\"^^<t>, 'y'@en, 3", 8),
        ("<<( \"x\"^^<t> <p> <o> )>> <q> 1, 2", 8),
        ("?s <p> \"x\"^^<t> ~ <r>", 5),
        // a reifier copies its triple
        ("?s <p> 1 ~ <r> ~ <t>", 6),
        ("?s <p> 1, 2 {| <q> 3 |}", 5),
        // the arguments of a function are no objects
        ("?s <p> ?o FILTER(?o IN (1, 2, 3))", 0),
        ("VALUES (?a ?b) { (1 2) (3 4) }", 0),
    ] {
        let q = format!("SELECT * {{ {triples} }}");
        assert_eq!(scan(&q).unwrap().repeated, repeated, "{triples}");
    }
    assert!(scan(&rep("{", MAX_NESTING + 1)).is_err());
}

/// The objects of a plain predicate stay in one basic graph pattern and add no level.
#[test]
fn objects_of_a_predicate_are_not_counted_as_nesting() {
    for predicate in ["<urn:p>", "?p", "a", "<urn:p>/<urn:q>", "^<urn:p>"] {
        let q = |k| {
            format!(
                "ASK {{ ?s {predicate} 1{} . ?s <urn:p>* ?o }}",
                rep(", 1", k)
            )
        };
        assert_eq!(measure(&q(5000)), measure(&q(1)), "{predicate}");
    }
    // a path elsewhere does not make later objects count
    let q = |k| format!("ASK {{ ?s <urn:p>* 1 ; <urn:q> 1{} }}", rep(", 1", k));
    assert_eq!(measure(&q(5000)), measure(&q(1)));
    // the sign of a number is not the `+` of a path, after a variable or in a list
    for list in ["?p +1, 2", "?p +1, +2", "<urn:q> 1, +2", "?p -1, -2"] {
        let q = |k| format!("ASK {{ ?s {list}{} }}", rep(", +3, 4", k));
        assert_eq!(measure(&q(5000)), measure(&q(0)), "{list}");
        assert!(measure(&q(5000)).depth < 10, "{list}");
        spargebra::SparqlParser::new()
            .parse_query(&q(1000))
            .unwrap_or_else(|e| panic!("{list}: {e}"));
    }
    // but it is after an IRI, where the longest match reads a path
    let q = |k| format!("ASK {{ ?s <urn:p> +1{} }}", rep(", 2", k));
    assert!(measure(&q(5000)).depth > MAX_DEPTH);
    // nor do operators in a filter or in the data of an update
    let q = |k| {
        format!(
            "ASK {{ FILTER(?a * ?b > 1) ?s <urn:q> 1{} }}",
            rep(", 1", k)
        )
    };
    assert_eq!(measure(&q(5000)), measure(&q(1)));
    let u = format!("INSERT DATA {{ <urn:s> <urn:p> +1{} }}", rep(", +1", 5000));
    assert!(measure(&u).depth < 10);
}

#[test]
fn describe_iris_are_refused_not_overflowed() {
    on_small_stack(|| {
        let q = format!(
            "DESCRIBE {} WHERE {{ ?s ?p ?o }}",
            "<urn:s> ".repeat(100_000)
        );
        refused(dataset().query(&q), "describe", MAX_DEPTH);
        let q = format!("DESCRIBE {} WHERE {{ ?s ?p ?o }}", "<urn:s> ".repeat(1000));
        assert!(measure(&q).depth <= MAX_DEPTH);
    });
}

#[test]
fn a_large_basic_graph_pattern_runs_on_a_small_stack() {
    // the plan of a basic graph pattern joins its triples one after the other, so the
    // executor recurses once per triple pattern
    on_small_stack(|| {
        let ds = dataset();
        let mut q = String::from("SELECT * { ");
        for i in 0..300 {
            q.push_str(&format!("?v{i} <urn:p> ?v{} . ", i + 1));
        }
        q.push('}');
        // ?v0 = <urn:s> follows <urn:s> <urn:p> <urn:s> and ends with <urn:o> or <urn:s>
        assert_eq!(ds.query(&q).unwrap().len(), 2);
    });
}

#[test]
fn explain_is_refused_past_the_limit() {
    on_small_stack(|| {
        let ds = dataset();
        let opts = sparkles::sparql::QueryOptions::default();
        for (what, q) in nested_queries(100) {
            sparkles::sparql::explain(ds.snapshot(), &q, &opts)
                .unwrap_or_else(|e| panic!("{what}: {e}"));
        }
        for (what, q) in nested_queries(100_000) {
            refused(
                sparkles::sparql::explain(ds.snapshot(), &q, &opts),
                what,
                MAX_NESTING,
            );
        }
    });
}

/// Updates whose brackets nest `n` levels.
fn nested_updates(n: usize) -> Vec<(&'static str, String)> {
    let r = rep;
    vec![
        (
            "data blank nodes",
            format!(
                "INSERT DATA {{ <urn:a> <urn:p> {}<urn:o>{} }}",
                r("[ <urn:p> ", n - 1),
                r(" ]", n - 1)
            ),
        ),
        (
            "data triple terms",
            format!(
                "INSERT DATA {{ <urn:a> <urn:p> {}<urn:o>{} }}",
                r("<<( <urn:s> <urn:p> ", n - 1),
                r(" )>>", n - 1)
            ),
        ),
        (
            "where groups",
            format!(
                "DELETE {{ ?s ?p ?o }} WHERE {}?s ?p <urn:x>{}",
                r("{ ", n),
                r(" }", n)
            ),
        ),
        (
            "where parentheses",
            format!(
                "INSERT {{ <urn:a> <urn:p> ?x }} WHERE {{ BIND({}1{} AS ?x) }}",
                r("(", n - 2),
                r(")", n - 2)
            ),
        ),
    ]
}

#[test]
fn nested_updates_are_refused_past_the_limit() {
    on_small_stack(|| {
        let ds = dataset();
        for (what, u) in nested_updates(100) {
            ds.update(&u).unwrap_or_else(|e| panic!("{what}: {e}"));
        }
        for n in [MAX_NESTING + 1, 10_000, 100_000] {
            for (what, u) in nested_updates(n) {
                refused(ds.update(&u), what, MAX_NESTING);
            }
        }
        let sum = |k| {
            format!(
                "INSERT {{ <urn:a> <urn:p> ?x }} WHERE {{ BIND(1{} AS ?x) }}",
                rep(" + 1", k)
            )
        };
        ds.update(&sum(100)).unwrap();
        refused(ds.update(&sum(100_000)), "sum", MAX_DEPTH);
        // many operations are not a chain
        ds.update(&rep("INSERT DATA { <urn:a> <urn:p> 1 } ; ", 5_000))
            .unwrap();
    });
}

#[test]
fn updates_cannot_grow_a_triple_term_past_the_limit() {
    on_small_stack(|| {
        let ds = Dataset::memory();
        ds.update("INSERT DATA { <urn:s> <urn:q> <urn:o> }")
            .unwrap();
        let wrap = "DELETE { <urn:s> <urn:q> ?o } INSERT { <urn:s> <urn:q> <<( <urn:s> <urn:p> ?o )>> } \
                    WHERE { <urn:s> <urn:q> ?o }";
        for _ in 0..sparkles::nesting::MAX_TRIPLE_TERMS {
            ds.update(wrap).unwrap();
        }
        let e = ds.update(wrap).unwrap_err().to_string();
        assert!(
            e.contains("triple term nested deeper than 256 levels"),
            "{e}"
        );
        // the deepest one stored reads back
        let r = ds.query("SELECT ?o { <urn:s> <urn:q> ?o }").unwrap();
        let o = r.rows().unwrap().row(0).unwrap().values()[0]
            .clone()
            .unwrap();
        assert!(o.to_string().starts_with("<<( <urn:s> <urn:p> <<("));
    });
}

/// Turtle whose triple terms nest `n` levels.
fn turtle(n: usize) -> String {
    format!(
        "<urn:s> <urn:p> {}<urn:o>{} .",
        rep("<<( <urn:s> <urn:p> ", n),
        rep(" )>>", n)
    )
}

/// JSON-LD whose objects nest `n` levels.
fn json_ld(n: usize) -> String {
    format!(
        "{}{{\"@id\": \"urn:o\"}}{}",
        rep("{\"urn:p\": ", n - 1),
        rep("}", n - 1)
    )
}

/// RDF/XML whose elements nest `n` levels (a node element and a property element per
/// level of description).
fn rdf_xml(n: usize) -> String {
    let levels = (n - 1) / 2;
    format!(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:e=\"urn:e#\">{}<rdf:Description/>{}</rdf:RDF>",
        rep("<rdf:Description><e:p>", levels),
        rep("</e:p></rdf:Description>", levels)
    )
}

#[test]
fn nested_documents_are_refused_past_the_limit() {
    use sparkles::nesting::{MAX_ELEMENTS, MAX_JSON_LD, MAX_TRIPLE_TERMS};
    on_small_stack(|| {
        let jsonld = || RdfFormat::JsonLd {
            profile: oxrdfio::JsonLdProfileSet::empty(),
        };
        let ds = Dataset::memory();
        ds.load_str(&turtle(MAX_TRIPLE_TERMS), RdfFormat::Turtle)
            .unwrap();
        ds.load_str(&json_ld(MAX_JSON_LD), jsonld()).unwrap();
        ds.load_str(&rdf_xml(MAX_ELEMENTS), RdfFormat::RdfXml)
            .unwrap();
        for n in [1, 10_000, 100_000] {
            for format in [RdfFormat::Turtle, RdfFormat::TriG, RdfFormat::NTriples] {
                refused(
                    ds.load_str(&turtle(MAX_TRIPLE_TERMS + n), format),
                    "triple terms",
                    MAX_TRIPLE_TERMS,
                );
            }
            refused(
                ds.load_str(&json_ld(MAX_JSON_LD + n), jsonld()),
                "JSON-LD",
                MAX_JSON_LD,
            );
            refused(
                ds.load_str(&rdf_xml(MAX_ELEMENTS + n), RdfFormat::RdfXml),
                "RDF/XML",
                MAX_ELEMENTS,
            );
        }
        // blank nodes and collections nest without recursion
        let blank = format!(
            "<urn:s> <urn:p> {}<urn:o>{} .",
            rep("[ <urn:p> ", 100_000),
            rep(" ]", 100_000)
        );
        ds.load_str(&blank, RdfFormat::Turtle).unwrap();
        // strings, IRIs and comments are skipped
        let quoted = format!(
            "<urn:s> <urn:p> \"{0}\", '''{0}''' . # {0}\n<urn:s> <urn:p> <urn:{1}> .",
            rep("<<", 1_000),
            rep("%3C%3C", 1_000)
        );
        ds.load_str(&quoted, RdfFormat::Turtle).unwrap();
    });
}

#[test]
fn the_text_count_bounds_the_algebra() {
    // the algebra nests at most about twice as deep as the text count, the bound
    // `MAX_ALGEBRA_DEPTH` relies on
    let mut queries: Vec<String> = Vec::new();
    for n in [3, 10, 50] {
        queries.extend(nested_queries(n).into_iter().map(|(_, q)| q));
        queries.extend(chained_queries(n).into_iter().map(|(_, q)| q));
    }
    queries.push(binds(50));
    for q in &queries {
        let parsed = spargebra::SparqlParser::new().parse_query(q).unwrap();
        let depth = query_depth(&parsed, usize::MAX);
        assert!(
            depth <= 2 * measure(q).depth + 64,
            "{depth} > {:?}: {q}",
            measure(q)
        );
    }
}

#[test]
fn the_w3c_queries_nest_far_below_the_limits() {
    let Some(dir) = std::env::var_os("SPARKLES_W3C_DIR") else {
        return;
    };
    let mut files = vec![std::path::PathBuf::from(dir)];
    let mut checked = 0;
    while let Some(p) = files.pop() {
        if p.is_dir() {
            files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        let ext = p.extension().and_then(|e| e.to_str());
        if !matches!(ext, Some("rq" | "ru")) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let m = measure(&text);
        assert!(
            m.brackets <= MAX_NESTING / 4 && m.depth <= MAX_DEPTH / 8,
            "{}: {m:?}",
            p.display()
        );
        checked += 1;
    }
    assert!(checked > 500, "{checked} files");
}

/// A basic graph pattern of `n` triple patterns over the two triples of [`dataset`],
/// each of which matches.
fn bgp(n: usize) -> String {
    let mut q = String::from("SELECT * { ");
    for i in 0..n {
        let o = if i % 2 == 0 { "s" } else { "o" };
        q.push_str(&format!("<urn:s> <urn:p> <urn:{o}> . "));
    }
    q.push('}');
    q
}

/// A `DELETE WHERE` of `n` triple patterns that match nothing.
fn delete_where(n: usize) -> String {
    let mut u = String::from("DELETE WHERE { ");
    for i in 0..n {
        u.push_str(&format!("<urn:x> <urn:p> <urn:o{i}> . "));
    }
    u.push('}');
    u
}

/// A flat group can contain more triples than the recursive plan limit.
#[test]
fn wide_basic_graph_patterns_run_and_explain_on_a_small_stack() {
    on_small_stack(|| {
        let ds = dataset();
        let n = MAX_PLAN_DEPTH + 1;
        let q = bgp(n);
        let parsed = spargebra::SparqlParser::new().parse_query(&q).unwrap();
        let measured = check_query(&parsed).unwrap();
        assert_eq!(ds.query(&q).unwrap().len(), 1);
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &q, &Default::default()).unwrap();
        assert!(plan.depth() <= measured);
        assert!(plan.depth() < 32);
        let text = serde_json::to_string(&plan).unwrap();
        assert!(text.len() > 100 * n, "{}", text.len());
        with_stack(plan.depth(), || {
            let value = serde_json::to_value(&plan).unwrap();
            assert_eq!(serde_json::to_string(&value).unwrap().len(), text.len());
        });
        let u = delete_where(n);
        let parsed = spargebra::SparqlParser::new().parse_update(&u).unwrap();
        assert!(check_update(&parsed).unwrap() < MAX_PLAN_DEPTH);
        ds.update(&u).unwrap();
    });
}

/// Every triple shares its only variable with the VALUES input. Cutting
/// single edges in this tree would recurse once for every triple.
#[test]
fn a_values_hub_with_ten_thousand_branches_plans_on_a_small_stack() {
    on_small_stack(|| {
        let ds = dataset();
        let n = 10_001;
        let vars: String = (0..n).map(|i| format!("?v{i} ")).collect();
        let triples: String = (0..n)
            .map(|i| format!("?v{i} <urn:p> <urn:o> . "))
            .collect();
        let row = "<urn:s> ".repeat(n);
        let q = format!("SELECT ?v0 {{ VALUES ({vars}) {{ ({row}) }} {triples} }}");
        let parsed = spargebra::SparqlParser::new().parse_query(&q).unwrap();
        let bound = check_query(&parsed).unwrap();
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &q, &Default::default()).unwrap();
        assert!(plan.depth() <= bound, "{} > {bound}", plan.depth());
        assert!(plan.depth() < 96, "depth {}", plan.depth());

        // A second row makes splitting the binding unsafe. The irreducible
        // chain is refused before it can exhaust the small stack.
        let q = format!("SELECT ?v0 {{ VALUES ({vars}) {{ ({row}) ({row}) }} {triples} }}");
        refused(ds.query(&q), "multi-row hub", MAX_PLAN_DEPTH);
    });
}

#[test]
fn singleton_hub_restricts_every_branch_on_a_small_stack() {
    on_small_stack(|| {
        let ds = dataset();
        ds.load_str("<urn:t> <urn:p> <urn:o> .", RdfFormat::Turtle)
            .unwrap();
        let vars: String = (0..257).map(|i| format!("?v{i} ")).collect();
        let triples: String = (0..257)
            .map(|i| format!("?v{i} <urn:p> <urn:o> . "))
            .collect();
        let row: String = (0..257)
            .map(|i| if i % 2 == 0 { "<urn:s> " } else { "<urn:t> " })
            .collect();
        let q = format!(
            "SELECT ?v0 {{ VALUES ({vars}) {{ ({row}) }} {triples}
            FILTER(?v0 = ?v256 && ?v3 != ?v4 && ?v255 = <urn:t>) }}"
        );
        assert_eq!(ds.query(&q).unwrap().len(), 1);
    });
}

/// Four triples with a cycle and a second predicate, so that the planner cannot order a
/// join by a constant and builds joins and sorts for variable joins.
fn cyclic() -> Dataset {
    let ds = Dataset::memory();
    ds.load_str(
        "<urn:s> <urn:p> <urn:o> . <urn:o> <urn:p> <urn:s> . \
         <urn:s> <urn:q> 1 . <urn:o> <urn:q> 2 .",
        RdfFormat::Turtle,
    )
    .unwrap();
    ds
}

/// Shapes of `n` triple patterns, each joined to the one before it by a variable, or in the
/// star and the hub to all the others by one.
fn plan_shapes(n: usize) -> Vec<(String, String)> {
    let select = |body: String| format!("SELECT * {{ {body} }}");
    let each = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let mut shapes = vec![
        (
            "chain",
            select(each(&|i| format!("?a{i} <urn:p> ?a{} . ", i + 1))),
        ),
        (
            "reversed chain",
            select(
                (0..n)
                    .rev()
                    .map(|i| format!("?a{i} <urn:p> ?a{} . ", i + 1))
                    .collect(),
            ),
        ),
        (
            "tree",
            select(each(&|i| format!("?a{} <urn:p> ?a{} . ", i / 2, i + 1))),
        ),
        (
            "star",
            select(each(&|i| {
                format!("?x <urn:{}> ?v{i} . ", ["p", "q"][i % 2])
            })),
        ),
        (
            "hub",
            select(each(&|i| format!("?a{i} ?hub ?a{} . ", i + 1))),
        ),
        (
            "pairs",
            select(each(&|i| format!("?x <urn:p> ?y{i} . ?y{i} <urn:q> ?z . "))),
        ),
        (
            "chain with a second predicate",
            select(each(&|i| {
                format!("?a{i} <urn:p> ?a{} . ?a{} <urn:q> [] . ", i + 1, i + 1)
            })),
        ),
        (
            "chain with values",
            select(each(&|i| {
                format!(
                    "?a{i} <urn:p> ?a{} . VALUES ?a{} {{ <urn:s> <urn:o> }} ",
                    i + 1,
                    i + 1
                )
            })),
        ),
        (
            "chain with filters",
            select(each(&|i| {
                format!("?a{i} <urn:p> ?a{} . FILTER(isIRI(?a{i})) ", i + 1)
            })),
        ),
        (
            "chain with optionals",
            select(each(&|i| {
                format!(
                    "?a{i} <urn:p> ?a{} . OPTIONAL {{ ?a{} <urn:q> ?c{i} }} ",
                    i + 1,
                    i + 1
                )
            })),
        ),
        (
            "chain with minus",
            select(each(&|i| {
                format!(
                    "?a{i} <urn:p> ?a{} . MINUS {{ ?a{} <urn:q> 3 }} ",
                    i + 1,
                    i + 1
                )
            })),
        ),
        (
            "chain with binds",
            select(each(&|i| {
                format!("?a{i} <urn:p> ?a{} . BIND(?a{} AS ?b{i}) ", i + 1, i + 1)
            })),
        ),
    ];
    // shapes that do not grow with n
    if n == 100 {
        let fixed = [
            ("nested ranges 8", "?s ((<urn:p>{8}){8}){8} ?o"),
            ("nested ranges 16", "?s ((<urn:p>{16}){16}){4} ?o"),
            ("nested ranges 3 to 5", "?s ((<urn:p>{3,5}){3,5}){3,5} ?o"),
            ("alternative", "?s (<urn:p>|<urn:q>)/(<urn:p>/<urn:q>)* ?o"),
            ("negated set", "?s !(<urn:p>)/<urn:p>{2} ?o"),
        ];
        shapes.extend(fixed.map(|(what, body)| (what, select(body.to_string()))));
    }
    shapes
        .into_iter()
        .map(|(what, q)| (format!("{what} of {n}"), q))
        .collect()
}

/// Each shape of [`plan_shapes`] with the most triple patterns the plan limit accepts.
fn shapes_at_the_limit() -> Vec<(String, String)> {
    let accepted = |q: &str| {
        spargebra::SparqlParser::new()
            .parse_query(q)
            .is_ok_and(|parsed| check_query(&parsed).is_ok())
    };
    (0..plan_shapes(1).len())
        .map(|i| {
            let (mut lo, mut hi) = (1, MAX_PLAN_DEPTH / 2);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if accepted(&plan_shapes(mid)[i].1) {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            plan_shapes(lo).swap_remove(i)
        })
        .collect()
}

#[test]
fn the_measured_plan_depth_bounds_the_plan() {
    on_small_stack(|| {
        let ds = cyclic();
        let opts = sparkles::sparql::QueryOptions::default();
        // the planner flattens joins and sorts before a blank node joins on, so a group of
        // basic graph patterns and a blank node count as deep as the plan they make
        let ground = |n: usize| "<urn:s> <urn:p> ?x . ".repeat(n);
        let chain = |n: usize, v: &str| {
            (0..n)
                .map(|i| format!("?{v}{i} <urn:p> ?{v}{} . ", i + 1))
                .collect::<String>()
        };
        let blank = |n: usize| "?s <urn:p> [ <urn:p> ?o ] . ".repeat(n);
        // (planning a few hundred of the joins takes minutes in a debug build)
        let mut queries: Vec<(String, String)> =
            [100, 200].into_iter().flat_map(plan_shapes).collect();
        let more = [
            format!("SELECT * {{ {} }}", blank(50)),
            format!(
                "SELECT * {{ {} }}",
                "?s <urn:p> [ <urn:p> [ <urn:p> ?o ] ] . ".repeat(30)
            ),
            format!("SELECT * {{ {} BIND(1 AS ?z) {} }}", ground(50), ground(50)),
            format!(
                "SELECT * {{ {} {{ SELECT * {{ {} }} }} }}",
                ground(50),
                ground(50)
            ),
            format!(
                "SELECT * {{ {} GRAPH ?g {{ {} }} }}",
                ground(50),
                ground(50)
            ),
            format!(
                "SELECT * {{ {} OPTIONAL {{ ?x <urn:p> ?y }} {} }}",
                ground(50),
                ground(50)
            ),
            format!(
                "SELECT * {{ {} FILTER(?x != 1) {} }}",
                ground(50),
                ground(50)
            ),
            format!(
                "SELECT * {{ {} OPTIONAL {{ {} }} }}",
                chain(50, "a"),
                chain(50, "b")
            ),
            format!(
                "SELECT * {{ {{ {} }} UNION {{ {} }} }}",
                ground(50),
                ground(50)
            ),
            format!(
                "SELECT * {{ {} MINUS {{ {} }} }}",
                chain(50, "a"),
                chain(50, "b")
            ),
            format!(
                "SELECT * {{ {} FILTER EXISTS {{ {} }} {} }}",
                chain(50, "a"),
                chain(50, "b"),
                chain(50, "c")
            ),
            format!("SELECT * {{ ?s <urn:p>{{3,5}} ?o . {} }}", ground(50)),
            format!("ASK {{ {} }}", chain(100, "a")),
            format!(
                "CONSTRUCT {{ ?a0 <urn:p> ?a1 }} WHERE {{ {} }}",
                chain(100, "a")
            ),
        ];
        queries.extend(more.into_iter().map(|q| (q.clone(), q)));
        for (what, q) in &queries {
            let parsed = spargebra::SparqlParser::new().parse_query(q).unwrap();
            let measured = check_query(&parsed).unwrap();
            let (_, plan) = sparkles::sparql::explain(ds.snapshot(), q, &opts).unwrap();
            assert!(
                plan.depth() <= measured,
                "{what}: {} > {measured}",
                plan.depth()
            );
        }
        // Each flat group has a bounded join depth, including blank nodes.
        let ds = dataset();
        let half = MAX_PLAN_DEPTH / 4;
        for body in [
            format!("{} BIND(1 AS ?z) {}", ground(half), ground(half)),
            format!("{} {{ SELECT * {{ {} }} }}", ground(half), ground(half)),
            blank(half + 1),
        ] {
            let q = format!("SELECT * {{ {body} }}");
            let parsed = spargebra::SparqlParser::new().parse_query(&q).unwrap();
            let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &q, &opts).unwrap();
            assert!(plan.depth() <= check_query(&parsed).unwrap());
        }
    });
}

/// Prints how long `explain` takes and how large its JSON plan is for chains of triple
/// patterns up to the plan limit. The planning time grows with the square of the chain,
/// and the plan JSON names each node by its path from the root. Run it in a release build
/// for the numbers in the docs, with
/// `cargo test --release -p sparkles --test nesting large_bgp_planning_time -- --ignored --nocapture`.
/// It then does the same for each of the shapes of [`plan_shapes`] at the limit, or for the
/// shapes whose name contains `SPARKLES_PLAN_SHAPE`.
#[test]
#[ignore = "measures time, not behaviour"]
fn large_bgp_planning_time() {
    let ds = cyclic();
    let opts = sparkles::sparql::QueryOptions::default();
    let only = std::env::var("SPARKLES_PLAN_SHAPE").unwrap_or_default();
    let sizes = if only.is_empty() {
        &[500, 1000, (MAX_PLAN_DEPTH - 3) / 2][..]
    } else {
        &[]
    };
    for &n in sizes {
        let q = format!(
            "SELECT * {{ {} }}",
            (0..n)
                .map(|i| format!("?a{i} <urn:p> ?a{} . ", i + 1))
                .collect::<String>()
        );
        let t = std::time::Instant::now();
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &q, &opts).unwrap();
        let planned = t.elapsed();
        let bytes = with_stack(plan.depth(), || serde_json::to_string(&plan).unwrap().len());
        println!(
            "chain of {n}: explain {planned:?}, plan depth {}, plan JSON {:.1} MB",
            plan.depth(),
            bytes as f64 / 1e6
        );
        with_stack(plan.depth(), || drop(plan));
    }
    for (what, q) in shapes_at_the_limit() {
        if !what.contains(&only) {
            continue;
        }
        let t = std::time::Instant::now();
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &q, &opts).unwrap();
        let planned = t.elapsed();
        let bytes = with_stack(plan.depth(), || serde_json::to_string(&plan).unwrap().len());
        with_stack(plan.depth(), || drop(plan));
        // the planner checks the timeout as it goes, so this stops after about half
        let timed = sparkles::sparql::QueryOptions {
            timeout: Some(planned / 2),
            ..Default::default()
        };
        let t = std::time::Instant::now();
        let r = sparkles::sparql::explain(ds.snapshot(), &q, &timed).map(|_| ());
        let stopped = t.elapsed();
        // on datasets of their own, since a run fills the result cache, which the
        // planner reads
        let t = std::time::Instant::now();
        let rows = cyclic().query(&q).unwrap().len();
        let ran = t.elapsed();
        let t = std::time::Instant::now();
        let cursor = sparkles::sparql::CursorOptions::default();
        let exec = sparkles::sparql::query_cursor(cyclic().snapshot(), &q, &opts, &cursor).unwrap();
        let opened = t.elapsed();
        with_stack(MAX_PLAN_DEPTH, || drop(exec));
        println!(
            "{what}: explain {planned:?}, plan JSON {:.1} MB, with half that as the timeout \
             {r:?} after {stopped:?}; query {ran:?} ({rows} rows), cursor opened in {opened:?}",
            bytes as f64 / 1e6,
        );
    }
}

/// Every shape at the plan limit stops soon after its timeout or its cancellation, in
/// planning as well as in running, since the planner checks them as it goes. The time
/// `explain` takes for a shape is the least of three runs, so that a run slowed by other
/// work does not make the timeouts too long. Each shape gets a quarter and a half of that
/// time as its timeout and must stop within half of it, or a second, past the timeout,
/// besides the time to parse it. Whether describing a plan checks the deadline is tested
/// without a clock in `sparkles-core`.
///
/// Other work on the machine stretches the overshoot, so a nextest group runs this test
/// alone.
#[test]
fn planning_at_the_limit_stops_at_the_timeout() {
    use std::time::{Duration, Instant};
    let ds = cyclic();
    let cursor = sparkles::sparql::CursorOptions::default();
    let stopped = |what: &str, r: sparkles::Result<()>, t: Instant, want: &str, by| {
        let took = t.elapsed();
        match r {
            Err(e) => assert!(e.to_string().contains(want), "{what}: {e}"),
            Ok(()) => panic!("{what}: not stopped, after {took:?}"),
        }
        assert!(took < by, "{what}: stopped after {took:?}, not by {by:?}");
    };
    let explain = |q: &str| {
        let opts = sparkles::sparql::QueryOptions::default();
        let t = Instant::now();
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), q, &opts).unwrap();
        let planned = t.elapsed();
        with_stack(plan.depth(), || drop(plan));
        planned
    };
    const REPRESENTATIVE: [&str; 4] = [
        "chain of ",
        "star of ",
        "chain with optionals of ",
        "chain with binds of ",
    ];
    let shapes: Vec<(String, String)> = shapes_at_the_limit()
        .into_iter()
        .filter(|(what, _)| REPRESENTATIVE.iter().any(|p| what.starts_with(p)))
        .collect();
    assert_eq!(shapes.len(), REPRESENTATIVE.len());
    explain(&shapes[0].1);
    for (i, (what, q)) in shapes.iter().enumerate() {
        let planned = explain(q);
        // the parse comes before the timeout starts
        let t = Instant::now();
        let parsed = spargebra::SparqlParser::new().parse_query(q).unwrap();
        check_query(&parsed).unwrap();
        drop(parsed);
        let parse = t.elapsed() * 2;
        // what the thread wake-ups and the drop of a half-built plan add under load
        let slack = (planned / 2).max(Duration::from_secs(1)) + parse;
        let timeout = planned / 4;
        let by = timeout + slack;
        let opts = sparkles::sparql::QueryOptions {
            timeout: Some(timeout),
            ..Default::default()
        };
        let t = Instant::now();
        let r = sparkles::sparql::explain(ds.snapshot(), q, &opts).map(|_| ());
        stopped(&format!("{what}, explain in 1/4"), r, t, "timed out", by);
        // a cancellation is checked at the same places
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled = sparkles::sparql::QueryOptions {
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        let t = Instant::now();
        let cancel = std::thread::spawn(move || {
            std::thread::sleep(timeout);
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let r = sparkles::sparql::explain(ds.snapshot(), q, &cancelled).map(|_| ());
        cancel.join().unwrap();
        stopped(&format!("{what}, cancelled explain"), r, t, "cancelled", by);
        // the other ways to run a query plan it the same way
        if i == 0 {
            let t = Instant::now();
            let r = ds.query_with(q, &opts).map(|_| ());
            stopped(&format!("{what}, query"), r, t, "timed out", by);
            let t = Instant::now();
            let r = sparkles::sparql::query_cursor(ds.snapshot(), q, &opts, &cursor).map(|_| ());
            stopped(&format!("{what}, cursor"), r, t, "timed out", by);
            // and they finish in a few times as long as planning takes, on datasets of their
            // own since a run fills the result cache: the keys of that cache and the
            // operators of a cursor each describe one node, not the subtree below it
            let opts = sparkles::sparql::QueryOptions {
                timeout: Some(planned * 10),
                ..Default::default()
            };
            assert_eq!(cyclic().query_with(q, &opts).unwrap().len(), 2, "{what}");
            let t = Instant::now();
            let exec = sparkles::sparql::query_cursor(cyclic().snapshot(), q, &opts, &cursor);
            let opened = t.elapsed();
            with_stack(MAX_PLAN_DEPTH, || drop(exec.unwrap()));
            assert!(
                opened < planned * 10,
                "{what}: a cursor opened in {opened:?}"
            );
        }
    }
}

/// Run the test `name` of this binary alone in a child process, where `CHILD` is set, and
/// check that it passed, so that a stack overflow in it fails the test rather than abort
/// the whole run.
fn in_child(name: &str) -> bool {
    const CHILD: &str = "SPARKLES_NESTING_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads", "1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{name}: {}\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

/// A query or update refused for how deeply it nests is dropped without recursion, so a
/// shape whose text the nesting scan undercounts cannot abort the process on the drop.
/// Each algebra is built directly, since the scan refuses such a text.
#[test]
fn a_refused_query_is_dropped_without_recursion() {
    use spargebra::algebra::{Expression, GraphPattern, PropertyPathExpression};
    use spargebra::term::{NamedNode, TermPattern, Variable};
    if !in_child("a_refused_query_is_dropped_without_recursion") {
        return;
    }
    const N: usize = 1_000_000;
    let deep = || {
        let v = Variable::new_unchecked("x");
        let p = NamedNode::new_unchecked("urn:p");
        let mut expr = Expression::Variable(v.clone());
        let mut path = PropertyPathExpression::NamedNode(p);
        for _ in 0..N {
            expr = Expression::Or(Box::new(expr), Box::new(Expression::Variable(v.clone())));
            path = PropertyPathExpression::Reverse(Box::new(path));
        }
        let mut pattern = GraphPattern::Path {
            subject: TermPattern::Variable(v.clone()),
            path,
            object: TermPattern::Variable(v),
        };
        pattern = GraphPattern::Filter {
            expr: Expression::Exists(Box::new(GraphPattern::Filter {
                expr,
                inner: Box::new(pattern),
            })),
            inner: Box::new(GraphPattern::Bgp { patterns: vec![] }),
        };
        for _ in 0..N {
            pattern = GraphPattern::Join {
                left: Box::new(pattern),
                right: Box::new(GraphPattern::Bgp { patterns: vec![] }),
            };
        }
        pattern
    };
    let query = spargebra::Query::Select {
        dataset: None,
        pattern: deep(),
        base_iri: None,
    };
    let update = spargebra::Update {
        base_iri: None,
        operations: vec![spargebra::GraphUpdateOperation::DeleteInsert {
            delete: vec![],
            insert: vec![],
            using: None,
            pattern: Box::new(deep()),
        }],
    };
    let want = "query algebra nested deeper than";
    let e = on_small_stack(move || checked_query(query).err().unwrap().to_string());
    assert!(e.contains(want), "{e}");
    let e = on_small_stack(move || checked_update(update).err().unwrap().to_string());
    assert!(e.contains(want), "{e}");
}

/// A plan deeper than `MAX_ID_DEPTH` is written in plan format 2, without node ids, so
/// that its JSON grows with the plan and not with the square of its depth. A shallower
/// plan keeps its ids, the paths from the root. The eager and the streamed plan are
/// written the same way.
#[test]
fn a_deep_plan_is_written_without_ids() {
    use sparkles::sparql::exec::{MAX_ID_DEPTH, PLAN_FORMAT};
    on_small_stack(|| {
        let ds = cyclic();
        ds.compact().unwrap();
        // the node sets estimate every link of a chain, and the planner then joins its
        // links in pairs into a shallow plan, so the chain is planned without them to stay
        // as deep as it is long
        let opts = sparkles::sparql::QueryOptions {
            optimizations: Some(sparkles::sparql::Optimizations {
                node_sets: false,
                ..sparkles::sparql::Optimizations::ALL
            }),
            ..Default::default()
        };
        let chain = |n: usize| {
            let body: String = (0..n)
                .map(|i| format!("?a{i} <urn:p> ?a{} . ", i + 1))
                .collect();
            format!("SELECT * {{ {body} }}")
        };
        // the bytes of a node besides its columns, which name every variable it binds, and
        // the nodes
        let per_node = |plan: &sparkles::sparql::PlanInfo, text: &str| {
            let (mut nodes, mut columns) = (0, 0);
            let mut todo = vec![plan];
            while let Some(n) = todo.pop() {
                nodes += 1;
                columns += n.columns.iter().map(|c| c.len() + 3).sum::<usize>();
                todo.extend(&n.children);
            }
            (text.len().saturating_sub(columns) / nodes, nodes)
        };
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &chain(50), &opts).unwrap();
        assert!(plan.depth() <= MAX_ID_DEPTH);
        let text = serde_json::to_string(&plan).unwrap();
        assert!(text.starts_with(r#"{"id":"0","#), "{}", &text[..100]);
        // every node, with its path
        assert_eq!(text.matches(r#""id":"0"#).count(), per_node(&plan, "").1);
        assert!(text.contains(r#""id":"0.0.1.0.1""#));
        assert!(!text.contains("planFormat"));
        // Sequential BINDs still produce a deep plan after flat chains balance.
        let deep = format!(
            "SELECT * {{ {} }}",
            (0..MAX_ID_DEPTH + 1)
                .map(|i| format!("BIND({i} AS ?a{i}) "))
                .collect::<String>()
        );
        let (_, plan) = sparkles::sparql::explain(ds.snapshot(), &deep, &opts).unwrap();
        assert!(plan.depth() > MAX_ID_DEPTH);
        let text = serde_json::to_string(&plan).unwrap();
        let start = format!(r#"{{"planFormat":{PLAN_FORMAT},"operator":"#);
        assert!(text.starts_with(&start), "{}", &text[..100]);
        assert!(!text.contains(r#""id":"#));
        // (the ids made it about 4000 bytes a node)
        let (bytes, _) = per_node(&plan, &text);
        assert!(bytes < 400, "{bytes} bytes a node");
        with_stack(plan.depth(), || drop(plan));
        // a streamed plan
        let cursor = sparkles::sparql::CursorOptions::default();
        let exec = sparkles::sparql::query_cursor(ds.snapshot(), &deep, &opts, &cursor).unwrap();
        let text = exec.plan_json().unwrap();
        let start = format!(r#"{{"planFormat":{PLAN_FORMAT},"operator":"#);
        assert!(text.starts_with(&start), "{}", &text[..100]);
        assert!(!text.contains(r#""id":"#));
        with_stack(MAX_PLAN_DEPTH, || drop(exec));
    });
}

#[test]
fn nested_ranges_are_refused_not_overflowed() {
    on_small_stack(|| {
        let ds = dataset();
        let opts = sparkles::sparql::QueryOptions::default();
        let cursor = sparkles::sparql::CursorOptions::default();
        // 4096 unrolled steps, from 44 bytes
        let q = "SELECT * { ?s ((<urn:p>{32}){32}){4} ?o }";
        plan_refused(ds.query(q));
        plan_refused(sparkles::sparql::explain(ds.snapshot(), q, &opts));
        plan_refused(sparkles::sparql::query_cursor(
            ds.snapshot(),
            q,
            &opts,
            &cursor,
        ));
        // 32 steps of 32 is within the bound
        let q = "SELECT * { ?s (<urn:p>{32}){32} ?o }";
        let parsed = spargebra::SparqlParser::new().parse_query(q).unwrap();
        check_query(&parsed).unwrap();
        sparkles::sparql::explain(ds.snapshot(), q, &opts).unwrap();
    });
}

fn plan_refused<T>(r: sparkles::Result<T>) {
    let want = format!("query plan nested deeper than {MAX_PLAN_DEPTH} levels");
    match r {
        Err(e) => assert!(e.to_string().contains(&want), "{e}"),
        Ok(_) => panic!("not refused"),
    }
}

#[test]
fn deep_exists_streams_safely_on_small_stack() {
    on_small_stack(|| {
        let ds = Dataset::memory();
        let mut ttl = String::new();
        for i in 0..32 {
            ttl.push_str(&format!("<urn:n{i}> <urn:p> <urn:n{}> .\n", i + 1));
        }
        ds.load_str(&ttl, RdfFormat::Turtle).unwrap();
        let build_chain = |depth: usize, alternating: bool| -> String {
            let mut q = String::from("SELECT (COUNT(*) AS ?n) { ?v0 <urn:p> ?v1");
            for level in 1..=depth {
                let kw = if alternating && level % 2 == 0 {
                    "FILTER NOT EXISTS"
                } else {
                    "FILTER EXISTS"
                };
                q.push_str(&format!(" {kw} {{ ?v{level} <urn:p> ?v{}", level + 1));
            }
            for _ in 0..depth {
                q.push_str(" }");
            }
            q.push_str(" }");
            q
        };
        let opts = sparkles::sparql::QueryOptions::default();
        let strict = sparkles::sparql::CursorOptions {
            fallback: sparkles::sparql::FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        for depth in [16usize, 32] {
            for alternating in [false, true] {
                let q = build_chain(depth, alternating);
                let eager = ds.query(&q).unwrap().rows().unwrap();
                let auto = sparkles::sparql::query_execution(
                    ds.snapshot(),
                    &q,
                    &opts,
                    &sparkles::sparql::CursorOptions::default(),
                    sparkles::sparql::ExecutionMode::Auto,
                )
                .unwrap();
                let auto_rows = match auto {
                    sparkles::sparql::QueryExecution::Select(mut c) => {
                        let mut out = Vec::new();
                        while let Some(b) = c.next_batch().unwrap() {
                            for i in 0..b.len() {
                                out.push(b.row(i).unwrap().values().to_vec());
                            }
                        }
                        out
                    }
                    sparkles::sparql::QueryExecution::Eager(r) => r
                        .into_result()
                        .rows()
                        .unwrap()
                        .iter()
                        .map(|r| r.values().to_vec())
                        .collect(),
                    _ => panic!("expected SELECT"),
                };
                let eager_rows: Vec<_> = eager.iter().map(|r| r.values().to_vec()).collect();
                assert_eq!(
                    auto_rows, eager_rows,
                    "depth {depth} alt {alternating}: auto"
                );

                let mut c =
                    sparkles::sparql::select_cursor(ds.snapshot(), &q, &opts, &strict).unwrap();
                assert!(
                    !c.plan().has_materialization(),
                    "depth {depth} alt {alternating}: strict cursor materialized"
                );
                let mut stream_rows = Vec::new();
                while let Some(b) = c.next_batch().unwrap() {
                    for i in 0..b.len() {
                        stream_rows.push(b.row(i).unwrap().values().to_vec());
                    }
                }
                assert_eq!(
                    stream_rows, eager_rows,
                    "depth {depth} alt {alternating}: strict streaming"
                );
            }
        }
    });
}
