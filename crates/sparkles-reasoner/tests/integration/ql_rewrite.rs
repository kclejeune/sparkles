//! OWL 2 QL query rewriting under `reasoning=demand` with the `owl-ql` profile (spec F17
//! §7): acceptance example A8, a union that reads the stored facts and derives nothing,
//! the fallback to the `owl-rl` demand program past `budget.maxUnion`, cancellation, and
//! the answers of the LUBM queries against an OWL 2 RL closure of LUBM's OWL 2 QL fragment.

use oxrdf::{BlankNode, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, QueryResult, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::{Extras, INFERRED_GRAPH, Inputs, Profile, ReasonOptions, materialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::lubm;

const QUERIES: &str = include_str!("../../../../scripts/bench-lubm/queries.txt");
const EX: &str = "http://ex.org/";
const HEAD: &str = "@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
";

fn store(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{HEAD}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn ql(max_union: Option<usize>) -> QueryOptions {
    let mut r = QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
    if let Some(n) = max_union {
        r = r.with_max_union(n);
    }
    QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        no_cache: true,
        reasoning: Some(r.provider()),
        ..Default::default()
    }
}

fn run(s: &Store, q: &str, o: &QueryOptions) -> QueryResult {
    query(s.snapshot(), q, o).unwrap_or_else(|e| panic!("{q}: {e}"))
}

/// The solutions as sorted strings, each once.
fn answers(r: &QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|t| t.as_ref().map_or("UNDEF".into(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

const A8: &str = "ex:Professor a owl:Class .
ex:teaches a owl:ObjectProperty .
ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ;
    owl:someValuesFrom owl:Thing ] .
ex:ann a ex:Professor .
";

#[test]
fn a8_an_existential_answers_ask_and_not_a_distinguished_variable() {
    let s = store(A8);
    let o = ql(None);
    let ask = run(&s, "ASK { ex:ann ex:teaches ?c }", &o);
    assert!(ask.boolean);
    let select = run(&s, "SELECT ?c { ex:ann ex:teaches ?c }", &o);
    assert_eq!(answers(&select), Vec::<String>::new());
    // the existential is anonymous: a non-projected variable takes it, a projected one not
    let who = run(&s, "SELECT ?x { ?x ex:teaches ?c }", &o);
    assert_eq!(answers(&who), vec![format!("<{EX}ann>")]);
    // the rewriting reads the stored facts: no session derives anything
    let report = &ask
        .reasoning()
        .expect("query-time reasoning applied")
        .report;
    assert_eq!((report.derived, report.tables), (0, 0));
    // the same query under owl-rl cannot use the existential
    let rl = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
    let o = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        reasoning: Some(rl.provider()),
        ..Default::default()
    };
    assert!(!run(&s, "ASK { ex:ann ex:teaches ?c }", &o).boolean);
}

#[test]
fn a_rewritten_union_gives_each_answer_once_and_explains_itself() {
    let s = store(
        "ex:Person a owl:Class . ex:Professor a owl:Class . ex:Student a owl:Class .
         ex:advises a owl:ObjectProperty .
         ex:Professor rdfs:subClassOf ex:Person . ex:Student rdfs:subClassOf ex:Person .
         ex:advises rdfs:range ex:Student .
         ex:ann a ex:Professor , ex:Person . ex:bob a ex:Student . ex:ann ex:advises ex:cy .",
    );
    let o = ql(None);
    let r = run(&s, "SELECT ?x { ?x a ex:Person }", &o);
    assert_eq!(
        answers(&r),
        vec![
            format!("<{EX}ann>"),
            format!("<{EX}bob>"),
            format!("<{EX}cy>")
        ]
    );
    // ann is a Person twice over, and the union gives her once
    assert_eq!(r.rows().unwrap().len(), 3);
    let (_, plan) =
        sparkles_core::sparql::explain(s.snapshot(), "SELECT ?x { ?x a ex:Person }", &o).unwrap();
    let text = format!("{plan:?}");
    assert!(text.contains("Rewrite"), "{text}");
    assert!(text.contains("into 4 branches"), "{text}");
}

#[test]
fn past_the_bound_the_owl_rl_demand_program_answers_with_a_warning() {
    let mut onto = String::from("ex:A a owl:Class . ex:B a owl:Class .\n");
    for i in 0..12 {
        onto.push_str(&format!(
            "ex:p{i} a owl:ObjectProperty ; rdfs:domain ex:A . ex:q{i} a owl:ObjectProperty ; rdfs:domain ex:B .\n"
        ));
    }
    onto.push_str("ex:x ex:p3 ex:u . ex:y ex:q7 ex:v .\n");
    let s = store(&onto);
    let q = "SELECT ?x ?y { ?x a ex:A . ?y a ex:B }";
    let rewritten = run(&s, q, &ql(None));
    // Factored rewriting stays within 4 irreducible alternatives; a smaller cap triggers fallback.
    let fallback = run(&s, q, &ql(Some(2)));
    assert_eq!(answers(&rewritten), answers(&fallback));
    assert_eq!(answers(&rewritten).len(), 1);
    assert_eq!(rewritten.reasoning().unwrap().report.tables, 0);
    assert!(fallback.reasoning().unwrap().report.tables > 0);
    let warned = format!("{:?}", fallback.plan().warnings);
    assert!(warned.contains("budget.maxUnion"), "{warned}");
}

#[test]
fn a_cancelled_query_stops_the_rewriting() {
    let mut onto = String::from("ex:A a owl:Class .\n");
    for i in 0..30 {
        onto.push_str(&format!("ex:C{i} a owl:Class ; rdfs:subClassOf ex:A .\n"));
    }
    let s = store(&onto);
    let cancel = Arc::new(AtomicBool::new(true));
    let o = QueryOptions {
        cancel: Some(cancel.clone()),
        ..ql(Some(100_000))
    };
    let e = query(
        s.snapshot(),
        "SELECT * { ?a a ex:A . ?b a ex:A . ?c a ex:A }",
        &o,
    )
    .err()
    .expect("a cancelled query fails");
    assert!(e.to_string().to_lowercase().contains("cancel"), "{e}");
    cancel.store(false, Ordering::Relaxed);
}

#[test]
fn materialization_refuses_owl_ql() {
    let s = store(A8);
    let e = materialize(&s, &Profile::OwlQl, &ReasonOptions::default()).unwrap_err();
    assert!(e.to_string().contains("owl-ql"), "{e}");
}

fn lubm_query(name: &str) -> String {
    let mut text = None::<String>;
    for line in QUERIES.lines() {
        if let Some(n) = line.strip_prefix("## ") {
            if text.is_some() {
                break;
            }
            if n.trim() == name {
                text = Some(String::new());
            }
        } else if let Some(t) = &mut text {
            t.push_str(line);
            t.push('\n');
        }
    }
    text.unwrap_or_else(|| panic!("no LUBM query {name}"))
}

/// The OWL 2 QL axioms of LUBM's ontology, written back as triples.
fn ql_fragment(ontology: &str) -> String {
    let triples: Vec<Triple> = oxttl::TurtleParser::new()
        .for_slice(ontology.as_bytes())
        .map(|t| t.unwrap())
        .collect();
    let o = sparkles_owl::read::read_graph(triples, Default::default());
    let part = sparkles_owl::profiles::partition(&o, sparkles_owl::profiles::Profile::Ql);
    assert!(!part.outside.is_empty(), "LUBM has axioms outside OWL 2 QL");
    let mut n = 0;
    let mut fresh = || {
        n += 1;
        BlankNode::new_unchecked(format!("q{n}"))
    };
    let mut out = String::new();
    for ax in &part.inside {
        for t in sparkles_owl::write::axiom_triples(ax, &mut fresh) {
            out.push_str(&format!("{t} .\n"));
        }
    }
    out
}

/// Every LUBM query under `owl-ql` over the whole ontology gives the answers of an OWL 2 RL
/// closure of its OWL 2 QL fragment, or more where the rewriting uses an existential
/// that OWL 2 RL cannot.
#[test]
fn lubm_answers_match_an_owl_2_rl_closure_of_the_ql_fragment() {
    let data = lubm::university(0);
    let full = Store::in_memory(StoreOptions::default());
    full.load(&[
        Source::from_bytes(lubm::ontology().into_bytes(), RdfFormat::Turtle, None),
        Source::from_bytes(data.clone().into_bytes(), RdfFormat::NTriples, None),
    ])
    .unwrap();
    let fragment = Store::in_memory(StoreOptions::default());
    fragment
        .load(&[
            Source::from_bytes(
                ql_fragment(&lubm::ontology()).into_bytes(),
                RdfFormat::NTriples,
                None,
            ),
            Source::from_bytes(data.into_bytes(), RdfFormat::NTriples, None),
        ])
        .unwrap();
    materialize(&fragment, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    let closure = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    let o = QueryOptions {
        prefixes: Vec::new(),
        ..ql(None)
    };
    let mut equal = 0;
    for i in 1..=14 {
        let name = format!("q{i}");
        let q = lubm_query(&name);
        let reference = answers(&run(&fragment, &q, &closure));
        let got = run(&full, &q, &o);
        let rewritten = answers(&got);
        let missing: Vec<&String> = reference
            .iter()
            .filter(|a| !rewritten.contains(a))
            .collect();
        assert!(
            missing.is_empty(),
            "{name}: {} answers missing, such as {:?}",
            missing.len(),
            missing.first()
        );
        eprintln!(
            "{name}: {} answers, {} from the RL closure, {} derived",
            rewritten.len(),
            reference.len(),
            got.reasoning().unwrap().report.derived
        );
        equal += (rewritten.len() == reference.len()) as usize;
        // the rows too, each as many times as the closure gives it
        let closure_rows = rows(&run(&fragment, &q, &closure));
        assert_eq!(rows(&got).len(), closure_rows.len(), "{name}: row counts");
        assert_eq!(rows(&got), closure_rows, "{name}: rows");
    }
    assert_eq!(equal, 14, "every query agrees with the closure");
}

/// Review findings of the rewriting: initial bindings, generated variables, repeated
/// atoms, property paths and EXPLAIN of a query that also derives.
#[test]
fn an_initial_binding_makes_its_variable_distinguished() {
    let s = store(A8);
    let o = QueryOptions {
        initial_bindings: vec![(
            "c".into(),
            oxrdf::NamedNode::new_unchecked(format!("{EX}none")).into(),
        )],
        ..ql(None)
    };
    assert!(!run(&s, "ASK { ex:ann ex:teaches ?c }", &o).boolean);
}

#[test]
fn a_generated_variable_does_not_take_the_name_of_a_query_variable() {
    let s = store(
        "ex:A a owl:Class . ex:B a owl:Class . ex:p a owl:ObjectProperty .
         ex:B rdfs:subClassOf ex:A . ex:a a ex:A . ex:s ex:p ex:b .",
    );
    let r = run(
        &s,
        "SELECT ?__ql1 { ?__ql1 a ex:A . ex:s ex:p ?o }",
        &ql(None),
    );
    assert_eq!(answers(&r), vec![format!("<{EX}a>")]);
}

#[test]
fn a_repeated_atom_still_takes_an_existential() {
    let s = store(A8);
    assert!(
        run(
            &s,
            "ASK { ex:ann ex:teaches ?c . ex:ann ex:teaches ?c }",
            &ql(None)
        )
        .boolean
    );
}

#[test]
fn a_property_path_warns_that_it_may_miss_unnamed_individuals() {
    let s = store(&format!("{A8} ex:advises a owl:ObjectProperty ."));
    let r = run(&s, "ASK { ex:ann (ex:teaches|ex:advises) ?c }", &ql(None));
    let warned = format!("{:?}", r.plan().warnings);
    assert!(warned.contains("property path"), "{warned}");
}

#[test]
fn explain_of_a_query_that_also_derives_shows_its_rewriting() {
    let s =
        store("ex:A a owl:Class . ex:B a owl:Class . ex:B rdfs:subClassOf ex:A . ex:a a ex:B .");
    let (_, plan) = sparkles_core::sparql::explain(
        s.snapshot(),
        "SELECT ?x { ?x a ex:A OPTIONAL { ?x ?p ?o } }",
        &ql(None),
    )
    .unwrap();
    let text = format!("{plan:?}");
    assert!(text.contains("OWL 2 QL rewriting"), "{text}");
}

/// A variable of the initial bindings unifies only with its own value.
#[test]
fn a_unification_keeps_the_value_of_an_initial_binding() {
    let s = store(
        "ex:p a owl:ObjectProperty . ex:q a owl:ObjectProperty . ex:q rdfs:subPropertyOf ex:p .
         ex:a ex:p ex:b .",
    );
    let bound = |v: &str| QueryOptions {
        initial_bindings: vec![(
            "c".into(),
            oxrdf::NamedNode::new_unchecked(format!("{EX}{v}")).into(),
        )],
        ..ql(None)
    };
    let q = "ASK { ex:a ex:p ?c . ex:a ex:p ex:b }";
    assert!(!run(&s, q, &bound("none")).boolean);
    assert!(run(&s, q, &bound("b")).boolean);
    let r = run(
        &s,
        "SELECT ?c { ex:a ex:p ?c . ex:a ex:p ex:b }",
        &bound("b"),
    );
    assert_eq!(answers(&r), vec![format!("<{EX}b>")]);
}

/// The queries the rewriting keeps are charged to the query's memory budget.
#[test]
fn the_rewriting_is_charged_to_the_memory_budget() {
    let pad = "p".repeat(16 * 1024);
    let mut onto = String::from("ex:A a owl:Class .\n");
    for i in 0..4 {
        onto.push_str(&format!(
            "ex:p{i}_{pad} a owl:ObjectProperty ; rdfs:domain ex:A .\n"
        ));
    }
    let s = store(&onto);
    // Four properties keep the terminology small. Each independent subject adds
    // a VALUES table with 64 KiB of padding, so 32 tables fill the budget on padding alone.
    let mut q = String::from("SELECT * { ");
    for i in 0..32 {
        q.push_str(&format!("?v{i} a ex:A . "));
    }
    q.push('}');
    let o = QueryOptions {
        max_memory_bytes: Some(2 << 20),
        ..ql(Some(1_000_000))
    };
    let e = query(s.snapshot(), &q, &o)
        .err()
        .expect("the rewriting passes the memory budget");
    assert!(e.to_string().contains("the OWL 2 QL rewriting"), "{e}");
}

/// The rows of a result, sorted, each as many times as the result gives it.
fn rows(r: &QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|t| t.as_ref().map_or("UNDEF".into(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    v.sort();
    v
}

/// The rows of `q` under `owl-rl` over a materialization of the store's own ontology.
fn materialized_rows(ttl: &str, q: &str) -> Vec<String> {
    let s = store(ttl);
    materialize(&s, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    let o = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    rows(&run(&s, q, &o))
}

/// A variable that the query does not project but that stored facts bind keeps its
/// values, so the rows are those of plain SPARQL and of the `owl-rl` modes.
#[test]
fn a_variable_bound_by_stored_facts_keeps_the_rows_of_plain_sparql() {
    let ttl = "ex:p a owl:ObjectProperty . ex:q a owl:ObjectProperty .
               ex:q rdfs:subPropertyOf ex:p . ex:a ex:p ex:b , ex:c .";
    let q = "SELECT ?s { ?s ex:p ?o }";
    let got = rows(&run(&store(ttl), q, &ql(None)));
    assert_eq!(got, vec![format!("<{EX}a>"), format!("<{EX}a>")]);
    assert_eq!(got, materialized_rows(ttl, q));
    let n = run(
        &store(ttl),
        "SELECT (COUNT(?s) AS ?n) { ?s ex:p ?o }",
        &ql(None),
    );
    assert_eq!(
        rows(&n),
        vec!["\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
    );
}

/// A pattern answered partly from the stored facts and partly by a rewritten branch gives
/// each solution once, as the `owl-rl` closure does, and an existential adds a row only
/// where no stored fact names the variable.
#[test]
fn stored_and_rewritten_answers_give_the_rows_of_the_closure() {
    let ttl = "ex:p a owl:ObjectProperty . ex:q a owl:ObjectProperty .
               ex:q rdfs:subPropertyOf ex:p .
               ex:a ex:p ex:b . ex:a ex:q ex:b , ex:c . ex:d ex:q ex:e .";
    for q in [
        "SELECT ?s { ?s ex:p ?o }",
        "SELECT ?s ?o { ?s ex:p ?o }",
        "SELECT ?s { ?s ex:p ?o . ?s ex:p ?o2 }",
    ] {
        let got = rows(&run(&store(ttl), q, &ql(None)));
        assert_eq!(got, materialized_rows(ttl, q), "{q}");
    }
    let ttl = format!("{A8} ex:bob a ex:Professor ; ex:teaches ex:c1 , ex:c2 .");
    let got = rows(&run(
        &store(&ttl),
        "SELECT ?x { ?x ex:teaches ?c }",
        &ql(None),
    ));
    assert_eq!(
        got,
        vec![
            format!("<{EX}ann>"),
            format!("<{EX}bob>"),
            format!("<{EX}bob>")
        ]
    );
}

/// A row left to an unnamed individual is dropped when a branch that names more of the
/// pattern's variables extends it, whether or not they share a variable.
#[test]
fn an_existential_row_gives_way_to_any_row_that_names_more() {
    let ttl = format!("{A8} ex:ann ex:teaches ex:c1 , ex:c2 .");
    let got = rows(&run(
        &store(&ttl),
        "SELECT (1 AS ?n) { ex:ann ex:teaches ?c }",
        &ql(None),
    ));
    assert_eq!(got.len(), 2, "{got:?}");
    let ttl = "ex:A a owl:Class . ex:B a owl:Class .
               ex:p a owl:ObjectProperty . ex:q a owl:ObjectProperty .
               ex:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p ;
                   owl:someValuesFrom owl:Thing ] .
               ex:B rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:q ;
                   owl:someValuesFrom owl:Thing ] .
               ex:a a ex:A , ex:B ; ex:p ex:b , ex:c .";
    let got = rows(&run(
        &store(ttl),
        "SELECT ?s { ?s ex:p ?o . ?s ex:q ?v }",
        &ql(None),
    ));
    assert_eq!(got, vec![format!("<{EX}a>"), format!("<{EX}a>")]);
}

/// A wider branch's bindings are tests of a row's values inside NOT EXISTS, so a branch
/// that unification bound to other constants does not drop the row.
#[test]
fn a_bound_wider_branch_keeps_rows_with_other_values() {
    let ttl = "ex:A a owl:Class . ex:p a owl:ObjectProperty .
               ex:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p ;
                   owl:someValuesFrom owl:Thing ] .
               ex:a a ex:A . ex:c ex:p ex:d .";
    let got = rows(&run(
        &store(ttl),
        "SELECT ?s { ?s ex:p ?o . ex:c ex:p ex:d }",
        &ql(None),
    ));
    assert_eq!(got, vec![format!("<{EX}a>"), format!("<{EX}c>")]);
}

/// Copies of wider branches count against `budget.maxUnion`, past which the pattern
/// falls back to the `owl-rl` demand program with a warning.
#[test]
fn copies_of_wider_branches_count_against_the_bound() {
    let mut onto = String::new();
    let mut q = String::from("ASK { ");
    for i in 0..10 {
        onto.push_str(&format!(
            "ex:A{i} a owl:Class . ex:p{i} a owl:ObjectProperty .
             ex:A{i} rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p{i} ;
                 owl:someValuesFrom owl:Thing ] . ex:a a ex:A{i} .\n"
        ));
        q.push_str(&format!("ex:a ex:p{i} ?v{i} . "));
    }
    q.push('}');
    let s = store(&onto);
    // Independent factors suppress witnesses locally (10 copies total), answering cleanly at 2048.
    assert!(run(&s, &q, &ql(Some(2048))).boolean);
    // A coupled 4-atom witness lattice sharing non-distinguished `?x` has 16 branches (<= 24)
    // but 65 wider-group copies (> 24), so the copies bound triggers owl-rl fallback.
    let coupled_q = "ASK { ?x ex:p0 ?v0 . ?x ex:p1 ?v1 . ?x ex:p2 ?v2 . ?x ex:p3 ?v3 }";
    let r = run(&s, coupled_q, &ql(Some(24)));
    assert!(!r.boolean);
    let warned = format!("{:?}", r.plan().warnings);
    assert!(warned.contains("copies"), "{warned}");
}

/// The copies of wider branches are charged with the strings of their terms.
#[test]
fn copies_are_charged_with_their_strings() {
    let long = "x".repeat(64 * 1024);
    let mut onto = String::from(
        "ex:A a owl:Class . ex:p a owl:ObjectProperty .
         ex:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p ;
             owl:someValuesFrom owl:Thing ] .\n",
    );
    for i in 0..100 {
        onto.push_str(&format!(
            "ex:q{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:p .\n"
        ));
    }
    let o = QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..ql(None)
    };
    let q = format!("ASK {{ <{EX}{long}> ex:p ?o }}");
    let e = query(store(&onto).snapshot(), &q, &o)
        .err()
        .expect("the copies pass the memory budget");
    assert!(e.to_string().contains("the OWL 2 QL rewriting"), "{e}");
}

/// The answers of `q` as one string per row, sorted, each once, under `o`.
fn sorted(s: &Store, q: &str, o: &QueryOptions) -> Vec<String> {
    answers(&run(s, q, o))
}

fn iri(local: &str) -> String {
    format!("<{EX}{local}>")
}

/// Item 985: a reflexive property relates each individual to itself, which W3C's
/// `New-Feature-ReflexiveProperty-001` asks of a named individual, and the individuals
/// are those the stored facts name, not their classes, properties or literals.
#[test]
fn a_reflexive_property_relates_each_individual_to_itself() {
    let s = store(
        "ex:knows a owl:ObjectProperty , owl:ReflexiveProperty .
         ex:peter a owl:NamedIndividual .
         ex:C a owl:Class . ex:a ex:other ex:b . ex:c ex:age 5 . ex:d a ex:C .
         ex:a ex:knows ex:b .",
    );
    let o = ql(None);
    assert!(run(&s, "ASK { ex:peter ex:knows ex:peter }", &o).boolean);
    assert!(run(&s, "ASK { ex:zed ex:knows ex:zed }", &o).boolean);
    assert!(!run(&s, "ASK { ex:peter ex:knows ex:a }", &o).boolean);
    let all = ["a", "b", "c", "d", "peter"].map(iri).to_vec();
    assert_eq!(sorted(&s, "SELECT ?x { ?x ex:knows ?x }", &o), all);
    let mut pairs: Vec<String> = all.iter().map(|x| format!("{x} {x}")).collect();
    pairs.push(format!("{} {}", iri("a"), iri("b")));
    pairs.sort();
    assert_eq!(sorted(&s, "SELECT ?x ?y { ?x ex:knows ?y }", &o), pairs);
    // an unnamed successor: every individual knows someone
    assert_eq!(sorted(&s, "SELECT ?x { ?x ex:knows ?y }", &o), all);
    // the rewriting reads the stored facts and derives nothing
    let r = run(&s, "SELECT ?x { ?x ex:knows ?x }", &o);
    assert_eq!(r.reasoning().unwrap().report.tables, 0);
}

/// Item 985: `owl:Thing ⊑ A` makes every individual of the stored facts an `A`.
#[test]
fn owl_thing_on_the_left_makes_every_individual_a_member() {
    let s = store(
        "ex:A a owl:Class . ex:B a owl:Class . owl:Thing rdfs:subClassOf ex:A .
         ex:a ex:p \"lit\" . ex:b a ex:B .",
    );
    let o = ql(None);
    assert_eq!(
        sorted(&s, "SELECT ?x { ?x a ex:A }", &o),
        ["a", "b"].map(iri).to_vec()
    );
    assert!(run(&s, "ASK { ex:zed a ex:A }", &o).boolean);
}

/// Item 985: a data existential with a datatype on the left holds for the values of the
/// property and its subproperties in the datatype's value space.
#[test]
fn a_datatype_existential_reads_values_in_its_datatype() {
    let s = store(
        "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
         ex:age a owl:DatatypeProperty . ex:years a owl:DatatypeProperty ;
             rdfs:subPropertyOf ex:age .
         ex:Aged a owl:Class .
         [ a owl:Restriction ; owl:onProperty ex:age ;
           owl:someValuesFrom xsd:nonNegativeInteger ] rdfs:subClassOf ex:Aged .
         ex:a ex:age 5 . ex:b ex:age -3 . ex:c ex:age \"x\" . ex:d ex:years \"7\"^^xsd:int .
         ex:e ex:age 2.5 .",
    );
    assert_eq!(
        sorted(&s, "SELECT ?x { ?x a ex:Aged }", &ql(None)),
        ["a", "d"].map(iri).to_vec()
    );
}

/// Item 985: the triples of undeclared properties state inclusions the rewriting uses.
#[test]
fn triples_about_undeclared_properties_are_used() {
    let s = store("ex:q rdfs:subPropertyOf ex:r . ex:r rdfs:domain ex:D . ex:a ex:q ex:b .");
    let o = ql(None);
    assert_eq!(
        sorted(&s, "SELECT ?x ?y { ?x ex:r ?y }", &o),
        vec![format!("{} {}", iri("a"), iri("b"))]
    );
    assert_eq!(sorted(&s, "SELECT ?x { ?x a ex:D }", &o), vec![iri("a")]);
    let r = run(&s, "SELECT ?x { ?x a ex:D }", &o);
    let warned = format!("{:?}", r.plan().warnings);
    assert!(!warned.contains("not OWL axioms"), "{warned}");
}

fn reasoner_options(profile: Profile, inputs: Inputs) -> QueryOptions {
    let r = QueryReasoner::new(profile, &Extras::default(), inputs).unwrap();
    QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        no_cache: true,
        reasoning: Some(r.provider()),
        ..Default::default()
    }
}

/// Item 985: the rewritten patterns read the named input graphs, as the `owl-rl` demand
/// program reads them, and no other named graph.
#[test]
fn rewritten_patterns_read_the_named_input_graphs() {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!(
            "{HEAD}
             ex:Person a owl:Class . ex:Professor a owl:Class .
             ex:teaches a owl:ObjectProperty ; rdfs:domain ex:Professor .
             ex:Professor rdfs:subClassOf ex:Person .
             ex:dan a ex:Professor .
             GRAPH <{EX}g> {{ ex:ann a ex:Professor . ex:bob a ex:Person .
                 ex:cy ex:teaches ex:c1 . }}
             GRAPH <{EX}other> {{ ex:eve a ex:Professor . }}"
        )
        .into_bytes(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let inputs = Inputs {
        data_graphs: vec![
            sparkles_reasoner::GraphRef::Default,
            sparkles_reasoner::GraphRef::Named(format!("{EX}g")),
        ],
        ..Inputs::default()
    };
    let q = "SELECT ?x { ?x a ex:Person }";
    let want = ["ann", "bob", "cy", "dan"].map(iri).to_vec();
    let got = run(&s, q, &reasoner_options(Profile::OwlQl, inputs.clone()));
    assert_eq!(answers(&got), want);
    assert_eq!(got.reasoning().unwrap().report.tables, 0);
    // the owl-rl demand program derives the same facts from the named input graph, and
    // adds to the query's view only those no input graph stores, so the stored fact of
    // ex:bob is the rewriting's alone
    let rl = sorted(&s, q, &reasoner_options(Profile::OwlRl, inputs.clone()));
    eprintln!("owl-rl demand over the named input graph: {rl:?}");
    assert!(rl.iter().all(|a| want.contains(a)), "{rl:?}");
    for derived in ["ann", "cy", "dan"].map(iri) {
        assert!(rl.contains(&derived), "{rl:?}");
    }
    // a join across the graphs: a stored fact of each
    assert_eq!(
        sorted(
            &s,
            "SELECT ?x { ?x a ex:Professor . ?x ex:teaches ?c }",
            &reasoner_options(Profile::OwlQl, inputs)
        ),
        vec![iri("cy")]
    );
    // the default inputs read the default graph alone
    assert_eq!(
        sorted(&s, q, &reasoner_options(Profile::OwlQl, Inputs::default())),
        vec![iri("dan")]
    );
}

/// Item 985: which variables may stand for an unnamed individual follows their scope.
#[test]
fn an_unnamed_individual_follows_the_scope_of_its_variable() {
    let s = store(&format!(
        "{A8} ex:advises a owl:ObjectProperty . ex:bob ex:advises ex:cy ."
    ));
    let o = ql(None);
    assert_eq!(
        sorted(
            &s,
            "SELECT ?x { { ?x ex:teaches ?c } UNION { ?x ex:advises ?c } }",
            &o
        ),
        ["ann", "bob"].map(iri).to_vec()
    );
    assert_eq!(
        sorted(
            &s,
            "SELECT ?x ?c { { SELECT ?x { ?x ex:teaches ?c } } BIND(ex:k AS ?c) }",
            &o
        ),
        vec![format!("{} {}", iri("ann"), iri("k"))]
    );
    // ?c read by the join stays a variable that stored facts bind
    assert!(sorted(&s, "SELECT ?x { ?x ex:teaches ?c . ?c ex:advises ?d }", &o).is_empty());
}

/// Item 985: past `budget.maxUnion`, and for a pattern the rewriting cannot express, the
/// demand program has the rules of the OWL 2 QL axioms, so an axiom outside the profile,
/// such as a transitive property, derives nothing that the rewriting would not.
#[test]
fn the_fallback_reads_only_the_ql_axioms() {
    let s = store(
        "ex:p a owl:ObjectProperty , owl:TransitiveProperty .
         ex:q a owl:ObjectProperty ; rdfs:subPropertyOf ex:p .
         ex:a ex:p ex:b . ex:b ex:p ex:c . ex:x ex:q ex:y .",
    );
    let q = "SELECT ?s ?o { ?s ?prop ?o FILTER(?prop = ex:p) }";
    let pair = |a: &str, b: &str| format!("{} {}", iri(a), iri(b));
    let r = run(&s, q, &ql(None));
    assert_eq!(
        answers(&r),
        vec![pair("a", "b"), pair("b", "c"), pair("x", "y")]
    );
    let warned = format!("{:?}", r.plan().warnings);
    assert!(warned.contains("over the OWL 2 QL axioms"), "{warned}");
    assert!(warned.contains("outside OWL 2 QL"), "{warned}");
    // the owl-rl program reads the transitive property
    let rl = reasoner_options(Profile::OwlRl, Inputs::default());
    assert!(sorted(&s, q, &rl).contains(&pair("a", "c")));
    // the same past the bound
    let mut onto = String::from(
        "ex:A a owl:Class . ex:B a owl:Class . ex:t a owl:ObjectProperty , owl:TransitiveProperty . ex:t rdfs:domain ex:A .\n",
    );
    for i in 0..12 {
        onto.push_str(&format!(
            "ex:p{i} a owl:ObjectProperty ; rdfs:domain ex:A . ex:q{i} a owl:ObjectProperty ; rdfs:domain ex:B .\n"
        ));
    }
    onto.push_str("ex:x ex:p3 ex:u . ex:y ex:q7 ex:v . ex:z ex:t ex:w .\n");
    let s = store(&onto);
    let q = "SELECT ?x ?y { ?x a ex:A . ?y a ex:B }";
    assert_eq!(
        answers(&run(&s, q, &ql(None))),
        answers(&run(&s, q, &ql(Some(50))))
    );
}

/// Item 985: an edit of the ontology changes the answers at the next query, and the
/// profile check of the axioms the rewriting reads is recorded with the commit of the
/// change, which a commit of data alone leaves as it was.
#[test]
fn an_ontology_edit_runs_the_profile_check_again() {
    use sparkles_core::sparql::reasoning::SessionRequest;
    let s = store("ex:A a owl:Class . ex:B a owl:Class . ex:b a ex:B .");
    let r = QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
    let o = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let check = || {
        let req = SessionRequest {
            snap: s.snapshot(),
            readable: None,
            stop: Arc::new(|| Ok(())),
            max_memory: None,
            memory_parent: None,
            no_cache: false,
        };
        r.owl_ql_tbox(&req).unwrap().unwrap()
    };
    let update = |u: &str| {
        sparkles_core::sparql::update::update(
            &s,
            &format!("{} {u}", "PREFIX ex: <http://ex.org/> PREFIX owl: <http://www.w3.org/2002/07/owl#> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>"),
            &QueryOptions::default(),
        )
        .unwrap();
    };
    let q = "SELECT ?x { ?x a ex:A }";
    assert!(sorted(&s, q, &o).is_empty());
    update("INSERT DATA { ex:B rdfs:subClassOf ex:A }");
    let changed = s.snapshot().commit;
    assert_eq!(sorted(&s, q, &o), vec![iri("b")]);
    assert_eq!(check().checked_at, changed);
    update("INSERT DATA { ex:c a ex:B }");
    assert_eq!(sorted(&s, q, &o), ["b", "c"].map(iri).to_vec());
    assert_eq!(check().checked_at, changed);
    assert_eq!(check().outside_count, 0);
    update("INSERT DATA { ex:B owl:equivalentClass [ owl:unionOf ( ex:A ex:C ) ] }");
    let t = check();
    assert_eq!(t.checked_at, s.snapshot().commit);
    assert_eq!(t.outside_count, 1);
}

/// The number of solutions of `r`, duplicates and all.
fn count(r: &QueryResult) -> usize {
    r.rows().unwrap().len()
}

const XSD_PREFIX: &str = "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
";

/// Item 985 (r2): a branch that a reflexive property answers gives `?x` its value with a
/// `LET`, which an enclosing `EXISTS` row that binds `?x` to another value fails, where a
/// `BIND` would have accepted it.
#[test]
fn a_reflexive_branch_tests_the_value_an_exists_row_gives() {
    let s = store(
        "ex:r a owl:ObjectProperty , owl:ReflexiveProperty .
         ex:a ex:other ex:c .",
    );
    let o = ql(None);
    let ok = |x: &str| {
        let q = format!(
            "SELECT ?ok {{ VALUES ?x {{ ex:{x} }} BIND(EXISTS {{ ?x ex:r ex:b }} AS ?ok) }}"
        );
        answers(&run(&s, &q, &o))
    };
    let f = "\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>";
    let t = "\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>";
    assert_eq!(ok("a"), vec![f.to_string()]);
    assert_eq!(ok("b"), vec![t.to_string()]);
    // the same in a filter, and in LATERAL
    assert!(
        answers(&run(
            &s,
            "SELECT ?x { VALUES ?x { ex:a } FILTER EXISTS { ?x ex:r ex:b } }",
            &o
        ))
        .is_empty()
    );
    assert!(
        answers(&run(
            &s,
            "SELECT ?x { VALUES ?x { ex:a } LATERAL { ?x ex:r ex:b } }",
            &o
        ))
        .is_empty()
    );
}

/// Item 985 (r2): the individuals answer an individual atom of a variable that the query
/// neither projects nor reads, each with its row, and the unnamed individual only when
/// the stored facts name none.
#[test]
fn an_unprojected_individual_variable_keeps_a_row_per_named_individual() {
    let onto = "ex:C a owl:Class . ex:D a owl:Class . owl:Thing rdfs:subClassOf ex:C .";
    let s = store(&format!("{onto} ex:a a ex:D . ex:b a ex:D ."));
    let o = ql(None);
    let r = run(&s, "SELECT (1 AS ?n) { ?x a ex:C }", &o);
    assert_eq!(count(&r), 2, "{:?}", r.rows().unwrap());
    assert_eq!(count(&run(&s, "SELECT ?x { ?x a ex:C }", &o)), 2);
    assert!(run(&s, "ASK { ?x a ex:C }", &o).boolean);
    // with no individual in the stored facts, the domain still holds one
    let empty = store(onto);
    assert!(run(&empty, "ASK { ?x a ex:C }", &o).boolean);
    assert_eq!(count(&run(&empty, "SELECT (1 AS ?n) { ?x a ex:C }", &o)), 1);
    assert_eq!(count(&run(&empty, "SELECT ?x { ?x a ex:C }", &o)), 0);
}

/// Item 985 (r2): the object of an object property is an individual, so an unnamed value
/// that an existential promises answers an individual atom of it. The value of a data
/// property may be a literal, which is no individual.
#[test]
fn an_unnamed_object_witness_satisfies_an_individual_atom() {
    let s = store(
        "ex:A a owl:Class . ex:C a owl:Class . ex:p a owl:ObjectProperty .
         ex:d a owl:DatatypeProperty .
         ex:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p ;
             owl:someValuesFrom owl:Thing ] .
         owl:Thing rdfs:subClassOf ex:C .
         ex:a a ex:A . ex:z ex:d \"lit\" .",
    );
    let o = ql(None);
    assert!(run(&s, "ASK { ex:a ex:p ?y . ?y a ex:C }", &o).boolean);
    assert!(!run(&s, "ASK { ex:z ex:d ?y . ?y a ex:C }", &o).boolean);
}

/// Item 985 (r2): a configured named input graph is read whatever the query's dataset
/// names, as derivation reads its premises, and not when the caller's graph policy denies
/// it. A user's own `GRAPH` name of the reserved prefix reads nothing.
#[test]
fn a_named_input_graph_is_read_outside_the_query_dataset_but_not_past_the_policy() {
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!(
            "{HEAD}
             ex:B a owl:Class . ex:C a owl:Class . ex:B rdfs:subClassOf ex:C .
             GRAPH <{EX}g> {{ ex:a a ex:B . }}"
        )
        .into_bytes(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let inputs = Inputs {
        data_graphs: vec![
            sparkles_reasoner::GraphRef::Default,
            sparkles_reasoner::GraphRef::Named(format!("{EX}g")),
        ],
        ..Inputs::default()
    };
    let o = reasoner_options(Profile::OwlQl, inputs);
    let q = "SELECT ?x FROM <urn:x-arq:DefaultGraph> WHERE { ?x a ex:C }";
    assert_eq!(answers(&run(&s, q, &o)), vec![iri("a")]);
    assert_eq!(
        answers(&run(&s, "SELECT ?x { ?x a ex:C }", &o)),
        vec![iri("a")]
    );
    // the query's own GRAPH pattern still follows its dataset
    assert!(
        answers(&run(
            &s,
            &format!("SELECT ?x FROM <urn:x-arq:DefaultGraph> {{ GRAPH <{EX}g> {{ ?x a ex:B }} }}"),
            &o
        ))
        .is_empty()
    );
    // a graph policy that denies the input graph keeps it out
    let mut denied = o.clone();
    denied.graphs = Some(Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["default"], &[])),
        Graphs::none(),
    )));
    assert!(answers(&run(&s, q, &denied)).is_empty());
    assert!(answers(&run(&s, "SELECT ?x { ?x a ex:C }", &denied)).is_empty());
    // the reserved graph name is an ordinary one without a rewriting, which lists none,
    // and the rewriting refuses a query that names it
    let plain = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        ..Default::default()
    };
    let reserved =
        format!("SELECT ?x {{ GRAPH <urn:x-sparkles:reasoning-input:{EX}g> {{ ?x ?p ?o }} }}");
    assert!(answers(&run(&s, &reserved, &plain)).is_empty());
    let Err(e) = query(s.snapshot(), &reserved, &o) else {
        panic!("a query naming a reserved graph is refused");
    };
    assert!(e.to_string().contains("reserves"), "{e}");
}

