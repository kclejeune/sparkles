//! Literal value equality under OWL 2 RL (roadmap item 518): `dt-type2`, `dt-eq` and
//! `dt-diff` decided from the data values of literals, where keys, inverse functional
//! properties, `owl:hasValue`, functional properties, cardinality restrictions and
//! `owl:sameAs` read them.

use serde_json::Value as J;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::diagnostics::{DiagnoseOptions, diagnose};
use sparkles_reasoner::{INFERRED_GRAPH, Profile, ReasonOptions, materialize};

const PREFIXES: &str = "@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
";

const SPARQL_PREFIXES: &str = "PREFIX ex: <http://ex.org/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
";

/// A store of `ttl` materialized under `owl-rl`.
fn reasoned(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap_or_else(|e| panic!("{e:#}\n{ttl}"));
    materialize(&s, &Profile::OwlRl, &ReasonOptions::default())
        .unwrap_or_else(|e| panic!("{e:#}\n{ttl}"));
    s
}

fn ask(s: &Store, pattern: &str) -> bool {
    let opts = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    query(
        s.snapshot(),
        &format!("{SPARQL_PREFIXES}ASK {{ {pattern} }}"),
        &opts,
    )
    .unwrap_or_else(|e| panic!("{pattern}: {e}"))
    .boolean
}

