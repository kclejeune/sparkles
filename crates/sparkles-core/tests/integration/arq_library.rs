//! The rest of Jena ARQ's query language (spec G06, Phase 3): `LET`, the composite
//! datatypes with `FOLD` and `UNFOLD`, the property function library, `SEMIJOIN` and
//! `ANTIJOIN`, and the path forms `distinct(…)`, `multi(…)` and `:p^:q`, against ARQ's
//! tests and Jena 6.2.0's answers, and the `EXISTS { … }` group elements.
//!
//! The cases cite their source: the tests of Jena's `jena-arq/testing/ARQ`
//! (`Syntax-ARQ`) and the output of Jena 6.2.0's `arq` command for the same data and
//! query ("arq 6.2.0"). Jena's `SPARQL-CDTs` and `PropertyFunctions` suites run in full
//! from `tests/w3c.rs`.
//! Expected solutions are compared as bags: rows sorted, cells abbreviated with the
//! prefixes below and separated by spaces, `-` for unbound and `""` for the empty
//! string.

use oxrdf::Term;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{CursorOptions, QueryOptions, query, select_cursor};
use sparkles_core::store::{Store, StoreOptions};

const PREFIXES: &str = "PREFIX : <http://example/>
PREFIX ex: <http://example.org/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/>
PREFIX list: <http://jena.apache.org/ARQ/list#>
PREFIX apf: <http://jena.apache.org/ARQ/property#>
";

fn load(data: &str, format: RdfFormat) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(data.as_bytes().to_vec(), format, None)])
        .unwrap();
    s
}

fn ttl(data: &str) -> Store {
    load(data, RdfFormat::Turtle)
}

fn short(t: &Option<Term>) -> String {
    match t {
        None => "-".into(),
        Some(Term::NamedNode(n)) => {
            let s = n.as_str();
            if let Some(l) = s.strip_prefix("http://example/") {
                format!(":{l}")
            } else if let Some(l) = s.strip_prefix("http://example.org/") {
                format!("ex:{l}")
            } else {
                format!("<{s}>")
            }
        }
        Some(Term::Literal(l)) if l.value().is_empty() => "\"\"".into(),
        Some(Term::Literal(l)) => l.value().replace(' ', ""),
        Some(t) => t.to_string(),
    }
}

fn rows(s: &Store, q: &str) -> Vec<String> {
    let text = format!("{PREFIXES}{q}");
    let r =
        query(s.snapshot(), &text, &QueryOptions::default()).unwrap_or_else(|e| panic!("{q}: {e}"));
    let mut out: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| row.values().iter().map(short).collect::<Vec<_>>().join(" "))
        .collect();
    out.sort();
    out
}

/// The query's solutions as a bag, against `want` (one row per line).
fn check(s: &Store, q: &str, want: &str) {
    let mut want: Vec<String> = want
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    want.sort();
    assert_eq!(rows(s, q), want, "{q}");
}

fn parses(q: &str) -> bool {
    sparkles_core::sparql::parse_query(&format!("{PREFIXES}{q}"), None, &[]).is_ok()
}

fn parses_strict(q: &str) -> bool {
    spargebra::SparqlParser::new()
        .with_arq_syntax(false)
        .parse_query(&format!("{PREFIXES}{q}"))
        .is_ok()
}