/// Item 985 (r2): a triple whose mapping a declaration of a conflicting kind blocked is
/// not read as the inclusion it would state: a data property has no inverse.
#[test]
fn a_conflicting_declaration_is_not_recovered() {
    let s = store(
        "ex:p a owl:DatatypeProperty . ex:p owl:inverseOf ex:q .
         ex:a ex:p \"text\" .",
    );
    let o = ql(None);
    assert!(answers(&run(&s, "SELECT ?s { ?s ex:q ex:a }", &o)).is_empty());
    assert!(answers(&run(&s, "SELECT ?s ?o { ?s ex:q ?o }", &o)).is_empty());
}

/// Item 985 (r2): a data existential reads the value of a literal, so an integral
/// `xsd:decimal` is a value of an integer datatype and a fractional one is not.
#[test]
fn a_datatype_existential_reads_decimal_values_of_integer_datatypes() {
    let s = store(&format!(
        "{XSD_PREFIX}
         ex:age a owl:DatatypeProperty . ex:Aged a owl:Class .
         [ a owl:Restriction ; owl:onProperty ex:age ;
           owl:someValuesFrom xsd:nonNegativeInteger ] rdfs:subClassOf ex:Aged .
         ex:a ex:age \"5.0\"^^xsd:decimal . ex:b ex:age \"5.5\"^^xsd:decimal .
         ex:c ex:age \"-2.0\"^^xsd:decimal . ex:d ex:age \"7\"^^xsd:byte ."
    ));
    let o = ql(None);
    let want = ["a", "d"].map(iri).to_vec();
    assert_eq!(answers(&run(&s, "SELECT ?x { ?x a ex:Aged }", &o)), want);
    // the fallback program reads the same values
    assert_eq!(
        answers(&run(
            &s,
            "SELECT ?x { ?x a ?class FILTER(?class = ex:Aged) }",
            &o
        )),
        want
    );
}