/// The findings of check `id` over the store and its inferences, as JSON.
fn findings(s: &Store, id: &str) -> Vec<J> {
    let r = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            inferences: true,
            prefixes: vec![("ex".into(), "http://ex.org/".into())],
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    r.to_json()["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["check"] == id)
        .cloned()
        .collect()
}

fn focus(f: &[J]) -> Vec<String> {
    let mut out: Vec<String> = f
        .iter()
        .map(|x| x["focus"]["value"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

/// `prp-key` with `dt-eq`: keys compare values, of any lexical form or datatype of one
/// value space, and never values of disjoint value spaces.
#[test]
fn keys_join_value_equal_literals() {
    let s = reasoned(
        r#"ex:C owl:hasKey ( ex:id ) .
        ex:a a ex:C ; ex:id "01"^^xsd:integer .
        ex:b a ex:C ; ex:id 1.0 .
        ex:c a ex:C ; ex:id "1"^^xsd:unsignedByte .
        ex:d a ex:C ; ex:id "1.0E0"^^xsd:double .
        ex:e a ex:C ; ex:id 2 .
        ex:f a ex:C ; ex:id "1" .
        ex:D owl:hasKey ( ex:at ex:name ) .
        ex:g a ex:D ; ex:at "2000-01-01T13:00:00+01:00"^^xsd:dateTime ; ex:name "abc"^^xsd:token .
        ex:h a ex:D ; ex:at "2000-01-01T12:00:00Z"^^xsd:dateTime ; ex:name "abc" .
        ex:i a ex:D ; ex:at "2000-01-01T12:00:00"^^xsd:dateTime ; ex:name "abc" .
        ex:j a ex:D ; ex:at "2000-01-01T12:00:00.000Z"^^xsd:dateTimeStamp ; ex:name "abc"@en ."#,
    );
    for (x, y) in [("a", "b"), ("b", "c"), ("a", "c"), ("g", "h")] {
        assert!(ask(&s, &format!("ex:{x} owl:sameAs ex:{y}")), "{x} {y}");
        assert!(ask(&s, &format!("ex:{y} owl:sameAs ex:{x}")), "{y} {x}");
    }
    for (x, y) in [("a", "d"), ("a", "e"), ("a", "f"), ("g", "i"), ("h", "j")] {
        assert!(!ask(&s, &format!("ex:{x} owl:sameAs ex:{y}")), "{x} {y}");
    }
    // the canonical form of each value is stated beside the asserted one
    assert!(ask(&s, "ex:a ex:id 1"));
    assert!(ask(&s, "ex:b ex:id 1"));
    assert!(ask(
        &s,
        r#"ex:g ex:at "2000-01-01T12:00:00Z"^^xsd:dateTime"#
    ));
    assert!(ask(&s, r#"ex:g ex:name "abc""#));
    // a value already canonical gets no copy, and a value without one keeps its form
    assert!(!ask(
        &s,
        r#"ex:d ex:id ?v . FILTER(?v != "1.0E0"^^xsd:double)"#
    ));
}

/// `prp-ifp` with `dt-eq`: two subjects with the same value of an inverse functional
/// property are the same.
#[test]
fn inverse_functional_properties_join_value_equal_literals() {
    let s = reasoned(
        r#"ex:ssn a owl:InverseFunctionalProperty .
        ex:a ex:ssn "007"^^xsd:int .
        ex:b ex:ssn 7 .
        ex:c ex:ssn "+7.000"^^xsd:decimal .
        ex:d ex:ssn "7" .
        ex:hex a owl:InverseFunctionalProperty .
        ex:e ex:hex "0a0b"^^xsd:hexBinary .
        ex:f ex:hex "0A0B"^^xsd:hexBinary ."#,
    );
    for (x, y) in [("a", "b"), ("a", "c"), ("b", "c"), ("e", "f")] {
        assert!(ask(&s, &format!("ex:{x} owl:sameAs ex:{y}")), "{x} {y}");
    }
    assert!(!ask(&s, "ex:a owl:sameAs ex:d"));
}

/// `cls-hv2` with `dt-eq`: a literal `owl:hasValue` restriction holds for any form of its
/// value, and `cls-hv1` states the value in canonical form too.
#[test]
fn has_value_restrictions_compare_values() {
    let s = reasoned(
        r#"ex:R owl:hasValue 1 ; owl:onProperty ex:p .
        ex:R2 owl:hasValue "1.0"^^xsd:decimal ; owl:onProperty ex:p .
        ex:R3 owl:hasValue "true"^^xsd:boolean ; owl:onProperty ex:flag .
        ex:u ex:p "01"^^xsd:int .
        ex:w ex:p 1 .
        ex:z ex:p "1.0E0"^^xsd:double .
        ex:t ex:flag "1"^^xsd:boolean .
        ex:m a ex:R2 ."#,
    );
    for (x, c) in [
        ("u", "R"),
        ("u", "R2"),
        ("w", "R"),
        ("w", "R2"),
        ("t", "R3"),
        ("m", "R"),
    ] {
        assert!(ask(&s, &format!("ex:{x} a ex:{c}")), "{x} {c}");
    }
    assert!(!ask(&s, "ex:z a ex:R"));
    assert!(ask(&s, "ex:m ex:p 1"));
}

/// `dt-type2`: `isDType` reads the value of a literal, so an existential restriction on a
/// datatype holds for the literals whose values its value space holds.
#[test]
fn literal_types_follow_values() {
    let s = reasoned(
        r#"ex:R owl:someValuesFrom xsd:dateTimeStamp ; owl:onProperty ex:t .
        ex:R2 owl:someValuesFrom xsd:int ; owl:onProperty ex:n .
        ex:R3 owl:someValuesFrom xsd:double ; owl:onProperty ex:n .
        ex:R4 owl:someValuesFrom xsd:token ; owl:onProperty ex:s .
        ex:a ex:t "2000-01-01T00:00:00Z"^^xsd:dateTime .
        ex:b ex:t "2000-01-01T00:00:00"^^xsd:dateTime .
        ex:c ex:n "01"^^xsd:integer .
        ex:d ex:n "1"^^xsd:float .
        ex:e ex:n "abc"^^xsd:integer .
        ex:f ex:s "abc" .
        ex:g ex:s " abc" ."#,
    );
    for (x, c) in [("a", "R"), ("c", "R2"), ("f", "R4")] {
        assert!(ask(&s, &format!("ex:{x} a ex:{c}")), "{x} {c}");
    }
    for (x, c) in [
        ("b", "R"),
        ("d", "R3"),
        ("d", "R2"),
        ("e", "R2"),
        ("g", "R4"),
    ] {
        assert!(!ask(&s, &format!("ex:{x} a ex:{c}")), "{x} {c}");
    }
}

/// `prp-fp` with `dt-eq` and `dt-diff`: values of a functional property that are equal
/// are consistent, and different values are an inconsistency (`eq-diff1`).
#[test]
fn functional_properties_compare_values() {
    let s = reasoned(
        r#"ex:p a owl:FunctionalProperty .
        ex:a ex:p 1, "01"^^xsd:int, 1.0 .
        ex:b ex:p "2000-01-01T13:00:00+01:00"^^xsd:dateTime, "2000-01-01T12:00:00Z"^^xsd:dateTime .
        ex:c ex:p "abc"^^xsd:token, "abc" .
        ex:d ex:p 1, "1.0E0"^^xsd:double .
        ex:e ex:p "2000-01-01T12:00:00Z"^^xsd:dateTime, "2000-01-01T12:00:01Z"^^xsd:dateTime .
        ex:f ex:p "0A"^^xsd:hexBinary, "0B"^^xsd:hexBinary .
        ex:g ex:p "a"@en, "a"@de .
        ex:h ex:p "x"^^ex:dt, "y"^^ex:dt ."#,
    );
    let f = findings(&s, "functional-literal-conflict");
    assert_eq!(
        focus(&f),
        ["d", "e", "f", "g"].map(|x| format!("http://ex.org/{x}")),
        "{f:#?}"
    );
}

/// `cls-maxc2` and `cls-maxqc4` with `dt-diff`: an instance of a restriction to one value
/// with two different literal values is an inconsistency, and two forms of one value
/// are not.
#[test]
fn max_cardinality_one_compares_values() {
    let s = reasoned(
        r#"ex:R owl:maxCardinality 1 ; owl:onProperty ex:p .
        ex:Q owl:maxQualifiedCardinality "1"^^xsd:nonNegativeInteger ; owl:onProperty ex:q ;
            owl:onClass owl:Thing .
        ex:S rdfs:subClassOf ex:R .
        ex:a a ex:R ; ex:p 1, "01"^^xsd:integer, 1.0 .
        ex:b a ex:R ; ex:p 1, 2 .
        ex:c a ex:Q ; ex:q "x", "x"^^xsd:string .
        ex:d a ex:Q ; ex:q "x", "y" .
        ex:e a ex:S ; ex:p "2000-01-01T00:00:00Z"^^xsd:dateTime, "2000-01-01T01:00:00Z"^^xsd:dateTime .
        ex:f ex:p 1, 2 ."#,
    );
    let f = findings(&s, "max-cardinality-literal-conflict");
    assert_eq!(
        focus(&f),
        ["b", "d", "e"].map(|x| format!("http://ex.org/{x}")),
        "{f:#?}"
    );
    let b = f
        .iter()
        .find(|x| x["focus"]["value"] == "http://ex.org/b")
        .unwrap();
    assert_eq!(b["rule"], "cls-maxc2");
    assert_eq!(b["evidence"]["restriction"]["value"], "http://ex.org/R");
}

/// `owl:sameAs` between literals: a term the same as two forms of one value is
/// consistent, and one the same as two different values is not (`dt-diff`, `eq-diff1`).
#[test]
fn same_as_classes_with_different_literal_values_are_inconsistent() {
    let s = reasoned(
        r#"ex:a owl:sameAs 3, "03"^^xsd:integer .
        ex:b owl:sameAs 1 .
        ex:b owl:sameAs ex:c .
        ex:c owl:sameAs 2 .
        ex:d owl:sameAs "x"@en, "x"@EN ."#,
    );
    let f = findings(&s, "same-as-literal-conflict");
    assert!(!f.is_empty());
    let foci = focus(&f);
    assert!(
        foci.iter()
            .all(|x| x == "http://ex.org/b" || x == "http://ex.org/c"),
        "{f:#?}"
    );
}