fn explain(s: &Store, q: &str) -> String {
    let (_, plan) = sparkles_core::sparql::explain(
        s.snapshot(),
        &format!("{PREFIXES}{q}"),
        &QueryOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{q}: {e}"));
    serde_json::to_string(&plan).unwrap()
}

// ----------------------------------------------------------------------- LET ------

/// `testing/ARQ/Syntax-ARQ`: syntax-let-01, syntax-let-02 and syntax-let-bad-01.
#[test]
fn let_syntax_matches_arq() {
    for ok in [
        "SELECT * { LET ( ?x := 3 ) }",
        "SELECT * { ?s ?p ?o . OPTIONAL { ?o :p ?q LET ( ?q := true ) } }",
        // LET may assign a variable in scope, unlike BIND
        "SELECT * { ?s ?p ?o LET (?o := 1) }",
    ] {
        assert!(parses(ok), "{ok}");
        assert!(!parses_strict(ok), "strict: {ok}");
    }
    assert!(!parses("SELECT * { LET ?x := (4+5) }"));
    assert!(parses_strict(
        "PREFIX let: <http://l/> SELECT * { let:s ?p ?o }"
    ));
}

const LET_DATA: &str = "PREFIX : <http://example/>
:a :p 1 .
:b :p 2 .
:c :q 3 .
:c :p \"x\" .
";

/// arq 6.2.0: a bound variable keeps a solution whose value is the same value (`1.0` is
/// the same value as `1`, `1e0` is not), an error keeps every solution, and an unbound
/// one takes the value.
#[test]
fn let_compares_a_bound_variable() {
    let s = ttl(LET_DATA);
    check(&s, "SELECT * { ?s :p ?o LET (?o := 1) }", ":a 1");
    check(&s, "SELECT * { ?s :p ?o LET (?o := 1.0) }", ":a 1");
    check(&s, "SELECT * { ?s :p ?o LET (?o := 1e0) }", "");
    check(
        &s,
        "SELECT * { ?s :p ?o LET (?o := 1/0) }",
        ":a 1 \n :b 2 \n :c x",
    );
    check(
        &s,
        "SELECT * { ?s :p ?o LET (?x := ?o + 1) LET (?x := 2) }",
        ":a 1 2 \n :c x 2",
    );
    check(
        &s,
        "SELECT ?s ?p ?v ?o { ?s ?p ?v OPTIONAL { ?s :q ?o } LET (?o := 3) }",
        ":a :p 1 3 \n :b :p 2 3 \n :c :q 3 3 \n :c :p x 3",
    );
    check(&s, "SELECT * { LET (?x := 3) LET (?x := 4) }", "");
    check(&s, "SELECT ?s ?o { ?s :p ?o LET (?o := \"x\") }", ":c x");
}

/// A LET of a variable the pattern does not bind is planned as BIND.
#[test]
fn let_of_a_new_variable_is_bind() {
    let s = ttl(LET_DATA);
    let plan = explain(&s, "SELECT * { ?s :p ?o LET (?x := ?o + 1) }");
    assert!(plan.contains("\"Bind\""), "{plan}");
    assert!(!plan.contains("\"Let\""), "{plan}");
    let plan = explain(&s, "SELECT * { ?s :p ?o LET (?o := 1) }");
    assert!(plan.contains("\"Let\""), "{plan}");
}

// ---------------------------------------------------------- FOLD and UNFOLD ------

/// arq 6.2.0: FOLD with ORDER BY, and UNFOLD of what FOLD built, per group.
#[test]
fn fold_and_unfold_round_trip() {
    let s = ttl("PREFIX : <http://example/>
:a :p 3, 1, 2 .
:b :p 5 .
");
    check(
        &s,
        "SELECT ?s ?l { { SELECT ?s (FOLD(?o ORDER BY DESC(?o)) AS ?l) { ?s :p ?o } GROUP BY ?s } }",
        ":a [3,2,1] \n :b [5]",
    );
    check(
        &s,
        "SELECT ?s ?x ?i { { SELECT ?s (FOLD(?o ORDER BY ?o) AS ?l) { ?s :p ?o } GROUP BY ?s } UNFOLD(?l AS ?x, ?i) }",
        ":a 1 1 \n :a 2 2 \n :a 3 3 \n :b 5 1",
    );
    check(
        &s,
        "SELECT ?k ?v { { SELECT (FOLD(?o, ?s) AS ?m) { ?s :p ?o } } UNFOLD(?m AS ?k, ?v) }",
        "1 :a \n 2 :a \n 3 :a \n 5 :b",
    );
    // a value that is not a composite literal leaves both variables unbound
    check(&s, "SELECT ?x ?y { UNFOLD(42 AS ?x, ?y) }", "- -");
    // an empty list gives no solutions
    check(&s, "SELECT ?x { UNFOLD(cdt:List() AS ?x) }", "");
    // FOLD over no solutions is the empty list
    check(&s, "SELECT (FOLD(?o) AS ?l) { ?s :nothing ?o }", "[]");
}

/// `testing/ARQ` UNFOLD scope: neither variable may be in scope (`checkUNFOLD`).
#[test]
fn unfold_and_fold_syntax() {
    assert!(parses(
        "SELECT * { BIND(cdt:List(1) AS ?l) UNFOLD(?l AS ?x) }"
    ));
    assert!(parses(
        "SELECT * { BIND(cdt:List(1) AS ?l) UNFOLD(?l AS ?x, ?i) }"
    ));
    assert!(!parses(
        "SELECT * { BIND(cdt:List(1) AS ?l) UNFOLD(?l AS ?l) }"
    ));
    assert!(!parses("SELECT * { ?s ?p ?o UNFOLD(?o AS ?x, ?s) }"));
    assert!(!parses_strict("SELECT * { UNFOLD(1 AS ?x) }"));
    assert!(parses(
        "SELECT (FOLD(DISTINCT ?o ORDER BY ?s DESC(?o)) AS ?l) { ?s ?p ?o }"
    ));
    assert!(parses("SELECT (FOLD(?s, ?o) AS ?m) { ?s ?p ?o }"));
    assert!(!parses_strict("SELECT (FOLD(?o) AS ?l) { ?s ?p ?o }"));
    assert!(!parses("SELECT (FOLD(COUNT(?o)) AS ?l) { ?s ?p ?o }"));
}

// ------------------------------------------------------- property functions ------

const PF_DATA: &str = "PREFIX : <http://example/>
:a :name \"x y\" ; :list (\"b\" \"c\") .
:b :name \"z\" ; :list () .
:g1 { :s :p (\"p\" \"q\") }
:g2 { :s :p (\"r\") }
";

/// arq 6.2.0 on `PF_DATA`: the list functions over lists the group binds or finds, per
/// named graph, and the `apf:` functions with inputs from the group.
#[test]
fn property_functions_match_arq() {
    let s = load(PF_DATA, RdfFormat::TriG);
    check(
        &s,
        "SELECT ?t { ?t apf:strSplit (\"a, b,,c, , \" \",\") }",
        "a \n b \n \"\" \n c \n \"\" \n \"\"",
    );
    check(
        &s,
        "SELECT ?t { ?t apf:strSplit (\",a\" \",\") }",
        "\"\" \n a",
    );
    check(
        &s,
        "SELECT ?s ?t { ?s :name ?n . ?t apf:strSplit (?n \" \") }",
        ":a x \n :a y \n :b z",
    );
    check(
        &s,
        "SELECT ?x { \"b\" apf:strSplit (\"a b c\" \" \") BIND(1 AS ?x) }",
        "1",
    );
    check(
        &s,
        "SELECT ?z { ?s :name ?n . ?z apf:concat (\"<\" ?n \">\") }",
        "<xy> \n <z>",
    );
    check(
        &s,
        "SELECT ?g ?m { GRAPH ?g { ?l list:member ?m } }",
        ":g1 p \n :g1 q \n :g2 r",
    );
    check(
        &s,
        "SELECT ?s ?n { ?s :list ?l . ?l list:length ?n }",
        ":a 2 \n :b 0",
    );
    check(
        &s,
        "SELECT ?s ?i ?m { ?s :list ?l . ?l list:index (?i ?m) }",
        ":a 0 b \n :a 1 c",
    );
    check(
        &s,
        "SELECT ?s ?ln { ?s :name ?n OPTIONAL { ?s apf:splitIRI (?ns ?ln) } }",
        ":a a \n :b b",
    );
    check(
        &s,
        "SELECT ?n ?ln { ?s :name ?n . ?s apf:splitIRI (\"http://example/\" ?ln) }",
        "xy a \n z b",
    );
    let heads = rows(&s, "SELECT ?l { ?l list:member \"b\" }");
    assert_eq!(heads.len(), 1, "{heads:?}");
    let v = rows(&s, "SELECT ?s ?v { ?s apf:versionARQ ?v }");
    assert_eq!(
        v,
        vec![format!("<urn:x-sparkles:> {}", env!("CARGO_PKG_VERSION"))]
    );
}

/// A call that reads no variable of its group is a leaf of the join order; one that
/// reads a variable bound before it runs over the rest of the group.
#[test]
fn property_function_plans() {
    let s = load(PF_DATA, RdfFormat::TriG);
    let leaf = explain(&s, "SELECT * { ?l list:member ?m . ?x :list ?l }");
    assert!(leaf.contains("\"PropertyFunction\""), "{leaf}");
    let dependent = explain(&s, "SELECT * { ?x :list ?l . ?l list:member ?m }");
    assert!(dependent.contains("\"PropertyFunction\""), "{dependent}");
    // the OPTIONAL runs per left row, so splitIRI reads ?s
    let optional = explain(
        &s,
        "SELECT * { ?s :name ?n OPTIONAL { ?s apf:splitIRI (?ns ?ln) } }",
    );
    assert!(optional.contains("\"Lateral\""), "{optional}");
    // a query without the library plans as before
    let plain = explain(&s, "SELECT * { ?s :name ?n OPTIONAL { ?s :list ?l } }");
    assert!(plain.contains("\"OptionalJoin\""), "{plain}");
}

/// `q` on its own thread, so that a planner that never returns fails the test instead of
/// hanging it.
fn rows_or_error(s: &Store, q: &str) -> Result<usize, String> {
    let (snapshot, text) = (s.snapshot(), format!("{PREFIXES}{q}"));
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = query(snapshot, &text, &QueryOptions::default())
            .map(|r| r.rows().unwrap().iter().count())
            .map_err(|e| e.to_string());
        let _ = done.send(r);
    });
    result
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|e| panic!("{q}: {e}"))
}

/// A list argument whose cells refer to themselves or to each other ends in OPTIONAL,
/// where the planner looks for the variables the call reads.
#[test]
fn cyclic_list_arguments_in_optional_end() {
    let s = ttl("@prefix : <http://example/> . :s :p \"a\" .");
    // without an rdf:first the object is no list, and the store holds no cell that matches
    // the patterns left over, so only the left row remains
    for cells in [
        "_:a rdf:rest _:a",
        "_:a rdf:rest _:b . _:b rdf:rest _:a",
        "_:a rdf:rest _:a , _:b . _:b rdf:rest _:a , _:b",
    ] {
        for call in ["concat", "str"] {
            let optional = format!("?s :p ?o OPTIONAL {{ ?x apf:{call} _:a . {cells} }}");
            for q in [
                format!("SELECT * {{ {optional} }}"),
                format!("SELECT ?s (COUNT(*) AS ?n) {{ {optional} }} GROUP BY ?s"),
            ] {
                assert_eq!(rows_or_error(&s, &q), Ok(1), "{q}");
            }
        }
    }
    // with one the call has a malformed list
    for cells in [
        "_:a rdf:first ?o ; rdf:rest _:a",
        "_:a rdf:first _:a ; rdf:rest _:a",
        "_:a rdf:first ?o ; rdf:rest _:b . _:b rdf:first ?o ; rdf:rest _:a",
    ] {
        let q = format!("SELECT * {{ ?s :p ?o OPTIONAL {{ ?x apf:concat _:a . {cells} }} }}");
        let e = rows_or_error(&s, &q).unwrap_err();
        assert!(e.contains("malformed argument list"), "{q}: {e}");
    }
    // cells shared by two paths are read once each, not once per path
    let cells: String = (0..40)
        .map(|i| format!("_:c{i} rdf:first _:c{0} ; rdf:rest _:c{0} . ", i + 1))
        .collect();
    let q = format!("SELECT * {{ ?s :p ?o OPTIONAL {{ ?x apf:concat _:c0 . {cells} }} }}");
    let e = rows_or_error(&s, &q).unwrap_err();
    assert!(e.contains("malformed argument list"), "{e}");
    // a well-formed list still reads the left side, repeated elements included
    check(
        &s,
        "SELECT ?x { ?s :p ?o OPTIONAL { ?x apf:concat (?o \"-\" ?o) } }",
        "a-a",
    );
}

const CONTAINER_DATA: &str = "PREFIX : <http://example/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
:b a rdf:Bag ; rdf:_1 :x ; rdf:_2 :y ; rdf:_3 :x .
:s a rdf:Seq ; rdf:_2 :z ; rdf:_1 :y ; rdf:_10 :w .
:a a rdf:Alt ; rdf:_1 :x .
:n rdf:_1 :x .
:m rdfs:member :x .
";

/// arq 6.2.0 on `CONTAINER_DATA`: `rdfs:member` gives the stored triples and the members
/// of every container, `apf:bag`, `apf:seq` and `apf:alt` those of one type, and a
/// resource without a container type has no members.
#[test]
fn container_functions_match_arq() {
    let s = ttl(CONTAINER_DATA);
    let member = "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> ";
    check(
        &s,
        &format!("{member} SELECT ?c ?m {{ ?c rdfs:member ?m }}"),
        ":m :x\n:s :y\n:s :z\n:s :w\n:a :x\n:b :x\n:b :y\n:b :x",
    );
    check(
        &s,
        &format!("{member} SELECT ?c {{ ?c rdfs:member :x }}"),
        ":m\n:a\n:b\n:b",
    );
    check(
        &s,
        &format!("{member} SELECT (COUNT(*) AS ?n) {{ :b rdfs:member :x }}"),
        "2",
    );
    check(
        &s,
        &format!("{member} SELECT ?m {{ :n rdfs:member ?m }}"),
        "",
    );
    check(&s, "SELECT ?c ?m { ?c apf:bag ?m }", ":b :x\n:b :y\n:b :x");
    check(&s, "SELECT ?c ?m { ?c apf:seq ?m }", ":s :y\n:s :z\n:s :w");
    check(&s, "SELECT ?c ?m { ?c apf:alt ?m }", ":a :x");
    check(
        &s,
        "SELECT ?c ?m { ?c apf:container ?m }",
        ":s :y\n:s :z\n:s :w\n:a :x\n:b :x\n:b :y\n:b :x",
    );
    check(&s, "SELECT ?c { ?c apf:seq :y }", ":s");
    check(&s, "SELECT ?m { :s apf:bag ?m }", "");
    // a container's members come in the order of their numbers
    let r = query(
        s.snapshot(),
        &format!("{PREFIXES} SELECT ?m {{ :s apf:seq ?m }}"),
        &QueryOptions::default(),
    )
    .unwrap();
    let got: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| short(&row.values()[0]))
        .collect();
    assert_eq!(got, [":y", ":z", ":w"]);
}

/// Without a container in the store, `rdfs:member` is an ordinary triple pattern, with
/// the same solutions and its plans; with one, it is the property function.
#[test]
fn rdfs_member_is_a_property_function_only_with_containers() {
    let q =
        "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> SELECT ?c ?m { ?c rdfs:member ?m }";
    let plain = ttl("PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
<http://example/m> rdfs:member <http://example/x> .
<http://example/n> <http://www.w3.org/1999/02/22-rdf-syntax-ns#_1> <http://example/y> .");
    assert!(!explain(&plain, q).contains("\"PropertyFunction\""));
    check(&plain, q, ":m :x");
    let s = ttl(CONTAINER_DATA);
    assert!(explain(&s, q).contains("\"PropertyFunction\""));
}

// ------------------------------------------------- half joins and path forms ------

const JOIN_DATA: &str = "PREFIX : <http://example/>
:a :p 1 ; :q 2 .
:b :p 3 .
:c :p 4 ; :q 5 ; :r 5 .
:a :n :b, :c ; :m :b .
:b :n :d .
:c :n :d .
:d :m :e .
";

/// arq 6.2.0 on `JOIN_DATA`: a row of the right side that shares no variable with a
/// left row is compatible with it, unlike in MINUS.
#[test]
fn semijoin_and_antijoin_match_arq() {
    let s = ttl(JOIN_DATA);
    check(
        &s,
        "SELECT * { ?s :p ?o SEMIJOIN { ?s :q ?z } }",
        ":a 1 \n :c 4",
    );
    check(&s, "SELECT * { ?s :p ?o ANTIJOIN { ?s :q ?z } }", ":b 3");
    check(
        &s,
        "SELECT * { ?s :p ?o SEMIJOIN { ?x :q ?z } }",
        ":a 1 \n :b 3 \n :c 4",
    );
    check(
        &s,
        "SELECT * { ?s :p ?o ANTIJOIN { ?x :nothing ?z } }",
        ":a 1 \n :b 3 \n :c 4",
    );
    check(&s, "SELECT * { ?s :p ?o ANTIJOIN { ?x :q ?z } }", "");
    check(
        &s,
        "SELECT ?s ?o ?r { ?s :p ?o OPTIONAL { ?s :r ?r } SEMIJOIN { ?s :q ?r } }",
        ":a 1 - \n :c 4 5",
    );
    check(
        &s,
        "SELECT * { ?s :p ?o MINUS { ?x :q ?z } }",
        ":a 1 \n :b 3 \n :c 4",
    );
    for q in [
        "SELECT * { ?s :p ?o SEMIJOIN { ?s :q ?z } }",
        "SELECT * { ?s :p ?o ANTIJOIN { ?s :q ?z } }",
    ] {
        assert!(!parses_strict(q), "{q}");
    }
    assert!(parses_strict(
        "PREFIX semijoin: <http://s/> SELECT * { semijoin:x ?p ?o }"
    ));
    let plan = explain(&s, "SELECT * { ?s :p ?o SEMIJOIN { ?s :q ?z } }");
    assert!(plan.contains("\"SemiJoin\""), "{plan}");
}

/// `check`, on an eager run and on a cursor with one row per batch.
fn check_streamed(s: &Store, q: &str, want: &str) {
    check(s, q, want);
    let one = CursorOptions {
        batch_rows: 1,
        ..Default::default()
    };
    let text = format!("{PREFIXES}{q}");
    let mut cursor = select_cursor(s.snapshot(), &text, &QueryOptions::default(), &one)
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    let mut got = Vec::new();
    while let Some(b) = cursor.next_batch().unwrap_or_else(|e| panic!("{q}: {e}")) {
        for r in 0..b.len() {
            let row = b.row(r).unwrap();
            got.push(row.values().iter().map(short).collect::<Vec<_>>().join(" "));
        }
    }
    got.sort();
    assert_eq!(got, rows(s, q), "{q}");
}

/// ARQ's `EXISTS { … }` and `NOT EXISTS { … }` elements filter the solutions of the
/// elements before them, where a FILTER tests the solutions of the whole group.
#[test]
fn exists_elements_filter_the_solutions_before_them() {
    let s = ttl(JOIN_DATA);
    // at the end of a group, an element is a FILTER
    for (not, want) in [("", ":a 1 \n :c 4"), ("NOT ", ":b 3")] {
        for filter in ["", "FILTER "] {
            check_streamed(
                &s,
                &format!("SELECT * {{ ?s :p ?o {filter}{not}EXISTS {{ ?s :q ?z }} }}"),
                want,
            );
        }
    }
    // a variable that a later triple pattern binds is free in the element
    for (filter, want) in [("", ":a 2 \n :c 5"), ("FILTER ", ":c 5")] {
        check_streamed(
            &s,
            &format!("SELECT ?s ?z {{ ?s :p ?o {filter}EXISTS {{ ?x :r ?z }} ?s :q ?z }}"),
            want,
        );
    }
    // and so is one that a later BIND assigns
    for (filter, want) in [("", ":a 2 \n :c 2"), ("FILTER ", ":a 2")] {
        check_streamed(
            &s,
            &format!("SELECT ?s ?z {{ ?s :p ?o {filter}EXISTS {{ ?s :q ?z }} BIND(2 AS ?z) }}"),
            want,
        );
    }
    // the first element of a group tests the empty solution
    check_streamed(
        &s,
        "SELECT ?s { EXISTS { ?s :r ?z } ?s :p ?o }",
        ":a \n :b \n :c",
    );
    check_streamed(&s, "SELECT ?s { NOT EXISTS { ?s :r ?z } ?s :p ?o }", "");
    check_streamed(
        &s,
        "SELECT ?s { FILTER NOT EXISTS { ?s :r ?z } ?s :p ?o }",
        ":a \n :b",
    );
    // several elements, and a variable that an OPTIONAL left unbound
    check_streamed(
        &s,
        "SELECT ?s { ?s :p ?o EXISTS { ?s :q ?z } . NOT EXISTS { ?s :r ?z } }",
        ":a",
    );
    check_streamed(
        &s,
        "SELECT ?s ?m { ?s :p ?o OPTIONAL { ?s :r ?r } EXISTS { ?s :q ?r } ?s :n ?m }",
        ":a :b \n :a :c \n :c :d",
    );
}

/// The elements inside the other group forms. At the end of an OPTIONAL group, the test
/// is part of the OPTIONAL's condition and reads the variables of its left side.
#[test]
fn exists_elements_in_nested_groups() {
    let s = ttl(JOIN_DATA);
    check_streamed(
        &s,
        "SELECT ?s ?z { ?s :p ?o OPTIONAL { ?s :q ?z EXISTS { ?s :r ?z } } }",
        ":a - \n :b - \n :c 5",
    );
    check_streamed(
        &s,
        "SELECT ?s ?z { ?s :p ?o OPTIONAL { ?t :q ?z EXISTS { ?s :r ?z } } }",
        ":a - \n :b - \n :c 5",
    );
    check_streamed(
        &s,
        "SELECT ?s { { ?s :p ?o EXISTS { ?s :r ?x } } UNION { ?s :m ?o NOT EXISTS { ?s :p ?x } } }",
        ":c \n :d",
    );
    check_streamed(
        &s,
        "SELECT ?s ?o { ?s :p ?x LATERAL { ?s :n ?o EXISTS { ?o :p ?v } ?o :n ?w } }",
        ":a :b \n :a :c",
    );
    check_streamed(
        &s,
        "SELECT ?s ?m { { SELECT ?s { ?s :p ?o EXISTS { ?s :q ?z } } } ?s :n ?m }",
        ":a :b \n :a :c \n :c :d",
    );
    check_streamed(
        &s,
        "SELECT ?s { ?s :p ?o EXISTS { ?s :n ?m NOT EXISTS { ?m :n ?k } } }",
        ":b \n :c",
    );
    let quads = load(
        "PREFIX : <http://example/>
:g1 { :a :p 1 ; :q 2 ; :r 3 . }
:g2 { :a :p 1 ; :r 3 . :b :q 1 . }",
        RdfFormat::TriG,
    );
    check_streamed(
        &quads,
        "SELECT ?g ?s { GRAPH ?g { ?s :p ?o EXISTS { ?s :q ?z } ?s :r ?z } }",
        ":g1 :a",
    );
    check_streamed(
        &quads,
        "SELECT ?g ?s { GRAPH ?g { ?s :p ?o NOT EXISTS { ?s :q ?z } ?s :r ?z } }",
        ":g2 :a",
    );
}

/// Updates and the strict parser.
#[test]
fn exists_elements_in_updates_and_strict_syntax() {
    let s = ttl(JOIN_DATA);
    let text = format!(
        "{PREFIXES} INSERT {{ ?s :seen ?z }} WHERE {{ ?s :p ?o EXISTS {{ ?x :r ?z }} ?s :q ?z }}"
    );
    sparkles_core::sparql::update::update(&s, &text, &QueryOptions::default()).unwrap();
    check(&s, "SELECT ?s ?z { ?s :seen ?z }", ":a 2 \n :c 5");
    for q in [
        "SELECT * { ?s :p ?o EXISTS { ?s :q ?z } }",
        "SELECT * { NOT EXISTS { ?s :q ?z } ?s :p ?o }",
    ] {
        assert!(!parses_strict(q), "{q}");
    }
    assert!(parses_strict(
        "PREFIX exists: <http://e/> PREFIX not: <http://n/> SELECT * { not:x exists:p ?o }"
    ));
}

/// arq 6.2.0 on `JOIN_DATA`: `distinct(…)` gives each pair once, `multi(…)` counts the
/// walks of its closures, and `^` between two elements inverts the second.
#[test]
fn path_forms_match_arq() {
    let s = ttl(JOIN_DATA);
    check(&s, "SELECT ?y { :a distinct(:n/:n) ?y }", ":d");
    check(&s, "SELECT ?y { :a :n/:n ?y }", ":d \n :d");
    check(
        &s,
        "SELECT ?y { :a multi(:n*) ?y }",
        ":a \n :b \n :c \n :d \n :d",
    );
    check(&s, "SELECT ?y { :a :n* ?y }", ":a \n :b \n :c \n :d");
    check(
        &s,
        "SELECT ?x ?y { ?x distinct(:n|:m) ?y }",
        ":a :b \n :a :c \n :b :d \n :c :d \n :d :e",
    );
    check(
        &s,
        "SELECT ?y { :a multi(:n+/:m?) ?y }",
        ":b \n :c \n :d \n :d \n :e \n :e",
    );
    // ARQ's `:p^:q` is `:p/^:q`
    check(&s, "SELECT ?x ?y { ?x :n^:m ?y }", ":a :a");
    check(
        &s,
        "SELECT ?x ?y { ?x :n^:n ?y }",
        ":a :a \n :a :a \n :b :b \n :b :c \n :c :b \n :c :c",
    );
    assert!(!parses_strict("SELECT * { ?s :n^:m ?o }"));
    assert!(!parses_strict("SELECT * { ?s distinct(:p) ?o }"));
}

/// ARQ parses `shortest(…)` but does not evaluate it. In Sparkles it gives each pair of
/// nodes that the path connects once.
#[test]
fn shortest_paths_give_each_connected_pair_once() {
    let s = ttl(JOIN_DATA);
    for (path, want) in [
        (":n/:n", ":d"),
        (":n*", ":a \n :b \n :c \n :d"),
        (":n{*}", ":a \n :b \n :c \n :d"),
        (":n{2,}", ":d"),
        (":n{+}/:m?", ":b \n :c \n :d \n :e"),
        ("multi(:n+)", ":b \n :c \n :d"),
        ("distinct(:n)/:n{0,1}", ":b \n :c \n :d"),
    ] {
        check_streamed(&s, &format!("SELECT ?y {{ :a shortest({path}) ?y }}"), want);
        // the other end bound, and both free
        check_streamed(
            &s,
            &format!("SELECT ?y {{ ?y ^shortest({path}) :a }}"),
            want,
        );
        assert_eq!(
            rows(&s, &format!("SELECT ?x ?y {{ ?x shortest({path}) ?y }}")),
            rows(
                &s,
                &format!("SELECT DISTINCT ?x ?y {{ ?x distinct({path}) ?y }}")
            ),
            "{path}"
        );
    }
    check_streamed(&s, "SELECT ?y { :a shortest(:n/:n)/:m ?y }", ":e");
    check_streamed(&s, "SELECT ?y { :a (shortest(:n/:n)|:m) ?y }", ":b \n :d");
    check_streamed(&s, "SELECT ?x { ?x shortest(:n+) ?x }", "");
    check_streamed(&s, "SELECT ?k { :a shortest(:n/:n) :d BIND(1 AS ?k) }", "1");
    assert!(explain(&s, "SELECT * { ?s shortest(:n*) ?o }").contains("shortest(path)"));
    assert!(!parses_strict("SELECT * { ?s shortest(:n) ?o }"));
    // cycles and self-loops
    let cycle = ttl("PREFIX : <http://example/> :x :n :x, :y . :y :n :x .");
    for path in [":n+", ":n{+}", ":n{*}"] {
        check_streamed(
            &cycle,
            &format!("SELECT ?x ?y {{ ?x shortest({path}) ?y }}"),
            ":x :x \n :x :y \n :y :x \n :y :y",
        );
    }
}

/// The ranges inside `shortest(…)` visit a node once. Counting the walks through this
/// graph would give 2^24 solutions before the duplicates are removed.
#[test]
fn shortest_paths_do_not_count_walks() {
    let mut data = String::from("PREFIX : <http://example/>\n:l0 :n :l1a, :l1b .\n");
    // a chain of 40 steps to the graph
    for i in 0..39 {
        data.push_str(&format!(":c{i} :n :c{} .\n", i + 1));
    }
    data.push_str(":c39 :n :l0 .\n");
    for i in 1..24 {
        for from in ["a", "b"] {
            data.push_str(&format!(":l{i}{from} :n :l{0}a, :l{0}b .\n", i + 1));
        }
    }
    let s = ttl(&data);
    let limited = QueryOptions {
        max_rows: Some(1000),
        ..Default::default()
    };
    for (from, path, n) in [
        (":l0", ":n{*}", 49),
        (":l0", ":n{+}", 48),
        (":l0", "multi(:n*)", 49),
        (":l0", ":n{2,}", 46),
        (":c38", ":n{2,}", 49),
        // a minimum above 32 runs in the path operator instead of as joined steps
        (":c0", ":n{33,}", 56),
        (":c0", ":n{40,}", 49),
        (":c0", ":n{41,}", 48),
    ] {
        let q = format!("{PREFIXES}SELECT ?y {{ {from} shortest({path}) ?y }}");
        let got = query(s.snapshot(), &q, &limited).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(got.rows().unwrap().len(), n, "{from} {path}");
    }
}

/// Under `GRAPH ?g`, `distinct(…)` and `shortest(…)` give a pair once per graph and keep
/// the graph's name.
#[test]
fn set_paths_keep_the_name_of_their_graph() {
    let s = load(
        "PREFIX : <http://example/>
:g1 { :a :n :b, :c . :b :n :d . :c :n :d . }
:g2 { :a :n :b . :b :n :d . }",
        RdfFormat::TriG,
    );
    for form in ["distinct", "shortest"] {
        check_streamed(
            &s,
            &format!("SELECT ?g ?y {{ GRAPH ?g {{ :a {form}(:n/:n) ?y }} }}"),
            ":g1 :d \n :g2 :d",
        );
        check_streamed(
            &s,
            &format!("SELECT ?g {{ GRAPH ?g {{ :a {form}(:n/:n) :d . :a :n :c }} }}"),
            ":g1",
        );
    }
}

/// RDFS on read entails links inside `shortest(…)` as it does inside `distinct(…)`.
#[test]
fn shortest_paths_follow_entailed_links() {
    use sparkles_core::sparql::rdfs::{RdfsOnRead, RdfsSchema};
    let iri = |s: &str| oxrdf::NamedNode::new(s).unwrap();
    let schema = RdfsSchema::from_triples(&[oxrdf::Triple::new(
        iri("http://example/m"),
        iri("http://www.w3.org/2000/01/rdf-schema#subPropertyOf"),
        iri("http://example/n"),
    )]);
    let o = QueryOptions {
        rdfs: Some(std::sync::Arc::new(RdfsOnRead::fixed(schema))),
        ..Default::default()
    };
    let s = ttl(JOIN_DATA);
    for (path, want) in [
        (":n", vec![":b", ":c"]),
        (":n*", vec![":a", ":b", ":c", ":d", ":e"]),
        (":n{*}", vec![":a", ":b", ":c", ":d", ":e"]),
    ] {
        let q = format!("{PREFIXES}SELECT ?y {{ :a shortest({path}) ?y }}");
        let r = query(s.snapshot(), &q, &o).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut got: Vec<String> = r
            .rows()
            .unwrap()
            .iter()
            .map(|row| short(&row.values()[0]))
            .collect();
        got.sort();
        assert_eq!(got, want, "{path}");
    }
}

// ------------------------------------------- blank nodes in composite literals ------

const CDT_LIST: &str = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/List";

/// A literal whose blank node labels name the subject's node: directly, in a nested
/// list, in a nested list written as a typed literal, and in a map nested in a map.
fn cdt_bnode_data() -> String {
    format!(
        "PREFIX ex: <http://example.org/>
PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/>
_:b ex:p \"\"\"[_:b, [_:b], '[_:b]'^^<{CDT_LIST}>]\"\"\"^^cdt:List ;
    ex:m \"{{'k': {{'j': _:b}}}}\"^^cdt:Map .
"
    )
}

const CDT_BNODES_SAME: &str = "SELECT ?a ?b ?c ?d {
  ?s ex:p ?l ; ex:m ?m .
  BIND(sameTerm(?s, cdt:get(?l, 1)) AS ?a)
  BIND(sameTerm(?s, cdt:get(cdt:get(?l, 2), 1)) AS ?b)
  BIND(sameTerm(?s, cdt:get(cdt:get(?l, 3), 1)) AS ?c)
  BIND(sameTerm(?s, cdt:get(cdt:get(?m, 'k'), 'j')) AS ?d)
}";

/// Jena's `SPARQL-CDTs/bnodes` turtle tests: a label inside a literal names the node the
/// same label names in the literal's file, and the labels of another file name other
/// nodes. The first load is a bulk build. The second goes through the transactional
/// delta, or rebuilds the store when `bulk_threshold` is 0.
#[test]
fn cdt_bnode_labels_name_the_files_nodes() {
    for bulk_threshold in [StoreOptions::default().bulk_threshold, 0] {
        let s = Store::in_memory(StoreOptions {
            bulk_threshold,
            ..Default::default()
        });
        let src = |d: String| Source::from_bytes(d.into_bytes(), RdfFormat::Turtle, None);
        s.load(&[src(cdt_bnode_data())]).unwrap();
        check(&s, CDT_BNODES_SAME, "true true true true");
        s.load(&[src("PREFIX ex: <http://example.org/>
PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/>
_:b ex:p2 \"[_:b]\"^^cdt:List .
"
        .into())])
            .unwrap();
        check(&s, CDT_BNODES_SAME, "true true true true");
        check(
            &s,
            "SELECT ?own ?other {
  ?s ex:p ?l . ?t ex:p2 ?l2 .
  BIND(sameTerm(?t, cdt:get(?l2, 1)) AS ?own)
  BIND(sameTerm(?s, cdt:get(?l2, 1)) AS ?other)
}",
            "true false",
        );
    }
}

/// Labels inside a literal of the query text name blank nodes of the query: the same
/// node for the same label in all its literals, and never a stored node, also when the
/// label is the one Sparkles writes for a stored node.
#[test]
fn cdt_bnode_labels_of_the_query_name_its_own_nodes() {
    let s = ttl(&cdt_bnode_data());
    let label = rows(&s, "SELECT ?s { ?s ex:p ?l }").remove(0);
    assert!(label.starts_with("_:b"), "{label}");
    // the stored literal carries the stored node's label
    let lex = rows(&s, "SELECT (STR(?l) AS ?x) { ?s ex:p ?l }").remove(0);
    assert!(lex.starts_with(&format!("[{label},")), "{lex}");
    for q in [
        format!(
            "SELECT ?same {{ ?s ex:p ?l BIND(sameTerm(?s, cdt:get(\"[{label}]\"^^cdt:List, 1)) AS ?same) }}"
        ),
        format!(
            "SELECT ?same {{ ?s ex:p ?l VALUES ?q {{ \"[{label}]\"^^cdt:List }} BIND(sameTerm(?s, cdt:head(?q)) AS ?same) }}"
        ),
        format!(
            "SELECT ?same {{ ?s ex:p ?l BIND(cdt:containsTerm(\"[{label}]\"^^cdt:List, ?s) AS ?same) }}"
        ),
    ] {
        check(&s, &q, "false");
    }
    check(
        &s,
        &format!(
            "SELECT ?same ?blank {{
  BIND(cdt:get(\"[{label}]\"^^cdt:List, 1) AS ?x)
  BIND(cdt:get(\"{{'k': [{label}]}}\"^^cdt:Map, 'k') AS ?y)
  BIND(sameTerm(?x, cdt:head(?y)) AS ?same)
  BIND(isBlank(?x) AS ?blank)
}}"
        ),
        "true true",
    );
}

/// `INSERT DATA` relates a literal's labels to the operation's blank nodes, a template
/// to the template's blank nodes of each solution, and a literal the WHERE clause built
/// to the nodes it names there.
#[test]
fn cdt_bnode_labels_in_updates() {
    use sparkles_core::sparql::update::update;
    let s = ttl("PREFIX ex: <http://example.org/>
ex:a a ex:T . ex:b a ex:T .
");
    let up = |u: &str| {
        update(&s, &format!("{PREFIXES}{u}"), &QueryOptions::default())
            .unwrap_or_else(|e| panic!("{u}: {e}"));
    };
    up("INSERT DATA { _:x ex:q \"[_:x, [_:x]]\"^^cdt:List }");
    check(
        &s,
        "SELECT ?a ?b { ?s ex:q ?l
  BIND(sameTerm(?s, cdt:get(?l, 1)) AS ?a)
  BIND(sameTerm(?s, cdt:get(cdt:get(?l, 2), 1)) AS ?b) }",
        "true true",
    );
    up("INSERT { ?s ex:r \"[_:n]\"^^cdt:List . _:n ex:of ?s } WHERE { ?s a ex:T }");
    check(
        &s,
        "SELECT ?s ?o { ?s ex:r ?l . ?n ex:of ?o FILTER(sameTerm(?n, cdt:get(?l, 1))) }",
        "ex:a ex:a \n ex:b ex:b",
    );
    up("INSERT { ex:c ex:l ?l . ?e ex:is 1 } WHERE {
  BIND(\"[_:z]\"^^cdt:List AS ?l) BIND(cdt:get(?l, 1) AS ?e) }");
    check(
        &s,
        "SELECT ?same { ex:c ex:l ?l . ?e ex:is 1 BIND(sameTerm(?e, cdt:get(?l, 1)) AS ?same) }",
        "true",
    );
}

/// A dump writes a literal's labels as it writes the labels of the triples, so loading
/// the dump keeps the relation, also through RDF Patch.
#[test]
fn cdt_bnode_labels_survive_a_dump_and_a_patch() {
    let s = ttl(&cdt_bnode_data());
    let mut out = Vec::new();
    s.dump_nquads(&mut out).unwrap();
    let dump = String::from_utf8(out).unwrap();
    let again = load(&dump, RdfFormat::NQuads);
    check(&again, CDT_BNODES_SAME, "true true true true");
    // the patch's labels are its own, as in INSERT DATA
    let p = Store::in_memory(StoreOptions::default());
    let patch: String = dump.lines().map(|l| format!("A {l}\n")).collect();
    p.apply_patch(
        patch.as_bytes(),
        &sparkles_core::store::PatchOptions::default(),
    )
    .unwrap();
    check(&p, CDT_BNODES_SAME, "true true true true");
}