/// Item 985 (r2): a data existential with a datatype implies one with a wider datatype,
/// so `Adult ⊑ ∃age.nonNegativeInteger` and `∃age.integer ⊑ Aged` make an adult aged
/// without a stored age.
#[test]
fn datatype_existentials_compose_across_wider_datatypes() {
    let s = store(&format!(
        "{XSD_PREFIX}
         ex:age a owl:DatatypeProperty . ex:Aged a owl:Class . ex:Adult a owl:Class .
         ex:Adult rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:age ;
             owl:someValuesFrom xsd:nonNegativeInteger ] .
         [ a owl:Restriction ; owl:onProperty ex:age ;
           owl:someValuesFrom xsd:integer ] rdfs:subClassOf ex:Aged .
         ex:ann a ex:Adult . ex:bob ex:age \"-4\"^^xsd:integer ."
    ));
    let o = ql(None);
    assert_eq!(
        answers(&run(&s, "SELECT ?x { ?x a ex:Aged }", &o)),
        ["ann", "bob"].map(iri).to_vec()
    );
    // a narrower datatype does not imply a wider one's subclass the other way
    let s = store(&format!(
        "{XSD_PREFIX}
         ex:age a owl:DatatypeProperty . ex:Aged a owl:Class . ex:Adult a owl:Class .
         ex:Adult rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:age ;
             owl:someValuesFrom xsd:integer ] .
         [ a owl:Restriction ; owl:onProperty ex:age ;
           owl:someValuesFrom xsd:nonNegativeInteger ] rdfs:subClassOf ex:Aged .
         ex:ann a ex:Adult ."
    ));
    assert!(answers(&run(&s, "SELECT ?x { ?x a ex:Aged }", &o)).is_empty());
}

