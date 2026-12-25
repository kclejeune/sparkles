//! Property chains and keys of any length in the `owl-rl` profile (roadmap item 517), and
//! the subsumption of the datatypes of OWL 2 RL (roadmap item 1740). A chain of two
//! properties and a key of one or two are one join each, and longer ones read their lists
//! through relations, so the rules cover every length. They
//! derive the same closure with the closure operators and `owl:sameAs` compression on
//! and off, the compression stays on for `owl-rl`, and query-time reasoning answers a
//! chain from either end as the materialization does.

use oxrdf::Triple;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, QueryResult, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::{
    Extras, INFERRED_GRAPH, Inputs, Profile, ReasonOptions, infer, infer_compressed, materialize,
};
use std::collections::BTreeSet;

const PREFIXES: &str = "@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
";

const SPARQL_PREFIXES: &str = "PREFIX ex: <http://ex.org/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
";

fn store(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap_or_else(|e| panic!("{e:#}\n{ttl}"));
    s
}

/// Chains of 2 to 7 properties over one path, a chain whose list shares its tail with
/// another, a chain that names one property twice, a cyclic list, and keys of 1 to 4
/// properties, with pairs that agree on every key property and pairs that miss one.
/// The merges come late: `ex:f` is functional and is itself a chain, so `ex:m1` and
/// `ex:m2` are the same only after the chain is derived, and the chain through
/// `ex:m1` and `ex:m2` and the key whose value they are hold only after that merge.
const DATA: &str = "
ex:c2 owl:propertyChainAxiom ( ex:p1 ex:p2 ) .
ex:c3 owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ) .
ex:c4 owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ) .
ex:c5 owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ex:p5 ) .
ex:c6 owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ex:p5 ex:p6 ) .
ex:c7 owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ex:p5 ex:p6 ex:p7 ) .
ex:shared owl:propertyChainAxiom _:l0 .
_:l0 rdf:first ex:p0 ; rdf:rest _:l1 .
ex:sharedTail owl:propertyChainAxiom _:l1 .
_:l1 rdf:first ex:p1 ; rdf:rest ( ex:p2 ex:p3 ) .
ex:twice owl:propertyChainAxiom ( ex:loop ex:loop ex:loop ) .
ex:cyclic owl:propertyChainAxiom _:k0 .
_:k0 rdf:first ex:p1 ; rdf:rest _:k1 .
_:k1 rdf:first ex:p2 ; rdf:rest _:k0 .
ex:n0 ex:p0 ex:u0 .
ex:u0 ex:p1 ex:u1 . ex:u1 ex:p2 ex:u2 . ex:u2 ex:p3 ex:u3 . ex:u3 ex:p4 ex:u4 .
ex:u4 ex:p5 ex:u5 . ex:u5 ex:p6 ex:u6 . ex:u6 ex:p7 ex:u7 . ex:u7 ex:p8 ex:u8 .
ex:v0 ex:p1 ex:v1 . ex:v1 ex:p2 ex:v2 . ex:v2 ex:p3 ex:v3 .
ex:a ex:loop ex:b . ex:b ex:loop ex:c . ex:c ex:loop ex:d .

ex:f a owl:FunctionalProperty .
ex:f owl:propertyChainAxiom ( ex:g1 ex:g2 ) .
ex:z ex:g1 ex:y . ex:y ex:g2 ex:m1 . ex:z ex:f ex:m2 .
ex:late owl:propertyChainAxiom ( ex:q1 ex:q2 ex:q3 ) .
ex:s ex:q1 ex:m1 . ex:m2 ex:q2 ex:t . ex:t ex:q3 ex:w .

