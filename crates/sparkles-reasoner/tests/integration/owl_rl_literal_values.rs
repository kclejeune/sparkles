//! Literal value equality under OWL 2 RL (roadmap item 518): `dt-type2`, `dt-eq` and
//! `dt-diff` decided from the data values of literals, where keys, inverse functional
//! properties, `owl:hasValue`, functional properties, cardinality restrictions and
//! `owl:sameAs` read them.

use serde_json::Value as J;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::diagnostics::{DiagnoseOptions, diagnose};
use sparkles_reasoner::explain::DemandInput;
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::whynot::{WhyNot, WhyNotOptions, why_not};
use sparkles_reasoner::{Extras, INFERRED_GRAPH, Inputs, Profile, ReasonOptions, materialize};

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
    report(s, id, true, 100)["findings"]
        .as_array()
        .unwrap()
        .clone()
}

/// The report of check `id` alone, with or without the inferences and with at most
/// `limit` findings, as JSON.
fn report(s: &Store, id: &str, inferences: bool, limit: usize) -> J {
    let r = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            checks: vec![id.into()],
            limit,
            inferences,
            prefixes: vec![("ex".into(), "http://ex.org/".into())],
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    r.to_json()
}

/// A store of `ttl` without inferences.
fn asserted(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap_or_else(|e| panic!("{e:#}\n{ttl}"));
    s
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
    // the qualified restriction is the rule that matched, with no unqualified one
    let d = f
        .iter()
        .find(|x| x["focus"]["value"] == "http://ex.org/d")
        .unwrap();
    assert_eq!(d["rule"], "cls-maxqc4", "{d:#?}");
    assert_eq!(d["evidence"]["restriction"]["value"], "http://ex.org/Q");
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

/// A numeric lexical form with surrounding whitespace is ill-typed (RDF 1.1 Concepts
/// reads XML Schema without its whitespace processing), so it has no value: a key value
/// `" 1 "^^xsd:int` states no canonical value and joins no other key value.
#[test]
fn whitespace_padded_numbers_have_no_value() {
    let s = reasoned(
        r#"ex:K owl:hasKey ( ex:id ) .
        ex:a a ex:K ; ex:id " 1 "^^xsd:int .
        ex:b a ex:K ; ex:id 1 .
        ex:c a ex:K ; ex:id "1 "^^xsd:double .
        ex:d a ex:K ; ex:id "1.0E0"^^xsd:double .
        ex:e a ex:K ; ex:id " true"^^xsd:boolean .
        ex:f a ex:K ; ex:id true ."#,
    );
    for (x, y) in [("a", "b"), ("c", "d"), ("e", "f")] {
        assert!(!ask(&s, &format!("ex:{x} owl:sameAs ex:{y}")), "{x} {y}");
    }
    assert!(!ask(&s, "ex:a ex:id 1"));
    assert!(!ask(
        &s,
        r#"ex:c ex:id ?v . FILTER(!sameTerm(?v, "1 "^^xsd:double))"#
    ));
}

/// An `xsd:anyURI` value is its string, every character of it significant: a
/// nonbreaking space is not XML Schema whitespace, and no whitespace is collapsed.
#[test]
fn any_uri_values_keep_every_character() {
    let s = reasoned(
        r#"ex:K owl:hasKey ( ex:uri ) .
        ex:a a ex:K ; ex:uri "urn:a b"^^xsd:anyURI .
        ex:b a ex:K ; ex:uri "urn:a b"^^xsd:anyURI .
        ex:c a ex:K ; ex:uri "urn:a  b"^^xsd:anyURI .
        ex:d a ex:K ; ex:uri "urn:a b"^^xsd:anyURI ."#,
    );
    for (x, y) in [("a", "b"), ("a", "c"), ("b", "c")] {
        assert!(!ask(&s, &format!("ex:{x} owl:sameAs ex:{y}")), "{x} {y}");
    }
    assert!(ask(&s, "ex:b owl:sameAs ex:d"));
}

/// Two date-times name the same instant whatever the precision of their fractions of a
/// second, past the eighteen digits that a fixed-precision parser keeps.
#[test]
fn date_times_compare_every_digit_of_their_fractions() {
    let s = reasoned(
        r#"ex:K owl:hasKey ( ex:at ) .
        ex:a a ex:K ; ex:at "2000-01-01T00:00:00.0000000000000000001Z"^^xsd:dateTime .
        ex:b a ex:K ; ex:at "2000-01-01T01:00:00.0000000000000000001+01:00"^^xsd:dateTime .
        ex:c a ex:K ; ex:at "2000-01-01T00:00:00.0000000000000000002Z"^^xsd:dateTime ."#,
    );
    assert!(ask(&s, "ex:a owl:sameAs ex:b"));
    assert!(!ask(&s, "ex:a owl:sameAs ex:c"));
}

/// An explicitly typed `rdf:PlainLiteral` is a string without its tag and a
/// language-tagged string with one, for membership as for equality, and a tag that is
/// not a well-formed language tag leaves the literal without a value.
#[test]
fn plain_literals_are_strings_or_tagged_strings() {
    let s = reasoned(
        r#"ex:T owl:someValuesFrom xsd:token ; owl:onProperty ex:s .
        ex:S owl:someValuesFrom xsd:string ; owl:onProperty ex:s .
        ex:L owl:someValuesFrom rdf:langString ; owl:onProperty ex:s .
        rdf:langString a rdfs:Datatype .
        ex:P owl:someValuesFrom rdf:PlainLiteral ; owl:onProperty ex:s .
        ex:a ex:s "abc@"^^rdf:PlainLiteral .
        ex:b ex:s "abc@en"^^rdf:PlainLiteral .
        ex:K owl:hasKey ( ex:k ) .
        ex:c a ex:K ; ex:k "abc@en-a"^^rdf:PlainLiteral .
        ex:d a ex:K ; ex:k "abc@EN"^^rdf:PlainLiteral .
        ex:e a ex:K ; ex:k "abc"@en ."#,
    );
    for (x, c) in [("a", "T"), ("a", "S"), ("a", "P"), ("b", "L"), ("b", "P")] {
        assert!(ask(&s, &format!("ex:{x} a ex:{c}")), "{x} {c}");
    }
    for (x, c) in [("a", "L"), ("b", "T"), ("b", "S")] {
        assert!(!ask(&s, &format!("ex:{x} a ex:{c}")), "{x} {c}");
    }
    assert!(ask(&s, "ex:d owl:sameAs ex:e"));
    // `en-a` ends with a singleton, which no well-formed tag does
    assert!(!ask(&s, "ex:c owl:sameAs ex:e"));
    assert!(!ask(&s, r#"ex:c ex:k ?v . FILTER(LANG(?v) != "")"#));
}

/// `xsd:base64Binary` lexical forms whose last character carries bits that the padding
/// drops are ill-typed and decide no conflict.
#[test]
fn base64_padding_bits_must_be_zero() {
    let s = asserted(
        r#"ex:p a owl:FunctionalProperty .
        ex:a ex:p "AR=="^^xsd:base64Binary, "AQ=="^^xsd:base64Binary .
        ex:b ex:p "AQ=="^^xsd:base64Binary, "Ag=="^^xsd:base64Binary ."#,
    );
    let f = report(&s, "functional-literal-conflict", false, 100);
    let f = f["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/b"], "{f:#?}");
}

/// The limit on findings counts findings: pairs of one value spelled differently, which
/// the query finds before a real conflict, neither fill it nor mark the check truncated.
#[test]
fn equal_value_pairs_do_not_fill_the_finding_limit() {
    // 24 spellings of one integer make 276 pairs, more than the first page of 256 rows,
    // so the conflict of `ex:z` is on a later page
    let ones: Vec<String> = (0..24)
        .map(|k| format!("\"{}1\"^^xsd:integer", "0".repeat(k)))
        .collect();
    let s = asserted(&format!(
        "ex:p a owl:FunctionalProperty .\nex:a ex:p {} .\nex:z ex:p 2, 3 .",
        ones.join(", ")
    ));
    let all = report(&s, "functional-literal-conflict", false, 100);
    assert_eq!(all["findings"].as_array().unwrap().len(), 1, "{all:#}");
    let r = report(&s, "functional-literal-conflict", false, 1);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/z"], "{r:#}");
    let check = &r["checks"][0];
    assert_eq!(check["status"], "violations", "{r:#}");
    assert_eq!(r["status"], "violations-found", "{r:#}");
}

/// Every term of an `owl:sameAs` class that holds two different values is reported,
/// whichever of its statements comes first, without the inferences.
#[test]
fn same_as_conflicts_report_every_term_of_the_class() {
    let s = asserted(
        r#"ex:a owl:sameAs 2, ex:b .
        ex:b owl:sameAs 1 ."#,
    );
    let r = report(&s, "same-as-literal-conflict", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/a", "http://ex.org/b"], "{r:#}");
}

/// Every term of an `owl:sameAs` class with two different literal values is reported,
/// also one with no statement of its own, which only its class's literals lead to.
#[test]
fn same_as_conflicts_start_from_the_literals() {
    let s = asserted(
        r#"ex:a owl:sameAs ex:b, 1, 2 .
        ex:c owl:sameAs ex:d .
        ex:d owl:sameAs ex:e ."#,
    );
    let r = report(&s, "same-as-literal-conflict", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/a", "http://ex.org/b"], "{r:#}");
}

/// A finding is asserted only when the asserted data state the rule it names: a
/// restriction whose asserted statement is `owl:maxQualifiedCardinality 1` on
/// `owl:Thing`, and whose `owl:maxCardinality 1` is only inferred, is reported as
/// `cls-maxc2` on the inferences, and as `cls-maxqc4` on the asserted data.
#[test]
fn cardinality_findings_hold_asserted_for_their_own_rule() {
    let s = Store::in_memory(StoreOptions::default());
    let trig = format!(
        "{PREFIXES}
        ex:R owl:maxQualifiedCardinality 1 ; owl:onClass owl:Thing ; owl:onProperty ex:p .
        ex:x a ex:R ; ex:p 1, 2 .
        <{INFERRED_GRAPH}> {{ ex:R owl:maxCardinality 1 . }}"
    );
    s.load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let r = report(&s, "max-cardinality-literal-conflict", true, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(f.len(), 1, "{r:#}");
    assert_eq!(f[0]["rule"], "cls-maxc2", "{r:#}");
    assert_eq!(f[0]["basis"], "uses-inferences", "{r:#}");
    let r = report(&s, "max-cardinality-literal-conflict", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(f.len(), 1, "{r:#}");
    assert_eq!(f[0]["rule"], "cls-maxqc4", "{r:#}");
    assert_eq!(f[0]["basis"], "asserted", "{r:#}");
}

/// The datatype check reads date-times as the reasoner does, with every digit of their
/// fractions of a second, so a date-time that the reasoner reads is not ill-typed.
#[test]
fn date_times_the_reasoner_reads_are_well_typed() {
    let s = asserted(
        r#"ex:a ex:at "2000-01-01T00:00:00.0000000000000000001Z"^^xsd:dateTime,
            "2000-01-01T00:00:00.0000000000000000001Z"^^xsd:dateTimeStamp .
        ex:b ex:at "2000-13-01T00:00:00Z"^^xsd:dateTime ."#,
    );
    let r = report(&s, "literal-not-in-datatype", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/b"], "{r:#}");
}

/// Why-not rules out a `canonicalValue` rule whose head binds the builtin's output to an
/// IRI before it walks the rule's body, so the many literal values of the property do not
/// exhaust the search's limit on matches and leave it incomplete.
#[test]
fn why_not_rules_out_iri_outputs_of_canonical_values() {
    let mut ttl = String::from("ex:K owl:hasKey ( ex:id ) .\nex:x a ex:K .\n");
    for i in 0..400 {
        ttl += &format!("ex:x ex:id \"v{i}\" .\n");
    }
    let s = asserted(&ttl);
    let profile = Profile::Rules(
        "[dt-eq-key: (?c owl:hasKey ?l), listMember(?l, ?p), (?x ?p ?z), \
         canonicalValue(?z, ?k) -> (?x ?p ?k)]"
            .into(),
    );
    let qr = QueryReasoner::new(profile, &Extras::default(), Inputs::default()).unwrap();
    let iri = |l: &str| {
        oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
            "http://ex.org/{l}"
        )))
    };
    let w = why_not(
        &DemandInput {
            reasoner: &qr,
            snap: s.snapshot(),
            readable: None,
        },
        &[iri("x"), iri("id"), iri("y")],
        &WhyNotOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    let WhyNot::NotEntailed {
        rules,
        hypotheses,
        complete,
    } = w
    else {
        panic!("entailed: {w:?}");
    };
    assert!(complete, "{rules:?}");
    assert!(hypotheses.is_empty(), "{hypotheses:?}");
    let c = rules.iter().find(|c| c.rule.name == "dt-eq-key").unwrap();
    assert!(!c.blocked_by.is_empty(), "{c:?}");
}