/// Item 985 (r2): the rewriting and the fallback program read a data existential's
/// datatype alike: a language-tagged string is an `rdf:PlainLiteral`.
#[test]
fn the_rewriting_and_the_fallback_agree_on_datatypes() {
    let s = store(&format!(
        "{XSD_PREFIX}
         ex:label a owl:DatatypeProperty . ex:C a owl:Class . ex:S a owl:Class .
         [ a owl:Restriction ; owl:onProperty ex:label ;
           owl:someValuesFrom rdf:PlainLiteral ] rdfs:subClassOf ex:C .
         [ a owl:Restriction ; owl:onProperty ex:label ;
           owl:someValuesFrom xsd:string ] rdfs:subClassOf ex:S .
         ex:a ex:label \"bonjour\"@fr . ex:b ex:label \"plain\" . ex:c ex:label 5 ."
    ));
    let o = ql(None);
    for (class, want) in [("C", vec!["a", "b"]), ("S", vec!["b"])] {
        let want: Vec<String> = want.into_iter().map(iri).collect();
        let rewritten = format!("SELECT ?s {{ ?s a ex:{class} }}");
        let fallback = format!("SELECT ?s {{ ?s a ?class FILTER(?class = ex:{class}) }}");
        assert_eq!(answers(&run(&s, &rewritten, &o)), want, "{rewritten}");
        assert_eq!(answers(&run(&s, &fallback, &o)), want, "{fallback}");
    }
}