ex:K1 owl:hasKey ( ex:k1 ) .
ex:K2 owl:hasKey ( ex:k1 ex:k2 ) .
ex:K3 owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .
ex:K4 owl:hasKey ( ex:k1 ex:k2 ex:k3 ex:k4 ) .
ex:a1 a ex:K1 ; ex:k1 ex:x1 . ex:b1 a ex:K1 ; ex:k1 ex:x1 .
ex:a2 a ex:K2 ; ex:k1 ex:x1 ; ex:k2 \"2\" . ex:b2 a ex:K2 ; ex:k1 ex:x1 ; ex:k2 \"2\" .
ex:c2x a ex:K2 ; ex:k1 ex:x1 ; ex:k2 \"9\" .
ex:a3 a ex:K3 ; ex:k1 ex:x3 ; ex:k2 ex:x2 ; ex:k3 ex:x3 .
ex:b3 a ex:K3 ; ex:k1 ex:x3 ; ex:k2 ex:x2 ; ex:k3 ex:x3 .
ex:c3x a ex:K3 ; ex:k1 ex:x3 ; ex:k2 ex:x2 .
ex:a4 a ex:K4 ; ex:k1 ex:x4 ; ex:k2 ex:x4 ; ex:k3 ex:x4 ; ex:k4 ex:m1 .
ex:b4 a ex:K4 ; ex:k1 ex:x4 ; ex:k2 ex:x4 ; ex:k3 ex:x4 ; ex:k4 ex:m2 .
ex:c4x a ex:K4 ; ex:k1 ex:x4 ; ex:k2 ex:x4 ; ex:k3 ex:x5 ; ex:k4 ex:m1 .
";

/// Patterns that the closure of [`DATA`] holds.
const ENTAILED: &str = "
ex:u0 ex:c2 ex:u2 . ex:u0 ex:c3 ex:u3 . ex:u0 ex:c4 ex:u4 . ex:u0 ex:c5 ex:u5 .
ex:u0 ex:c6 ex:u6 . ex:u0 ex:c7 ex:u7 . ex:v0 ex:c3 ex:v3 .
ex:n0 ex:shared ex:u3 . ex:u0 ex:sharedTail ex:u3 . ex:v0 ex:sharedTail ex:v3 .
ex:a ex:twice ex:d .
ex:z ex:f ex:m1 . ex:m1 owl:sameAs ex:m2 . ex:s ex:late ex:w .
ex:a1 owl:sameAs ex:b1 . ex:a2 owl:sameAs ex:b2 . ex:a3 owl:sameAs ex:b3 .
ex:a4 owl:sameAs ex:b4 .
";

/// Patterns that the closure of [`DATA`] must not hold.
const NOT_ENTAILED: &[&str] = &[
    "ex:u1 ex:c3 ?x",
    "ex:u0 ex:c7 ex:u8",
    "ex:u0 ex:cyclic ?x",
    "ex:a ex:twice ex:c",
    "ex:a2 owl:sameAs ex:c2x",
    "ex:a3 owl:sameAs ex:c3x",
    "ex:a4 owl:sameAs ex:c4x",
    "ex:a1 owl:sameAs ex:a2",
    "ex:a1 owl:sameAs ex:a1",
];

fn modes() -> [(&'static str, ReasonOptions); 3] {
    [
        (
            "joins",
            ReasonOptions {
                closure_operators: false,
                same_as_compression: false,
                ..ReasonOptions::default()
            },
        ),
        (
            "operators",
            ReasonOptions {
                closure_operators: true,
                same_as_compression: false,
                ..ReasonOptions::default()
            },
        ),
        ("operators and compression", ReasonOptions::default()),
    ]
}

fn closure(s: &Store, opts: &ReasonOptions) -> BTreeSet<String> {
    let (derived, _) = infer(s.snapshot(), &Profile::OwlRl, opts).unwrap();
    derived.iter().map(Triple::to_string).collect()
}

fn ask(s: &Store, pattern: &str) -> bool {
    let opts = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    let q = format!("{SPARQL_PREFIXES}ASK {{ {pattern} }}");
    query(s.snapshot(), &q, &opts).unwrap().boolean
}

#[test]
fn chains_and_keys_of_any_length_hold_in_every_mode() {
    let s = store(DATA);
    let mut closures = Vec::new();
    for (mode, opts) in modes() {
        closures.push((mode, closure(&s, &opts)));
    }
    for w in closures.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let only_a: Vec<_> = a.1.difference(&b.1).collect();
        let only_b: Vec<_> = b.1.difference(&a.1).collect();
        assert!(
            only_a.is_empty() && only_b.is_empty(),
            "{} and {} differ: {only_a:?} {only_b:?}",
            a.0,
            b.0
        );
    }
    materialize(&s, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    assert!(ask(&s, ENTAILED), "the closure misses part of {ENTAILED}");
    for p in NOT_ENTAILED {
        assert!(!ask(&s, p), "the closure holds {p}");
    }
}

/// `owl-rl` with its relations keeps `owl:sameAs` compression, which a rule set with a
/// relation tail turned off before item 517, and the merges reach the relations.
#[test]
fn compression_stays_on_with_the_relations() {
    let s = store(DATA);
    let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    assert!(c.is_compressed());
    assert!(c.equiv_class_count() >= 5, "{}", c.equiv_class_count());
    let ex = |l: &str| {
        oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
            "http://ex.org/{l}"
        )))
    };
    assert!(c.same_as(&ex("m1"), &ex("m2")).unwrap());
    assert!(c.same_as(&ex("a4"), &ex("b4")).unwrap());
    assert!(!c.same_as(&ex("a4"), &ex("c4x")).unwrap());
}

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

