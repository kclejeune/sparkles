//! Literal value equality under OWL 2 RL (roadmap items 518 and 1742): `dt-type2`,
//! `dt-eq` and `dt-diff` decided from the data values of literals, where keys, inverse
//! functional properties, `owl:hasValue`, functional properties, cardinality
//! restrictions, `owl:sameAs`, `owl:differentFrom`, `owl:AllDifferent` and negative
//! property assertions read them.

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

/// A store of the asserted `ttl` with `inferred` in the inferred graph, as a
/// materialization would leave it.
fn with_inferred(ttl: &str, inferred: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let trig = format!("{PREFIXES}{ttl}\n<{INFERRED_GRAPH}> {{ {inferred} }}");
    s.load(&[Source::from_bytes(
        trig.clone().into_bytes(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap_or_else(|e| panic!("{e:#}\n{trig}"));
    s
}

/// The finding of `r` whose focus is `ex:{local}`.
fn finding_of<'a>(r: &'a J, local: &str) -> &'a J {
    r["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["focus"]["value"] == format!("http://ex.org/{local}"))
        .unwrap_or_else(|| panic!("no finding for {local}: {r:#}"))
}

/// `prp-npa2` with `dt-eq`: a negative property assertion denies every form of its
/// target value, and a value of a disjoint value space or a literal without a value
/// that is not the target's term is not denied.
#[test]
fn negative_property_assertions_deny_every_form_of_the_value() {
    let s = asserted(
        r#"ex:n1 owl:sourceIndividual ex:a ; owl:assertionProperty ex:age ; owl:targetValue 1 .
        ex:a ex:age "01"^^xsd:int .
        ex:n2 owl:sourceIndividual ex:b ; owl:assertionProperty ex:age ;
            owl:targetValue "1.0E0"^^xsd:double .
        ex:b ex:age 1 .
        ex:n3 owl:sourceIndividual ex:c ; owl:assertionProperty ex:code ;
            owl:targetValue "x"^^ex:dt .
        ex:c ex:code "x"^^ex:dt .
        ex:n4 owl:sourceIndividual ex:d ; owl:assertionProperty ex:code ;
            owl:targetValue "x"^^ex:dt .
        ex:d ex:code "y"^^ex:dt, "x" .
        ex:n5 owl:sourceIndividual ex:e ; owl:assertionProperty ex:at ;
            owl:targetValue "2000-01-01T13:00:00+01:00"^^xsd:dateTime .
        ex:e ex:at "2000-01-01T12:00:00Z"^^xsd:dateTime .
        ex:n6 owl:sourceIndividual ex:f ; owl:assertionProperty ex:name ;
            owl:targetValue "abc"^^xsd:token .
        ex:f ex:name "abc"@en, "abd" .
        ex:n7 owl:sourceIndividual ex:g ; owl:assertionProperty ex:knows ;
            owl:targetIndividual ex:h .
        ex:g ex:knows ex:i ."#,
    );
    let r = report(&s, "negative-property-assertion", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(
        focus(f),
        ["a", "c", "e"].map(|x| format!("http://ex.org/{x}")),
        "{r:#}"
    );
    let a = finding_of(&r, "a");
    assert_eq!(a["rule"], "prp-npa2", "{a:#}");
    assert_eq!(a["basis"], "asserted", "{a:#}");
    assert_eq!(a["evidence"]["target"]["value"], "1", "{a:#}");
    assert_eq!(a["evidence"]["value"]["value"], "01", "{a:#}");
    assert_eq!(
        a["message"],
        "ex:a ex:age \"01\"^^xsd:int is stated, which is the value 1 that the negative \
         property assertion ex:n1 denies",
    );
    // the same term needs no value and states no other form
    let c = finding_of(&r, "c");
    assert!(c["evidence"].get("value").is_none(), "{c:#}");
}

/// `eq-diff1` with `dt-eq`: two individuals declared different whose `owl:sameAs`
/// classes hold two forms of one value are the same individual, and two different values
/// or values of disjoint value spaces leave them different.
#[test]
fn different_individuals_with_one_value_are_inconsistent() {
    let s = asserted(
        r#"ex:a owl:sameAs 1 . ex:b owl:sameAs "01"^^xsd:int . ex:a owl:differentFrom ex:b .
        ex:c owl:sameAs "x" . ex:d owl:sameAs "x"^^xsd:string . ex:d owl:differentFrom ex:c .
        ex:e owl:sameAs 2 . ex:f owl:sameAs "2.0E0"^^xsd:double . ex:e owl:differentFrom ex:f .
        ex:g owl:differentFrom 3 . ex:g owl:sameAs "3.0"^^xsd:decimal .
        ex:h owl:sameAs ex:i . ex:i owl:sameAs "4"^^xsd:short . ex:j owl:sameAs 4 .
        ex:h owl:differentFrom ex:j .
        ex:k owl:sameAs 5 . ex:l owl:sameAs 6 . ex:k owl:differentFrom ex:l .
        ex:m owl:sameAs "y"@en . ex:n owl:sameAs "y"@de . ex:m owl:differentFrom ex:n ."#,
    );
    let r = report(&s, "same-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(
        focus(f),
        ["a", "d", "g", "h"].map(|x| format!("http://ex.org/{x}")),
        "{r:#}"
    );
    let a = finding_of(&r, "a");
    assert_eq!(a["rule"], "eq-diff1", "{a:#}");
    assert_eq!(a["basis"], "asserted", "{a:#}");
    assert_eq!(a["evidence"]["other"]["value"], "http://ex.org/b", "{a:#}");
    let values: Vec<&str> = a["evidence"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["01", "1"], "{a:#}");
    // a literal declared different is its own class's value
    let g = finding_of(&r, "g");
    assert_eq!(g["evidence"]["other"]["value"], "3", "{g:#}");
}

/// `eq-diff2` and `eq-diff3` with `dt-eq`: two members of an `owl:AllDifferent` axiom
/// whose classes hold two forms of one value are the same individual, as are two
/// members that are themselves two forms of one value. One member with two forms of its
/// value is no conflict, and neither are values of disjoint value spaces.
#[test]
fn all_different_members_with_one_value_are_inconsistent() {
    let s = asserted(
        r#"ex:D1 a owl:AllDifferent ; owl:members ( ex:a ex:b ex:c ) .
        ex:a owl:sameAs 1 . ex:c owl:sameAs "01"^^xsd:int .
        ex:D2 a owl:AllDifferent ; owl:distinctMembers ( 2 ex:e "2.0"^^xsd:decimal ) .
        ex:D3 a owl:AllDifferent ; owl:members ( ex:f ex:g ) .
        ex:f owl:sameAs 3 . ex:g owl:sameAs "3.0E0"^^xsd:double .
        ex:D4 a owl:AllDifferent ; owl:members ( ex:h 4 ) .
        ex:h owl:sameAs "+4"^^xsd:integer .
        ex:D5 a owl:AllDifferent ; owl:members ( ex:i ex:j ) .
        ex:i owl:sameAs 5, "05"^^xsd:int . ex:j owl:sameAs 6 ."#,
    );
    let r = report(&s, "all-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    let mut axioms: Vec<&str> = f
        .iter()
        .map(|x| x["evidence"]["axiom"]["value"].as_str().unwrap())
        .collect();
    axioms.sort();
    assert_eq!(
        axioms,
        ["D1", "D2", "D4"].map(|x| format!("http://ex.org/{x}")),
        "{r:#}"
    );
    let by_axiom = |d: &str| {
        f.iter()
            .find(|x| x["evidence"]["axiom"]["value"] == format!("http://ex.org/{d}"))
            .unwrap()
    };
    let d1 = by_axiom("D1");
    assert_eq!(d1["rule"], "eq-diff2", "{d1:#}");
    assert_eq!(
        d1["evidence"]["individuals"],
        serde_json::json!([
            {"type": "uri", "value": "http://ex.org/a"},
            {"type": "uri", "value": "http://ex.org/c"}
        ]),
        "{d1:#}"
    );
    assert_eq!(d1["evidence"]["values"].as_array().unwrap().len(), 2);
    assert_eq!(by_axiom("D2")["rule"], "eq-diff3");
    assert_eq!(by_axiom("D4")["rule"], "eq-diff2");
}

/// A finding that joins by value is asserted only when the asserted data hold it, and
/// uses the inferences when one of its `owl:sameAs` statements is inferred. A term
/// match that only the inferences state uses them even when the asserted data hold
/// another literal of the property or class that is not the same value.
#[test]
fn value_joined_findings_report_their_basis() {
    let s = with_inferred(
        r#"ex:a owl:sameAs 1 . ex:a owl:differentFrom ex:b .
        ex:c owl:sameAs 2 . ex:d owl:sameAs "02"^^xsd:int . ex:c owl:differentFrom ex:d .
        ex:e owl:differentFrom ex:f . ex:e owl:sameAs 3 . ex:f owl:sameAs 4 .
        ex:D1 a owl:AllDifferent ; owl:members ( ex:g ex:h ) . ex:g owl:sameAs 5 .
        ex:D2 a owl:AllDifferent ; owl:members ( ex:i ex:j ) . ex:i owl:sameAs 6 .
        ex:j owl:sameAs "6.0"^^xsd:decimal .
        ex:n1 owl:sourceIndividual ex:k ; owl:assertionProperty ex:p ; owl:targetValue 7 .
        ex:n2 owl:sourceIndividual ex:l ; owl:assertionProperty ex:p ; owl:targetValue 8 .
        ex:l ex:p 9 .
        ex:n3 owl:sourceIndividual ex:m ; owl:assertionProperty ex:p ; owl:targetValue 10 .
        ex:m ex:p "010"^^xsd:long ."#,
        r#"ex:b owl:sameAs "01"^^xsd:int . ex:e owl:sameAs ex:f .
        ex:h owl:sameAs "+5"^^xsd:integer . ex:k ex:p "7.0"^^xsd:decimal . ex:l ex:p 8 .
        ex:m ex:p "+10"^^xsd:integer ."#,
    );
    for (check, expect) in [
        (
            "same-different",
            [
                ("a", "uses-inferences"),
                ("c", "asserted"),
                ("e", "uses-inferences"),
            ]
            .as_slice(),
        ),
        (
            "all-different",
            [("g", "uses-inferences"), ("i", "asserted")].as_slice(),
        ),
        (
            "negative-property-assertion",
            [
                ("k", "uses-inferences"),
                ("l", "uses-inferences"),
                ("m", "asserted"),
            ]
            .as_slice(),
        ),
    ] {
        let r = report(&s, check, true, 100);
        let f = r["findings"].as_array().unwrap();
        assert_eq!(f.len(), expect.len(), "{check}: {r:#}");
        for (x, basis) in expect {
            assert_eq!(finding_of(&r, x)["basis"], *basis, "{check} {x}: {r:#}");
        }
        if check == "negative-property-assertion" {
            // the finding shows the form that the asserted data state
            let m = finding_of(&r, "m");
            assert_eq!(m["evidence"]["value"]["value"], "010", "{m:#}");
        }
        // without the inferences only the asserted findings remain
        let r = report(&s, check, false, 100);
        let asserted: Vec<String> = expect
            .iter()
            .filter(|(_, b)| *b == "asserted")
            .map(|(x, _)| format!("http://ex.org/{x}"))
            .collect();
        assert_eq!(
            focus(r["findings"].as_array().unwrap()),
            asserted,
            "{check}: {r:#}"
        );
    }
}

/// The limit on findings counts findings of the checks that join by value: more than a
/// page of candidates that are not the same value, which the order reads first, neither
/// fill it nor hide the conflict after them.
#[test]
fn different_value_candidates_do_not_fill_the_finding_limit() {
    let mut ttl = String::from("ex:a owl:sameAs 1 .\n");
    for i in 0..300 {
        // ex:a sorts before ex:z, and every pair is two values
        ttl += &format!(
            "ex:a owl:differentFrom ex:b{i:03} . ex:b{i:03} owl:sameAs {} .\n",
            i + 2
        );
        // the axioms ex:n### sort before ex:nz, and no value is the target
        ttl += &format!(
            "ex:n{i:03} owl:sourceIndividual ex:a ; owl:assertionProperty ex:p ; \
             owl:targetValue {} .\n",
            i + 1000
        );
    }
    ttl += "ex:a ex:p 0 .\n";
    ttl +=
        "ex:z owl:sameAs 7 . ex:zz owl:sameAs \"07\"^^xsd:int . ex:z owl:differentFrom ex:zz .\n";
    ttl += "ex:nz owl:sourceIndividual ex:z ; owl:assertionProperty ex:p ; \
            owl:targetValue 7 . ex:z ex:p \"007\"^^xsd:int .\n";
    // 25 members of distinct values make 300 pairs before the axiom ex:D9
    ttl += "ex:D0 a owl:AllDifferent ; owl:members (";
    for i in 0..25 {
        ttl += &format!(" ex:m{i:02}");
    }
    ttl += " ) .\n";
    for i in 0..25 {
        ttl += &format!("ex:m{i:02} owl:sameAs {} .\n", i + 100);
    }
    ttl += "ex:D9 a owl:AllDifferent ; owl:members ( ex:y ex:yy ) .
        ex:y owl:sameAs 8 . ex:yy owl:sameAs \"8.0\"^^xsd:decimal .\n";
    let s = asserted(&ttl);
    for (check, expect) in [
        ("same-different", "z"),
        ("negative-property-assertion", "z"),
        ("all-different", "y"),
    ] {
        let all = report(&s, check, false, 100);
        assert_eq!(
            all["findings"].as_array().unwrap().len(),
            1,
            "{check}: {all:#}"
        );
        let r = report(&s, check, false, 1);
        let f = r["findings"].as_array().unwrap();
        assert_eq!(
            focus(f),
            [format!("http://ex.org/{expect}")],
            "{check}: {r:#}"
        );
        assert_eq!(r["checks"][0]["status"], "violations", "{check}: {r:#}");
        assert_eq!(r["status"], "violations-found", "{check}: {r:#}");
    }
}

/// Graphs whose `owl:sameAs` classes, `owl:differentFrom` statements, `owl:AllDifferent`
/// lists and negative property assertions hold no literal report what they reported
/// when the checks joined by term.
#[test]
fn checks_that_join_by_value_keep_their_term_findings() {
    let s = asserted(
        r#"ex:a owl:sameAs ex:b . ex:b owl:sameAs ex:c . ex:a owl:differentFrom ex:c .
        ex:d owl:differentFrom ex:e .
        [] a owl:AllDifferent ; owl:members ( ex:a ex:d ex:c ) .
        [] a owl:AllDifferent ; owl:distinctMembers ( ex:d ex:e ) .
        ex:n1 owl:sourceIndividual ex:a ; owl:assertionProperty ex:knows ;
            owl:targetIndividual ex:d .
        ex:a ex:knows ex:d, ex:e ."#,
    );
    let r = report(&s, "same-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/a"], "{r:#}");
    assert!(f[0]["evidence"].get("values").is_none(), "{r:#}");
    let r = report(&s, "all-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/a"], "{r:#}");
    assert_eq!(f[0]["rule"], "eq-diff2", "{r:#}");
    let r = report(&s, "negative-property-assertion", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(focus(f), ["http://ex.org/a"], "{r:#}");
    assert_eq!(f[0]["rule"], "prp-npa1", "{r:#}");
}

/// `eq-diff2` with `dt-eq` pairs only the members of one list: an axiom with two
/// singleton lists of one value each pairs no members, by term or by value.
#[test]
fn all_different_values_pair_members_of_one_list() {
    let s = asserted(
        r#"ex:D1 a owl:AllDifferent ; owl:members ( 1 ), ( "01"^^xsd:int ) .
        ex:D2 a owl:AllDifferent ; owl:members ( ex:a ), ( ex:b ) .
        ex:a owl:sameAs 2 . ex:b owl:sameAs "02"^^xsd:int .
        ex:D3 a owl:AllDifferent ; owl:distinctMembers ( ex:c ), ( ex:c ) ."#,
    );
    let r = report(&s, "all-different", false, 100);
    assert!(r["findings"].as_array().unwrap().is_empty(), "{r:#}");
    assert_eq!(r["status"], "none-found", "{r:#}");
}

/// A finding that the asserted data hold by term is asserted even when the inferences
/// state the same pair of individuals in the other order, through their values first.
#[test]
fn both_orders_of_a_pair_are_one_finding_with_the_asserted_basis() {
    let s = with_inferred(
        r#"ex:D a owl:AllDifferent ; owl:members ( ex:b ex:a ) . ex:a owl:sameAs ex:b .
        ex:d owl:differentFrom ex:c . ex:c owl:sameAs ex:d ."#,
        r#"ex:D owl:members ( ex:a ex:b ) .
        ex:a owl:sameAs "+1"^^xsd:integer . ex:b owl:sameAs 1 .
        ex:c owl:differentFrom ex:d .
        ex:c owl:sameAs "+2"^^xsd:integer . ex:d owl:sameAs 2 ."#,
    );
    // same-different shows the statement that the asserted data hold
    for (check, focus_local) in [("all-different", "a"), ("same-different", "d")] {
        let r = report(&s, check, true, 100);
        let f = r["findings"].as_array().unwrap();
        assert_eq!(f.len(), 1, "{check}: {r:#}");
        assert_eq!(
            f[0]["focus"]["value"],
            format!("http://ex.org/{focus_local}"),
            "{check}: {r:#}"
        );
        assert_eq!(f[0]["basis"], "asserted", "{check}: {r:#}");
    }
}

/// `eq-diff1` with `dt-eq` reaches the literals of both sides through `owl:sameAs` in
/// either direction, and a class without literals on either side is no conflict.
#[test]
fn different_individuals_reach_values_on_both_sides() {
    let s = asserted(
        r#"ex:a owl:differentFrom ex:b . ex:b owl:sameAs ex:c . ex:c owl:sameAs "7"^^xsd:short .
        ex:z owl:sameAs ex:a . ex:z owl:sameAs 7 .
        ex:d owl:differentFrom ex:e . ex:e owl:sameAs ex:f . ex:f owl:sameAs ex:g .
        ex:d owl:sameAs 8 .
        ex:h owl:differentFrom "09"^^xsd:int . ex:h owl:sameAs 9 ."#,
    );
    let r = report(&s, "same-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(
        focus(f),
        ["a", "h"].map(|x| format!("http://ex.org/{x}")),
        "{r:#}"
    );
}

/// An `owl:AllDifferent` axiom whose `owl:members` list the asserted data hold and
/// whose `owl:distinctMembers` list only the inferences state, with one pair of members
/// in either order, is one finding. It is asserted, and it names the rule of the list
/// that the asserted data hold, although the inferred list's row sorts first.
#[test]
fn all_different_basis_reads_both_list_properties() {
    let s = with_inferred(
        r#"ex:D a owl:AllDifferent ; owl:members ( ex:z ex:a ) . ex:a owl:sameAs ex:z ."#,
        r#"ex:D owl:distinctMembers ( ex:a ex:z ) ."#,
    );
    let r = report(&s, "all-different", true, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(f.len(), 1, "{r:#}");
    assert_eq!(f[0]["basis"], "asserted", "{r:#}");
    assert_eq!(f[0]["rule"], "eq-diff2", "{r:#}");
    let r = report(&s, "all-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(f.len(), 1, "{r:#}");
    assert_eq!(f[0]["rule"], "eq-diff2", "{r:#}");
}

/// A list cell whose `rdf:rest` is the cell itself is never paired with itself, by term
/// or by value, so a one-cell cyclic list of an `owl:AllDifferent` axiom is no conflict.
#[test]
fn all_different_cyclic_cells_are_not_paired_with_themselves() {
    let s = asserted(
        r#"ex:D1 a owl:AllDifferent ; owl:members _:l1 .
        _:l1 rdf:first ex:a ; rdf:rest _:l1 .
        ex:D2 a owl:AllDifferent ; owl:distinctMembers _:l2 .
        _:l2 rdf:first 1 ; rdf:rest _:l2 ."#,
    );
    let r = report(&s, "all-different", false, 100);
    assert!(r["findings"].as_array().unwrap().is_empty(), "{r:#}");
    assert_eq!(r["status"], "none-found", "{r:#}");
}

/// Members that are literals of one form differing only in their base direction are
/// different terms and different values. Each pairs only with the individual that is
/// the same as it.
#[test]
fn all_different_directional_literals_are_different_members() {
    let s = asserted(
        r#"ex:D a owl:AllDifferent ; owl:members ( "text"@en--ltr "text"@en--rtl ex:x ) .
        ex:x owl:sameAs "text"@en--ltr ."#,
    );
    let r = report(&s, "all-different", false, 100);
    let f = r["findings"].as_array().unwrap();
    assert_eq!(f.len(), 1, "{r:#}");
    let message = f[0]["message"].as_str().unwrap();
    assert!(
        message.contains("--ltr") && !message.contains("--rtl"),
        "{r:#}"
    );
}

/// The literal object of differentFrom belongs to its own class. That
/// identity cannot establish a different literal reached only by inference.
#[test]
fn asserted_identity_cannot_replace_an_inferred_value_path() {
    let s = with_inferred(
        "ex:a owl:sameAs 2 ; owl:differentFrom 1 .",
        r#"ex:b owl:sameAs 1, "02"^^xsd:int ."#,
    );
    let r = report(&s, "same-different", true, 1);
    assert_eq!(finding_of(&r, "a")["basis"], "uses-inferences", "{r:#}");
    assert!(
        report(&s, "same-different", false, 1)["findings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