/// Item 985 (r2): the variables a subquery keeps to itself are not those of the row
/// around it, so a `LATERAL` subquery that does not project `?c` leaves the outer `?c` to
/// an unnamed individual.
#[test]
fn a_lateral_subquery_does_not_read_its_hidden_variables() {
    let s = store(&format!(
        "{A8} ex:advises a owl:ObjectProperty . ex:bob ex:advises ex:cy ."
    ));
    let o = ql(None);
    assert!(
        run(
            &s,
            "ASK { ex:ann ex:teaches ?c LATERAL { SELECT ?z { ?z ex:advises ?c } } }",
            &o
        )
        .boolean
    );
    assert!(
        run(
            &s,
            "ASK { ex:ann ex:teaches ?c FILTER EXISTS { SELECT ?z { ?z ex:advises ?c } } }",
            &o
        )
        .boolean
    );
    // a subquery that projects ?c reads it
    assert!(
        !run(
            &s,
            "ASK { ex:ann ex:teaches ?c LATERAL { SELECT ?c { ?z ex:advises ?c } } }",
            &o
        )
        .boolean
    );
}

/// Item 985 (r2): an edit of the ontology that a later commit undoes before the next read
/// leaves the terminology the kept TBox was read from, so the check keeps its commit: the
/// status records net changes of the terminology between reads.
#[test]
fn an_ontology_edit_undone_before_the_next_read_keeps_the_check() {
    use sparkles_core::sparql::reasoning::SessionRequest;
    let s =
        store("ex:A a owl:Class . ex:B a owl:Class . ex:B rdfs:subClassOf ex:A . ex:b a ex:B .");
    let r = QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
    let o = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let check = || {
        let req = SessionRequest {
            snap: s.snapshot(),
            readable: None,
            stop: Arc::new(|| Ok(())),
            max_memory: None,
            memory_parent: None,
            no_cache: false,
        };
        r.owl_ql_tbox(&req).unwrap().unwrap()
    };
    let update = |u: &str| {
        sparkles_core::sparql::update::update(
            &s,
            &format!(
                "PREFIX ex: <http://ex.org/> PREFIX owl: <http://www.w3.org/2002/07/owl#> {u}"
            ),
            &QueryOptions::default(),
        )
        .unwrap();
    };
    let q = "SELECT ?x { ?x a ex:A }";
    assert_eq!(sorted(&s, q, &o), vec![iri("b")]);
    let first = check();
    update("INSERT DATA { ex:p a owl:TransitiveProperty }");
    update("DELETE DATA { ex:p a owl:TransitiveProperty }");
    let t = check();
    assert_eq!(t.checked_at, first.checked_at);
    assert_eq!(t.outside_count, 0);
    assert_eq!(sorted(&s, q, &o), vec![iri("b")]);
}