/// A second query of the same reasoner reads the schema the first one derived from the
/// table cache, with the cells of the chains and keys, and still answers chains and keys
/// the first query did not ask for.
#[test]
fn a_cached_schema_keeps_the_cells_of_chains_and_keys() {
    let s = store(DATA);
    let r = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
    let on_demand = QueryOptions {
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let materialized = store(DATA);
    materialize(&materialized, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    let in_graph = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    for q in [
        "SELECT ?x ?y { ?x ex:c2 ?y }",
        "SELECT ?x ?y { ?x ex:c7 ?y }",
        "SELECT ?y { ex:s ex:late ?y }",
        "SELECT ?y { ex:a4 owl:sameAs ?y }",
        "SELECT ?y { ex:a3 owl:sameAs ?y }",
    ] {
        let q = format!("{SPARQL_PREFIXES}{q}");
        let got = rows(&query(s.snapshot(), &q, &on_demand).unwrap());
        let want = rows(&query(materialized.snapshot(), &q, &in_graph).unwrap());
        assert!(!want.is_empty(), "{q}");
        assert_eq!(got, want, "{q}");
    }
}

/// Query-time reasoning answers a chain of any length and a key from the subject, the
/// object or neither, as the materialization does.
#[test]
fn demand_answers_chains_and_keys_from_either_end() {
    let s = store(DATA);
    let r = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
    let on_demand = QueryOptions {
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let queries = [
        "SELECT ?y WHERE { ex:u0 ex:c7 ?y }",
        "SELECT ?x WHERE { ?x ex:c7 ex:u7 }",
        "SELECT ?x ?y WHERE { ?x ex:c5 ?y }",
        "SELECT ?x WHERE { ?x ex:c3 ex:v3 }",
        "SELECT ?y WHERE { ex:n0 ex:shared ?y }",
        "SELECT ?x WHERE { ?x ex:sharedTail ex:u3 }",
        "SELECT ?y WHERE { ex:s ex:late ?y }",
        "SELECT ?x WHERE { ?x ex:late ex:w }",
        "SELECT ?y WHERE { ex:a4 owl:sameAs ?y }",
        "SELECT ?x WHERE { ?x owl:sameAs ex:b3 }",
        "SELECT ?x ?y WHERE { ?x owl:sameAs ?y }",
        "SELECT ?x WHERE { ?x ex:cyclic ?y }",
    ];
    let demanded: Vec<Vec<String>> = queries
        .iter()
        .map(|q| {
            let q = format!("{SPARQL_PREFIXES}{q}");
            rows(&query(s.snapshot(), &q, &on_demand).unwrap_or_else(|e| panic!("{q}: {e}")))
        })
        .collect();
    materialize(&s, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    let materialized = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    for (q, got) in queries.iter().zip(demanded) {
        let q = format!("{SPARQL_PREFIXES}{q}");
        let want = rows(&query(s.snapshot(), &q, &materialized).unwrap());
        assert_eq!(got, want, "{q}");
    }
}

/// A range of one datatype entails the ranges of the datatypes that contain it, and two
/// ranges the datatypes that contain the intersection of their value spaces (the W3C
/// cases WebOnt-I5.8-006, -008 and -009).
#[test]
fn datatype_ranges_entail_their_supertypes_and_intersections() {
    let s = store(
        "ex:byteP rdfs:range xsd:byte .
         ex:meetP rdfs:range xsd:short , xsd:unsignedInt .
         ex:zeroP rdfs:range xsd:nonNegativeInteger , xsd:nonPositiveInteger .
         ex:nameP rdfs:range xsd:NCName .
         ex:langP rdfs:range xsd:language .
         ex:tokenNameP rdfs:range xsd:Name .
         ex:emptyP rdfs:range xsd:positiveInteger , xsd:negativeInteger .",
    );
    materialize(&s, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    for p in [
        "ex:byteP rdfs:range xsd:short , xsd:int , xsd:long , xsd:integer , xsd:decimal",
        "ex:meetP rdfs:range xsd:unsignedShort , xsd:int , xsd:unsignedLong , xsd:nonNegativeInteger",
        "ex:zeroP rdfs:range xsd:short , xsd:byte , xsd:unsignedByte , xsd:unsignedShort , xsd:int",
        "ex:nameP rdfs:range xsd:Name , xsd:NMTOKEN , xsd:token , xsd:normalizedString , xsd:string",
        // a language tag is an NCName, and so a Name and an NMTOKEN
        "ex:langP rdfs:range xsd:NCName , xsd:Name , xsd:NMTOKEN , xsd:token , xsd:normalizedString , xsd:string",
        "ex:tokenNameP rdfs:range xsd:NMTOKEN , xsd:token",
        // the two ranges meet in no value, and the empty set is in every datatype: the
        // ranges they contain meet in 0
        "ex:emptyP rdfs:range xsd:nonNegativeInteger , xsd:nonPositiveInteger , xsd:byte",
    ] {
        assert!(ask(&s, p), "{p}");
    }
    for p in [
        "ex:byteP rdfs:range xsd:unsignedByte",
        "ex:meetP rdfs:range xsd:byte",
        "ex:meetP rdfs:range xsd:unsignedByte",
        "ex:zeroP rdfs:range xsd:positiveInteger",
        "ex:nameP rdfs:range xsd:language",
        "ex:tokenNameP rdfs:range xsd:NCName",
        "ex:tokenNameP rdfs:range xsd:language",
        // the datatypes themselves gain no axioms, since the tables are relations
        "xsd:byte rdfs:subClassOf xsd:short",
    ] {
        assert!(!ask(&s, p), "{p}");
    }
}

/// Without a chain or a key, a session evaluates the Jena rules of the program with the
/// datatype tables unfolded, and answers datatype ranges, and the types that ranges give
/// to IRIs, as the materialization does.
#[test]
fn demand_without_chains_or_keys_answers_datatype_ranges() {
    let ttl = "ex:byteP rdfs:range xsd:byte .
         ex:meetP rdfs:range xsd:short , xsd:unsignedInt .
         ex:zeroP rdfs:range xsd:nonNegativeInteger , xsd:nonPositiveInteger .
         ex:nameP rdfs:range xsd:NCName .
         ex:sub rdfs:subPropertyOf ex:byteP .
         ex:x ex:sub ex:y . ex:x ex:nameP \"n\"^^xsd:NCName . ex:x ex:zeroP 0 .";
    let s = store(ttl);
    let r = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
    let on_demand = QueryOptions {
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let materialized = store(ttl);
    materialize(&materialized, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    let in_graph = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    for q in [
        "SELECT ?p ?d { ?p rdfs:range ?d }",
        "SELECT ?d { ex:sub rdfs:range ?d }",
        "SELECT ?p { ?p rdfs:range xsd:unsignedShort }",
        "SELECT ?t { ex:y a ?t }",
        "SELECT ?x { ?x a xsd:decimal }",
    ] {
        let q = format!("{SPARQL_PREFIXES}{q}");
        let got = rows(&query(s.snapshot(), &q, &on_demand).unwrap_or_else(|e| panic!("{q}: {e}")));
        let want = rows(&query(materialized.snapshot(), &q, &in_graph).unwrap());
        assert!(!want.is_empty(), "{q}");
        assert_eq!(got, want, "{q}");
    }
}

/// The bounds of the integer types of OWL 2 RL, `None` for none (XML Schema 1.1 Part 2,
/// §3.4).
fn bounds(local: &str) -> (Option<i128>, Option<i128>) {
    match local {
        "integer" => (None, None),
        "long" => (Some(i64::MIN.into()), Some(i64::MAX.into())),
        "int" => (Some(i32::MIN.into()), Some(i32::MAX.into())),
        "short" => (Some(i16::MIN.into()), Some(i16::MAX.into())),
        "byte" => (Some(i8::MIN.into()), Some(i8::MAX.into())),
        "nonNegativeInteger" => (Some(0), None),
        "nonPositiveInteger" => (None, Some(0)),
        "positiveInteger" => (Some(1), None),
        "negativeInteger" => (None, Some(-1)),
        "unsignedLong" => (Some(0), Some(u64::MAX.into())),
        "unsignedInt" => (Some(0), Some(u32::MAX.into())),
        "unsignedShort" => (Some(0), Some(u16::MAX.into())),
        "unsignedByte" => (Some(0), Some(u8::MAX.into())),
        _ => panic!("{local} is no integer type"),
    }
}

const INTEGERS: &[&str] = &[
    "integer",
    "long",
    "int",
    "short",
    "byte",
    "nonNegativeInteger",
    "nonPositiveInteger",
    "positiveInteger",
    "negativeInteger",
    "unsignedLong",
    "unsignedInt",
    "unsignedShort",
    "unsignedByte",
];

type Interval = (Option<i128>, Option<i128>);

fn within(a: Interval, b: Interval) -> bool {
    let lo = match (a.0, b.0) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(x), Some(y)) => x >= y,
    };
    let hi = match (a.1, b.1) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(x), Some(y)) => x <= y,
    };
    lo && hi
}

fn meet(a: Interval, b: Interval) -> Option<Interval> {
    let lo = match (a.0, b.0) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    };
    let hi = match (a.1, b.1) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    };
    match (lo, hi) {
        (Some(l), Some(h)) if l > h => None,
        _ => Some((lo, hi)),
    }
}

/// The facts of a relation that the rules file states in its axioms, as lists of local
/// names: each atom of the relation whose arguments are all constants.
fn facts(relation: &str) -> BTreeSet<Vec<String>> {
    let local = |t: &str| {
        t.trim()
            .rsplit_once(':')
            .map_or(t.trim(), |(_, l)| l)
            .to_string()
    };
    let text = sparkles_reasoner::OWL_RL_RULES;
    let open = format!("{relation}(");
    let mut out = BTreeSet::new();
    for (at, _) in text.match_indices(&open) {
        let rest = &text[at + open.len()..];
        let args = &rest[..rest.find(')').expect("a closed atom")];
        // the declaration names columns, and the rules' atoms variables
        if text[..at].ends_with(".decl ") || args.contains('?') {
            continue;
        }
        out.insert(args.split(',').map(local).collect::<Vec<_>>());
    }
    out
}

/// The integer rows of `dtSub` are exactly the proper inclusions of the integer types'
/// bounds, and `dtMeet` holds, for each pair of integer types of which neither contains
/// the other and whose value spaces meet, the smallest integer types that contain the
/// intersection and neither of the pair.
#[test]
fn the_datatype_tables_match_the_integer_bounds() {
    let sub = facts("dtSub");
    let ints: BTreeSet<&str> = INTEGERS.iter().copied().collect();
    let int_sub: BTreeSet<Vec<String>> = sub
        .iter()
        .filter(|f| ints.contains(f[0].as_str()) && ints.contains(f[1].as_str()))
        .cloned()
        .collect();
    let mut want = BTreeSet::new();
    for a in INTEGERS {
        assert!(
            sub.contains(&vec![a.to_string(), "decimal".to_string()]),
            "{a} in decimal"
        );
        for b in INTEGERS {
            if a != b && within(bounds(a), bounds(b)) {
                want.insert(vec![a.to_string(), b.to_string()]);
            }
        }
    }
    assert_eq!(int_sub, want);
    let mut want = BTreeSet::new();
    for (i, a) in INTEGERS.iter().enumerate() {
        for b in &INTEGERS[i + 1..] {
            let (x, y) = (bounds(a), bounds(b));
            if within(x, y) || within(y, x) {
                continue;
            }
            let Some(m) = meet(x, y) else {
                continue;
            };
            let holds: Vec<&str> = INTEGERS
                .iter()
                .copied()
                .filter(|c| within(m, bounds(c)) && !within(x, bounds(c)) && !within(y, bounds(c)))
                .collect();
            for c in &holds {
                if !holds.iter().any(|d| d != c && within(bounds(d), bounds(c))) {
                    want.insert(vec![a.to_string(), b.to_string(), c.to_string()]);
                }
            }
        }
    }
    assert_eq!(facts("dtMeet"), want);
}

/// The string rows of `dtSub` are exactly the proper inclusions of the chain of the string
/// types' value spaces, `xsd:language` in `xsd:NCName` in `xsd:Name` in `xsd:NMTOKEN` in
/// `xsd:token` in `xsd:normalizedString` in `xsd:string` (XML Schema 1.1 Part 2, §3.4),
/// and the only other row outside the integers is `xsd:dateTimeStamp` in `xsd:dateTime`.
#[test]
fn the_datatype_table_holds_the_string_chain() {
    const CHAIN: [&str; 7] = [
        "language",
        "NCName",
        "Name",
        "NMTOKEN",
        "token",
        "normalizedString",
        "string",
    ];
    let ints: BTreeSet<&str> = INTEGERS.iter().copied().chain(["decimal"]).collect();
    let rest: BTreeSet<Vec<String>> = facts("dtSub")
        .into_iter()
        .filter(|f| !(ints.contains(f[0].as_str()) && ints.contains(f[1].as_str())))
        .collect();
    let mut want: BTreeSet<Vec<String>> = CHAIN
        .iter()
        .enumerate()
        .flat_map(|(i, a)| {
            CHAIN[i + 1..]
                .iter()
                .map(|b| vec![a.to_string(), b.to_string()])
        })
        .collect();
    want.insert(vec!["dateTimeStamp".to_string(), "dateTime".to_string()]);
    assert_eq!(rest, want);
}

/// Without equality the schema pass closes the chain cells and the datatype tables, so a
/// session that reads the cached schema, with its relation rows and their tails, proves
/// the same relations complete and stores that proof, and a third session reads the proof.
/// Each answers its chain as the first session would.
#[test]
fn sessions_of_a_cached_schema_and_proof_answer_chains() {
    let s = store(
        "ex:c owl:propertyChainAxiom ( ex:p1 ex:p2 ex:p3 ex:p4 ) .
         ex:d owl:propertyChainAxiom ( ex:p1 ex:p2 ) .
         ex:a ex:p1 ex:b . ex:b ex:p2 ex:c1 . ex:c1 ex:p3 ex:d1 . ex:d1 ex:p4 ex:e .
         ex:r rdfs:range xsd:byte .",
    );
    let r = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
    let o = QueryOptions {
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    for (q, want) in [
        ("SELECT ?y { ex:a ex:c ?y }", "<http://ex.org/e>"),
        ("SELECT ?y { ex:a ex:d ?y }", "<http://ex.org/c1>"),
        ("SELECT ?x { ?x ex:c ex:e }", "<http://ex.org/a>"),
        (
            "SELECT ?x { ex:r rdfs:range ?x FILTER(?x = xsd:short) }",
            "<http://www.w3.org/2001/XMLSchema#short>",
        ),
    ] {
        let q = format!("{SPARQL_PREFIXES}{q}");
        assert_eq!(
            rows(&query(s.snapshot(), &q, &o).unwrap()),
            vec![want.to_string()],
            "{q}"
        );
    }
}

/// A rule text that includes `owl-rl` beside a Jena rule that reads a list and calls
/// `makeTemp`. The OWL relations keep the Jena path's order of list reads, so the program
/// does not read lists again when their cells arrive, and both materialization and
/// query-time reasoning accept the rule, as they did before the relations.
const TEMP_OVER_LIST: &str = "@include <owl-rl> .
[r: (?x <http://ex.org/list> ?l), listMember(?l, ?m), makeTemp(?t) -> (?t <http://ex.org/member> ?m)]";

#[test]
fn materialization_accepts_make_temp_over_a_list_beside_owl_rl() {
    let s = store("ex:a ex:list ( ex:m1 ex:m2 ) .");
    let profile = Profile::Rules(TEMP_OVER_LIST.into());
    let (derived, _) = infer(s.snapshot(), &profile, &ReasonOptions::default())
        .unwrap_or_else(|e| panic!("{e:#}"));
    let members: BTreeSet<String> = derived
        .iter()
        .filter(|t| t.predicate.as_str() == "http://ex.org/member")
        .map(|t| t.object.to_string())
        .collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "<http://ex.org/m1>".to_string(),
            "<http://ex.org/m2>".to_string()
        ])
    );
    materialize(&s, &profile, &ReasonOptions::default()).unwrap_or_else(|e| panic!("{e:#}"));
    assert!(ask(&s, "?t ex:member ex:m1 , ex:m2"));
}

#[test]
fn query_compilation_accepts_make_temp_over_a_list_beside_owl_rl() {
    let s = store("ex:a ex:list ( ex:m1 ex:m2 ) . ex:p rdfs:subPropertyOf ex:q . ex:x ex:p ex:y .");
    let r = QueryReasoner::new(
        Profile::Rules(TEMP_OVER_LIST.into()),
        &Extras::default(),
        Inputs::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    let o = QueryOptions {
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let q = format!("{SPARQL_PREFIXES}SELECT ?y {{ ex:x ex:q ?y }}");
    assert_eq!(
        rows(&query(s.snapshot(), &q, &o).unwrap_or_else(|e| panic!("{e:#}"))),
        vec!["<http://ex.org/y>".to_string()]
    );
}

/// The limit of inferred triples counts triples only: the relation rows of `owl-rl`, its
/// datatype tables among them, do not count against it, so one triple of data stays
/// within a limit of 450 as it did before the relations.
#[test]
fn relation_rows_do_not_count_against_the_limit_of_inferred_triples() {
    let s = store("ex:a ex:p ex:b .");
    let opts = ReasonOptions {
        max_inferred: 450,
        ..ReasonOptions::default()
    };
    let (derived, _) =
        infer(s.snapshot(), &Profile::OwlRl, &opts).unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(derived.len(), 401);
    let joins = ReasonOptions {
        closure_operators: false,
        same_as_compression: false,
        ..opts.clone()
    };
    let (derived, _) =
        infer(s.snapshot(), &Profile::OwlRl, &joins).unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(derived.len(), 401);
    let report = materialize(&s, &Profile::OwlRl, &opts).unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(report.inferred, 401);
    // the limit still holds for the triples
    let tight = ReasonOptions {
        max_inferred: 400,
        ..ReasonOptions::default()
    };
    let e = infer(s.snapshot(), &Profile::OwlRl, &tight).unwrap_err();
    assert!(
        e.downcast_ref::<sparkles_reasoner::InferredLimitExceeded>()
            .is_some(),
        "{e:#}"
    );
}

/// A program with a relation of its own reads lists again when their cells arrive, so a
/// rule that reads a list and calls `makeTemp` is still refused there.
#[test]
fn make_temp_over_a_list_is_refused_where_lists_are_read_again() {
    let s = store("ex:a ex:list ( ex:m1 ex:m2 ) .");
    let text = ".decl seen(x)
[s: (?x <http://ex.org/list> ?l) -> seen(?x)]
[r: (?x <http://ex.org/list> ?l), seen(?x), listMember(?l, ?m), makeTemp(?t) -> (?t <http://ex.org/member> ?m)]";
    let e = infer(
        s.snapshot(),
        &Profile::Rules(text.into()),
        &ReasonOptions::default(),
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("makeTemp"), "{e:#}");
}