/// Rank #10: shared-root fixture with 6 independent 4-way heterogeneous factors
/// (`4,096` flat combinations) rewrites cleanly at default `maxUnion = 1,024` with zero
/// fallback derivation, mixing classes, forward/inverse roles, and `Rd` datatypes.
#[test]
fn shared_root_six_by_four_heterogeneous_factors_rewrite_at_default_max_union() {
    let mut ttl = String::from(XSD_PREFIX);
    for i in 0..6 {
        let dt = if i % 2 == 0 {
            "xsd:nonNegativeInteger"
        } else {
            "rdf:PlainLiteral"
        };
        ttl.push_str(&format!(
            "ex:A{i} a owl:Class . ex:SubA{i} a owl:Class ; rdfs:subClassOf ex:A{i} .\n\
             ex:pf{i} a owl:ObjectProperty ; rdfs:domain ex:A{i} .\n\
             ex:pr{i} a owl:ObjectProperty ; rdfs:range ex:A{i} .\n\
             ex:pd{i} a owl:DatatypeProperty .\n\
             [ a owl:Restriction ; owl:onProperty ex:pd{i} ; owl:someValuesFrom {dt} ] \
                 rdfs:subClassOf ex:A{i} .\n"
        ));
    }
    ttl.push_str(
        "ex:alice a ex:SubA0 ; ex:pd1 \"bonjour\"@fr ; ex:pf2 ex:o2 ; \
         ex:pd3 \"plain\" ; ex:pd4 \"5.0\"^^xsd:decimal .\n\
         ex:s5 ex:pr5 ex:alice .\n\
         ex:bob a ex:SubA0 ; ex:pd1 \"hi\"@en ; ex:pf2 ex:o2 ; \
         ex:pd3 \"ok\" ; ex:pd4 \"5.5\"^^xsd:decimal .\n\
         ex:s5 ex:pr5 ex:bob .\n",
    );
    let s = store(&ttl);
    let q =
        "SELECT ?x { ?x a ex:A0 . ?x a ex:A1 . ?x a ex:A2 . ?x a ex:A3 . ?x a ex:A4 . ?x a ex:A5 }";
    let res = run(&s, q, &ql(None));
    assert_eq!(res.reasoning().unwrap().report.tables, 0);
    assert!(
        !res.plan()
            .warnings
            .iter()
            .any(|w| w.message.contains("budget.maxUnion")),
        "{:?}",
        res.plan().warnings
    );
    assert_eq!(rows(&res), vec![iri("alice")]);
}

/// Rank #10: overlapping-witness positive and negative twins joined with a wide
/// independent factor preserve exact anonymous-witness and suppression semantics.
#[test]
fn overlapping_witness_twins_with_wide_independent_factor() {
    let mut ttl = String::from(
        "ex:Wide a owl:Class . ex:Course a owl:Class . ex:Prof a owl:Class .\n\
         ex:teaches a owl:ObjectProperty .\n\
         ex:Prof rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
             owl:someValuesFrom ex:Course ] .\n",
    );
    for i in 0..20 {
        ttl.push_str(&format!(
            "ex:WideSub{i} a owl:Class ; rdfs:subClassOf ex:Wide .\n\
             ex:wideProp{i} a owl:ObjectProperty ; rdfs:domain ex:Wide .\n"
        ));
    }
    ttl.push_str(
        "ex:ann a ex:Prof , ex:WideSub7 .\n\
         ex:bob a ex:WideSub3 .\n\
         ex:carol a ex:Prof .\n\
         ex:dave a ex:Prof ; ex:wideProp11 ex:u1 ; ex:teaches ex:c1 , ex:c2 .\n\
         ex:c1 a ex:Course . ex:c2 a ex:Course .\n",
    );
    let s = store(&ttl);
    let o = ql(None);
    let res = run(
        &s,
        "SELECT ?x { ?x ex:teaches ?c . ?c a ex:Course . ?x a ex:Wide }",
        &o,
    );
    assert_eq!(res.reasoning().unwrap().report.tables, 0);
    assert_eq!(rows(&res), vec![iri("ann"), iri("dave"), iri("dave")]);
    assert!(
        run(
            &s,
            "ASK { ex:ann ex:teaches ?c . ?c a ex:Course . ex:ann a ex:Wide }",
            &o
        )
        .boolean
    );
    assert!(
        !run(
            &s,
            "ASK { ex:bob ex:teaches ?c . ?c a ex:Course . ex:bob a ex:Wide }",
            &o
        )
        .boolean
    );
    assert!(
        !run(
            &s,
            "ASK { ex:carol ex:teaches ?c . ?c a ex:Course . ex:carol a ex:Wide }",
            &o
        )
        .boolean
    );
}

/// Rank #10: factored multi-atom rewriting preserves exact SPARQL bag/multiset semantics,
/// extended datatypes, scopes, initial bindings, and multi-graph deduplication.
#[test]
fn factored_extended_datatypes_and_sparql_bag_scopes() {
    let ttl = format!(
        "{XSD_PREFIX}
         ex:Aged a owl:Class . ex:Labeled a owl:Class .
         ex:age a owl:DatatypeProperty . ex:lbl a owl:DatatypeProperty .
         [ a owl:Restriction ; owl:onProperty ex:age ; owl:someValuesFrom xsd:nonNegativeInteger ]
             rdfs:subClassOf ex:Aged .
         [ a owl:Restriction ; owl:onProperty ex:lbl ; owl:someValuesFrom rdf:PlainLiteral ]
             rdfs:subClassOf ex:Labeled .
         ex:p a owl:ObjectProperty . ex:p1 a owl:ObjectProperty ; rdfs:subPropertyOf ex:p .
         ex:opt a owl:ObjectProperty .
         ex:a ex:age \"5.0\"^^xsd:decimal ; ex:lbl \"bonjour\"@fr ; ex:p1 ex:o1 , ex:o2 ; ex:opt ex:k1 .
         ex:b ex:age \"5.5\"^^xsd:decimal ; ex:lbl \"plain\" ; ex:p1 ex:o3 .
         ex:c ex:age 3 ; ex:lbl \"hallo\"@de ; ex:p ex:o4 ."
    );
    let s = store(&ttl);
    let o = ql(None);

    // Non-DISTINCT vs DISTINCT
    assert_eq!(
        rows(&run(&s, "SELECT ?x { ?x a ex:Aged . ?x ex:p ?v }", &o)),
        vec![iri("a"), iri("a"), iri("c")]
    );
    assert_eq!(
        rows(&run(
            &s,
            "SELECT DISTINCT ?x { ?x a ex:Aged . ?x ex:p ?v }",
            &o
        )),
        vec![iri("a"), iri("c")]
    );
    // COUNT(*) and COUNT(?v)
    assert_eq!(
        rows(&run(
            &s,
            "SELECT (COUNT(*) AS ?n) { ?x a ex:Aged . ?x ex:p ?v }",
            &o
        )),
        vec!["\"3\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
    );
    assert_eq!(
        rows(&run(
            &s,
            "SELECT (COUNT(?v) AS ?n) { ?x a ex:Aged . ?x ex:p ?v }",
            &o
        )),
        vec!["\"3\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
    );
    // OPTIONAL + BOUND
    let opt_rows = rows(&run(
        &s,
        "SELECT ?x (BOUND(?k) AS ?ok) { ?x a ex:Aged . ?x a ex:Labeled OPTIONAL { ?x ex:opt ?k } }",
        &o,
    ));
    assert_eq!(
        opt_rows,
        vec![
            format!(
                "{} \"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>",
                iri("a")
            ),
            format!(
                "{} \"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>",
                iri("c")
            ),
        ]
    );
    // FILTER
    assert_eq!(
        rows(&run(
            &s,
            "SELECT ?x { ?x a ex:Aged . ?x ex:p ?v FILTER(?v != ex:o1) }",
            &o
        )),
        vec![iri("a"), iri("c")]
    );
    // Correlated EXISTS and LATERAL
    assert_eq!(
        rows(&run(
            &s,
            "SELECT ?x { VALUES ?x { ex:a ex:b ex:c } FILTER EXISTS { ?x a ex:Aged . ?x a ex:Labeled } }",
            &o
        )),
        vec![iri("a"), iri("c")]
    );
    assert_eq!(
        rows(&run(
            &s,
            "SELECT ?x { VALUES ?x { ex:a ex:b ex:c } LATERAL { ?x a ex:Aged . ?x a ex:Labeled } }",
            &o
        )),
        vec![iri("a"), iri("c")]
    );
    // Initial bindings
    let init_opts = QueryOptions {
        initial_bindings: vec![(
            "x".into(),
            oxrdf::NamedNode::new_unchecked(format!("{EX}a")).into(),
        )],
        ..ql(None)
    };
    assert_eq!(
        rows(&run(
            &s,
            "SELECT ?x ?v { ?x a ex:Aged . ?x ex:p ?v }",
            &init_opts
        )),
        vec![
            format!("{} {}", iri("a"), iri("o1")),
            format!("{} {}", iri("a"), iri("o2")),
        ]
    );
}

/// Rank #10: residual cap overflow discards only the overflowing candidate BGP and passes
/// its original patterns to `Outcome::Derive`, retaining successfully rewritten sibling BGPs.
#[test]
fn residual_overflow_discards_only_overflowing_bgp_and_retains_sibling() {
    let ttl = "ex:Small a owl:Class . ex:SubSmall a owl:Class ; rdfs:subClassOf ex:Small .
               ex:A a owl:Class . ex:B a owl:Class .
               ex:p a owl:ObjectProperty ; rdfs:domain ex:A .
               ex:q a owl:ObjectProperty ; rdfs:domain ex:B .
               ex:r a owl:ObjectProperty ; rdfs:range ex:A .
               ex:s1 a ex:SubSmall . ex:s2 ex:p ex:u . ex:s2 ex:q ex:v .";
    let s = store(ttl);
    let q = "SELECT ?x { { ?x a ex:Small } UNION { ?x a ex:A . ?x a ex:B } }";
    // Small cap 3 admits `{ ?x a ex:Small }` (2 branches) while overflowing `{ ?x a ex:A . ?x a ex:B }` (5 choices).
    let res = run(&s, q, &ql(Some(3)));
    assert_eq!(rows(&res), vec![iri("s1"), iri("s2")]);
    let (_, plan) = sparkles_core::sparql::explain(s.snapshot(), q, &ql(Some(3))).unwrap();
    let text = format!("{plan:?}");
    assert!(
        text.contains("into 2 branches"),
        "sibling BGP must remain rewritten: {text}"
    );
    assert!(
        text.contains("not rewritten"),
        "overflowing BGP must fall back: {text}"
    );
}

#[test]
fn fallback_closes_the_named_schema_of_the_ql_fragment() {
    let s = store(
        "ex:A rdfs:subClassOf ex:B . ex:B rdfs:subClassOf ex:C .
        ex:p rdfs:domain ex:A . ex:q rdfs:subPropertyOf ex:p .
        ex:r rdfs:subPropertyOf ex:q . ex:z owl:inverseOf ex:r .
        ex:bad a owl:TransitiveProperty .",
    );
    for pattern in [
        "ex:A rdfs:subClassOf ex:C",
        "ex:r rdfs:subPropertyOf ex:p",
        "ex:r rdfs:domain ex:C",
        "ex:z rdfs:range ex:C",
    ] {
        let q = format!("PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> ASK {{ {pattern} }}");
        assert!(run(&s, &q, &ql(None)).boolean, "{pattern}");
    }
}

#[test]
fn review_ql_describe_rewrites_targets_and_derives_traversal_edges() {
    let s =
        store("owl:Thing rdfs:subClassOf ex:A . ex:p rdfs:subPropertyOf ex:q . ex:x ex:p ex:y .");
    let result = run(&s, "DESCRIBE ?x WHERE { ?x a ex:A }", &ql(None));
    let triples = result.triples();
    for pred in ["p", "q"] {
        assert!(
            triples
                .iter()
                .any(|t| t.predicate.as_str() == format!("{EX}{pred}")),
            "{triples:?}"
        );
    }
    assert!(result.reasoning().unwrap().report.tables > 0);
}

#[test]
fn review_ql_describe_uses_reflexive_and_existential_targets() {
    let s = store(&format!(
        "{A8} ex:knows a owl:ObjectProperty, owl:ReflexiveProperty . ex:ann ex:name 'Ann' ."
    ));
    for query in [
        "DESCRIBE ?x WHERE { ?x ex:knows ?x }",
        "DESCRIBE ?x WHERE { ?x ex:teaches ?unknown }",
    ] {
        let result = run(&s, query, &ql(None));
        assert!(
            result
                .triples()
                .iter()
                .any(|t| t.predicate.as_str() == "http://ex.org/name"),
            "{query}"
        );
        assert!(
            !result
                .triples()
                .iter()
                .any(|t| t.predicate.as_str() == "http://ex.org/teaches")
        );
    }
}
