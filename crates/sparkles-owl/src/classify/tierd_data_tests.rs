//! Tier D with the data restrictions of a run as checker atoms (F24, "The disjunctive
//! rules", roadmap items 768 and 1386): the probe that starts a data attempt, the clauses
//! of [`super::dl_data::wire`], and the declines, whose answers equal those of a run
//! without the attempt. The tests before item 1386's run without counting, which they
//! state, and those after it run with counting and without it.

use super::*;
use std::collections::BTreeSet;

fn axioms(body: &str) -> Vec<AxiomKind> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:dt:>)\nPrefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\n\
         Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\nPrefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)\nOntology(\n{body}\n)"
    ))
    .expect("test ontology")
    .axioms
    .into_iter()
    .map(|a| a.kind)
    .collect()
}

/// How a test run is set up.
#[derive(Clone, Copy, Default)]
struct Opts {
    /// a run before data attempts
    no_probe: bool,
    /// every atom a body atom
    all_body: bool,
    cap: Option<usize>,
    threads: usize,
    /// `Limits::counting`, which every test states, so that the default of counting
    /// cannot change what the tests before item 1386 check
    counting: bool,
    /// `Limits::rooted`
    rooted: bool,
}

fn fresh(o: Opts) -> Saturation {
    let mut sat = Saturation::new();
    sat.dl_data_no_probe = o.no_probe;
    sat.dl_data_all_body = o.all_body;
    sat.dl_data_cap = o.cap;
    sat
}

fn limits(o: Opts) -> Limits {
    Limits {
        threads: o.threads.max(1),
        counting: o.counting,
        rooted: o.rooted,
        ..Limits::default()
    }
}

/// What a run answers: its consistency, the named classes that are unsatisfiable, the
/// subsumptions among the named classes, and the axioms it leaves out with their gaps.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    consistent: bool,
    unsat: BTreeSet<String>,
    subs: BTreeSet<(String, String)>,
    excluded: BTreeSet<String>,
}

/// The named classes of a test body, those written `:Upper…`.
fn classes(body: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let b = body.as_bytes();
    for (i, _) in body.match_indices(':') {
        if b.get(i + 1).is_some_and(|c| c.is_ascii_uppercase()) {
            let end = body[i + 1..]
                .find(|c: char| !c.is_ascii_alphanumeric())
                .map_or(body.len(), |e| i + 1 + e);
            out.insert(body[i + 1..end].to_string());
        }
    }
    out.into_iter().collect()
}

fn answer(sat: &Saturation, consistent: bool, names: &[String]) -> Answer {
    let mut unsat = BTreeSet::new();
    let mut subs = BTreeSet::new();
    if consistent {
        for a in names {
            // a class that an edit removed from the signature has no description
            let Some(d) = sat.describe(&Class::new(format!("urn:dt:{a}"))) else {
                continue;
            };
            if !d.satisfiable {
                unsat.insert(a.clone());
                continue;
            }
            for b in names {
                if a != b
                    && d.superclasses
                        .iter()
                        .any(|c| c.as_str() == format!("urn:dt:{b}"))
                {
                    subs.insert((a.clone(), b.clone()));
                }
            }
        }
    }
    let excluded = sat
        .excluded()
        .iter()
        .map(|e| format!("{:?} {:?}", e.axiom, e.gap))
        .collect();
    Answer {
        consistent,
        unsat,
        subs,
        excluded,
    }
}

/// One run of `body` from nothing.
fn run(body: &str, o: Opts) -> (Saturation, Answer, Stats) {
    let ax = axioms(body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let mut sat = fresh(o);
    let out = sat.saturate(&all, None, &limits(o)).unwrap();
    let a = answer(&sat, out.consistent, &classes(body));
    (sat, a, out.stats)
}

/// The answer of a run before data attempts.
fn baseline(body: &str) -> Answer {
    run(
        body,
        Opts {
            no_probe: true,
            ..Opts::default()
        },
    )
    .1
}

fn holds(a: &Answer, sub: &str, sup: &str) -> bool {
    a.unsat.contains(sub) || a.subs.contains(&(sub.to_string(), sup.to_string()))
}

const UNION: &str = "SubClassOf(:X ObjectUnionOf(:Y :Z))";
const NESTED_PATTERN: &str = r#"SubClassOf(:P ObjectUnionOf(:B DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "a*"))))"#;

fn assert_pattern_decline(sat: &Saturation) {
    assert!(!sat.dl_data_last);
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|why| why.starts_with("Tier D leaves out axiom ")),
        "{:?}",
        sat.dl_data_why
    );
    assert_eq!(sat.dl_data_wired, 0);
}

#[test]
fn functional_data_properties_no_longer_keep_tier_d_from_object_unions() {
    let body = "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)";
    let (sat, a, stats) = run(body, Opts::default());
    assert!(sat.dl_data_last, "the answer comes from the data attempt");
    assert!(sat.dl_data_why.is_none());
    assert_eq!(stats.tier, Tier::Disjunctive);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "D"));
    // before data attempts the Horn rules took the run and left the union out
    let b = baseline(body);
    assert!(!holds(&b, "A", "D"));
    assert!(!b.excluded.is_empty());
}

/// The default counts (roadmap item 896), and a run with no axiom that needs counting is
/// a run without counting, so it keeps the data attempt as `counting: false` does. A
/// maximum inside the filler of a minimum of zero is no such axiom, since the
/// normalization reads that minimum as `⊤` and never reads its filler. Neither is a
/// maximum among disjoint classes, which the normalization reads in negative positions
/// only, though the check of the Horn share still refuses the attempt for such an axiom
/// with or without counting. Nor is a minimum above one that a disjointness never reads,
/// since a class that occurs twice is read as `X ⊑ ⊥` and leaves the minimum the only
/// class that occurs once.
#[test]
fn the_default_of_counting_keeps_the_attempt_without_an_axiom_that_counts() {
    let union = "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)";
    let ignored = "SubClassOf(:X ObjectSomeValuesFrom(:s \
         ObjectMinCardinality(0 :r ObjectMaxCardinality(2 :t :Y))))";
    let disjoint = "DisjointClasses(:X ObjectMaxCardinality(2 :t :Y))";
    let skipped = "DisjointClasses(:X :X ObjectMinCardinality(2 :r :Y))";
    match &axioms(skipped)[..] {
        [AxiomKind::DisjointClasses(cs)] => assert_eq!(cs.len(), 3, "{skipped}"),
        other => panic!("{skipped}: {other:?}"),
    }
    for body in [
        union.to_string(),
        format!("{union}\n{ignored}"),
        format!("{union}\n{skipped}"),
    ] {
        let ax = axioms(&body);
        let all: Vec<&AxiomKind> = ax.iter().collect();
        let mut answers = Vec::new();
        for counting in [true, false] {
            let mut sat = fresh(Opts::default());
            let l = Limits {
                counting,
                ..limits(Opts::default())
            };
            let out = sat.saturate(&all, None, &l).unwrap();
            assert!(
                sat.dl_data_last,
                "counting {counting}: the data attempt answers {body}"
            );
            assert!(sat.dl_data_why.is_none(), "counting {counting}: {body}");
            answers.push(answer(&sat, out.consistent, &classes(&body)));
        }
        assert!(holds(&answers[0], "A", "D"), "{body}");
        assert!(answers[0].excluded.is_empty(), "{:?}", answers[0].excluded);
        assert_eq!(answers[0], answers[1], "{body}");
        if body.contains(skipped) {
            assert!(answers[0].unsat.contains("X"), "{:?}", answers[0].unsat);
        }
    }
    for one in [ignored, disjoint, skipped] {
        let ax = axioms(one);
        assert!(!counts(&ax[0], false), "{one}");
    }
    for one in [ignored, skipped] {
        assert!(!counts(&axioms(one)[0], true), "{one}");
    }
    // the operands that the normalization does read still count
    for one in [
        "DisjointClasses(:X :Z ObjectMinCardinality(2 :r :Y))",
        "DisjointClasses(:X ObjectMinCardinality(2 :r :Y) ObjectMinCardinality(2 :r :Y))",
        "DisjointClasses(:Z ObjectMinCardinality(2 :r :Y))",
        "DisjointClasses(:A :Z ObjectMinCardinality(2 :r :Y) :W)",
        // the minimum sorts first, and its answer waits for the second class that occurs once
        "DisjointClasses(ObjectMinCardinality(2 :r :Y) ObjectMaxCardinality(1 :t :Z))",
        "DisjointUnion(:U :X :X ObjectMaxCardinality(2 :t :Y))",
        "DisjointUnion(:U :X ObjectMaxCardinality(2 :t :Y))",
        "EquivalentClasses(:X ObjectMaxCardinality(2 :t :Y))",
    ] {
        assert!(counts(&axioms(one)[0], false), "{one}");
    }
    // a repeated class of a disjoint union is read as `X ⊑ ⊥` only, and an equivalence of
    // one class reads nothing, nor does a minimum that sorts first and stays the only class
    // that occurs once beside a repeated one
    for one in [
        "DisjointClasses(ObjectMinCardinality(2 :r :Y) \
         ObjectMaxCardinality(1 :t :Z) ObjectMaxCardinality(1 :t :Z))",
        "DisjointUnion(:U :X ObjectMaxCardinality(2 :t :Y) ObjectMaxCardinality(2 :t :Y))",
        "EquivalentClasses(ObjectMaxCardinality(2 :t :Y) ObjectMaxCardinality(2 :t :Y))",
    ] {
        assert!(!counts(&axioms(one)[0], false), "{one}");
    }
}

/// Whether an axiom needs counting, with a stop check that never stops.
fn counts(ax: &AxiomKind, rooted: bool) -> bool {
    dl_norm::axiom_counts(ax, rooted, false, &|| false).expect("no stop")
}

/// The test that an axiom needs counting reads the operands of a disjointness in one pass
/// and calls its stop check inside one wide axiom, both while it reads distinct operands
/// and while it compares two large repeated ones, so a stop ends it there (roadmap item
/// 896). The data probe and the normalization of Tier D call it outside the bounds of the
/// top-case planner.
#[test]
fn the_counting_test_stops_inside_a_wide_disjointness() {
    use ClassExpression as C;
    use std::cell::Cell;
    let named = |i: usize| C::Class(Class::new(format!("urn:dt:C{i}")));
    let wide: Multiset<ClassExpression> = (0..20_000).map(named).collect();
    let repeat = |c: C| -> Multiset<ClassExpression> { [c.clone(), c].into_iter().collect() };
    let big = C::ObjectIntersectionOf((0..20_000).map(named).collect());
    // `(≥2 r.⊤) ⊓ (C0 ⊔ … ⊔ C19999)`, whose minimum the selector reads in a few nodes
    // and whose comparison with itself reads every class of the union
    let min = C::ObjectMinCardinality(2, ObjectProperty::new("urn:dt:r").into(), None);
    let early = C::ObjectIntersectionOf(
        [
            C::ObjectIntersectionOf([min].into()),
            C::ObjectUnionOf((0..20_000).map(named).collect()),
        ]
        .into(),
    );
    let cases = [
        (AxiomKind::DisjointClasses(wide.clone()), false),
        (
            AxiomKind::DisjointUnion(Class::new("urn:dt:U"), wide),
            false,
        ),
        (AxiomKind::DisjointClasses(repeat(big)), false),
        (AxiomKind::DisjointClasses(repeat(early)), true),
    ];
    for (i, (ax, expected)) in cases.iter().enumerate() {
        for rooted in [false, true] {
            let calls = Cell::new(0usize);
            let never = || {
                calls.set(calls.get() + 1);
                false
            };
            assert_eq!(
                dl_norm::axiom_counts(ax, rooted, false, &never),
                Ok(*expected),
                "case {i}"
            );
            assert!(calls.get() >= 10, "case {i}: {} stop checks", calls.get());
            let calls = Cell::new(0usize);
            let now = || {
                calls.set(calls.get() + 1);
                true
            };
            assert_eq!(
                dl_norm::axiom_counts(ax, rooted, false, &now),
                Err(super::index::Halt::Stopped),
                "case {i}"
            );
            assert_eq!(calls.get(), 1, "case {i}");
        }
    }
    // the check is shared across the axioms of a probe
    let few: Vec<AxiomKind> = axioms("SubClassOf(:A :B)\nDisjointClasses(:X :Y)");
    let calls = Cell::new(0usize);
    let never = || {
        calls.set(calls.get() + 1);
        false
    };
    assert_eq!(
        dl_norm::any_counts(few.iter(), false, false, &never),
        Ok(false)
    );
    assert_eq!(calls.get(), 0);
}

#[test]
fn two_values_of_a_functional_property_in_disjunctions_give_the_other_disjuncts() {
    // A ⊑ B ⊔ d=1, A ⊑ C ⊔ d=2 and d functional give A ⊑ B ⊔ C, so A ⊑ E
    let premises = "SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)";
    let body = format!("FunctionalDataProperty(:d)\n{premises}");
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "E"));
    // without the functionality there is a model of A with both values and neither B nor C
    let (sat, a, _) = run(premises, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(!holds(&a, "A", "E"));
    assert!(!a.unsat.contains("A"));
}

#[test]
fn a_universal_meets_the_value_of_a_successor() {
    // the spec's first example: the successor of A holds d=1 and d=2 with d functional
    let body = format!(
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:A ObjectAllValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:B DataHasValue(:d \"2\"^^xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(a.unsat.contains("A"));
    assert!(!a.unsat.contains("B"));
}

#[test]
fn a_boolean_value_is_true_or_false() {
    let body = format!(
        "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n\
         SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :B)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "B"));
    // one value alone covers nothing
    let body = format!(
        "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(!holds(&a, "A", "B"));
}

#[test]
fn a_cover_inside_a_negative_existential_reaches_its_filler() {
    // the atoms occur only in the fillers of existential restrictions on the left, which
    // the registered body atoms must reach as the run with every atom a body atom does
    let body = format!(
        "SubClassOf(:A ObjectSomeValuesFrom(:r DataSomeValuesFrom(:d xsd:boolean)))\n\
         SubClassOf(ObjectSomeValuesFrom(:r DataHasValue(:d \"true\"^^xsd:boolean)) :B)\n\
         SubClassOf(ObjectSomeValuesFrom(:r DataHasValue(:d \"false\"^^xsd:boolean)) :B)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(holds(&a, "A", "B"));
    let (sat, all, _) = run(
        &body,
        Opts {
            all_body: true,
            ..Opts::default()
        },
    );
    assert!(sat.dl_data_last);
    assert_eq!(a, all);
}

#[test]
fn the_registered_body_atoms_answer_as_every_atom_does() {
    let bodies = [
        format!(
            "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
             SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n\
             SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :B)\n{UNION}"
        ),
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)"
            .to_string(),
        format!(
            "DataPropertyRange(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer xsd:maxInclusive \"1\"^^xsd:integer))\n\
             SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
             SubClassOf(DataHasValue(:d \"0\"^^xsd:integer) :B)\n\
             SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) :C)\n\
             SubClassOf(:B :E)\n\
             SubClassOf(:C :E)\n{UNION}"
        ),
        format!(
            "SubClassOf(:A DataAllValuesFrom(:d xsd:boolean))\n\
             SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
             SubClassOf(DataSomeValuesFrom(:d rdfs:Literal) :B)\n{UNION}"
        ),
    ];
    for body in &bodies {
        let (sat, reg, _) = run(body, Opts::default());
        assert!(sat.dl_data_last, "{body}");
        let (_, all, _) = run(
            body,
            Opts {
                all_body: true,
                ..Opts::default()
            },
        );
        assert_eq!(reg, all, "{body}");
        let (_, four, _) = run(
            body,
            Opts {
                threads: 4,
                ..Opts::default()
            },
        );
        assert_eq!(reg, four, "{body}");
    }
}

#[test]
fn a_range_and_a_cover_of_its_values() {
    let body = format!(
        "DataPropertyRange(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer xsd:maxInclusive \"1\"^^xsd:integer))\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
         SubClassOf(DataHasValue(:d \"0\"^^xsd:integer) :B)\n\
         SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) :C)\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "E"));
    assert!(!holds(&a, "A", "B"));
}

#[test]
fn a_minimum_past_the_values_of_its_range_is_empty() {
    let body = format!(
        "SubClassOf(:A DataMinCardinality(3 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer xsd:maxInclusive \"2\"^^xsd:integer)))\n\
         SubClassOf(:B DataMinCardinality(2 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer xsd:maxInclusive \"2\"^^xsd:integer)))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(a.unsat.contains("A"));
    assert!(!a.unsat.contains("B"));
}

#[test]
fn a_value_counts_for_the_properties_above_it() {
    let body = format!(
        "SubDataPropertyOf(:d :e)\n\
         FunctionalDataProperty(:e)\n\
         SubClassOf(:A DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:A DataHasValue(:e \"2\"^^xsd:integer))\n\
         SubClassOf(:B DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:B DataHasValue(:e \"1\"^^xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(a.unsat.contains("A"));
    assert!(!a.unsat.contains("B"));
}

#[test]
fn a_data_property_domain_with_a_union_is_taken() {
    let body = "DataPropertyDomain(:d ObjectUnionOf(:B :C))\n\
         DataPropertyRange(:d xsd:boolean)\n\
         SubClassOf(:A DataHasValue(:d \"true\"^^xsd:boolean))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)";
    let (sat, a, stats) = run(body, Opts::default());
    assert!(sat.dl_data_last);
    assert_eq!(stats.tier, Tier::Disjunctive);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "E"));
}

/// A universal, a maximum and an exact cardinality on the left are taken through their
/// duals (roadmap item 1388): `∀d.R ⊑ C` as `⊤ ⊑ C ⊔ ∃d.¬R`, `≤n d.R ⊑ C` as
/// `⊤ ⊑ C ⊔ ≥(n+1) d.R` and `=n d.R ⊑ C` as `≥n d.R ⊑ C ⊔ ≥(n+1) d.R`.
#[test]
fn universals_maximums_and_exact_cardinalities_on_the_left_are_taken() {
    let one = |v: &str| format!("DataOneOf(\"{v}\"^^xsd:boolean)");
    let body = format!(
        "SubClassOf(DataAllValuesFrom(:d xsd:boolean) :C)\n\
         SubClassOf(:A DataAllValuesFrom(:d {}))\n\
         SubClassOf(DataAllValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"5\"^^xsd:integer)) :Big)\n\
         SubClassOf(:G DataAllValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"7\"^^xsd:integer)))\n\
         SubClassOf(:H DataSomeValuesFrom(:d xsd:integer))\n\
         SubClassOf(DataMaxCardinality(2 :e xsd:integer) :M)\n\
         SubClassOf(:B DataMaxCardinality(1 :e xsd:integer))\n\
         SubClassOf(DataExactCardinality(1 :f xsd:boolean) :X1)\n\
         SubClassOf(:K DataHasValue(:f \"true\"^^xsd:boolean))\n\
         SubClassOf(:K DataAllValuesFrom(:f {}))\n\
         SubClassOf(DataExactCardinality(0 :f xsd:integer) :Z0)\n\
         SubClassOf(:N DataAllValuesFrom(:f DataComplementOf(xsd:integer)))\n{UNION}",
        one("true"),
        one("true"),
    );
    let (sat, a, stats) = run(&body, Opts::default());
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert_eq!(stats.tier, Tier::Disjunctive);
    // ∀d.{true} lies within ∀d.xsd:boolean, and ∀d.[≥7] within ∀d.[≥5]
    assert!(holds(&a, "A", "C") && holds(&a, "G", "Big"), "{a:?}");
    // an existential leaves a universal open
    assert!(!holds(&a, "H", "Big") && !holds(&a, "H", "C"), "{a:?}");
    // at most one integer is at most two
    assert!(holds(&a, "B", "M") && !holds(&a, "H", "M"), "{a:?}");
    // exactly the one boolean value true, and no integer value at all
    assert!(
        holds(&a, "K", "X1") && holds(&a, "N", "Z0") && !holds(&a, "H", "Z0"),
        "{a:?}"
    );
    // the values of K are the one value true, so it has no integer value either
    assert!(holds(&a, "K", "Z0") && !holds(&a, "A", "X1"), "{a:?}");
}

#[test]
fn an_exact_cardinality_on_the_left_is_taken() {
    let body = format!("SubClassOf(DataExactCardinality(1 :d) :C)\n{UNION}");
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
}

/// A data restriction over several properties is left out by the attempt's
/// normalization. In an axiom outside OWL 2 EL the probe's scan finds it and asks for no
/// attempt (roadmap item 1387), and in one that the EL normalization uses in part the
/// attempt declines after that normalization; either answers as the run without it.
#[test]
fn a_restriction_over_several_properties_asks_for_no_attempt() {
    for (body, asks) in [
        (
            format!(
                "SubClassOf(:Q ObjectUnionOf(:B DataSomeValuesFrom(:d :e xsd:integer)))\n\
                 SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
            ),
            false,
        ),
        (
            format!(
                "SubClassOf(DataSomeValuesFrom(:d :e xsd:integer) :C)\n\
                 SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
            ),
            true,
        ),
    ] {
        let (sat, a, _) = run(&body, Opts::default());
        assert!(!sat.dl_data_last, "{body}");
        assert_eq!(
            sat.dl_data_why.is_some(),
            asks,
            "{body}: {:?}",
            sat.dl_data_why
        );
        assert_eq!(a, baseline(&body), "{body}");
    }
}

#[test]
fn counting_object_axioms_keep_the_horn_rules() {
    // a functional object property, which Tier D without counting leaves out
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert!(sat.dl_data_why.is_none(), "the probe asks for no attempt");
    assert_eq!(a, baseline(&body));
    // a nested data restriction beside a maximum in a positive position: the Horn rules
    // take the axiom, so the accepted axioms are those of the run without the attempt
    let body = format!(
        "SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) ObjectMaxCardinality(1 :r))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert!(sat.dl_data_why.is_none());
    assert_eq!(a, baseline(&body));
}

/// Runs `body`, then each edit in turn on the same saturation, and compares every answer
/// with a fresh run of the same axioms, with the attempt and without it.
fn edits(body: &str, o: Opts, steps: &[(&[&str], &[&str])]) -> Vec<(bool, Option<String>)> {
    let mut held = axioms(body);
    let mut sat = fresh(o);
    let all: Vec<&AxiomKind> = held.iter().collect();
    let out = sat.saturate(&all, None, &limits(o)).unwrap();
    let mut text = body.to_string();
    let names = classes(body);
    let first = answer(&sat, out.consistent, &names);
    if !sat.dl_data_last {
        assert_eq!(first, baseline(&text), "first run, as the baseline");
    }
    let mut seen = vec![(sat.dl_data_last, sat.dl_data_why.clone())];
    for (added, removed) in steps {
        let add: Vec<AxiomKind> = added.iter().flat_map(|a| axioms(a)).collect();
        let rem: Vec<AxiomKind> = removed.iter().flat_map(|a| axioms(a)).collect();
        for r in &rem {
            let i = held.iter().position(|k| k == r).expect("a held axiom");
            held.remove(i);
        }
        held.extend(add.iter().cloned());
        for r in *removed {
            text = text.replacen(r, "", 1);
        }
        for a in *added {
            text.push('\n');
            text.push_str(a);
        }
        let all: Vec<&AxiomKind> = held.iter().collect();
        let add_refs: Vec<&AxiomKind> = add.iter().collect();
        let rem_refs: Vec<&AxiomKind> = rem.iter().collect();
        sat.dl_data_why = None;
        let out = sat
            .saturate(
                &all,
                Some(Changes {
                    added: &add_refs,
                    removed: &rem_refs,
                }),
                &limits(o),
            )
            .unwrap();
        let got = answer(&sat, out.consistent, &names);
        let (_, again, _) = run(&text, o);
        assert_eq!(got, again, "after an edit, as a fresh run: {text}");
        // a run whose attempt declines answers as a run without it
        if !sat.dl_data_last {
            assert_eq!(
                got,
                baseline(&text),
                "after an edit, as the baseline: {text}"
            );
        }
        seen.push((sat.dl_data_last, sat.dl_data_why.clone()));
    }
    seen
}

#[test]
fn a_decline_at_the_cap_after_a_valid_clause_answers_as_the_run_without_the_attempt() {
    let _eager = EagerOnly::new();
    // the component of :d has one atom, whose conflict is a clause, and the one of :e has
    // four values of a functional property, whose pairs pass the cap before its clauses
    // are in
    let empty = "SubClassOf(:A DataMinCardinality(3 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer xsd:maxInclusive \"2\"^^xsd:integer)))";
    let body = format!(
        "{empty}\n\
         FunctionalDataProperty(:e)\n\
         SubClassOf(:B1 DataHasValue(:e \"1\"^^xsd:integer))\n\
         SubClassOf(:B2 DataHasValue(:e \"2\"^^xsd:integer))\n\
         SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))\n\
         SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))\n{UNION}"
    );
    let o = Opts {
        cap: Some(8),
        ..Opts::default()
    };
    let seen = edits(
        &body,
        o,
        &[
            // two atoms of :e stay under the cap, so the attempt takes the run
            (
                &[],
                &[
                    "SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))",
                    "SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))",
                ],
            ),
            // the datatype axiom goes, and the attempt takes the rest
            (&[], &[empty]),
            // a fourth atom of :e again passes the cap
            (
                &[
                    "SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))",
                    "SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))",
                ],
                &[],
            ),
        ],
    );
    assert!(!seen[0].0);
    assert!(
        seen[0].1.as_deref().is_some_and(|w| w.contains("Cap")),
        "{seen:?}"
    );
    assert!(seen[1].0, "{seen:?}");
    assert!(seen[2].0, "{seen:?}");
    assert!(!seen[3].0, "{seen:?}");
}

#[test]
fn a_standalone_pattern_preserves_supported_datatype_entailments() {
    let pattern = r#"SubClassOf(:Pattern DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "[A-Z]")))"#;
    let numeric = r#"
        SubClassOf(:Source ObjectUnionOf(
            DataSomeValuesFrom(:d DatatypeRestriction(xsd:float xsd:minInclusive "0.0"^^xsd:float))
            DataSomeValuesFrom(:d DatatypeRestriction(xsd:double xsd:minInclusive "0.0"^^xsd:double))))
        SubClassOf(DataSomeValuesFrom(:d DataUnionOf(xsd:float xsd:double)) :Target)
        SubClassOf(:Other DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer)))
        SubClassOf(:ObjectSource ObjectUnionOf(:Left :Right))
        SubClassOf(:Left :ObjectTarget)
        SubClassOf(:Right :ObjectTarget)
    "#;
    let opts = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let (control, expected, _) = run(numeric, opts);
    assert!(control.dl_data_last);
    assert!(control.excluded().is_empty());
    assert!(holds(&expected, "Source", "Target"));

    let (sat, got, _) = run(&format!("{pattern}\n{numeric}"), opts);
    assert!(got.consistent);
    assert!(holds(&got, "ObjectSource", "ObjectTarget"));
    assert!(
        holds(&got, "Source", "Target"),
        "standalone pattern discarded supported datatype entailments: {got:?}"
    );
    assert!(sat.dl_data_last);
    let [refused] = sat.excluded() else {
        panic!("expected exactly the pattern exclusion: {:?}", got.excluded);
    };
    assert_eq!(refused.axiom, axioms(pattern)[0]);
    assert!(matches!(refused.gap, Gap::Outside { .. }));

    let float_only = numeric.replace("DataUnionOf(xsd:float xsd:double)", "xsd:float");
    let (sat, got, _) = run(&format!("{pattern}\n{float_only}"), opts);
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert_eq!(
        sat.excluded(),
        [profile_exclusion(axioms(pattern).remove(0))]
    );
    assert!(got.consistent && !got.unsat.contains("Source"));
    assert!(!holds(&got, "Source", "Target"));
    assert!(holds(&got, "ObjectSource", "ObjectTarget"));
}

const STANDALONE_PATTERN: &str =
    r#"SubClassOf(:P DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "a*")))"#;

fn profile_exclusion(axiom: AxiomKind) -> Excluded {
    let why = el_break(&axiom).expect("out-of-profile axiom");
    Excluded {
        axiom,
        gap: Gap::Outside {
            rule: why.rule.to_owned(),
            message: why.message,
        },
    }
}

#[test]
fn the_standalone_pattern_preserves_functional_and_boolean_proofs_without_counting() {
    let functional = r#"
        FunctionalDataProperty(:d)
        SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d "1"^^xsd:integer)))
        SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d "2"^^xsd:integer)))
        SubClassOf(:B :E)
        SubClassOf(:C :E)
    "#;
    let boolean = r#"
        SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))
        SubClassOf(DataHasValue(:d "true"^^xsd:boolean) :B)
        SubClassOf(DataHasValue(:d "false"^^xsd:boolean) :B)
    "#;
    let expected = profile_exclusion(axioms(STANDALONE_PATTERN).remove(0));
    for (premises, target) in [(functional, "E"), (boolean, "B")] {
        let body = format!("{STANDALONE_PATTERN}\n{premises}\n{UNION}");
        let (sat, answer, _) = run(&body, Opts::default());
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        assert_eq!(sat.dl_data_wired, 1);
        assert_eq!(sat.excluded(), std::slice::from_ref(&expected));
        assert!(!answer.unsat.contains("A"));
        assert!(holds(&answer, "A", target), "{answer:?}");
    }
}

#[test]
fn only_whole_named_string_pattern_axioms_are_selected_out() {
    let eligible = |body: &str| isolated_string_pattern(&axioms(body)[0]);
    assert!(eligible(STANDALONE_PATTERN));
    let typed = STANDALONE_PATTERN.replace("\"a*\"", "\"a*\"^^xsd:string");
    assert!(eligible(&typed));
    for body in [
        STANDALONE_PATTERN.replace(":P ", "owl:Thing "),
        STANDALONE_PATTERN.replace(":P ", "owl:Nothing "),
        STANDALONE_PATTERN.replace(":d ", "owl:topDataProperty "),
        STANDALONE_PATTERN.replace(":d ", "owl:bottomDataProperty "),
        STANDALONE_PATTERN.replace(":d ", ":d :e "),
        STANDALONE_PATTERN.replace("xsd:string", "xsd:integer"),
        STANDALONE_PATTERN.replace("xsd:string", ":Alias"),
        STANDALONE_PATTERN.replace("xsd:pattern", ":pattern"),
        STANDALONE_PATTERN.replace("\"a*\"", "\"a*\"@en"),
        STANDALONE_PATTERN.replace("\"a*\"", "\"1\"^^xsd:integer"),
        STANDALONE_PATTERN.replace("\"a*\"", "\"a*\" xsd:minLength \"1\"^^xsd:integer"),
        STANDALONE_PATTERN.replace("SubClassOf", "EquivalentClasses"),
        NESTED_PATTERN.to_owned(),
        r#"SubClassOf(DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "a*")) :P)"#
            .to_owned(),
        r#"SubClassOf(:P ObjectIntersectionOf(:B DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "a*"))))"#
            .to_owned(),
    ] {
        assert!(!eligible(&body), "{body}");
    }
}

fn build_data_attempt(
    sat: &mut Saturation,
    all: &[&AxiomKind],
    l: &Limits,
) -> Result<(Axioms, Index, usize, OutsideEl, usize), Error> {
    let outside = all
        .iter()
        .enumerate()
        .filter_map(|(i, k)| el_break(k).map(|why| (i, (why.rule.to_owned(), why.message))))
        .collect();
    sat.dl_data = DataMode::Attempt;
    sat.build(
        all,
        &outside,
        None,
        1,
        0,
        0,
        l,
        AttemptProvenance::Ineligible,
    )
}

#[test]
fn the_selection_preserves_atoms_clauses_and_original_candidate_ordinals() {
    let declarations = axioms(
        "Declaration(Class(:A)) Declaration(Class(:C)) Declaration(Class(:L))
         Declaration(Class(:M)) Declaration(Class(:R)) Declaration(Class(:T))
         Declaration(Class(:Z))",
    );
    let retained = axioms(
        r#"
        FunctionalDataProperty(:d)
        SubClassOf(:C ObjectUnionOf(:L DataHasValue(:d "1"^^xsd:integer)))
        SubClassOf(:T ObjectUnionOf(:R DataHasValue(:d "2"^^xsd:integer)))
        SubClassOf(DataHasValue(:d "1"^^xsd:integer) :L)
        "#,
    );
    let skipped: Vec<_> = ["A", "M", "Z"]
        .iter()
        .flat_map(|name| axioms(&STANDALONE_PATTERN.replace(":P", &format!(":{name}"))))
        .collect();
    let expected: Vec<_> = skipped.iter().cloned().map(profile_exclusion).collect();
    let control: Vec<_> = declarations.iter().chain(&retained).collect();
    let mixed: Vec<_> = declarations
        .iter()
        .chain(skipped.iter().rev())
        .chain(retained.iter().rev())
        .chain(&skipped[..1])
        .collect();
    let o = Opts::default();
    let l = limits(o);
    let mut plain = fresh(o);
    let (plain_ax, _, _, plain_shape, _) = build_data_attempt(&mut plain, &control, &l).unwrap();
    let mut projected = fresh(o);
    let (ax, _, _, shape, _) = build_data_attempt(&mut projected, &mixed, &l).unwrap();
    assert_eq!(projected.dl_data_wired, 1);
    assert_eq!(plain_shape.taken, 2);
    assert_eq!(shape.horn, plain_shape.horn + 3);
    assert_eq!(shape.taken, plain_shape.taken);
    assert_eq!(projected.excluded(), expected);
    assert_eq!(projected.interner.nodes, plain.interner.nodes);
    let atoms = &projected.interner.dt.atoms;
    assert!(!atoms.is_empty());
    assert_eq!(atoms, &plain.interner.dt.atoms);
    let ranges = projected.interner.dt.ranges().unwrap();
    let plain_ranges = plain.interner.dt.ranges().unwrap();
    for atom in atoms {
        assert_eq!(ranges.nf(atom.range), plain_ranges.nf(atom.range));
    }
    // With the same signature, the body occurrences and emitted clauses have the same
    // expression IDs, including the implications that the checker adds as subsumptions.
    let as_set = |subs: &[(Ex, Ex)]| subs.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(as_set(&ax.subs), as_set(&plain_ax.subs));
    assert_eq!(ax.dl.unwrap().clauses, plain_ax.dl.unwrap().clauses);
    for key in &skipped {
        assert!(projected.interner.scope_axiom_growth(key).unwrap() > 0);
    }

    let refused = axioms(NESTED_PATTERN).remove(0);
    let mut blocked = mixed.clone();
    blocked.push(&refused);
    let mut sorted: Vec<_> = blocked
        .iter()
        .copied()
        .filter(|k| el_break(k).is_some())
        .collect();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 6);
    let ordinal = sorted.binary_search(&&refused).unwrap();
    assert_eq!(ordinal, 3);
    let mut declined = fresh(o);
    build_data_attempt(&mut declined, &blocked, &l).unwrap();
    assert_pattern_decline(&declined);
    assert_eq!(declined.dl_data_next, Some(DataMode::Off));
    assert_eq!(declined.dl_data_cause, DeclineCause::Other);
    assert_eq!(
        declined.dl_data_why.as_deref(),
        Some("Tier D leaves out axiom 3 of the 6 outside OWL 2 EL")
    );
    assert!(!declined.report_replaced);
    assert!(declined.excluded().is_empty());
}

fn selection_scan_fixture() -> Vec<AxiomKind> {
    use std::fmt::Write as _;
    let mut body =
        format!("{STANDALONE_PATTERN}\nSubClassOf(:B DataSomeValuesFrom(:d xsd:boolean))");
    for i in 0..=DATA_CANDIDATE_POLL_STEP {
        write!(body, "\nSubClassOf(:X{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    // The original vector still holds every duplicate slot after its sort and dedup.
    for _ in 0..3 {
        body.push_str("\nSubClassOf(:X0 ObjectUnionOf(:Y :Z))");
    }
    axioms(&body)
}

#[test]
fn only_the_original_split_input_enters_selection() {
    use std::cell::Cell;
    use std::rc::Rc;

    let o = Opts {
        rooted: true,
        ..Opts::default()
    };
    let original =
        format!("{STANDALONE_PATTERN}\n{UNION}\nSubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))");
    // Exercise the shared entry after branch source assembly.
    for (forked, top_case, extra) in [
        (false, false, ""),
        (true, false, "DifferentIndividuals(:a :b)"),
        (false, true, "SubClassOf(:Replacement :A)"),
    ] {
        let ax = axioms(&format!("{extra}\n{original}"));
        let refs: Vec<_> = ax.iter().collect();
        let mut sat = fresh(o);
        sat.split_cfg = Some(SplitBranchCfg {
            mode: dl_rules::SplitMode::Disabled,
            probe: 0,
            top_probe: 0,
            top_probe_total: false,
            epoch: 1,
            forked,
            top_case,
            orig_individuals: std::sync::Arc::default(),
            neq: Vec::new(),
        });
        let scanned = Rc::new(Cell::new(false));
        let scan_hook = scanned.clone();
        admission_test::with_hook(
            move |point| {
                if matches!(point, admission_test::Point::DataSelectionCount(_)) {
                    scan_hook.set(true);
                }
            },
            || build_data_attempt(&mut sat, &refs, &limits(o)),
        )
        .unwrap();
        assert_eq!(scanned.get(), !forked && !top_case);
        if forked || top_case {
            assert_pattern_decline(&sat);
            assert_eq!(sat.dl_data_next, Some(DataMode::Off));
            assert!(!sat.report_replaced);
        } else {
            assert_eq!(sat.dl_data_wired, 1);
            assert_eq!(
                sat.excluded(),
                [profile_exclusion(axioms(STANDALONE_PATTERN).remove(0))]
            );
        }
    }
}

fn publication_selection_fixture() -> Vec<AxiomKind> {
    use std::fmt::Write as _;

    // The clauses keep a substantial rule buffer live. The distinct tautologies
    // exercise both scan checkpoints and the key table without adding clauses.
    let mut body =
        format!("{STANDALONE_PATTERN}\nSubClassOf(:B DataSomeValuesFrom(:d xsd:boolean))\n");
    for i in 0..32 {
        writeln!(body, "SubClassOf(:Clause{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    for i in 0..1536 {
        writeln!(
            body,
            "SubClassOf(:Tautology{i} ObjectUnionOf(:Tautology{i} :Y))"
        )
        .unwrap();
    }
    // The original reader keeps these slots even after deduplication.
    for _ in 0..3 {
        body.push_str("\nSubClassOf(:Clause0 ObjectUnionOf(:Y :Z))");
    }
    axioms(&body)
}

fn accepted_key_table_allocation(count: usize) -> (usize, usize) {
    // Use the allocator's requested layout as the oracle for the table, independently
    // of the publication estimate and of the box, which this control never allocates.
    let mut keys = FxHashSet::<&AxiomKind>::default();
    let ((), storage) = numeric::tests::measure(|| keys.try_reserve(count).unwrap());
    assert_eq!(storage.alloc_events, 1);
    assert_eq!(storage.realloc_events, 0);
    (keys.capacity(), storage.requested_alloc_bytes)
}

#[test]
fn data_selection_admits_live_storage_before_allocation_and_keeps_the_reservation() {
    use admission_test::{Point, with_hook};
    use numeric::tests::{measure, sample};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let ax = publication_selection_fixture();
    let all: Vec<_> = ax.iter().collect();
    let o = Opts::default();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Pool {
        Off,
        Accept,
        DenyProjection,
    }

    let run = |max_memory: Option<usize>, pool: Pool, cancel_publication: bool| {
        let pool_armed = Arc::new(AtomicBool::new(false));
        let pool_delta = Arc::new(AtomicUsize::new(0));
        let (blocked, observed) = (pool_armed.clone(), pool_delta.clone());
        let charge = (pool != Pool::Off).then(|| -> Arc<dyn Fn(usize) -> bool + Send + Sync> {
            Arc::new(move |more| {
                if blocked.swap(false, Ordering::Relaxed) {
                    observed.store(more, Ordering::Relaxed);
                    return false;
                }
                true
            })
        });
        let cancel_armed = Arc::new(AtomicBool::new(false));
        let cancel_polls = Arc::new(AtomicUsize::new(0));
        let (armed, polls) = (cancel_armed.clone(), cancel_polls.clone());
        let cancelled = cancel_publication.then(|| -> Arc<dyn Fn() -> bool + Send + Sync> {
            Arc::new(move || {
                let cancelled = armed.swap(false, Ordering::Relaxed);
                if cancelled {
                    polls.fetch_add(1, Ordering::Relaxed);
                }
                cancelled
            })
        });
        let l = Limits {
            max_memory,
            charge,
            cancelled,
            ..limits(o)
        };
        let points = Rc::new(RefCell::new(Vec::with_capacity(8)));
        let allocation_checkpoint = Rc::new(Cell::new(None));
        let watched = points.clone();
        let checkpoint = allocation_checkpoint.clone();
        let allocation_events = || {
            let s = sample();
            (s.alloc_events, s.realloc_events)
        };
        let mut sat = fresh(o);
        assert_eq!(sat.merge_extra_bytes(), 0);
        // Keep a real payload on the shared ledger. Interning it as a value would
        // disqualify the checker-backed attempt before the selection scan.
        let (value, opaque) = sat.interner.ranges.literal(&Literal::typed(
            "123456789012345678901234567890123456789012345678901",
            crate::vocab::XSD_INTEGER,
        ));
        assert!(!opaque);
        let ledger = sat.interner.ranges.ledger.clone().unwrap();
        let live = ledger.bytes();
        let (result, measured) = with_hook(
            move |point| {
                match point {
                    Point::DataSelectionReserve { .. } => {
                        if !cancel_publication {
                            checkpoint.set(Some(allocation_events()));
                        }
                        pool_armed.store(pool == Pool::DenyProjection, Ordering::Relaxed);
                    }
                    Point::DataSelectionNormalized { .. } if cancel_publication => {
                        checkpoint.set(Some(allocation_events()));
                    }
                    Point::DataSelectionPublish { .. } if cancel_publication => {
                        cancel_armed.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
                if matches!(
                    point,
                    Point::DataSelectionCount(_)
                        | Point::DataSelectionReserve { .. }
                        | Point::DataSelectionFill(_)
                        | Point::DataSelectionNormalized { .. }
                        | Point::DataSelectionPublish { .. }
                        | Point::DataSelectionDropped { .. }
                ) {
                    watched.borrow_mut().push(point);
                }
            },
            || measure(|| build_data_attempt(&mut sat, &all, &l)),
        );
        assert_eq!(ledger.bytes(), live);
        assert!(Arc::ptr_eq(
            &ledger,
            sat.interner.ranges.ledger.as_ref().unwrap()
        ));
        drop(value);
        assert!(ledger.bytes() < live);
        if result.is_err() {
            assert_eq!(
                Some((measured.alloc_events, measured.realloc_events)),
                allocation_checkpoint.get(),
                "allocated after the last successful admission"
            );
            assert_eq!(sat.dl_data_wired, 0);
            assert!(!sat.report_replaced);
            assert!(sat.excluded().is_empty());
        }
        assert_eq!(
            cancel_polls.load(Ordering::Relaxed),
            usize::from(cancel_publication),
            "the publication reserve must consume the one-shot cancellation"
        );
        (
            sat,
            points.take(),
            result,
            pool_delta.load(Ordering::Relaxed),
        )
    };

    let successful = |max_memory, pool| {
        let (sat, points, result, _) = run(max_memory, pool, false);
        let (ax, _, peak, shape, _) = result.unwrap();
        assert_eq!(sat.dl_data_wired, 1, "{:?}", sat.dl_data_why);
        assert_eq!(shape.taken, 32 + 1536 + 1);
        assert!(ax.dl.unwrap().clauses.len() >= 32);
        let [
            Point::DataSelectionCount(0),
            Point::DataSelectionCount(DATA_CANDIDATE_POLL_STEP),
            Point::DataSelectionReserve {
                base,
                scratch: 0,
                ledger,
                peak: projection_peak,
                original,
                selected,
            },
            Point::DataSelectionFill(0),
            Point::DataSelectionFill(DATA_CANDIDATE_POLL_STEP),
            Point::DataSelectionNormalized {
                held,
                interner,
                axioms,
                chain_ranges,
                original: norm_original,
                base: norm_base,
                scratch: norm_scratch,
                pair,
                pair_scratch,
                ledger: norm_ledger,
                peak: norm_peak,
                rules,
                flags,
            },
            Point::DataSelectionPublish {
                base: key_base,
                scratch: key_scratch,
                ledger: key_ledger,
                peak: key_peak,
                bytes,
            },
            Point::DataSelectionDropped { scratch: 0 },
        ] = points[..]
        else {
            panic!("unexpected selection events: {points:?}");
        };
        let slot = std::mem::size_of::<&AxiomKind>();
        assert_eq!(selected, shape.taken * slot);
        assert_eq!(original, selected + 4 * slot);
        assert_eq!(flags, shape.taken * std::mem::size_of::<bool>());
        assert!(rules > 1024);
        assert!(ledger > 64);
        assert_eq!(norm_ledger, ledger);
        assert_eq!(norm_original, original);
        // The fresh build has no kept contexts or merge storage. Its floor is the
        // held input diagnostics. Use the interner after all scope growth.
        assert_eq!(
            norm_base,
            held + interner + axioms + chain_ranges + norm_original + rules + flags,
            "exact live baseline at normalization return"
        );
        assert_eq!(norm_scratch, selected);
        assert_eq!(pair.is_some(), max_memory.is_some() || pool != Pool::Off);
        if let Some(pair) = pair {
            assert!(pair >= original);
            assert!(pair_scratch >= selected + flags + rules);
        } else {
            assert_eq!(pair_scratch, selected);
        }
        assert!(norm_peak >= norm_base + norm_scratch + norm_ledger);
        assert_eq!(
            (key_base, key_scratch, key_ledger, key_peak),
            (norm_base, norm_scratch, norm_ledger, norm_peak)
        );
        let (_, table_bytes) = accepted_key_table_allocation(shape.taken);
        assert_eq!(bytes, table_bytes + std::mem::size_of::<dl_norm::DlAx>());
        let projection_need = base + ledger + selected;
        let publication_need = key_base + key_scratch + key_ledger + bytes;
        assert!(peak >= projection_need.max(publication_need).max(norm_peak));
        (projection_need, projection_peak)
    };
    successful(None, Pool::Off);
    let (required, before) = successful(Some(usize::MAX), Pool::Off);
    let (pool_required, pool_before) = successful(None, Pool::Accept);

    let denied_projection = |points: &[Point]| {
        let Some(Point::DataSelectionReserve {
            base,
            scratch,
            ledger,
            peak,
            selected,
            ..
        }) = points.last()
        else {
            panic!("projection refusal did not stop at the reader reservation: {points:?}");
        };
        let used = base + scratch + ledger + selected;
        assert!(used > *peak);
        (used, *peak)
    };
    let cap = required - 1;
    let (_, points, result, _) = run(Some(cap), Pool::Off, false);
    assert_eq!(denied_projection(&points), (required, before));
    assert_eq!(
        result.err(),
        Some(Error::Memory {
            limit: cap,
            used: required
        })
    );

    let (_, points, result, delta) = run(None, Pool::DenyProjection, false);
    assert_eq!(denied_projection(&points), (pool_required, pool_before));
    assert_eq!(
        result.err(),
        Some(Error::Memory {
            limit: usize::MAX,
            used: pool_required
        })
    );
    assert_eq!(delta, pool_required - pool_before);

    let (_, points, result, _) = run(None, Pool::Off, true);
    assert_eq!(result.err(), Some(Error::Cancelled));
    assert!(
        matches!(
            points.as_slice(),
            [
                ..,
                Point::DataSelectionNormalized { .. },
                Point::DataSelectionPublish { .. }
            ]
        ),
        "{points:?}"
    );
}

#[test]
fn accepted_key_publication_refuses_before_allocating() {
    use numeric::tests::{measure, sample};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let ax = publication_selection_fixture();
    let count = 17;
    let keys = &ax[1..count + 2];
    let slot = std::mem::size_of::<&AxiomKind>();
    let original_bytes = keys.len() * slot;
    let selected_bytes = count * slot;
    let (expected_capacity, table_bytes) = accepted_key_table_allocation(count);
    let publication_bytes = table_bytes + std::mem::size_of::<dl_norm::DlAx>();

    for (shortfall, reject_pool) in [(Some(1), false), (None, true), (Some(0), false)] {
        let mut interner = Interner::new();
        let (payload, opaque) = interner.ranges.literal(&Literal::typed(
            "123456789012345678901234567890123456789012345678901",
            crate::vocab::XSD_INTEGER,
        ));
        assert!(!opaque);
        let ledger = interner.ranges.ledger.clone().unwrap();
        let live_payload_bytes = ledger.bytes();
        assert!(live_payload_bytes > 64);
        let live = original_bytes + selected_bytes + live_payload_bytes;
        let required = live + publication_bytes;
        let max_memory = shortfall.map(|n| required - n);
        let exact_fit = max_memory == Some(required);

        let armed = Arc::new(AtomicBool::new(false));
        let delta = Arc::new(AtomicUsize::new(0));
        let (blocked, observed) = (armed.clone(), delta.clone());
        let charge = reject_pool.then(|| -> Arc<dyn Fn(usize) -> bool + Send + Sync> {
            Arc::new(move |more| {
                if blocked.swap(false, Ordering::Relaxed) {
                    observed.store(more, Ordering::Relaxed);
                    return false;
                }
                true
            })
        });
        let first_poll_events = Arc::new(AtomicUsize::new(usize::MAX));
        let first = first_poll_events.clone();
        let cancelled = exact_fit.then(|| -> Arc<dyn Fn() -> bool + Send + Sync> {
            Arc::new(move || {
                let s = sample();
                let _ = first.compare_exchange(
                    usize::MAX,
                    s.alloc_events + s.realloc_events,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
                false
            })
        });
        let l = Limits {
            max_memory,
            charge,
            cancelled,
            ..Limits::default()
        };
        let budget = numeric::Budget::new(&l, 0, Some(ledger.clone()));
        budget.baseline(original_bytes).unwrap();
        let mut original: Vec<&AxiomKind> = Vec::with_capacity(keys.len());
        original.extend(keys);
        let selection = budget.reserve(selected_bytes).unwrap();
        let mut selected = Vec::with_capacity(count);
        selected.extend_from_slice(&original[..count]);
        assert_eq!(
            (vec_bytes(&original), vec_bytes(&selected)),
            (original_bytes, selected_bytes)
        );
        assert_eq!(budget.retained_storage(), (original_bytes, selected_bytes));
        let prior_peak = budget.peak();
        assert_eq!(prior_peak, live);

        let mut taken = FxHashSet::default();
        armed.store(reject_pool, Ordering::Relaxed);
        first_poll_events.store(usize::MAX, Ordering::Relaxed);
        let (result, measured) =
            measure(|| reserve_accepted_data_keys(&budget, &mut taken, selected.len()));

        if exact_fit {
            assert_eq!(first_poll_events.load(Ordering::Relaxed), 0);
            assert_eq!(result, Ok(publication_bytes));
            assert_eq!((measured.alloc_events, measured.realloc_events), (1, 0));
            assert_eq!(measured.requested_alloc_bytes, table_bytes);
            assert_eq!(taken.capacity(), expected_capacity);
            assert_eq!(budget.peak(), required);
            assert_eq!(
                budget.retained_storage(),
                (original_bytes + publication_bytes, selected_bytes)
            );
        } else {
            assert_eq!(
                result,
                Err(Error::Memory {
                    limit: max_memory.unwrap_or(usize::MAX),
                    used: required
                })
            );
            assert_eq!(measured.events, 0);
            assert_eq!(taken.capacity(), 0);
            assert_eq!(budget.peak(), prior_peak);
            assert_eq!(budget.retained_storage(), (original_bytes, selected_bytes));
        }
        assert!(taken.is_empty());
        assert_eq!(
            delta.load(Ordering::Relaxed),
            if reject_pool {
                required - prior_peak
            } else {
                0
            }
        );
        assert_eq!(ledger.bytes(), live_payload_bytes);
        drop(payload);
        assert!(ledger.bytes() < live_payload_bytes);
        drop(selected);
        drop(selection);
        assert_eq!(budget.retained_storage().1, 0);
    }
}

#[test]
fn data_selection_honors_the_first_stop_in_either_scan() {
    use admission_test::{Point, with_hook};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let ax = selection_scan_fixture();
    let all: Vec<_> = ax.iter().collect();
    let o = Opts::default();
    for target in [
        Point::DataSelectionCount(DATA_CANDIDATE_POLL_STEP),
        Point::DataSelectionFill(DATA_CANDIDATE_POLL_STEP),
    ] {
        let armed = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(AtomicUsize::new(0));
        let armed_cb = armed.clone();
        let seen_cb = seen.clone();
        let l = Limits {
            cancelled: Some(Arc::new(move || {
                if armed_cb.swap(false, Ordering::Relaxed) {
                    seen_cb.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
                false
            })),
            ..limits(o)
        };
        let last = Rc::new(Cell::new(None));
        let watch = last.clone();
        let mut sat = fresh(o);
        let result = with_hook(
            move |point| {
                if point == target {
                    armed.store(true, Ordering::Relaxed);
                }
                if matches!(
                    point,
                    Point::DataSelectionCount(_)
                        | Point::DataSelectionReserve { .. }
                        | Point::DataSelectionFill(_)
                        | Point::DataSelectionNormalized { .. }
                ) {
                    watch.set(Some(point));
                }
            },
            || sat.saturate(&all, None, &l),
        );
        assert!(
            matches!(result, Err(Error::Cancelled)),
            "{target:?}: {result:?}"
        );
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        assert_eq!(last.get(), Some(target));
        assert_eq!(sat.dl_data_wired, 0);
        assert!(!sat.report_replaced);
        assert!(sat.excluded().is_empty());
        let recovered = sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(recovered.consistent && sat.dl_data_last);
        assert_eq!(
            sat.excluded(),
            [profile_exclusion(axioms(STANDALONE_PATTERN).remove(0))]
        );
    }
}

#[test]
fn a_range_the_checker_refuses_declines_and_its_removal_lets_the_attempt_take_the_run() {
    let refused = NESTED_PATTERN;
    let body = format!(
        "{refused}\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)"
    );
    assert_pattern_decline(&run(&body, Opts::default()).0);
    let seen = edits(&body, Opts::default(), &[(&[], &[refused])]);
    assert!(!seen[0].0, "{seen:?}");
    assert!(
        seen[0].1.is_some(),
        "the attempt ran and declined: {seen:?}"
    );
    assert!(seen[1].0, "{seen:?}");
}

#[test]
fn a_range_the_checker_refuses_added_and_removed() {
    let refused = NESTED_PATTERN;
    let body = format!(
        "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n\
         SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :B)\n{UNION}"
    );
    assert_pattern_decline(&run(&format!("{body}\n{refused}"), Opts::default()).0);
    let seen = edits(
        &body,
        Opts::default(),
        &[(&[refused], &[]), (&[], &[refused])],
    );
    assert!(seen[0].0, "{seen:?}");
    assert!(!seen[1].0 && seen[1].1.is_some(), "{seen:?}");
    assert!(seen[2].0, "{seen:?}");
}

#[test]
fn a_refused_pattern_union_does_not_prove_its_supported_disjunct() {
    let refused = NESTED_PATTERN.replace(":B", ":UnusedDisjunct");
    let body = format!("{refused}\n{UNION}\nSubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))");
    let (sat, got, _) = run(&body, Opts::default());
    assert_pattern_decline(&sat);
    assert_eq!(got, baseline(&body));
    assert!(got.consistent && !got.unsat.contains("P"));
    assert!(!holds(&got, "P", "UnusedDisjunct"));
}

/// One run of `base` and then of `base` with `add` and without `remove` on the same
/// saturation, with the answer of the edit, its statistics and a fresh run's answer.
fn edit_once(
    base: &str,
    add: &str,
    remove: &str,
    o: Opts,
) -> (Saturation, Answer, Stats, Answer, bool) {
    let held = axioms(base);
    let add_ax = axioms(add);
    let rem_ax = axioms(remove);
    let mut after: Vec<AxiomKind> = held
        .iter()
        .filter(|k| !rem_ax.contains(k))
        .cloned()
        .collect();
    after.extend(add_ax.iter().cloned());
    let held_refs: Vec<&AxiomKind> = held.iter().collect();
    let after_refs: Vec<&AxiomKind> = after.iter().collect();
    let add_refs: Vec<&AxiomKind> = add_ax.iter().collect();
    let rem_refs: Vec<&AxiomKind> = rem_ax.iter().collect();
    let mut sat = fresh(o);
    sat.saturate(&held_refs, None, &limits(o)).unwrap();
    let first_attempt = sat.dl_data_last;
    let out = sat
        .saturate(
            &after_refs,
            Some(Changes {
                added: &add_refs,
                removed: &rem_refs,
            }),
            &limits(o),
        )
        .unwrap();
    let mut names = classes(base);
    names.extend(classes(add));
    names.sort();
    names.dedup();
    let got = answer(&sat, out.consistent, &names);
    let mut again = fresh(o);
    let all: Vec<&AxiomKind> = after.iter().collect();
    let o2 = again.saturate(&all, None, &limits(o)).unwrap();
    let want = answer(&again, o2.consistent, &names);
    (sat, got, out.stats, want, first_attempt)
}

const KEPT_BASE: &str = "SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
     SubClassOf(:Y :U)\n\
     SubClassOf(:Z :U)\n\
     SubClassOf(:A DataHasValue(:d \"1\"^^xsd:int))\n\
     SubClassOf(DataAllValuesFrom(:d DataOneOf(\"1\"^^xsd:int)) :One)\n\
     SubClassOf(:B DataAllValuesFrom(:d DataOneOf(\"1\"^^xsd:int)))";

#[test]
fn shifting_a_pattern_candidate_keeps_the_direct_attempt_and_its_contexts() {
    let neutral = "SubClassOf(:Before ObjectUnionOf(:Y :Z))";
    let base = format!("{KEPT_BASE}\n{STANDALONE_PATTERN}");
    let with_neutral = format!("{base}\n{neutral}");
    let edit = axioms(neutral).remove(0);
    let pattern = axioms(STANDALONE_PATTERN).remove(0);
    assert!(tier_neutral(&edit) && el_break(&edit).is_some());
    assert!(edit < pattern);
    for (before, added, removed) in [
        (base.as_str(), neutral, ""),
        (with_neutral.as_str(), "", neutral),
    ] {
        let (sat, got, stats, want, first) = edit_once(before, added, removed, Opts::default());
        assert!(first);
        assert!(
            sat.dl_data_last && sat.dl_data_kept,
            "{:?}",
            sat.dl_data_why
        );
        assert_eq!(sat.dl_data_wired, 2);
        assert!(stats.incremental, "{added} {removed}");
        assert_eq!(got, want);
        assert!(holds(&got, "B", "One"));
        assert_eq!(sat.excluded(), [profile_exclusion(pattern.clone())]);
    }
}

/// An edit whose axioms are all neutral to the tier leaves the checker components and
/// their clauses as they were, so the attempt keeps its contexts and answers as a fresh
/// run (roadmap item 1387).
#[test]
fn a_data_attempt_keeps_its_contexts_across_an_edit_neutral_to_the_tier() {
    for (add, remove) in [
        ("SubClassOf(:W :V)", ""),
        ("SubClassOf(:B :W)\nSubClassOf(:W ObjectUnionOf(:Y :Z))", ""),
        ("", "SubClassOf(:Y :U)"),
    ] {
        let (sat, got, stats, want, first) = edit_once(KEPT_BASE, add, remove, Opts::default());
        assert!(first, "the first run takes the attempt");
        assert!(sat.dl_data_last, "{add} {remove}: {:?}", sat.dl_data_why);
        assert!(stats.incremental, "{add} {remove}: the contexts are kept");
        assert_eq!(got, want, "{add} {remove}");
        assert!(got.excluded.is_empty(), "{:?}", got.excluded);
        assert!(holds(&got, "B", "One"), "{got:?}");
    }
    // a chain of such edits keeps them each time
    let (_, got, stats, want, _) = edit_once(
        &format!("{KEPT_BASE}\nSubClassOf(:W :V)"),
        "SubClassOf(:V :Q)",
        "SubClassOf(:W :V)",
        Opts::default(),
    );
    assert!(stats.incremental);
    assert_eq!(got, want);
}

/// A decline in a component's clauses rests on the data axioms alone, so an edit whose
/// axioms are all neutral to the tier runs the pass without the attempt again, whether it
/// adds or removes axioms, and answers as a fresh run. An edit inside OWL 2 EL keeps that
/// pass's contexts (roadmap item 1387).
#[test]
fn a_component_decline_keeps_the_pass_without_the_attempt_across_neutral_edits() {
    let _eager = EagerOnly::new();
    let body = format!(
        "FunctionalDataProperty(:e)\n\
         SubClassOf(:B1 DataHasValue(:e \"1\"^^xsd:integer))\n\
         SubClassOf(:B2 DataHasValue(:e \"2\"^^xsd:integer))\n\
         SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))\n\
         SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))\n\
         SubClassOf(:K :L)\n\
         SubClassOf(:Y :U)\n{UNION}"
    );
    let o = Opts {
        cap: Some(8),
        ..Opts::default()
    };
    for (add, remove, kept) in [
        ("SubClassOf(:M :L)", "", true),
        ("", "SubClassOf(:K :L)", true),
        (
            "SubClassOf(:W ObjectUnionOf(:Y :Z))",
            "SubClassOf(:Y :U)",
            false,
        ),
    ] {
        let (sat, got, stats, want, first) = edit_once(&body, add, remove, o);
        assert!(!first, "the first attempt declines");
        assert!(
            sat.dl_data_why
                .as_deref()
                .is_some_and(|w| w.contains("Cap")),
            "{:?}",
            sat.dl_data_why
        );
        assert!(!sat.dl_data_last, "{add} {remove}: no attempt");
        assert_eq!(got, want, "{add} {remove}");
        if kept {
            assert!(stats.incremental, "{add} {remove}: the contexts are kept");
        }
    }
}

/// An edit of the data, or one that a probe would answer without an attempt, runs as a
/// fresh run does.
#[test]
fn an_edit_of_the_data_after_an_attempt_runs_from_nothing() {
    for (add, remove, attempt) in [
        // a data axiom changes the components' atoms and clauses
        (
            "SubClassOf(:C DataHasValue(:d \"2\"^^xsd:int))",
            "",
            Some(true),
        ),
        (
            "",
            "SubClassOf(:A DataHasValue(:d \"1\"^^xsd:int))",
            Some(true),
        ),
        // the Horn rules take a maximum that Tier D without counting leaves out, so the
        // probe asks for no attempt and the kept attempt declines
        ("SubClassOf(:P ObjectMaxCardinality(1 :r))", "", Some(false)),
        // the object union goes, and the run answers as a fresh run, with the attempt or
        // without it
        ("", "SubClassOf(:X ObjectUnionOf(:Y :Z))", None),
    ] {
        let (sat, got, stats, want, first) = edit_once(KEPT_BASE, add, remove, Opts::default());
        assert!(first);
        if let Some(attempt) = attempt {
            assert_eq!(
                sat.dl_data_last, attempt,
                "{add} {remove}: {:?}",
                sat.dl_data_why
            );
        }
        assert_eq!(got, want, "{add} {remove}");
        if attempt == Some(true) {
            assert!(!stats.incremental, "{add} {remove}");
        }
    }
}

/// The probe that asks for an attempt ends its pass before the Horn normalization and the
/// index, so a run that the attempt takes builds one index (roadmap item 1387).
#[test]
fn the_probe_that_asks_for_an_attempt_builds_no_index() {
    let (sat, _, _) = run(KEPT_BASE, Opts::default());
    assert!(sat.dl_data_last);
    assert_eq!(sat.index_builds, 1);
    let (sat, _, _) = run(
        KEPT_BASE,
        Opts {
            no_probe: true,
            ..Opts::default()
        },
    );
    assert!(!sat.dl_data_last);
    assert_eq!(sat.index_builds, 1);
}

#[test]
fn a_component_past_the_cap_declines_before_any_check() {
    let _eager = EagerOnly::new();
    // 80 atoms of one property, which share no link, so the attempt takes them with one
    // check each, where every set of heads would pass any cap (roadmap item 1388)
    let mut body = String::new();
    for i in 0..80 {
        body.push_str(&format!(
            "SubClassOf(:A{i} DataSomeValuesFrom(:d DataOneOf(\"{i:0>120}\"^^xsd:string \"x{i:0>120}\"^^xsd:string)))\n"
        ));
    }
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(a.excluded.is_empty());
    // a cap below the heads declines before any check
    let o = Opts {
        cap: Some(79),
        ..Opts::default()
    };
    let (sat, a, stats) = run(&body, o);
    assert!(!sat.dl_data_last);
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|w| w.contains("Cap")),
        "{:?}",
        sat.dl_data_why
    );
    let (_, b, base) = run(
        &body,
        Opts {
            no_probe: true,
            ..Opts::default()
        },
    );
    assert_eq!(a, b);
    // the discarded passes cost about what the run without them costs
    assert!(
        stats.peak_memory <= base.peak_memory.saturating_mul(2).saturating_add(1 << 20),
        "{} against {}",
        stats.peak_memory,
        base.peak_memory
    );
}

#[test]
fn an_edit_that_cannot_change_the_tier_after_a_decline_stays_incremental() {
    let body = format!(
        "{NESTED_PATTERN}\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n{UNION}"
    );
    let add = axioms("SubClassOf(:W :V)");
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    let mut incremental = Vec::new();
    for no_probe in [false, true] {
        let o = Opts {
            no_probe,
            ..Opts::default()
        };
        let mut held = axioms(&body);
        let mut sat = fresh(o);
        let all: Vec<&AxiomKind> = held.iter().collect();
        sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(!sat.dl_data_last);
        if !no_probe {
            assert_pattern_decline(&sat);
        }
        held.extend(add.iter().cloned());
        let all: Vec<&AxiomKind> = held.iter().collect();
        let out = sat
            .saturate(
                &all,
                Some(Changes {
                    added: &add_refs,
                    removed: &[],
                }),
                &limits(o),
            )
            .unwrap();
        incremental.push(out.stats.incremental);
    }
    assert_eq!(incremental[0], incremental[1], "{incremental:?}");
}

/// A data property disjointness and a datatype definition outside OWL 2 EL are taken by
/// the attempt, as the Horn rules take them (roadmap item 1388).
#[test]
fn property_disjointness_and_datatype_definitions_are_taken() {
    for (extra, sub, sup, unsat) in [
        (
            "DisjointDataProperties(:d :e)\nSubClassOf(:B DataHasValue(:e \"1\"^^xsd:integer))\n\
             EquivalentClasses(:AB ObjectIntersectionOf(:A :B))",
            "",
            "",
            "AB",
        ),
        (
            "DatatypeDefinition(:small DatatypeRestriction(xsd:integer xsd:maxInclusive \"3\"^^xsd:integer))\n\
             SubClassOf(:B DataSomeValuesFrom(:d :small))\n\
             SubClassOf(DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:maxInclusive \"5\"^^xsd:integer)) :F)",
            "B",
            "F",
            "",
        ),
    ] {
        let body = format!(
            "{extra}\n\
             SubClassOf(:A DataHasValue(:d \"1\"^^xsd:integer))\n{UNION}"
        );
        let (sat, a, _) = run(&body, Opts::default());
        assert!(sat.dl_data_last, "{body}: {:?}", sat.dl_data_why);
        assert!(a.excluded.is_empty(), "{body}: {:?}", a.excluded);
        if !sub.is_empty() {
            assert!(holds(&a, sub, sup), "{body}: {a:?}");
        }
        if !unsat.is_empty() {
            assert!(a.unsat.contains(unsat), "{body}: {a:?}");
        }
    }
}

const ROOTED_DEFINITION: &str = r#"DatatypeDefinition(:small DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer xsd:maxInclusive "2"^^xsd:integer))"#;
const ROOTED_DEFINITION_USE: &str = r#"ClassAssertion(:Source :a)
       SubClassOf(:Source ObjectUnionOf(
           DataSomeValuesFrom(:d :small)
           DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive "3"^^xsd:integer))))
       SubClassOf(DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer)) :Target)"#;

#[test]
fn a_rooted_data_attempt_takes_a_converted_datatype_definition() {
    let defined = format!("{ROOTED_DEFINITION}\n{ROOTED_DEFINITION_USE}");
    let inlined = ROOTED_DEFINITION_USE.replace(
        ":small",
        r#"DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer xsd:maxInclusive "2"^^xsd:integer)"#,
    );
    let clash = "ClassAssertion(ObjectComplementOf(:Target) :a)";
    for counting in [false, true] {
        let counting_axiom = if counting {
            "SubClassOf(:Counted ObjectMinCardinality(2 :r :Filler))"
        } else {
            ""
        };
        let inlined = format!("{inlined}\n{counting_axiom}");
        let defined = format!("{defined}\n{counting_axiom}");
        let o = Opts {
            rooted: true,
            counting,
            ..Opts::default()
        };
        let (inline_sat, inline, inline_stats) = run(&inlined, o);
        assert!(inline_sat.dl_data_last, "{:?}", inline_sat.dl_data_why);
        assert!(!inline_stats.dl_over_budget);
        assert!(
            inline.consistent && inline.excluded.is_empty(),
            "{inline:?}"
        );
        assert!(!inline.unsat.contains("Source"));
        assert!(holds(&inline, "Source", "Target"));

        let (sat, got, stats) = run(&defined, o);
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        assert!(!stats.dl_over_budget);
        assert_eq!(got, inline);
        assert_eq!(sat.interner.individuals.len(), 1);
        assert_eq!(
            sat.interner.dt.atoms.len(),
            inline_sat.interner.dt.atoms.len()
        );

        // The implication also applies at the root that holds :Source.
        for body in [&inlined, &defined] {
            let (sat, got, _) = run(&format!("{body}\n{clash}"), o);
            assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
            assert!(got.excluded.is_empty() && !got.consistent, "{got:?}");
        }
    }
}

#[test]
fn a_rooted_data_attempt_leaves_out_ineligible_datatype_definitions() {
    let o = Opts {
        rooted: true,
        ..Opts::default()
    };
    // Seed the probe with a supported use of data even when the definition is unused.
    let seed = r#"ClassAssertion(:Anchor :a)
                  SubClassOf(:Source ObjectUnionOf(:Other DataSomeValuesFrom(:d xsd:integer)))"#;
    let (sat, got, _) = run(seed, o);
    assert!(sat.dl_data_last && got.excluded.is_empty(), "{got:?}");

    for definitions in [
        r#"DatatypeDefinition(:small DatatypeRestriction(xsd:string xsd:pattern "[A-Z]"))"#,
        "DatatypeDefinition(:small DataUnionOf(:small xsd:integer))",
        r#"DatatypeDefinition(xsd:integer DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer))"#,
        &format!(
            "{ROOTED_DEFINITION}\nDatatypeDefinition(:small DataUnionOf(xsd:integer xsd:string))"
        ),
        &format!("DatatypeDefinition(:small xsd:integer)\n{ROOTED_DEFINITION}"),
    ] {
        let (sat, _, _) = run(&format!("{seed}\n{definitions}"), o);
        assert!(!sat.dl_data_last, "{definitions}");
        assert_eq!(sat.dl_data_wired, 0, "{definitions}");
        let why = sat.dl_data_why.as_deref().unwrap();
        assert!(
            why.starts_with("Tier D leaves out axiom") || why.ends_with("axioms used in part"),
            "{definitions}: {why}"
        );
        let rejected = axioms(definitions);
        assert!(
            sat.excluded().iter().any(|e| rejected.contains(&e.axiom)),
            "{definitions}: {:?}",
            sat.excluded()
        );
    }

    let (sat, _, _) = run(
        &format!("ClassAssertion(:Anchor :a)\n{UNION}\n{ROOTED_DEFINITION}"),
        o,
    );
    assert!(!sat.dl_data_last);
    assert!(sat.dl_data_why.is_none(), "{:?}", sat.dl_data_why);
    assert!(
        sat.excluded()
            .iter()
            .any(|e| matches!(&e.axiom, AxiomKind::DatatypeDefinition(..)))
    );
}

/// A rooted attempt with a converted definition takes the other constructs of item 1388
/// too, a disjointness of data properties and a universal, a maximum or an exact data
/// restriction in a negative position (roadmap item 1599), and answers as the run with
/// the definition inlined.
#[test]
fn a_rooted_definition_admits_the_other_data_constructs() {
    let inlined_use = ROOTED_DEFINITION_USE.replace(
        ":small",
        r#"DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer xsd:maxInclusive "2"^^xsd:integer)"#,
    );
    for counting in [false, true] {
        let o = Opts {
            rooted: true,
            counting,
            ..Opts::default()
        };
        for construct in [
            "DisjointDataProperties(:d :e)",
            "SubClassOf(DataMaxCardinality(0 :d xsd:integer) :Bound)",
            "SubClassOf(DataExactCardinality(1 :d xsd:integer) :Bound)",
            "SubClassOf(DataAllValuesFrom(:d xsd:integer) :Bound)",
        ] {
            // an axiom that needs counting, so that the run with counting counts
            let counted = if counting {
                "SubClassOf(:Counted ObjectMinCardinality(2 :r :Filler))"
            } else {
                ""
            };
            let body =
                format!("{ROOTED_DEFINITION}\n{ROOTED_DEFINITION_USE}\n{construct}\n{counted}");
            let (sat, got, stats) = run(&body, o);
            assert!(sat.dl_data_last, "{construct}: {:?}", sat.dl_data_why);
            assert_eq!(sat.dl_counted, counting, "{construct}");
            assert!(sat.dl_data_wired > 0, "{construct}");
            assert!(!stats.dl_over_budget, "{construct}");
            assert!(got.excluded.is_empty(), "{construct}: {got:?}");
            assert!(
                got.consistent && holds(&got, "Source", "Target"),
                "{construct}"
            );
            assert!(!holds(&got, "Source", "Bound"), "{construct}: {got:?}");
            let (_, inline, _) = run(&format!("{inlined_use}\n{construct}\n{counted}"), o);
            assert_eq!(got, inline, "{construct}");
        }
    }
}

#[test]
fn a_cancellation_during_the_attempt_stops_the_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let body = format!(
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)\n{UNION}"
    );
    let (_, full, _) = run(&body, Opts::default());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let mut stopped = 0;
    for k in 0..400 {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let l = Limits {
            threads: 1,
            // once it answers true it stays true, as a caller's flag does
            cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) >= k)),
            counting: false,
            ..Limits::default()
        };
        let mut sat = fresh(Opts::default());
        match sat.saturate(&all, None, &l) {
            Err(Error::Cancelled) => stopped += 1,
            Ok(out) => {
                // a run that the cancellation missed answers in full, never as the
                // run without the attempt
                assert!(sat.dl_data_last, "k = {k}");
                assert_eq!(
                    answer(&sat, out.consistent, &classes(&body)),
                    full,
                    "k = {k}"
                );
            }
            Err(e) => panic!("k = {k}: {e:?}"),
        }
    }
    assert!(stopped > 0);
}

#[test]
fn a_restriction_over_the_bottom_data_property_is_empty_in_the_attempt() {
    // the bottom data property is no checker property, so the normalization of the
    // attempt keeps the restriction over it as a lattice restriction, and the index's
    // roles under the bottom property relate nothing, so the disjunct is empty
    for disjunct in [
        "DataHasValue(owl:bottomDataProperty \"1\"^^xsd:integer)",
        "DataSomeValuesFrom(owl:bottomDataProperty xsd:integer)",
    ] {
        let body = format!(
            "SubClassOf(:X DataHasValue(:d \"1\"^^xsd:integer))\n\
             SubClassOf(:A ObjectUnionOf(:B {disjunct}))\n{UNION}"
        );
        let (sat, a, _) = run(&body, Opts::default());
        assert!(sat.dl_data_last, "{body}");
        assert!(holds(&a, "A", "B"), "{a:?}");
        assert!(a.excluded.is_empty(), "{a:?}");
    }
}

#[test]
fn removing_an_object_maximum_after_a_decline_lets_the_attempt_take_the_run() {
    for (body, max) in [
        (
            "FunctionalDataProperty(:d)\n\
             SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
             SubClassOf(:Y :W)\n\
             SubClassOf(:Z :W)",
            "SubClassOf(:U ObjectMaxCardinality(2 :r))",
        ),
        (
            "SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
             SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
             SubClassOf(:Y :W)\n\
             SubClassOf(:Z :W)",
            "SubClassOf(:P ObjectMaxCardinality(2 :r :Q))",
        ),
    ] {
        let body = format!("{body}\n{max}");
        let seen = edits(&body, Opts::default(), &[(&[], &[max])]);
        assert!(!seen[0].0 && seen[0].1.is_some(), "{seen:?}");
        assert!(seen[1].0, "{seen:?}");
        // a run that counts takes the maximum into its data attempt directly (roadmap
        // item 1386), and stays on the attempt after the edit removes it
        let seen = edits(&body, counting(), &[(&[], &[max])]);
        assert!(seen[0].0 && seen[0].1.is_none(), "{seen:?}");
        assert!(seen[1].0, "{seen:?}");
    }
}

#[test]
fn a_union_added_after_a_decline_answers_as_a_fresh_run() {
    let refused = NESTED_PATTERN;
    let body = format!(
        "{refused}\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n{UNION}"
    );
    assert_pattern_decline(&run(&body, Opts::default()).0);
    let seen = edits(
        &body,
        Opts::default(),
        &[
            (&["SubClassOf(:P ObjectUnionOf(:Q :R))"], &[]),
            (&[], &[refused]),
        ],
    );
    assert!(!seen[0].0 && seen[0].1.is_some(), "{seen:?}");
    assert!(!seen[1].0, "{seen:?}");
    assert!(seen[2].0, "{seen:?}");
}

#[test]
fn a_declined_attempt_ends_its_pass_before_the_clauses() {
    // a key over a checker property is used in part by the EL normalization, and a
    // maximum in a union is left out by Tier D without counting; either ends the attempt's
    // pass at once
    let mut why = Vec::new();
    for body in [
        format!(
            "HasKey(:K () (:d))\n\
             SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
             SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n{UNION}"
        ),
        format!(
            "SubClassOf(:Q ObjectUnionOf(:B ObjectMaxCardinality(1 :r)))\n\
             SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n{UNION}"
        ),
    ] {
        let (sat, a, _) = run(&body, Opts::default());
        assert!(!sat.dl_data_last, "{body}");
        assert_eq!(sat.dl_data_wired, 0, "{body}: {:?}", sat.dl_data_why);
        assert_eq!(a, baseline(&body), "{body}");
        why.push(sat.dl_data_why.clone().unwrap_or_default());
    }
    assert!(why[0].contains("used in part"), "{why:?}");
    assert!(why[1].contains("leaves out axiom"), "{why:?}");
}

#[test]
fn a_cancellation_seen_once_during_the_attempt_stops_the_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // many independent properties, so the preparation and the publication of the clauses
    // poll as well as the enumeration
    let mut body = String::from(UNION);
    for i in 0..40 {
        body.push_str(&format!(
            "\nFunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectUnionOf(:C{i} DataHasValue(:d{i} \"2\"^^xsd:integer)))"
        ));
    }
    let (_, full, _) = run(&body, Opts::default());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let names = classes(&body);
    let mut stopped = 0;
    for k in (0..4000).step_by(7) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let l = Limits {
            threads: 1,
            // it answers true once, as a caller's one-shot signal does
            cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) == k)),
            ..Limits::default()
        };
        let mut sat = fresh(Opts::default());
        match sat.saturate(&all, None, &l) {
            Err(Error::Cancelled) => stopped += 1,
            Ok(out) => {
                assert!(sat.dl_data_last, "k = {k}");
                assert_eq!(answer(&sat, out.consistent, &names), full, "k = {k}");
            }
            Err(e) => panic!("k = {k}: {e:?}"),
        }
    }
    assert!(stopped > 0);
}

#[test]
fn a_memory_cap_stops_or_admits_the_attempt_within_it() {
    let mut body = String::from(UNION);
    for i in 0..40 {
        body.push_str(&format!(
            "\nFunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectUnionOf(:C{i} DataHasValue(:d{i} \"2\"^^xsd:integer)))"
        ));
    }
    let (_, _, stats) = run(&body, Opts::default());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let (mut refused, mut taken) = (0, 0);
    for i in 1..=24 {
        let cap = stats.peak_memory.saturating_mul(i) / 20;
        let l = Limits {
            threads: 1,
            max_memory: Some(cap),
            counting: false,
            ..Limits::default()
        };
        let mut sat = fresh(Opts::default());
        match sat.saturate(&all, None, &l) {
            // a run whose Tier D passed the cap answers with the Horn rules and reports the
            // refused request as its peak, as every such run does
            Ok(out) => {
                assert!(
                    out.stats.dl_over_budget || out.stats.peak_memory <= cap,
                    "{} past the cap of {cap}",
                    out.stats.peak_memory
                );
                taken += usize::from(sat.dl_data_last);
            }
            Err(Error::Memory { .. }) => refused += 1,
            Err(e) => panic!("cap {cap}: {e:?}"),
        }
    }
    assert!(refused > 0 && taken > 0, "{refused} refused, {taken} taken");
}

#[test]
fn removing_a_deep_el_axiom_after_a_decline_lets_the_attempt_take_the_run() {
    // an existential nested past the depth that the EL normalization takes is inside
    // OWL 2 EL and neutral to the tier, yet the normalization uses it in part, which
    // declines the attempt; its removal must let the attempt take the run again
    let base = "FunctionalDataProperty(:d)\n\
                SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
                SubClassOf(:Y :W)\n\
                SubClassOf(:Z :W)";
    let mut nested = ClassExpression::Class(Class::new("urn:dt:Leaf"));
    for _ in 0..257 {
        nested = ClassExpression::some(ObjectProperty::new("urn:dt:r"), nested);
    }
    let deep = AxiomKind::SubClassOf(ClassExpression::Class(Class::new("urn:dt:Deep")), nested);
    assert!(tier_neutral(&deep) && el_break(&deep).is_none());
    let o = Opts::default();
    let mut held = axioms(base);
    held.push(deep.clone());
    let mut sat = fresh(o);
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(o)).unwrap();
    assert!(!sat.dl_data_last);
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|w| w.contains("used in part")),
        "the attempt ran and declined on the deep axiom: {:?}",
        sat.dl_data_why
    );
    held.pop();
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.dl_data_why = None;
    let out = sat
        .saturate(
            &all,
            Some(Changes {
                added: &[],
                removed: &[&deep],
            }),
            &limits(o),
        )
        .unwrap();
    let got = answer(&sat, out.consistent, &classes(base));
    let (_, again, _) = run(base, o);
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert_eq!(got, again);
    assert!(holds(&got, "X", "W"), "{got:?}");
}

/// Exercise the previous eager cap and its incremental fallback.
struct EagerOnly(bool);

impl EagerOnly {
    fn new() -> Self {
        Self(super::dl_data::probe::EAGER_ONLY.with(|v| v.replace(true)))
    }
}

impl Drop for EagerOnly {
    fn drop(&mut self) {
        super::dl_data::probe::EAGER_ONLY.with(|v| v.set(self.0));
    }
}

#[test]
fn lazy_boolean_cover_keeps_both_choices() {
    let input = "SubClassOf(:X ObjectUnionOf(:Y :Z))
         SubClassOf(:Source DataSomeValuesFrom(:d xsd:boolean))
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :Yes)
         SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :No)
         SubClassOf(:Yes :Either)
         SubClassOf(:No :Either)";
    for threads in [1, 4] {
        for (input, either) in [
            (input.to_string(), true),
            (input.replace("SubClassOf(:No :Either)", ""), false),
        ] {
            let (sat, got, stats) = run(
                &input,
                Opts {
                    cap: Some(1),
                    threads,
                    ..counting()
                },
            );
            assert!(
                sat.dl_data_last && got.excluded.is_empty() && !stats.dl_over_budget,
                "{got:?}"
            );
            assert!(got.consistent && !got.unsat.contains("Source"));
            assert_eq!(holds(&got, "Source", "Either"), either);
            assert!(!holds(&got, "Source", "No") && !holds(&got, "Source", "Yes"));
        }
    }
}

#[test]
fn lazy_conflict_replays_another_premise_of_the_same_atom() {
    let a = "SubClassOf(:Source ObjectUnionOf(:A DataHasValue(:d \"1\"^^xsd:int)))";
    let b = "SubClassOf(:Source ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:int)))";
    for (first, last) in [(a, b), (b, a)] {
        let input = format!(
            "FunctionalDataProperty(:d)\n{first}\n{last}
            SubClassOf(:Source ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:int)))
            SubClassOf(:A :AC) SubClassOf(:C :AC)
            SubClassOf(:B :BC) SubClassOf(:C :BC)"
        );
        for threads in [1, 4] {
            for functional in [true, false] {
                let input = if functional {
                    input.clone()
                } else {
                    input.replace("FunctionalDataProperty(:d)", "")
                };
                let (sat, got, _) = run(
                    &input,
                    Opts {
                        cap: Some(1),
                        threads,
                        ..counting()
                    },
                );
                assert!(
                    sat.dl_data_last && got.consistent && got.excluded.is_empty(),
                    "{got:?}"
                );
                for target in ["AC", "BC"] {
                    assert_eq!(holds(&got, "Source", target), functional, "{got:?}");
                }
                for target in ["A", "B", "C"] {
                    assert!(!holds(&got, "Source", target));
                }
            }
        }
    }
}

#[test]
fn lazy_checker_cache_replays_cold_work_at_the_counting_bound() {
    // All subjects offer the same atom to the general checker. Its empty
    // answer used to skip the entire checker charge on every cache hit.
    let mut body = String::from(
        r#"FunctionalDataProperty(:super)
        SubDataPropertyOf(:d :super)
        FunctionalObjectProperty(:s)
        SubClassOf(:Count ObjectMinCardinality(2 :r))
        SubClassOf(:Other DataHasValue(:d "b"))
        SubClassOf(:P DataHasValue(:d "a"))
        SubClassOf(:Q DataHasValue(:d "c"))
        SubClassOf(:Choice ObjectUnionOf(:P :Q))"#,
    );
    for i in 0..24 {
        body.push_str(&format!(" SubClassOf(:Subject{i} :P)"));
    }
    let ax = axioms(&body);
    let all: Vec<_> = ax.iter().collect();
    let classify = |threads, dl_work| {
        let o = Opts {
            cap: Some(1),
            threads,
            ..counting()
        };
        let mut sat = fresh(o);
        let out = sat
            .saturate(
                &all,
                None,
                &Limits {
                    dl_work,
                    ..limits(o)
                },
            )
            .unwrap();
        (out.stats, sat.dl_counted)
    };
    let _probe = Probe::on(false);
    super::dl_data::probe::NO_MEMO.with(|v| v.set(true));
    let (cold, counted) = classify(1, None);
    assert!(counted && !cold.dl_counting_over && cold.dl_work > 1);
    super::dl_data::probe::NO_MEMO.with(|v| v.set(false));
    for threads in [1, 4] {
        let (full, counted) = classify(threads, Some(cold.dl_work));
        assert!(counted && !full.dl_counting_over);
        assert_eq!(full.dl_work, cold.dl_work);
        let (tight, _) = classify(threads, Some(cold.dl_work - 1));
        assert!(tight.dl_counting_over);
    }
}

#[test]
fn sparse_siblings_of_a_functional_property_keep_the_eager_rules() {
    let mut body = String::from(
        "FunctionalDataProperty(:f)
        SubDataPropertyOf(:f :super)
        SubClassOf(:Empty DataMinCardinality(2 :f))
        SubClassOf(:Choice ObjectUnionOf(:P0 :P1))",
    );
    for i in 0..40 {
        body.push_str(&format!(
            " SubDataPropertyOf(:d{i} :super)
            SubClassOf(:P{i} DataMinCardinality(2 :d{i}))"
        ));
    }
    let (sat, ans, _) = run(
        &body,
        Opts {
            cap: Some(700),
            ..counting()
        },
    );
    assert!(sat.dl_data_last && ans.excluded.is_empty());
    assert!(ans.unsat.contains("Empty") && !ans.unsat.contains("P0"));
    assert!(sat.index.unwrap().dl.unwrap().theory.is_none());
}

#[test]
fn the_index_takes_the_normalized_theory_under_a_single_allocation_cap() {
    let (mut sat, _, _) = run(
        r#"FunctionalDataProperty(:d)
           SubClassOf(:P DataHasValue(:d "a"))
           SubClassOf(:Q DataHasValue(:d "b"))
           SubClassOf(:Choice ObjectUnionOf(:P :Q))"#,
        Opts {
            cap: Some(1),
            ..counting()
        },
    );
    let theory = sat.index.take().unwrap().dl.unwrap().theory.unwrap();
    let mut ax = index::Axioms {
        dl: Some(Box::default()),
        ..Default::default()
    };
    // Measure the ordinary buffers independently of where the build puts the
    // theory. Its postings are present in this index even with its Arc removed.
    ax.dl.as_mut().unwrap().theory = Some(theory.clone());
    let mut ix = Index::build(&ax, &mut sat.interner, None, &|| false).unwrap();
    ix.dl.as_mut().unwrap().theory.take();
    let single = sat.interner.bytes() + ax.bytes() + ix.bytes();
    drop(ix);
    let cap = single + theory.bytes() / 2;
    let budget = numeric::Budget::new(
        &Limits {
            max_memory: Some(cap),
            ..Limits::default()
        },
        0,
        None,
    );
    budget.baseline(sat.interner.bytes() + ax.bytes()).unwrap();
    let ix = Index::build_counted(&mut ax, &mut sat.interner, Some(cap), &|| false, false).unwrap();
    let retained = sat.interner.bytes() + ax.bytes() + ix.bytes();
    budget.baseline(retained).unwrap();
    assert_eq!(retained, single);
    assert!(std::sync::Arc::ptr_eq(
        ix.dl.unwrap().theory.as_ref().unwrap(),
        &theory
    ));
}

#[test]
fn only_an_unconditional_nominal_premise_discharges_a_singleton_denial() {
    let common = r#"FunctionalDataProperty(:d)
        SubClassOf(:P DataHasValue(:d "1"^^xsd:int))
        SubClassOf(:Q DataHasValue(:d "2"^^xsd:int))
        SubClassOf(:R DataHasValue(:d "3"^^xsd:int))
        SubClassOf(:S DataHasValue(:d "4"^^xsd:int))
        DataPropertyRange(:bad xsd:anyURI)
        SubClassOf(:Empty DataHasValue(:bad "text"^^xsd:string))
        ClassAssertion(ObjectUnionOf(:Empty :Live) :a)
        SubClassOf(:Count ObjectMinCardinality(2 :r))"#;
    for asserted in [false, true] {
        let mut input = common.to_string();
        if asserted {
            input.push_str(r#" DataPropertyAssertion(:bad :a "text"^^xsd:string)"#);
        }
        let o = Opts {
            cap: Some(24),
            rooted: true,
            ..counting()
        };
        let answer = attempt(&input, o);
        if asserted {
            let ax = axioms(&input);
            let all: Vec<_> = ax.iter().collect();
            for threads in [1, 4] {
                let mut sat = fresh(o);
                let out = sat
                    .classify(
                        &all,
                        None,
                        &Limits {
                            threads,
                            dl_work: Some(2),
                            ..limits(o)
                        },
                    )
                    .unwrap();
                assert!(!out.consistent && out.complete && sat.excluded().is_empty());
                assert!(sat.dl_counted && !out.stats.dl_counting_over);
            }
        }
        assert_eq!(answer.consistent, !asserted);
        if !asserted {
            assert!(answer.unsat.contains("Empty") && !answer.unsat.contains("Live"));
        }
    }
}

#[test]
fn lazy_conflicts_above_65536_point_pairs_are_subject_local() {
    use std::fmt::Write;
    let mut input = String::from(
        "FunctionalDataProperty(:super)
        SubDataPropertyOf(:d :super)
        FunctionalObjectProperty(:s)
        SubClassOf(:Count ObjectMinCardinality(2 :r))
        SubClassOf(:Both :P0) SubClassOf(:Both :P369)
        SubClassOf(:Case ObjectUnionOf(:P0 :P369))\n",
    );
    for n in 0..370 {
        writeln!(
            input,
            "SubClassOf(:P{n} DataHasValue(:d \"{n}\"^^xsd:integer))"
        )
        .unwrap();
    }
    for threads in [1, 4] {
        let (sat, got, stats) = run(
            &input,
            Opts {
                threads,
                ..counting()
            },
        );
        assert!(
            sat.dl_data_last
                && sat.dl_counted
                && got.excluded.is_empty()
                && !stats.dl_counting_over,
            "{:?}",
            sat.dl_data_why
        );
        assert!(got.consistent && got.unsat.contains("Both"));
        assert!(
            !got.unsat.contains("Case") && !got.unsat.contains("P0") && !got.unsat.contains("P369")
        );
    }
}

/// Resets the probe of the clauses' preparation and publication when a test ends.
struct Probe;

impl Probe {
    fn on(full: bool) -> Probe {
        use super::dl_data::probe;
        probe::reset();
        probe::ON.with(|c| c.set(true));
        probe::FULL.with(|c| c.set(full));
        Probe
    }

    fn report(&self) -> super::dl_data::probe::Report {
        super::dl_data::probe::REPORT.with(std::cell::Cell::get)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        use super::dl_data::probe;
        probe::reset();
        probe::ON.with(|c| c.set(false));
        probe::FULL.with(|c| c.set(false));
    }
}

fn scalar_answer(body: &str, o: Opts, force: Option<bool>, routes: usize) -> Answer {
    let p = Probe::on(false);
    super::dl_data::probe::SCALAR.with(|s| s.set(force));
    let ax = axioms(body);
    let all: Vec<_> = ax.iter().collect();
    let mut sat = fresh(o);
    let out = sat.classify(&all, None, &limits(o)).unwrap();
    let stats = out.stats;
    assert!(
        sat.dl_data_last && sat.dl_data_why.is_none(),
        "{:?}",
        sat.dl_data_why
    );
    assert!(out.complete && out.complete_for_taken, "{stats:?}");
    assert!(
        !stats.dl_over_budget && !stats.dl_rooted_over && !stats.dl_counting_over,
        "{stats:?}"
    );
    assert_eq!(p.report().scalar, routes, "{:?}", p.report());
    let answer = answer(&sat, out.consistent, &classes(body));
    assert!(answer.excluded.is_empty(), "{answer:?}");
    answer
}

#[test]
fn scalar_wiring_at_stock_cap_preserves_the_point_domain_branch() {
    let _eager = EagerOnly::new();
    use std::fmt::Write as _;

    let mut body = String::from(
        "DataPropertyDomain(:d :Domain)\n\
         DataPropertyRange(:d xsd:string)\n\
         SubClassOf(:Source ObjectUnionOf(:B DataHasValue(:d \"v0\")))\n\
         SubClassOf(:B :Target)\n\
         SubClassOf(:Domain :Target)\n",
    );
    for k in 0..216 {
        writeln!(body, "DataPropertyAssertion(:d :a{k} \"v{k}\")").unwrap();
    }
    let control = body.replace("SubClassOf(:Domain :Target)", "");
    for threads in [1, 4] {
        let o = Opts {
            rooted: true,
            threads,
            ..counting()
        };
        let got = scalar_answer(&body, o, None, 1);
        assert!(
            got.consistent && !got.unsat.contains("Source") && holds(&got, "Source", "Target"),
            "{got:?}"
        );
        let got = scalar_answer(&control, o, None, 1);
        assert!(
            got.consistent && !got.unsat.contains("Source") && !holds(&got, "Source", "Target"),
            "{got:?}"
        );
    }
    let p = Probe::on(false);
    super::dl_data::probe::SCALAR.with(|s| s.set(Some(false)));
    let o = Opts {
        rooted: true,
        ..counting()
    };
    let (sat, old, _) = run(&body, o);
    assert!(!sat.dl_data_last, "{old:?}");
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|why| why.contains("Cap in a component")),
        "{:?}",
        sat.dl_data_why
    );
    assert!(
        !holds(&old, "Source", "Target") && !old.excluded.is_empty(),
        "{old:?}"
    );
    assert_eq!(p.report().ground_work, super::dl_data::CAP);
}

#[test]
fn scalar_clashes_preserve_the_eager_conjunction_and_residual_heads() {
    let common = "DataPropertyRange(:d xsd:string)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"p\")))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"q\")))\n\
         SubClassOf(:B :Target)\nSubClassOf(:C :Target)\n\
         SubClassOf(:Clash DataHasValue(:d \"p\"))\n\
         SubClassOf(:Clash DataHasValue(:d \"q\"))\n\
         SubClassOf(:Successor ObjectSomeValuesFrom(:r :Clash))";
    let maximum =
        "SubClassOf(:A DataMaxCardinality(1 :d))\nSubClassOf(:Clash DataMaxCardinality(1 :d))";
    for threads in [1, 4] {
        let o = Opts {
            threads,
            ..counting()
        };
        for (bound, distinct) in [(true, true), (false, true), (true, false)] {
            let mut body = common.to_string();
            if !distinct {
                body = body.replace("\"q\"", "\"p\"^^xsd:string");
            }
            if bound {
                body.push('\n');
                body.push_str(maximum);
            }
            let eager = scalar_answer(&body, o, Some(false), 0);
            let got = scalar_answer(&body, o, Some(true), 1);
            assert_eq!(got, eager);
            assert!(got.consistent && !got.unsat.contains("A"), "{got:?}");
            assert_eq!(holds(&got, "A", "Target"), bound && distinct, "{got:?}");
            assert_eq!(got.unsat.contains("Clash"), bound && distinct, "{got:?}");
            assert_eq!(
                got.unsat.contains("Successor"),
                bound && distinct,
                "{got:?}"
            );
        }
    }
}

#[test]
fn scalar_rooted_clashes_are_local_and_replayed_after_equality() {
    let common = "DataPropertyRange(:d xsd:string)\n\
         SubClassOf(:Holder DataMaxCardinality(1 :d))\n\
         ClassAssertion(:Holder :a)\n\
         SubClassOf(:X ObjectUnionOf(:Y :Z))";
    for threads in [1, 4] {
        let o = Opts {
            threads,
            rooted: true,
            ..counting()
        };
        for (relation, consistent) in [("DifferentIndividuals", true), ("SameIndividual", false)] {
            for points in [
                "DataPropertyAssertion(:d :a \"p\")\nDataPropertyAssertion(:d :b \"q\")",
                "DataPropertyAssertion(:d :b \"q\")\nDataPropertyAssertion(:d :a \"p\")",
            ] {
                let body = format!("{common}\n{points}\n{relation}(:a :b)");
                let eager = scalar_answer(&body, o, Some(false), 0);
                let got = scalar_answer(&body, o, Some(true), 1);
                assert_eq!(got, eager, "{body}");
                let (sat, lazy, _) = run(&body, Opts { cap: Some(1), ..o });
                assert!(sat.dl_data_last);
                assert_eq!(lazy, eager, "{body}");
                assert_eq!(got.consistent, consistent, "{body}");
            }
        }
        let _p = Probe::on(false);
        super::dl_data::probe::SCALAR.with(|s| s.set(Some(true)));
        let max = "SubClassOf(:Holder DataMaxCardinality(1 :d))";
        let p = "DataPropertyAssertion(:d :b \"q\")";
        let alias = "SameIndividual(:a :b)";
        let neutral = "SubClassOf(:Y :Z)";
        let start = format!("{common}\nDataPropertyAssertion(:d :a \"p\")");
        let states = edits(
            &start,
            Opts { cap: Some(1), ..o },
            &[
                (&[p], &[max]),
                (&[max], &[]),
                (&[alias], &[]),
                (&[neutral], &[]),
                (&[], &[alias]),
                (&[], &[p]),
            ],
        );
        assert!(
            states.iter().all(|(took, why)| *took && why.is_none()),
            "{states:?}"
        );
    }
}

#[test]
fn scalar_and_eager_components_share_the_attempt() {
    let _eager = EagerOnly::new();
    use std::fmt::Write as _;

    let body = "DataPropertyRange(:d xsd:string)\n\
         DataPropertyDomain(:d :Domain)\n\
         SubClassOf(:Source ObjectUnionOf(:Domain DataHasValue(:d \"p\")))\n\
         DataPropertyRange(:b xsd:boolean)\n\
         SubClassOf(:BoolSource DataSomeValuesFrom(:b xsd:boolean))\n\
         SubClassOf(DataHasValue(:b \"true\"^^xsd:boolean) :BoolTarget)\n\
         SubClassOf(DataHasValue(:b \"false\"^^xsd:boolean) :BoolTarget)";
    let o = counting();
    let got = scalar_answer(body, o, Some(true), 1);
    assert!(
        got.consistent
            && holds(&got, "Source", "Domain")
            && holds(&got, "BoolSource", "BoolTarget"),
        "{got:?}"
    );
    assert_eq!(got, scalar_answer(body, o, Some(false), 0));

    let mut declined = format!("{body}\nFunctionalDataProperty(:z)\n");
    for k in 0..16 {
        writeln!(declined, "SubClassOf(:A{k} DataHasValue(:z \"v{k}\"))").unwrap();
    }
    let _p = Probe::on(false);
    super::dl_data::probe::SCALAR.with(|s| s.set(Some(true)));
    let o = Opts {
        cap: Some(128),
        ..o
    };
    let (sat, a, _) = run(&declined, o);
    assert!(!sat.dl_data_last && !a.excluded.is_empty(), "{a:?}");
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|why| why.contains("Cap in a component")),
        "{:?}",
        sat.dl_data_why
    );
}

#[test]
fn scalar_wiring_latches_stops_and_retries_from_fresh_state() {
    use super::dl_data::probe::{REFUSE, SCALAR, STOP, STOP_AS_TIMEOUT};
    use super::dtcheck::atoms::Halted;
    use std::fmt::Write as _;

    let mut body = format!(
        "{UNION}\nDataPropertyRange(:d xsd:string)\n\
         SubClassOf(:Holder DataMaxCardinality(1 :d))\n\
         SubClassOf(:Holder :Holder0)\nSubClassOf(:Holder :Holder1)\n"
    );
    for k in 0..24 {
        writeln!(body, "SubClassOf(:Holder{k} DataHasValue(:d \"v{k}\"))").unwrap();
    }
    let o = counting();
    let expected = scalar_answer(&body, o, Some(false), 0);
    assert!(
        expected.consistent && expected.unsat.contains("Holder"),
        "{expected:?}"
    );
    let names = classes(&body);
    let ax = axioms(&body);
    let all: Vec<_> = ax.iter().collect();

    for owned in [false, true] {
        let fresh_input = || {
            let mut input = Classifier::new();
            input.sat = fresh(o);
            if owned {
                input.add_kinds(all.iter().copied());
            }
            input
        };
        let classify = |input: &mut Classifier, limits: &Limits| {
            if owned {
                input.classify(limits)
            } else {
                input.sat.classify(&all, None, limits)
            }
        };
        let saturate = |input: &mut Classifier, limits: &Limits| {
            if owned {
                input.saturate(limits)
            } else {
                input.sat.saturate(&all, None, limits)
            }
        };
        let baseline = {
            let p = Probe::on(false);
            SCALAR.with(|s| s.set(Some(true)));
            let mut input = fresh_input();
            let out = saturate(&mut input, &limits(o)).unwrap();
            assert!(input.sat.dl_data_last && !out.stats.dl_over_budget);
            assert_eq!(answer(&input.sat, out.consistent, &names), expected);
            p.report()
        };
        assert!(baseline.scalar_work > 4 * super::dl_data::POLL && baseline.scalar_entry_poll > 0);

        for (stop, partial) in [
            (Halted::Cancelled, false),
            (Halted::Timeout, false),
            (Halted::Memory(1), false),
            (Halted::Memory(1), true),
        ] {
            let mut input = fresh_input();
            let p = Probe::on(false);
            SCALAR.with(|s| s.set(Some(true)));
            match stop {
                Halted::Cancelled => STOP.with(|s| s.set(Some(baseline.scalar_entry_poll + 1))),
                Halted::Timeout => {
                    STOP.with(|s| s.set(Some(baseline.scalar_entry_poll + 4)));
                    STOP_AS_TIMEOUT.with(|s| s.set(true));
                }
                Halted::Memory(_) => REFUSE.with(|r| r.set(Some(baseline.scalar_entry_grow + 1))),
            }
            let interrupted_limits = Limits {
                partial,
                ..limits(o)
            };
            let out = if partial {
                classify(&mut input, &interrupted_limits).map(|out| out.stats)
            } else {
                saturate(&mut input, &interrupted_limits).map(|out| out.stats)
            };
            match (stop, partial) {
                (Halted::Cancelled, _) => assert!(matches!(out, Err(Error::Cancelled)), "{out:?}"),
                (Halted::Timeout, _) => assert!(matches!(out, Err(Error::Timeout)), "{out:?}"),
                (Halted::Memory(used), true) => {
                    assert!(
                        matches!(out, Err(Error::Memory { used: n, .. }) if n == used),
                        "{out:?}"
                    );
                }
                (Halted::Memory(_), false) => {
                    // The default run may downgrade after a Tier D scratch refusal.
                    let stats = out.unwrap();
                    assert!(
                        stats.dl_over_budget && !input.sat.excluded().is_empty(),
                        "{stats:?}"
                    );
                }
            }
            assert!(!input.sat.dl_data_last && input.sat.interner.dt_run.is_none());
            let report = p.report();
            assert_eq!(report.halted, Some(stop), "{report:?}");
            assert!(
                report.after_latch <= 4
                    && report.scalar_work < baseline.scalar_work
                    && report.publish_ticks == 0,
                "{report:?}"
            );
            match stop {
                Halted::Cancelled => {
                    assert_eq!(
                        (report.stopped_in, report.scalar, report.scalar_work),
                        (2, 0, 0)
                    );
                }
                Halted::Timeout => {
                    assert_eq!((report.stopped_in, report.scalar), (2, 1), "{report:?}");
                    assert!(report.grows > baseline.scalar_entry_grow + 1, "{report:?}");
                }
                Halted::Memory(_) => {
                    assert_eq!(
                        (report.scalar, report.refused_in, report.grows),
                        (1, 2, baseline.scalar_entry_grow + 1),
                        "{report:?}"
                    );
                }
            }

            drop(p);
            let retry = Probe::on(false);
            SCALAR.with(|s| s.set(Some(true)));
            let out = classify(&mut input, &limits(o)).unwrap();
            assert!(out.complete && out.complete_for_taken && input.sat.dl_data_last);
            assert!(
                !out.stats.incremental && !out.stats.dl_over_budget,
                "{:?}",
                out.stats
            );
            assert_eq!(retry.report().scalar, 1);
            assert_eq!(retry.report().halted, None);
            assert_eq!(answer(&input.sat, out.consistent, &names), expected);
        }
    }
}

const SCALAR_STRING_DEFINITION: &str = "DatatypeDefinition(:scalarRange xsd:string)";
const SCALAR_FULL_DEFINITION: &str = "DatatypeDefinition(:scalarRange rdfs:Literal)";

fn projected_scalar_fixture(points: usize) -> String {
    use std::fmt::Write as _;

    let pattern = STANDALONE_PATTERN.replace(":d ", ":patternProperty ");
    let mut body = format!(
        "{pattern}\n{SCALAR_STRING_DEFINITION}\n\
         DataPropertyRange(:d :scalarRange)\n\
         DataPropertyDomain(:d :Domain)\n\
         SubClassOf(:Source ObjectUnionOf(:Branch DataHasValue(:d \"v0\")))\n\
         SubClassOf(:Branch :Target)\n\
         SubClassOf(:Domain :Target)\n\
         SubClassOf(:IntegerPoint DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:Holder DataMaxCardinality(1 :d))\n\
         ClassAssertion(:Source :a)\n"
    );
    for i in 0..points {
        writeln!(body, "SubClassOf(:Value{i} DataHasValue(:d \"v{i}\"))").unwrap();
    }
    body
}

#[test]
fn projected_scalar_takes_a_defined_range_and_keeps_original_coverage_after_edits() {
    let body = projected_scalar_fixture(8);
    let edited = body.replace(SCALAR_STRING_DEFINITION, SCALAR_FULL_DEFINITION);
    let o = Opts {
        rooted: true,
        ..counting()
    };
    let pattern = STANDALONE_PATTERN.replace(":d ", ":patternProperty ");
    let excluded = profile_exclusion(axioms(&pattern).remove(0));
    for (body, integer_denied) in [(&body, true), (&edited, false)] {
        let ax = axioms(body);
        let all: Vec<_> = ax.iter().collect();
        let original = all.iter().filter(|k| el_break(k).is_some()).count();
        let mut outcomes = Vec::new();
        for scalar in [false, true] {
            let p = Probe::on(false);
            super::dl_data::probe::SCALAR.with(|s| s.set(Some(scalar)));
            let mut sat = fresh(o);
            let out = sat.classify(&all, None, &limits(o)).unwrap();
            assert!(sat.dl_data_last && sat.dl_data_why.is_none());
            assert_eq!(p.report().scalar, usize::from(scalar), "{:?}", p.report());
            assert_eq!(sat.excluded(), std::slice::from_ref(&excluded));
            assert!(out.complete_for_taken && !out.complete, "{:?}", out.stats);
            let coverage = out.stats.outside_el;
            assert_eq!(coverage.horn + coverage.disjunctive, original);
            assert_eq!(coverage.taken + 1, original);
            let got = answer(&sat, out.consistent, &classes(body));
            assert!(got.consistent && !got.unsat.contains("Source"), "{got:?}");
            assert!(holds(&got, "Source", "Target"), "{got:?}");
            assert_eq!(
                got.unsat.contains("IntegerPoint"),
                integer_denied,
                "{got:?}"
            );
            assert!(holds(&got, "IntegerPoint", "Target"), "{got:?}");
            outcomes.push(got);
        }
        assert_eq!(outcomes[0], outcomes[1]);
    }

    let _p = Probe::on(false);
    super::dl_data::probe::SCALAR.with(|s| s.set(Some(true)));
    let states = edits(
        &body,
        o,
        &[
            (&[SCALAR_FULL_DEFINITION], &[SCALAR_STRING_DEFINITION]),
            (&[SCALAR_STRING_DEFINITION], &[SCALAR_FULL_DEFINITION]),
        ],
    );
    assert!(
        states.iter().all(|(took, why)| *took && why.is_none()),
        "{states:?}"
    );
}

#[test]
fn projected_scalar_admits_live_profile_storage_and_definition_memo_with_rows() {
    use admission_test::{Point, with_hook};
    use std::cell::Cell;
    use std::rc::Rc;

    let ax = axioms(&projected_scalar_fixture(96));
    let all: Vec<_> = ax.iter().collect();
    let o = Opts {
        rooted: true,
        ..counting()
    };
    let base = Limits {
        max_memory: Some(usize::MAX),
        ..limits(o)
    };
    let normalized = Rc::new(Cell::new(None));
    let accepted = Rc::new(Cell::new(None));
    let p = Probe::on(false);
    super::dl_data::probe::SCALAR.with(|s| s.set(Some(true)));
    let mut sat = fresh(o);
    let (_, _, _, coverage, _) = with_hook(
        {
            let normalized = normalized.clone();
            let accepted = accepted.clone();
            move |pt| match pt {
                Point::DataSelectionNormalized {
                    held,
                    interner,
                    axioms,
                    rules,
                    original,
                    chain_ranges,
                    ..
                } => normalized.set(Some((
                    held,
                    interner,
                    axioms,
                    rules,
                    original,
                    chain_ranges,
                ))),
                Point::DataSelectionPublish { bytes, .. } => accepted.set(Some(bytes)),
                _ => {}
            }
        },
        || build_data_attempt(&mut sat, &all, &base),
    )
    .unwrap();
    assert_eq!(coverage.taken + 1, coverage.horn + coverage.disjunctive);
    let report = p.report();
    assert_eq!(report.scalar, 1, "{report:?}");
    let row = report
        .scalar_row_admission
        .expect("a scalar row reservation");
    let (held, interner, axioms, rules, original, chain_ranges) =
        normalized.get().expect("the projected normalization");
    let accepted = accepted.get().expect("the accepted-key reservation");
    let (_, table) = accepted_key_table_allocation(coverage.taken);
    assert_eq!(accepted, table + std::mem::size_of::<dl_norm::DlAx>());
    assert!(original > 0 && report.definition_memo > 0 && row.scratch > row.bytes);
    assert_eq!(report.base, interner + axioms + rules);
    assert_eq!(
        row.base,
        held + report.base + chain_ranges + original + accepted
    );
    let required = row.required();
    assert!(required > row.peak, "{row:?}");
    drop(p);

    let p = Probe::on(false);
    super::dl_data::probe::SCALAR.with(|s| s.set(Some(true)));
    let mut sat = fresh(o);
    let cap = Limits {
        max_memory: Some(required - 1),
        ..base
    };
    let result = build_data_attempt(&mut sat, &all, &cap);
    assert_eq!(
        result.err(),
        Some(Error::Memory {
            limit: required - 1,
            used: required
        })
    );
    let report = p.report();
    assert_eq!(report.scalar, 1, "{report:?}");
    assert_eq!(report.scalar_row_admission.unwrap().required(), required);
    assert!(!sat.report_replaced && sat.excluded().is_empty());
}

/// Independent checker components, each a functional property with two values, and
/// `subs` named subclass axioms beside them.
fn components(n: usize, subs: usize) -> String {
    let mut body = String::from(UNION);
    for i in 0..n {
        body.push_str(&format!(
            "\nFunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectUnionOf(:C{i} DataHasValue(:d{i} \"2\"^^xsd:integer)))"
        ));
    }
    for i in 0..subs {
        body.push_str(&format!("\nSubClassOf(:P{i} :Q{i})"));
    }
    body
}

#[test]
fn the_preparation_and_the_publication_admit_every_allocation_first() {
    // the counting allocator compares the live bytes at every allocation with the bytes
    // the meter admitted, and the publication starts with full destinations
    let body = components(40, 2000);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    for full in [false, true] {
        let p = Probe::on(full);
        let o = Opts::default();
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        let r = p.report();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        assert!(r.prepare.events > 0 && r.prepare.admitted > 0, "{r:?}");
        assert!(r.publish.events > 0 && r.publish.admitted > 0, "{r:?}");
        assert_eq!(
            (r.prepare.over, r.publish.over, r.excess),
            (0, 0, 0),
            "full {full}: {r:?}"
        );
    }
}

#[test]
fn a_refused_admission_in_the_preparation_or_the_publication_allocates_nothing_after_it() {
    let body = components(40, 0);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let grows = {
        let p = Probe::on(true);
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(sat.dl_data_last);
        p.report().grows
    };
    assert!(grows > 0);
    let mut hit = [0usize; 4];
    for n in 1..=grows {
        let p = Probe::on(true);
        super::dl_data::probe::REFUSE.with(|c| c.set(Some(n)));
        let mut sat = fresh(o);
        let res = sat.saturate(&all, None, &limits(o));
        let r = p.report();
        // the refusal latches, so the meter counts no admission after it; a refusal
        // between the phases counts as phase 0, and one at the enumeration or at the
        // shared ranges' first table as phase 2
        assert_eq!(r.grows, n, "n = {n}: {r:?}");
        hit[usize::from(r.refused_in)] += 1;
        match &res {
            Ok(_) => assert!(!sat.dl_data_last, "n = {n}: a refused attempt took the run"),
            Err(Error::Memory { .. }) => {}
            Err(e) => panic!("n = {n}: {e:?}"),
        }
        assert_eq!(
            (r.prepare.after_refusal, r.publish.after_refusal),
            (0, 0),
            "n = {n}: {r:?}"
        );
        assert_eq!((r.prepare.over, r.publish.over), (0, 0), "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "refusals by phase {hit:?}");
}

#[test]
fn a_stop_in_the_preparation_or_the_publication_ends_its_loops_at_once() {
    // enough components that the publication polls, and enough roots that the
    // preparation's walk of the axioms polls many times
    let body = components(100, 300);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let polls = {
        let p = Probe::on(false);
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(sat.dl_data_last);
        p.report().polls
    };
    assert!(polls > 0);
    let mut hit = [0usize; 4];
    for n in 1..=polls {
        let p = Probe::on(false);
        super::dl_data::probe::STOP.with(|c| c.set(Some(n)));
        let mut sat = fresh(o);
        let res = sat.saturate(&all, None, &limits(o));
        let r = p.report();
        assert!(matches!(res, Err(Error::Cancelled)), "n = {n}: {res:?}");
        hit[usize::from(r.stopped_in)] += 1;
        assert!(r.after_latch <= 4, "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "stops by phase {hit:?}");
}

#[test]
fn the_refreshed_baseline_counts_the_spare_slots_of_the_tier_d_clauses() {
    // spare slots that the normalization leaves in the Tier D clauses live beside the
    // attempt's scratch, so the refreshed baseline counts them, and a cap that only an
    // omission of them meets refuses the attempt before its preparation
    let body = components(8, 0);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let (base0, cap0, peak0) = {
        let p = Probe::on(false);
        let mut sat = fresh(o);
        let out = sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        let r = p.report();
        assert!(r.dl_clauses > 0, "{r:?}");
        (r.base, r.dl_capacity, out.stats.peak_memory)
    };
    let slot = std::mem::size_of::<(Vec<super::index::Ex>, Vec<super::index::Ex>)>();
    // several times the whole run's peak
    let spare = peak0.saturating_mul(4) / slot + 1;
    {
        let p = Probe::on(false);
        super::dl_data::probe::SPARE.with(|c| c.set(spare));
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        let r = p.report();
        // the reserve keeps the spare slots the normalization left, so the table holds
        // `r.dl_capacity - cap0` more slots than without it
        let more = r.dl_capacity.saturating_sub(cap0).saturating_mul(slot);
        assert!(
            more >= spare.saturating_sub(cap0).saturating_mul(slot),
            "{r:?}"
        );
        assert!(
            r.base.saturating_sub(base0) >= more,
            "the baseline grew {} for {more} spare bytes",
            r.base.saturating_sub(base0)
        );
    }
    let cap = peak0.saturating_mul(2);
    let capped = Limits {
        threads: 1,
        max_memory: Some(cap),
        ..Limits::default()
    };
    // the control under the same cap takes the attempt
    {
        let _p = Probe::on(false);
        let mut sat = fresh(o);
        sat.saturate(&all, None, &capped).unwrap();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    }
    let p = Probe::on(false);
    super::dl_data::probe::SPARE.with(|c| c.set(spare));
    let mut sat = fresh(o);
    let res = sat.saturate(&all, None, &capped);
    let r = p.report();
    match &res {
        Err(Error::Memory { .. }) => {}
        Ok(out) => assert!(
            out.stats.dl_over_budget || !sat.dl_data_last,
            "the attempt took the run under the cap of {cap}: {r:?}"
        ),
        Err(e) => panic!("{e:?}"),
    }
    assert_eq!(
        r.prepare.events, 0,
        "the refusal precedes the preparation: {r:?}"
    );
}

/// A Tier D data attempt whose only atom is an unqualified minimum, which converts no
/// data range, so the shared ranges have no table when the attempt starts.
const UNQUALIFIED: &str = "SubClassOf(:A DataMinCardinality(2 :d))\n\
     SubClassOf(:X ObjectUnionOf(:Y :Z))";

#[test]
fn the_shared_ranges_table_is_admitted_before_it_is_made_and_only_for_jobs() {
    let ax = axioms(UNQUALIFIED);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let p = Probe::on(false);
    let mut sat = fresh(o);
    sat.saturate(&all, None, &limits(o)).unwrap();
    let r = p.report();
    assert!(sat.dl_data_wired > 0, "{:?}", sat.dl_data_why);
    assert_eq!(r.tables, 1, "{r:?}");
    assert!(r.table.events > 0 && r.table.admitted > 0, "{r:?}");
    assert_eq!(
        r.table.over, 0,
        "the table's constructor passed its grant: {r:?}"
    );
    drop(p);
    // an attempt without atoms has no job and makes no table
    let body = "FunctionalDataProperty(:d)\n{UNION}".replace("{UNION}", UNION);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let p = Probe::on(false);
    let mut sat = fresh(o);
    sat.saturate(&all, None, &limits(o)).unwrap();
    let r = p.report();
    assert!(sat.dl_data_wired > 0, "{:?}", sat.dl_data_why);
    assert_eq!(r.tables, 0, "an attempt without jobs made a table: {r:?}");
}

/// The meter's steps of the walks of one data attempt on `body`.
fn walk_ticks(body: &str) -> super::dl_data::probe::Report {
    let ax = axioms(body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let p = Probe::on(false);
    let mut sat = fresh(o);
    sat.saturate(&all, None, &limits(o)).unwrap();
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    p.report()
}

/// `n` clauses without premises, which the walk of the roots reads as rows with no
/// entry, beside one component.
fn empty_premises(n: usize) -> String {
    let mut body = components(1, 0);
    for i in 0..n {
        body.push_str(&format!(
            "\nSubClassOf(owl:Thing ObjectUnionOf(:Top :Top{i}))"
        ));
    }
    body
}

/// `n` components whose enumeration finds no clause, which the publication reads as
/// empty outputs, each with its own data property that the held bytes count, beside one
/// component.
fn quiet_components(n: usize) -> String {
    let mut body = components(1, 0);
    for i in 0..n {
        body.push_str(&format!(
            "\nSubClassOf(:Q{i} DataSomeValuesFrom(:q{i} xsd:integer))"
        ));
    }
    body
}

#[test]
fn clauses_without_premises_step_the_walk_of_the_roots() {
    let n = 4 * super::dl_data::POLL;
    let d = walk_ticks(&empty_premises(n))
        .root_ticks
        .saturating_sub(walk_ticks(&empty_premises(0)).root_ticks);
    assert!(d >= n, "{d} root steps for {n} clauses without premises");
}

#[test]
fn empty_outputs_step_the_publication() {
    let n = 4 * super::dl_data::POLL;
    let d = walk_ticks(&quiet_components(n))
        .publish_ticks
        .saturating_sub(walk_ticks(&quiet_components(0)).publish_ticks);
    // the sizing pass and the insertion each step once per output
    assert!(d >= 2 * n, "{d} publication steps for {n} empty outputs");
}

#[test]
fn the_held_bytes_step_across_the_data_properties() {
    let n = 4 * super::dl_data::POLL;
    let d = walk_ticks(&quiet_components(n))
        .held_ticks
        .saturating_sub(walk_ticks(&quiet_components(0)).held_ticks);
    assert!(
        d >= n,
        "{d} steps of the held bytes for {n} more data properties"
    );
}

/// The pairs of a data property disjointness are admitted before they are reserved, for
/// one axiom alone and for the pairs of a second one that join those of the first
/// (roadmap item 1388).
#[test]
fn the_pairs_of_a_data_property_disjointness_are_admitted_before_they_are_reserved() {
    use super::numeric::tests::measure;
    let group = |p: &str, n: usize| {
        let mut s = String::from("DisjointDataProperties(");
        for i in 0..n {
            s.push_str(&format!(" :{p}{i}"));
        }
        s.push(')');
        s
    };
    let pair = std::mem::size_of::<(super::index::Role, super::index::Role)>();
    let one = 2000usize;
    let two = 1400usize;
    let single = format!(
        "{UNION}\nSubClassOf(:A DataHasValue(:p0 \"1\"^^xsd:integer))\n{}",
        group("p", one)
    );
    let double = format!(
        "{UNION}\nSubClassOf(:A DataHasValue(:p0 \"1\"^^xsd:integer))\n\
         SubClassOf(:B DataHasValue(:q0 \"1\"^^xsd:integer))\n{}\n{}",
        group("p", two),
        group("q", two)
    );
    let buf = two * (two - 1) / 2 * pair;
    // the pairs and a range of 60,000 values, whose admission while the pairs live sees
    // them. The range has no fresh classes, so normalization must not clone
    // its enumeration as a scope key before the checker admits its values.
    let mut values = String::from("DataOneOf(");
    for i in 0..60_000 {
        values.push_str(&format!(" \"{i}\"^^xsd:integer"));
    }
    values.push(')');
    let ranged = format!("{single}\nDataPropertyRange(:p1 {values})");
    let held = one * (one - 1) / 2 * pair + (3 << 20);
    for pool in [false, true] {
        let ax = axioms(&ranged);
        let all: Vec<&AxiomKind> = ax.iter().collect();
        let granted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let g = granted.clone();
        let l = if pool {
            Limits {
                threads: 1,
                charge: Some(std::sync::Arc::new(move |n| {
                    g.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n <= held
                })),
                ..Limits::default()
            }
        } else {
            Limits {
                threads: 1,
                max_memory: Some(held),
                ..Limits::default()
            }
        };
        let mut sat = fresh(Opts::default());
        let (response, sample) = measure(|| sat.saturate(&all, None, &l));
        assert!(
            sample.peak <= held,
            "{} bytes live under {held}, pool {pool}",
            sample.peak
        );
        match response {
            Ok(out) => {
                assert!(out.stats.dl_over_budget, "pool {pool}");
                assert!(
                    out.stats.peak_memory <= held + (64 << 10),
                    "pool {pool}: refused at {} under the cap of {held}",
                    out.stats.peak_memory
                );
            }
            Err(Error::Memory { used, .. }) => {
                assert!(used <= held + (64 << 10), "pool {pool}: {used}");
            }
            Err(e) => panic!("{e:?}"),
        }
    }
    for (body, cap, pool) in [
        // one buffer of every pair, under a cap of half of it, as the caller's limit and
        // as the pool's grant
        (&single, one * (one - 1) / 2 * pair / 2, false),
        (&single, one * (one - 1) / 2 * pair / 2, true),
        // two buffers of equal size that fit one beside the other, under a cap between
        // the three buffers that their growth adds and the four that are live while the
        // aggregate moves, the old one, the new one of twice its size and the incoming one
        (&double, buf * 7 / 2, false),
        (&double, buf * 7 / 2, true),
    ] {
        let ax = axioms(body);
        let all: Vec<&AxiomKind> = ax.iter().collect();
        // the control without a cap takes the attempt
        let mut sat = fresh(Opts::default());
        sat.saturate(&all, None, &limits(Opts::default())).unwrap();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        let granted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let g = granted.clone();
        let l = if pool {
            Limits {
                threads: 1,
                charge: Some(std::sync::Arc::new(move |n| {
                    g.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n <= cap
                })),
                ..Limits::default()
            }
        } else {
            Limits {
                threads: 1,
                max_memory: Some(cap),
                ..Limits::default()
            }
        };
        let mut sat = fresh(Opts::default());
        let (res, sample) = measure(|| sat.saturate(&all, None, &l));
        match &res {
            Err(Error::Memory { .. }) => {}
            Ok(out) => assert!(
                out.stats.dl_over_budget || !sat.dl_data_last,
                "the attempt took the run under the cap of {cap}, pool {pool}"
            ),
            Err(e) => panic!("{e:?}"),
        }
        assert!(
            sample.peak <= cap,
            "{} bytes live under the cap of {cap}, pool {pool}",
            sample.peak
        );
    }
}

/// A datatype definition outside OWL 2 EL asks for the attempt when the only property of
/// its component is one that only an axiom outside OWL 2 EL names, and that Tier D takes
/// without the attempt, whether the probe's components put it on the checker or only the
/// attempt's do (roadmap item 1388).
#[test]
fn a_definition_alone_asks_for_the_attempt() {
    for filler in [
        "DataMinCardinality(1 :d xsd:integer)",
        "DataSomeValuesFrom(:d xsd:integer)",
    ] {
        let body = format!(
            "DatatypeDefinition(:small DatatypeRestriction(xsd:integer xsd:maxInclusive \"3\"^^xsd:integer))\n\
             SubClassOf(:K ObjectMinCardinality(0 :r {filler}))\n{UNION}"
        );
        let (sat, a, _) = run(&body, Opts::default());
        assert!(sat.dl_data_last, "{filler}: {:?}", sat.dl_data_why);
        assert!(a.excluded.is_empty(), "{filler}: {:?}", a.excluded);
    }
}

#[test]
fn a_definition_alone_asks_for_a_rooted_data_attempt() {
    let o = Opts {
        rooted: true,
        ..Opts::default()
    };
    for filler in [
        "DataMinCardinality(1 :d xsd:integer)",
        "DataSomeValuesFrom(:d xsd:integer)",
    ] {
        let body = format!(
            "ClassAssertion(:Anchor :a)\n\
             SubClassOf(:K ObjectMinCardinality(0 :r {filler}))\n{UNION}"
        );
        let (sat, _, _) = run(&body, o);
        assert!(!sat.dl_data_last);
        let (sat, got, _) = run(&format!("{body}\n{ROOTED_DEFINITION}"), o);
        assert!(sat.dl_data_last, "{filler}: {:?}", sat.dl_data_why);
        assert!(got.excluded.is_empty(), "{filler}: {:?}", got.excluded);
    }
}

#[test]
fn datatype_component_preparation_stops_during_the_definition_copy() {
    use super::admission_test::TestDeadline;
    use super::numeric::tests::measure;
    use std::sync::{Arc, atomic::AtomicUsize};

    let width = 16 * RANGE_POLL_STEP;
    let range = DataRange::OneOf(
        (0..width)
            .map(|i| {
                Literal::typed(
                    format!("{i:0128}"),
                    "http://www.w3.org/2001/XMLSchema#integer",
                )
            })
            .collect(),
    );
    let mut held = axioms(&format!(
        "ClassAssertion(:Anchor :a)\n\
         SubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom(:d xsd:integer)))\n{UNION}"
    ));
    held.push(AxiomKind::DatatypeDefinition(
        Datatype::new("urn:dt:first"),
        range.clone(),
    ));
    held.push(AxiomKind::DatatypeDefinition(
        Datatype::new("urn:dt:next"),
        range,
    ));
    let all: Vec<&AxiomKind> = held.iter().collect();
    for error in [Error::Cancelled, Error::Timeout] {
        let deadline = Arc::new(TestDeadline::future());
        let grants = Arc::new(AtomicUsize::new(0));
        let copy_polls = Arc::new(AtomicUsize::new(0));
        let expire_on_grant = error == Error::Timeout;
        let l = Limits {
            deadline: Some(deadline.instant()),
            charge: Some(Arc::new({
                let grants = grants.clone();
                let deadline = deadline.clone();
                move |_| {
                    if grants.fetch_add(1, Ordering::Relaxed) == 0 && expire_on_grant {
                        deadline.expire();
                    }
                    true
                }
            })),
            cancelled: Some(Arc::new({
                let grants = grants.clone();
                let copy_polls = copy_polls.clone();
                move || {
                    if grants.load(Ordering::Relaxed) == 0
                        || copy_polls.fetch_add(1, Ordering::Relaxed) != 1
                    {
                        return false;
                    }
                    // A re-poll would see Timeout in place of this one-shot Cancelled.
                    deadline.expire();
                    true
                }
            })),
            ..Limits::default()
        };
        let budget = numeric::Budget::new(&l, 0, None);
        let (result, sample) = measure(|| dt_comps(&all, &all, &budget, &l));
        assert_eq!(
            grants.load(Ordering::Relaxed),
            1,
            "the stop must prevent admission of the second definition"
        );
        assert!(
            sample.peak < width * 128 / 2,
            "the stop must prevent most of the first copy, peak was {}",
            sample.peak
        );
        assert_eq!(result.err(), Some(error));
        assert_eq!(budget.retained_storage(), (0, 0));
    }
}

#[test]
fn datatype_component_preparation_stops_inside_nested_definition_comparison() {
    use super::admission_test::{Point, TestDeadline, with_point_hook};
    use super::numeric::tests::measure;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, atomic::AtomicBool};

    let facet =
        |n| format!(r#"DatatypeRestriction(xsd:integer xsd:minInclusive "{n}"^^xsd:integer)"#);
    let common = (100..132).map(facet).collect::<Vec<_>>().join(" ");
    let wide = format!(
        "DatatypeDefinition(:wide DataUnionOf(DataIntersectionOf({common} {}) \
         DataIntersectionOf({common} {})))",
        facet(198),
        facet(199)
    );
    let source = format!("ClassAssertion(:Anchor :a)\n{UNION}\n{wide}\n{ROOTED_DEFINITION}");
    let with_property = |d| {
        format!(
            "{source}\nSubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom({d} xsd:integer)))"
        )
    };
    let hidden = with_property(":d");
    let held = axioms(&hidden);
    let all: Vec<_> = held.iter().collect();
    for expected in [Some(Error::Cancelled), Some(Error::Timeout), None] {
        let deadline = Arc::new(TestDeadline::future());
        let armed = Arc::new(AtomicBool::new(false));
        let visits = Rc::new(Cell::new(0));
        let comparison_polls = Rc::new(Cell::new(0));
        let timeout = expected == Some(Error::Timeout);
        let limits = Limits {
            deadline: Some(deadline.instant()),
            cancelled: Some(Arc::new({
                let deadline = deadline.clone();
                let armed = armed.clone();
                move || {
                    if !armed.swap(false, Ordering::Relaxed) {
                        return false;
                    }
                    // The one-shot cancellation must survive a later deadline check.
                    deadline.expire();
                    true
                }
            })),
            ..Limits::default()
        };
        let budget = numeric::Budget::new(&limits, 0, None);
        let mut baseline = budget.scratch_guard();
        baseline.grow(128).unwrap();
        let (result, sample) = with_point_hook(
            {
                let visits = visits.clone();
                let comparison_polls = comparison_polls.clone();
                let stopping = expected.is_some();
                move |point| match point {
                    Point::DatatypeDefinitionVisit => visits.set(visits.get() + 1),
                    Point::AxiomCopySetComparePoll { operands: 2 } if visits.get() == 1 => {
                        // Only the union has two operands. Its sole key comparison is
                        // between the two wide intersections. By its second checkpoint
                        // it has descended into their common prefix.
                        comparison_polls.set(comparison_polls.get() + 1);
                        if stopping && comparison_polls.get() == 2 {
                            armed.store(true, Ordering::Relaxed);
                            if timeout {
                                deadline.expire();
                            }
                        }
                    }
                    _ => {}
                }
            },
            || measure(|| dt_comps(&all, &all, &budget, &limits).map(drop)),
        );
        assert!(
            comparison_polls.get() >= 2,
            "the nested comparison was not polled"
        );
        if expected.is_some() {
            assert_eq!(
                comparison_polls.get(),
                2,
                "comparison continued after its stop"
            );
            assert_eq!(
                visits.get(),
                1,
                "the stop must prevent visiting the later definition"
            );
        } else {
            assert_eq!(visits.get(), 2, "both definitions should be visited");
            assert_eq!(sample.live, 0);
            assert!(sample.peak > 0 && sample.peak <= budget.peak() - baseline.bytes());
        }
        assert_eq!(result.err(), expected);
        assert_eq!(budget.retained_storage(), (0, baseline.bytes()));
    }

    let o = Opts {
        rooted: true,
        ..Opts::default()
    };
    let (sat, got, _) = run(&hidden, o);
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(got.consistent && got.excluded.is_empty(), "{got:?}");
    for body in [
        source.clone(),
        with_property("owl:topDataProperty"),
        with_property("owl:bottomDataProperty"),
    ] {
        let (sat, got, _) = run(&body, o);
        assert!(!sat.dl_data_last && sat.dl_data_why.is_none(), "{body}");
        assert!(got.excluded.iter().any(|k| k.contains("wide")), "{got:?}");
    }
}

/// A typed stop at a checked definition comparison inside Tier D normalization, with the
/// projected reader and the bounded pair scope live, ends that scope and returns the
/// first stop before any measurement or publication (roadmap items 1303 and 1599).
#[test]
fn a_stop_in_a_projected_definition_comparison_ends_the_pair_scope_with_its_first_error() {
    use super::admission_test::{Point, TestDeadline, with_point_hook};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::{Arc, atomic::AtomicBool};

    let facet =
        |n| format!(r#"DatatypeRestriction(xsd:integer xsd:minInclusive "{n}"^^xsd:integer)"#);
    let common = (100..132).map(facet).collect::<Vec<_>>().join(" ");
    let wide = format!(
        "DatatypeDefinition(:wide DataUnionOf(DataIntersectionOf({common} {}) \
         DataIntersectionOf({common} {})))",
        facet(198),
        facet(199)
    );
    let pattern = profile_exclusion(axioms(STANDALONE_PATTERN).remove(0));
    for rooted in [false, true] {
        let anchor = if rooted {
            "ClassAssertion(:Anchor :a)\n"
        } else {
            ""
        };
        let body = format!(
            "{anchor}{UNION}\n{wide}\n{ROOTED_DEFINITION}\n{STANDALONE_PATTERN}\n\
             SubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom(:d xsd:integer)))"
        );
        let held = axioms(&body);
        let all: Vec<_> = held.iter().collect();
        // The unstopped control runs first and shows that the stop's poll is reached.
        for stop_at in [None, Some(2)] {
            let deadline = Arc::new(TestDeadline::future());
            let armed = Arc::new(AtomicBool::new(false));
            let l = Limits {
                threads: 1,
                rooted,
                counting: false,
                // A cap that refuses nothing still opens the bounded pair scope.
                max_memory: Some(usize::MAX),
                deadline: Some(deadline.instant()),
                cancelled: Some(Arc::new({
                    let deadline = deadline.clone();
                    let armed = armed.clone();
                    move || {
                        if !armed.swap(false, Ordering::Relaxed) {
                            return false;
                        }
                        // A re-poll would see Timeout in place of this one-shot Cancelled.
                        deadline.expire();
                        true
                    }
                })),
                ..Limits::default()
            };
            let filled = Rc::new(Cell::new(false));
            let comparison_polls = Rc::new(Cell::new(0usize));
            let points = Rc::new(RefCell::new(Vec::new()));
            let mut sat = fresh(Opts::default());
            let result = with_point_hook(
                {
                    let filled = filled.clone();
                    let comparison_polls = comparison_polls.clone();
                    let points = points.clone();
                    move |point| match point {
                        Point::DataSelectionFill(_) => filled.set(true),
                        // Only Tier D normalization reports this poll. After the fill,
                        // the selected reader and the pair scope are live.
                        Point::TierDDefinitionComparePoll if filled.get() => {
                            comparison_polls.set(comparison_polls.get() + 1);
                            if stop_at == Some(comparison_polls.get()) {
                                armed.store(true, Ordering::Relaxed);
                            }
                        }
                        Point::DataSelectionReserve { .. }
                        | Point::DataSelectionNormalized { .. }
                        | Point::DataSelectionPublish { .. }
                        | Point::DataSelectionDropped { .. }
                        | Point::DataSelectionStopped { .. } => points.borrow_mut().push(point),
                        _ => {}
                    }
                },
                || build_data_attempt(&mut sat, &all, &l),
            );
            let points = points.take();
            let [
                Point::DataSelectionReserve {
                    scratch: reserved,
                    selected,
                    ..
                },
                rest @ ..,
            ] = points.as_slice()
            else {
                panic!("rooted {rooted}: the projected reader was not reserved: {points:?}");
            };
            match stop_at {
                Some(n) => {
                    assert_eq!(
                        comparison_polls.get(),
                        n,
                        "rooted {rooted}: the comparison continued after its stop"
                    );
                    let [
                        Point::DataSelectionStopped {
                            projecting: true,
                            pair_before,
                            pair,
                            scratch,
                        },
                    ] = rest
                    else {
                        panic!("rooted {rooted}: the stop missed its latched exit: {points:?}");
                    };
                    assert!(
                        pair_before.is_some(),
                        "rooted {rooted}: the bounded pair scope was not live"
                    );
                    assert_eq!(
                        *pair, None,
                        "rooted {rooted}: the stop left the pair scope open"
                    );
                    assert_eq!(
                        *scratch,
                        reserved + selected,
                        "rooted {rooted}: the stop left pair storage held"
                    );
                    assert_eq!(
                        result.err(),
                        Some(Error::Cancelled),
                        "rooted {rooted}: the first typed stop was lost"
                    );
                    assert_eq!(sat.dl_data_wired, 0);
                }
                None => {
                    assert!(
                        comparison_polls.get() >= 2,
                        "rooted {rooted}: the definition comparison was not polled"
                    );
                    assert!(
                        matches!(
                            rest,
                            [
                                Point::DataSelectionNormalized { .. },
                                Point::DataSelectionPublish { .. },
                                Point::DataSelectionDropped { .. },
                            ]
                        ),
                        "rooted {rooted}: {points:?}"
                    );
                    result.unwrap();
                    assert_eq!(sat.dl_data_wired, 1, "{:?}", sat.dl_data_why);
                    assert_eq!(sat.excluded(), std::slice::from_ref(&pattern));
                }
            }
        }
    }
}

#[test]
fn datatype_definition_preparation_keeps_the_grant_floor_and_refusal_kind() {
    use super::numeric::tests::measure;
    use std::sync::{Arc, atomic::AtomicBool};

    let held = axioms("DatatypeDefinition(:only xsd:integer)");
    let [AxiomKind::DatatypeDefinition(d, r)] = held.as_slice() else {
        unreachable!();
    };
    let all: Vec<_> = held.iter().collect();
    let entry = std::mem::size_of::<(Datatype, Arc<DataRange>)>();
    let floor =
        16 * (entry + 1) + entry + d.as_str().len() + dtcheck::range::data_range_bytes(r) + 48;
    let limits = Limits {
        max_memory: Some(floor),
        ..Limits::default()
    };
    let budget = numeric::Budget::new(&limits, 0, None);
    let (result, sample) = measure(|| dt_comps(&all, &all, &budget, &limits).map(drop));
    result.unwrap();
    assert_eq!(
        budget.peak(),
        floor,
        "the copier already has credit for both IRIs"
    );
    assert_eq!(budget.retained_storage(), (0, 0));
    assert_eq!(sample.live, 0);

    for (limits, limit) in [
        (
            Limits {
                max_memory: Some(floor - 1),
                ..Limits::default()
            },
            floor - 1,
        ),
        (
            Limits {
                charge: Some(Arc::new(|_| false)),
                ..Limits::default()
            },
            usize::MAX,
        ),
    ] {
        let budget = numeric::Budget::new(&limits, 0, None);
        let err = dt_comps(&all, &all, &budget, &limits).err();
        assert_eq!(err, Some(Error::Memory { limit, used: floor }));
        assert_eq!(budget.retained_storage(), (0, 0));
    }

    let component =
        axioms("SubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom(:d xsd:integer)))");
    let component: Vec<_> = component.iter().collect();
    for axioms in [&all, &component] {
        let armed = Arc::new(AtomicBool::new(false));
        let limits = Limits {
            charge: Some(Arc::new({
                let armed = armed.clone();
                move |_| {
                    armed.store(true, Ordering::Relaxed);
                    false
                }
            })),
            cancelled: Some(Arc::new(move || armed.swap(false, Ordering::Relaxed))),
            ..Limits::default()
        };
        let budget = numeric::Budget::new(&limits, 0, None);
        assert_eq!(
            dt_comps(axioms, axioms, &budget, &limits).err(),
            Some(Error::Cancelled),
            "the stop signaled by the refusing pool takes precedence"
        );
        assert_eq!(budget.retained_storage(), (0, 0));
    }
}

#[test]
fn datatype_definition_backing_stays_in_the_installed_and_refreshed_baseline() {
    use super::admission_test::{Point, with_point_hook};
    use super::numeric::tests::{measure, sample};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, atomic::AtomicBool};

    let mut held = axioms(&format!(
        "ClassAssertion(:Anchor :a)\n\
         SubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom(:d xsd:integer)))\n{UNION}"
    ));
    let definition = AxiomKind::DatatypeDefinition(
        Datatype::new("urn:dt:wide"),
        DataRange::OneOf(
            (0..20)
                .map(|i| Literal::typed(i.to_string(), "http://www.w3.org/2001/XMLSchema#integer"))
                .collect(),
        ),
    );
    let (bulk, bulk_sample) = measure(|| definition.clone());
    let (rebuilt, rebuilt_sample) =
        measure(|| copy::copy_axiom_checked(&definition, |_| Ok::<(), Error>(())).unwrap());
    assert_eq!(bulk, rebuilt);
    // A bulk-built set has two leaves. The checked copy inserts in order and has three.
    assert_eq!(rebuilt_sample.alloc_events, bulk_sample.alloc_events + 1);
    assert!(rebuilt_sample.live > bulk_sample.live);
    held.push(definition);
    let all: Vec<_> = held.iter().collect();

    let stopped = Arc::new(AtomicBool::new(false));
    let cap = 32 * 1024;
    let limits = Limits {
        max_memory: Some(cap),
        rooted: true,
        cancelled: Some(Arc::new({
            let stopped = stopped.clone();
            move || stopped.swap(false, Ordering::Relaxed)
        })),
        ..Limits::default()
    };
    let budget = numeric::Budget::new(&limits, 0, None);
    let mut sat = Saturation::new();
    sat.dl_data = DataMode::Attempt;
    let initial = sat.interner.bytes();
    budget.baseline(initial).unwrap();
    sat.interner.ranges.begin(budget.clone());

    let installed = Rc::new(Cell::new(None));
    let (result, _) = with_point_hook(
        {
            let installed = installed.clone();
            let mut before = None;
            move |point| match point {
                Point::DatatypeDefinitionVisit => before = Some(sample().live),
                Point::DatatypeComponentsRetained { base, scratch } => {
                    let live =
                        sample().live - before.expect("definition visit before installation");
                    installed.set(Some((base, scratch, live)));
                    // Stop before serial normalization replaces the installed baseline.
                    stopped.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        },
        || {
            measure(|| {
                sat.build_inner(
                    &all,
                    &Vec::new(),
                    None,
                    1,
                    0,
                    &limits,
                    AttemptProvenance::OriginalDefault,
                    None,
                    None,
                )
            })
        },
    );
    assert_eq!(result.err(), Some(Error::Cancelled));
    let (base, scratch, live) = installed.get().expect("checker tables were installed");
    assert_eq!((base, scratch), budget.retained_storage());
    assert_eq!(scratch, 0);
    assert!(live >= rebuilt_sample.live);
    assert!(
        base - initial >= live,
        "installed checker baseline misses live storage: retained {}, live {live}",
        base - initial
    );

    let run = sat.interner.dt_run.as_ref().expect("retained checker");
    assert!(run.comps.checker(&DataProperty::new("urn:dt:d")));
    let retained = sat.interner.dt_run_static_bytes();
    let mut checks = 0;
    let polled = sat
        .interner
        .dt_run_static_bytes_poll(&mut || {
            checks += 1;
            Ok::<(), Error>(())
        })
        .unwrap();
    assert_eq!(checks, 23); // component, definition, range and 20 literals
    assert_eq!(polled, retained);
    assert_eq!(retained, base - initial);

    let mut out = Normalized::default();
    let without_checker =
        sat.interner.core_bytes() + sat.interner.canon_bytes() + out.ax.rough_bytes();
    normalize_axioms(
        &all[1..2],
        0,
        &[false],
        &mut sat.interner,
        &mut out,
        &limits,
        None,
    )
    .unwrap();
    assert_eq!(budget.retained_storage(), (without_checker + retained, 0));
    // This request would pass if the refreshed baseline omitted the live leaf.
    let request = cap - without_checker - live + 1;
    assert_eq!(
        budget.reserve(request).err(),
        Some(Error::Memory {
            limit: cap,
            used: without_checker + retained + request,
        })
    );
    assert_eq!(budget.retained_storage(), (without_checker + retained, 0));
    drop(sat.interner.dt_run.take());
    let after_drop = sat.interner.bytes() + out.ax.rough_bytes();
    budget.refresh_base(after_drop).unwrap();
    let reservation = budget.reserve(request).unwrap();
    drop(reservation);
    assert_eq!(budget.retained_storage(), (after_drop, 0));
}

/// A component decline keeps the pass without the attempt across successive edits neutral
/// to the tier, and a data edit that makes the component fit lets the attempt take the
/// run (roadmap item 1387).
#[test]
fn a_component_decline_stays_across_successive_neutral_edits() {
    let _eager = EagerOnly::new();
    let b3 = "SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))";
    let b4 = "SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))";
    let body = format!(
        "FunctionalDataProperty(:e)\n\
         SubClassOf(:B1 DataHasValue(:e \"1\"^^xsd:integer))\n\
         SubClassOf(:B2 DataHasValue(:e \"2\"^^xsd:integer))\n\
         {b3}\n{b4}\n\
         SubClassOf(:K :L)\n\
         SubClassOf(:M :L)\n{UNION}"
    );
    let o = Opts {
        cap: Some(8),
        ..Opts::default()
    };
    let mut held = axioms(&body);
    let mut text = body.clone();
    let names = classes(&body);
    let mut sat = fresh(o);
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(o)).unwrap();
    assert!(!sat.dl_data_last);
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|w| w.contains("Cap")),
        "{:?}",
        sat.dl_data_why
    );
    let wired = sat.dl_data_wired;
    for (removed, neutral) in [
        (vec!["SubClassOf(:K :L)"], true),
        (vec!["SubClassOf(:M :L)"], true),
        (vec![b3, b4], false),
    ] {
        let rem: Vec<AxiomKind> = removed.iter().flat_map(|a| axioms(a)).collect();
        for r in &rem {
            let i = held.iter().position(|k| k == r).expect("a held axiom");
            held.remove(i);
        }
        for r in &removed {
            text = text.replacen(r, "", 1);
        }
        let all: Vec<&AxiomKind> = held.iter().collect();
        let rem_refs: Vec<&AxiomKind> = rem.iter().collect();
        let out = sat
            .saturate(
                &all,
                Some(Changes {
                    added: &[],
                    removed: &rem_refs,
                }),
                &limits(o),
            )
            .unwrap();
        let got = answer(&sat, out.consistent, &names);
        let mut again = fresh(o);
        let o2 = again.saturate(&all, None, &limits(o)).unwrap();
        assert_eq!(got, answer(&again, o2.consistent, &names), "{removed:?}");
        if neutral {
            assert!(!sat.dl_data_last, "{removed:?}");
            assert!(out.stats.incremental, "{removed:?}: the contexts are kept");
            assert_eq!(sat.dl_data_wired, wired, "{removed:?}: no attempt is wired");
        } else {
            assert!(sat.dl_data_last, "{removed:?}: {:?}", sat.dl_data_why);
            assert!(sat.dl_data_wired > wired, "{removed:?}");
        }
    }
}

/// A disjointness of data properties and a datatype definition outside OWL 2 EL ask for
/// the attempt when no data restriction does (roadmap item 1388).
#[test]
fn a_disjointness_alone_asks_for_the_attempt() {
    for extra in [
        "",
        "DatatypeDefinition(:small DatatypeRestriction(xsd:integer xsd:maxInclusive \"3\"^^xsd:integer))",
    ] {
        let body = format!("DisjointDataProperties(:d :e)\n{extra}\n{UNION}");
        let (sat, a, _) = run(&body, Opts::default());
        assert!(sat.dl_data_last, "{body}: {:?}", sat.dl_data_why);
        assert!(a.excluded.is_empty(), "{body}: {:?}", a.excluded);
        assert!(sat.excluded().is_empty(), "{body}");
    }
}

/// The negative maximum and exact data restrictions take the largest cardinality, whose
/// successor the checker counts (roadmap item 1388).
#[test]
fn the_largest_data_cardinality_is_taken_in_negative_positions() {
    let data = "SubClassOf(:B DataHasValue(:d \"true\"^^xsd:boolean))";
    // at most 4,294,967,295 booleans always holds, so every class is below :A
    let body =
        format!("SubClassOf(DataMaxCardinality(4294967295 :d xsd:boolean) :A)\n{data}\n{UNION}");
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    for c in ["B", "X", "Y", "Z"] {
        assert!(holds(&a, c, "A"), "{c}: {a:?}");
    }
    // exactly 4,294,967,295 booleans never holds, so nothing is below :A
    let body =
        format!("SubClassOf(DataExactCardinality(4294967295 :d xsd:boolean) :A)\n{data}\n{UNION}");
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    for c in ["B", "X", "Y", "Z"] {
        assert!(!holds(&a, c, "A"), "{c}: {a:?}");
    }
}

/// The probe's view of the attempt's definitions is gone before its charge is released,
/// so a large definition that a later report copies is not live twice, and a run whose
/// probe cannot ask for an attempt builds no such view, under the caller's limit and the
/// pool's grant alone (roadmap item 1388).
#[test]
fn the_probe_holds_no_copy_of_the_definitions() {
    use super::numeric::tests::measure;
    let mut values = String::from("DataOneOf(");
    for i in 0..20_000 {
        values.push_str(&format!(" \"{i}\"^^xsd:integer"));
    }
    values.push(')');
    let def = format!("DatatypeDefinition(:big {values})");
    let body = format!(
        "{def}\nSubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom(:d xsd:integer)))\n{UNION}"
    );
    // the definition's range as the definitions hold it
    let copy = super::dtcheck::range::data_range_bytes(match &axioms(&def)[0] {
        AxiomKind::DatatypeDefinition(_, r) => r,
        _ => unreachable!(),
    });
    assert!(copy > 1 << 20, "{copy}");
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    for (name, tierd_data, counting, view) in [
        ("the probe", true, false, true),
        ("no data attempts", false, false, false),
        ("counting", true, true, true),
    ] {
        for pool in [false, true] {
            let cap = 1usize << 30;
            let granted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let g = granted.clone();
            let mut l = Limits {
                threads: 1,
                tierd_data,
                counting,
                ..Limits::default()
            };
            if pool {
                l.charge = Some(std::sync::Arc::new(move |n| {
                    g.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n <= cap
                }));
            } else {
                l.max_memory = Some(cap);
            }
            super::DEFS_VIEW.with(|v| v.set(None));
            let mut sat = fresh(Opts::default());
            let (res, _) = measure(|| sat.saturate(&all, None, &l));
            res.unwrap();
            let seen = super::DEFS_VIEW.with(|v| v.take());
            if view {
                let (before, after) = seen.expect("the probe builds the view");
                assert!(
                    after < before + copy / 2,
                    "{name}, pool {pool}: {} bytes stay live after the view, for a copy of {copy}",
                    after.saturating_sub(before)
                );
                assert!(sat.dl_data_last, "{name}: {:?}", sat.dl_data_why);
            } else {
                assert!(seen.is_none(), "{name}, pool {pool}: the view was built");
                assert!(!sat.dl_data_last, "{name}");
            }
        }
    }
}

/// The probe's view keeps nothing that grows with the number of definitions it matches,
/// on a run that goes on past a probe that refuses the attempt for an individual, under
/// the caller's limit and the pool's grant alone (roadmap item 1388).
#[test]
fn the_probe_keeps_nothing_per_matching_definition() {
    use super::numeric::tests::measure;
    let left = |n: usize, pool: bool| {
        let mut body = String::from(
            "SubClassOf(:K ObjectMinCardinality(0 :r DataSomeValuesFrom(:d xsd:integer)))\n\
             ClassAssertion(:A :i)\n",
        );
        body.push_str(UNION);
        for i in 0..n {
            body.push_str(&format!(
                "\nDatatypeDefinition(:t{i} DatatypeRestriction(xsd:integer xsd:maxInclusive \"{i}\"^^xsd:integer))"
            ));
        }
        let ax = axioms(&body);
        let all: Vec<&AxiomKind> = ax.iter().collect();
        let cap = 1usize << 30;
        let granted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let g = granted.clone();
        let mut l = Limits {
            threads: 1,
            rooted: false,
            ..Limits::default()
        };
        if pool {
            l.charge = Some(std::sync::Arc::new(move |n| {
                g.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n <= cap
            }));
        } else {
            l.max_memory = Some(cap);
        }
        super::DEFS_VIEW.with(|v| v.set(None));
        let mut sat = fresh(Opts::default());
        let (res, _) = measure(|| sat.saturate(&all, None, &l));
        res.unwrap();
        assert!(!sat.dl_data_last, "{n}: {:?}", sat.dl_data_why);
        let (before, after) = super::DEFS_VIEW
            .with(|v| v.take())
            .expect("the probe builds the view");
        after.saturating_sub(before)
    };
    for pool in [false, true] {
        let one = left(1, pool);
        let wide = left(2000, pool);
        assert!(
            wide <= one + 1024,
            "pool {pool}: {wide} bytes stay after the view of 2,000 definitions, {one} after one"
        );
    }
}

// --- Data attempts in runs that count (roadmap item 1386) ---

fn counting() -> Opts {
    Opts {
        counting: true,
        ..Opts::default()
    }
}

/// `o` as a run before data attempts.
fn before(o: Opts) -> Opts {
    Opts {
        no_probe: true,
        ..o
    }
}

/// Runs `body` with `o` at one and four threads and asserts that the answers agree, that
/// both come from a data attempt that takes every axiom, and returns the answer.
fn attempt(body: &str, o: Opts) -> Answer {
    let (sat, a, stats) = run(body, Opts { threads: 1, ..o });
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    // a run counts exactly when it may and the body has a construct that needs counting
    let needs = [
        "ObjectMinCardinality(",
        "ObjectMaxCardinality(",
        "ObjectExactCardinality(",
        "FunctionalObjectProperty(",
        "InverseFunctionalObjectProperty(",
        "DisjointObjectProperties(",
        "AsymmetricObjectProperty(",
    ]
    .iter()
    .any(|c| body.contains(c));
    assert_eq!(sat.dl_counted, o.counting && needs);
    assert!(sat.dl_data_why.is_none());
    assert_eq!(stats.tier, Tier::Disjunctive);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    let (sat4, a4, _) = run(body, Opts { threads: 4, ..o });
    assert!(sat4.dl_data_last, "{:?}", sat4.dl_data_why);
    assert_eq!(a, a4, "one and four threads");
    a
}

#[test]
fn a_counting_run_takes_functional_object_properties_beside_data() {
    // the twin of counting_object_axioms_keep_the_horn_rules
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
    );
    let a = attempt(&body, counting());
    assert!(a.consistent && a.unsat.is_empty());
    // the counting run before data attempts left the union out
    assert!(!run(&body, before(counting())).1.excluded.is_empty());
    let body = format!(
        "SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) ObjectMaxCardinality(1 :r))\n{UNION}"
    );
    let b = attempt(&body, counting());
    assert!(b.consistent && b.unsat.is_empty());
    assert!(!run(&body, before(counting())).1.excluded.is_empty());
    // without counting both keep the Horn rules, as before
    let (sat, _, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last && sat.dl_data_why.is_none());
}

#[test]
fn successors_merged_by_a_functional_object_property_meet_their_values() {
    // A's two r-successors are one, which holds d=1 and d=2 of a functional d
    let premises = "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :C))\n\
         SubClassOf(:B DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:C DataHasValue(:d VALUE))\n\
         EquivalentClasses(:BC ObjectIntersectionOf(:B :C))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :BC) :E)";
    let functional = format!("FunctionalDataProperty(:d)\n{UNION}\n{premises}");
    let conflict = functional.replace("VALUE", "\"2\"^^xsd:integer");
    let a = attempt(&conflict, counting());
    assert!(a.unsat.contains("A"), "{a:?}");
    assert!(!a.unsat.contains("B") && !a.unsat.contains("C"));
    // the same value, or two values of a property that is not functional, keep A
    let same = functional.replace("VALUE", "\"1\"^^xsd:integer");
    let a = attempt(&same, counting());
    assert!(!a.unsat.contains("A") && holds(&a, "A", "E"), "{a:?}");
    let plain = format!("{UNION}\n{premises}").replace("VALUE", "\"2\"^^xsd:integer");
    let a = attempt(&plain, counting());
    assert!(!a.unsat.contains("A") && holds(&a, "A", "E"), "{a:?}");
    assert!(!a.unsat.contains("BC"));
}

#[test]
fn a_data_restriction_qualifies_a_maximum_and_an_exact_cardinality() {
    // both successors have an integer value, so at most one of them makes them one
    for bound in [
        "ObjectMaxCardinality(1 :r DataSomeValuesFrom(:d xsd:integer))",
        "ObjectExactCardinality(1 :r DataSomeValuesFrom(:d xsd:integer))",
    ] {
        let body = format!(
            "{UNION}\n\
             SubClassOf(:A {bound})\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B DataHasValue(:d \"1\"^^xsd:integer))))\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:C DataHasValue(:d \"2\"^^xsd:integer))))\n\
             EquivalentClasses(:BC ObjectIntersectionOf(:B :C))\n\
             SubClassOf(ObjectSomeValuesFrom(:r :BC) :E)"
        );
        let a = attempt(&body, counting());
        assert!(holds(&a, "A", "E"), "{bound}: {a:?}");
        assert!(!a.unsat.contains("A"));
        let a = attempt(&format!("FunctionalDataProperty(:d)\n{body}"), counting());
        assert!(a.unsat.contains("A"), "{bound}: {a:?}");
        // a value outside the qualifier keeps the successors apart
        let body = body.replace(
            "DataHasValue(:d \"2\"^^xsd:integer)",
            "DataHasValue(:d \"x\"^^xsd:string)",
        );
        let a = attempt(&format!("FunctionalDataProperty(:d)\n{body}"), counting());
        assert!(
            !a.unsat.contains("A") && !holds(&a, "A", "E"),
            "{bound}: {a:?}"
        );
    }
}

#[test]
fn a_data_restriction_qualifies_a_minimum_in_a_negative_position() {
    // A's two successors have different values of a functional d, so they are two
    let body = format!(
        "{UNION}\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(ObjectMinCardinality(2 :r DataSomeValuesFrom(:d xsd:integer)) :E)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:F ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:F ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:int)))"
    );
    let a = attempt(&body, counting());
    assert!(holds(&a, "A", "E"), "{a:?}");
    // the same value twice may be one successor
    assert!(!holds(&a, "F", "E"), "{a:?}");
}

#[test]
fn a_rooted_counting_run_merges_a_named_and_an_anonymous_successor() {
    let body = |value: &str| {
        format!(
            "{UNION}\n\
             FunctionalObjectProperty(:r)\n\
             FunctionalDataProperty(:d)\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
             ClassAssertion(:A :a)\n\
             ObjectPropertyAssertion(:r :a :b)\n\
             DataPropertyAssertion(:d :b \"{value}\"^^xsd:integer)"
        )
    };
    let o = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    for cap in [None, Some(1)] {
        let o = Opts { cap, ..o };
        let a = attempt(&body("2"), o);
        assert!(!a.consistent, "{a:?}");
        let a = attempt(&body("1"), o);
        assert!(a.consistent, "{a:?}");
        // Without the functionality of r the successors stay apart.
        let a = attempt(&body("2").replace("FunctionalObjectProperty(:r)\n", ""), o);
        assert!(a.consistent, "{a:?}");
    }
}

#[test]
fn counting_and_its_absence_agree_where_both_take_the_run() {
    for body in [
        format!(
            "FunctionalDataProperty(:d)\n\
             SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
             SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
             SubClassOf(:B :E)\n\
             SubClassOf(:C :E)\n{UNION}"
        ),
        format!(
            "FunctionalDataProperty(:d)\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
             SubClassOf(:A ObjectAllValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
             SubClassOf(:B DataHasValue(:d \"2\"^^xsd:integer))\n{UNION}"
        ),
    ] {
        let plain = attempt(&body, Opts::default());
        let counted = attempt(&body, counting());
        assert_eq!(plain, counted);
    }
}

#[test]
fn a_decline_without_counting_does_not_keep_a_counting_run_from_its_attempt() {
    // Tier D without counting leaves the maximum of two out, which the Horn rules do not
    // take, so the attempt declines; with counting it takes the run
    let body = format!(
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:U ObjectMaxCardinality(2 :r))\n{UNION}"
    );
    let mut held = axioms(&body);
    let mut sat = fresh(Opts::default());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(Opts::default())).unwrap();
    assert!(!sat.dl_data_last && sat.dl_data_why.is_some());
    let add = axioms("SubClassOf(:W :V)");
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    held.extend(add.iter().cloned());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.dl_data_why = None;
    let out = sat
        .saturate(
            &all,
            Some(Changes {
                added: &add_refs,
                removed: &[],
            }),
            &limits(counting()),
        )
        .unwrap();
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    let text = format!("{body}\nSubClassOf(:W :V)");
    let a = answer(&sat, out.consistent, &classes(&text));
    assert_eq!(a, attempt(&text, counting()));
}

#[test]
fn a_counting_restriction_in_a_data_property_domain_activates_counting() {
    // the only counting construct is inside DataPropertyDomain, in positive position
    let body = format!(
        "DataPropertyDomain(:d ObjectMaxCardinality(2 :r))\n\
         SubClassOf(:A DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :C))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :D))\n\
         DisjointClasses(:B :C :D)\n{UNION}"
    );
    let a = attempt(&body, counting());
    assert!(a.unsat.contains("A"), "{a:?}");
    assert!(!a.unsat.contains("B") && !a.unsat.contains("C") && !a.unsat.contains("D"));
    let relaxed = body.replace("ObjectMaxCardinality(2 :r)", "ObjectMaxCardinality(3 :r)");
    let a = attempt(&relaxed, counting());
    assert!(!a.unsat.contains("A"), "{a:?}");

    // rooted variant: a positive minimum >= 2 only requires counting in a rooted run
    let rooted_body = format!(
        "DataPropertyDomain(:d ObjectMinCardinality(2 :r :B))\n\
         DataPropertyAssertion(:d :a \"1\"^^xsd:integer)\n\
         EquivalentClasses(:B ObjectOneOf(:b))\n{UNION}"
    );
    let rooted_counting = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let a = attempt(&rooted_body, rooted_counting);
    assert!(!a.consistent, "{a:?}");
    let two_ok = rooted_body.replace("ObjectOneOf(:b)", "ObjectOneOf(:b :c)");
    let a = attempt(&two_ok, rooted_counting);
    assert!(a.consistent, "{a:?}");
}

#[test]
fn a_decline_without_rooted_does_not_keep_a_rooted_run_from_its_attempt() {
    // ObjectOneOf outside EL makes the unrooted counting attempt decline; enabling
    // rooted alongside a neutral EL addition must probe again and take the attempt
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:B DataSomeValuesFrom(:d xsd:integer))\n\
         SubClassOf(:P ObjectOneOf(:a :b))\n{UNION}"
    );
    let mut held = axioms(&body);
    let mut sat = fresh(counting());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(counting())).unwrap();
    assert!(!sat.dl_data_last && sat.dl_data_why.is_some());
    let add = axioms("SubClassOf(:W :V)");
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    held.extend(add.iter().cloned());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.dl_data_why = None;
    let rooted_counting = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let out = sat
        .saturate(
            &all,
            Some(Changes {
                added: &add_refs,
                removed: &[],
            }),
            &limits(rooted_counting),
        )
        .unwrap();
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(sat.dl_counted);
    let text = format!("{body}\nSubClassOf(:W :V)");
    let a = answer(&sat, out.consistent, &classes(&text));
    assert_eq!(a, attempt(&text, rooted_counting));
}

#[test]
fn a_counting_attempt_past_its_bound_answers_as_the_run_without_counting() {
    use std::fmt::Write as _;
    let mut body = String::from(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:int)))\n\
         SubClassOf(:Y :U)\n\
         SubClassOf(:Z :U)\n",
    );
    for i in 0..24 {
        writeln!(body, "SubClassOf(:X{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let bounded = Limits {
        dl_work: Some(1),
        ..limits(counting())
    };
    let mut sat = fresh(counting());
    let out = sat.saturate(&all, None, &bounded).unwrap();
    assert!(out.stats.dl_counting_over, "{:?}", out.stats);
    assert!(!sat.dl_counted);
    let names = classes(&body);
    let a = answer(&sat, out.consistent, &names);
    // the run that starts again without counting takes the policy of a run without it
    let mut plain = fresh(Opts::default());
    let bounded_plain = plain
        .saturate(
            &all,
            None,
            &Limits {
                dl_work: Some(1),
                ..limits(Opts::default())
            },
        )
        .unwrap();
    assert_eq!(a, answer(&plain, bounded_plain.consistent, &names));
    assert_eq!(sat.dl_data_last, plain.dl_data_last);
    assert!(holds(&a, "X0", "U"));
}

#[test]
fn a_rooted_counting_attempt_past_its_bound_answers_as_the_run_without_counting() {
    use std::fmt::Write as _;
    let mut body = String::from(
        "FunctionalObjectProperty(:r)\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:int)))\n\
         ClassAssertion(:A :a)\n\
         ObjectPropertyAssertion(:r :a :b)\n\
         DataPropertyAssertion(:d :b \"1\"^^xsd:int)\n\
         SubClassOf(:Y :U)\n\
         SubClassOf(:Z :U)\n",
    );
    for i in 0..24 {
        writeln!(body, "SubClassOf(:X{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    let rooted_counting = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let rooted_plain = Opts {
        counting: false,
        rooted: true,
        ..Opts::default()
    };
    // without the tight bound, the rooted counting run takes the data attempt completely
    let full = attempt(&body, rooted_counting);
    assert!(full.consistent && full.excluded.is_empty(), "{full:?}");

    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let bounded = Limits {
        dl_work: Some(1),
        ..limits(rooted_counting)
    };
    let mut sat = fresh(rooted_counting);
    let out = sat.saturate(&all, None, &bounded).unwrap();
    assert!(out.stats.dl_counting_over, "{:?}", out.stats);
    assert!(!sat.dl_counted);
    assert!(!sat.dl_data_last);
    let names = classes(&body);
    let a = answer(&sat, out.consistent, &names);
    // the rooted rerun without counting declines Tier D normalization when the counting
    // axiom is left out, producing the same answer and coverage as an uncounted rooted run
    let mut plain = fresh(rooted_plain);
    let bounded_plain = plain
        .saturate(
            &all,
            None,
            &Limits {
                dl_work: Some(1),
                ..limits(rooted_plain)
            },
        )
        .unwrap();
    let plain_answer = answer(&plain, bounded_plain.consistent, &names);
    assert_eq!(a, plain_answer);
    assert_eq!(sat.dl_data_last, plain.dl_data_last);
    assert!(!a.excluded.is_empty(), "the fallback leaves unions out");
}

#[test]
fn a_cancellation_during_a_counting_attempt_stops_the_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // the functional object property keeps a run without counting on the Horn rules
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:B ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:C :E)\n{UNION}"
    );
    let full = attempt(&body, counting());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let (mut stopped, mut finished) = (0, 0);
    for k in 0..600 {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let l = Limits {
            cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) >= k)),
            ..limits(counting())
        };
        let mut sat = fresh(counting());
        match sat.saturate(&all, None, &l) {
            Err(Error::Cancelled) => stopped += 1,
            Ok(out) => {
                finished += 1;
                assert!(sat.dl_data_last && sat.dl_counted, "k = {k}");
                assert_eq!(
                    answer(&sat, out.consistent, &classes(&body)),
                    full,
                    "k = {k}"
                );
            }
            Err(e) => panic!("k = {k}: {e:?}"),
        }
    }
    assert!(
        stopped > 0 && finished > 0,
        "{stopped} stopped, {finished} finished"
    );

    // pin stops inside the counting data attempt's preparation and publication phases
    let probed_body = format!("FunctionalObjectProperty(:r)\n{}", components(100, 300));
    let (plain_sat, _, _) = run(&probed_body, Opts::default());
    assert!(
        !plain_sat.dl_data_last,
        "without counting the functional object property keeps the run off the data attempt"
    );
    let pax = axioms(&probed_body);
    let pall: Vec<&AxiomKind> = pax.iter().collect();
    let polls = {
        let p = Probe::on(false);
        let mut sat = fresh(counting());
        sat.saturate(&pall, None, &limits(counting())).unwrap();
        assert!(sat.dl_data_last && sat.dl_counted, "{:?}", sat.dl_data_why);
        p.report().polls
    };
    assert!(polls > 0);
    let mut hit = [0usize; 4];
    for n in 1..=polls {
        let p = Probe::on(false);
        super::dl_data::probe::STOP.with(|c| c.set(Some(n)));
        let mut sat = fresh(counting());
        let res = sat.saturate(&pall, None, &limits(counting()));
        let r = p.report();
        assert!(matches!(res, Err(Error::Cancelled)), "n = {n}: {res:?}");
        hit[usize::from(r.stopped_in)] += 1;
        assert!(r.after_latch <= 4, "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "stops by phase {hit:?}");
}

#[test]
fn a_memory_cap_stops_or_admits_a_counting_attempt_within_it() {
    let mut body = String::from(UNION);
    for i in 0..40 {
        body.push_str(&format!(
            "\nFunctionalObjectProperty(:r{i})\n\
             FunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectSomeValuesFrom(:r{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectSomeValuesFrom(:r{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"2\"^^xsd:integer))))"
        ));
    }
    let (plain_sat, _, _) = run(&body, Opts::default());
    assert!(
        !plain_sat.dl_data_last,
        "without counting the functional object properties keep the run off the data attempt"
    );
    let (sat, full, stats) = run(&body, counting());
    assert!(sat.dl_data_last && sat.dl_counted, "{:?}", sat.dl_data_why);
    assert!(full.excluded.is_empty(), "{:?}", full.excluded);
    let names = classes(&body);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let (mut refused, mut taken) = (0, 0);
    for i in 1..=24 {
        let cap = stats.peak_memory.saturating_mul(i) / 20;
        let l = Limits {
            max_memory: Some(cap),
            ..limits(counting())
        };
        let mut sat = fresh(counting());
        match sat.saturate(&all, None, &l) {
            Ok(out) => {
                assert!(
                    !out.stats.dl_counting_over,
                    "cap {cap}: memory cap must not report dl_counting_over"
                );
                assert!(
                    out.stats.dl_over_budget || out.stats.peak_memory <= cap,
                    "{} past the cap of {cap}",
                    out.stats.peak_memory
                );
                if sat.dl_data_last {
                    assert!(sat.dl_counted, "cap {cap}");
                    assert_eq!(answer(&sat, out.consistent, &names), full, "cap {cap}");
                    taken += 1;
                }
            }
            Err(Error::Memory { .. }) => refused += 1,
            Err(e) => panic!("cap {cap}: {e:?}"),
        }
    }
    assert!(refused > 0 && taken > 0, "{refused} refused, {taken} taken");

    // pin refused admissions inside the counting data attempt's preparation and publication
    let grows = {
        let p = Probe::on(true);
        let mut sat = fresh(counting());
        sat.saturate(&all, None, &limits(counting())).unwrap();
        assert!(sat.dl_data_last && sat.dl_counted, "{:?}", sat.dl_data_why);
        p.report().grows
    };
    assert!(grows > 0);
    let mut hit = [0usize; 4];
    for n in 1..=grows {
        let p = Probe::on(true);
        super::dl_data::probe::REFUSE.with(|c| c.set(Some(n)));
        let mut sat = fresh(counting());
        let res = sat.saturate(&all, None, &limits(counting()));
        let r = p.report();
        assert_eq!(r.grows, n, "n = {n}: {r:?}");
        hit[usize::from(r.refused_in)] += 1;
        match &res {
            Ok(out) => {
                assert!(!sat.dl_data_last, "n = {n}: a refused attempt took the run");
                assert!(
                    !out.stats.dl_counting_over,
                    "n = {n}: memory refusal must not report dl_counting_over"
                );
            }
            Err(Error::Memory { .. }) => {}
            Err(e) => panic!("n = {n}: {e:?}"),
        }
        assert_eq!(
            (r.prepare.after_refusal, r.publish.after_refusal),
            (0, 0),
            "n = {n}: {r:?}"
        );
        assert_eq!((r.prepare.over, r.publish.over), (0, 0), "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "refusals by phase {hit:?}");
}

/// Roadmap item 1365, the first review of the checker memo: a data attempt puts every
/// component on the checker, so its build runs no check of every axiom for components
/// that may reach it, and the run's record of that check stays unknown, so that the
/// next kept run checks every axiom again.
#[test]
fn data_attempts_leave_out_the_check_for_checker_components() {
    let all_axioms = axioms(
        "Declaration(Class(:A)) Declaration(Class(:B))
         SubClassOf(:A :B)
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))",
    );
    let all: Vec<&AxiomKind> = all_axioms.iter().collect();
    let o = Opts::default();
    let l = limits(o);
    let scans = || super::retained_norm::DT_SCANS.with(|c| c.get());
    let mut probe = fresh(o);
    let before = scans();
    probe
        .build(
            &all,
            &Vec::new(),
            None,
            1,
            0,
            0,
            &l,
            AttemptProvenance::Ineligible,
        )
        .unwrap();
    assert_eq!(
        scans(),
        before + 1,
        "a build without a data attempt checks every axiom"
    );
    let mut attempt = fresh(o);
    let before = scans();
    build_data_attempt(&mut attempt, &all, &l).unwrap();
    assert_eq!(
        scans(),
        before,
        "a data attempt checks no axiom for checker components"
    );
    assert_eq!(
        attempt.dt_free_run,
        Some(false),
        "a build that left the check out leaves no record for the next run"
    );
}

// The invalidation closure can clear other contexts too. Observe the retained
// owl:Thing root directly, before phase two could supply a missing Real.
fn count_horn_top_clears<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = count.clone();
    let out = admission_test::with_hook(
        move |point| {
            if point == admission_test::Point::HornTopCleared {
                seen.set(seen.get() + 1);
            }
        },
        run,
    );
    (out, count.get())
}

#[test]
fn promoting_a_declared_horn_individual_keeps_nominals_in_expression_order() {
    let base = axioms(
        "Declaration(NamedIndividual(:z)) FunctionalDataProperty(:d)
         SubClassOf(:A ObjectAllValuesFrom(:r :B))",
    );
    let edits = axioms("ClassAssertion(:A :a) SubClassOf(:X :Y)");
    let lim = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut rows: Vec<_> = base.iter().collect();
    let mut sat = Saturation::new();
    let first = sat.classify(&rows, None, &lim).unwrap();
    assert_eq!(first.stats.tier, Tier::Horn);
    assert!(sat.index.as_ref().unwrap().nominals.is_empty());
    for (i, edit) in edits.iter().enumerate() {
        rows.insert(0, edit);
        let change = Changes {
            added: &[edit],
            removed: &[],
        };
        let (out, top_clears) =
            count_horn_top_clears(|| sat.classify(&rows, Some(change), &lim).unwrap());
        assert!(out.complete && out.stats.incremental);
        let noms = &sat.index.as_ref().unwrap().nominals;
        assert_eq!(noms.len(), 2);
        assert!(noms.is_sorted());
        if i == 1 {
            assert_eq!(out.stats.cleared, 0);
        } else {
            assert_eq!(top_clears, 1);
        }
        assert_horn_top_real(&sat);
        let mut fresh = Saturation::new();
        let expected = fresh.classify(&rows, None, &lim).unwrap();
        assert_eq!(out.taxonomy, expected.taxonomy);
        assert_eq!(out.consistency, expected.consistency);
        assert_eq!(sat.realization(), fresh.realization());
    }
}

fn assert_horn_top_real(sat: &Saturation) {
    let top = sat.ctx[TOP as usize].get().unwrap().st.lock();
    assert!(top.init && top.real);
    assert_eq!(
        top.extra.as_ref().unwrap().horn.real_parent,
        saturate::REAL_ROOT
    );
}

#[test]
fn promoting_a_declared_horn_individual_propagates_real_to_an_old_successor() {
    for threads in [1, 2] {
        for functional in [false, true] {
            let mut base = axioms(
                "Declaration(NamedIndividual(:z))
                 SubClassOf(:A ObjectAllValuesFrom(:r :B))
                 SubClassOf(owl:Thing ObjectSomeValuesFrom(:s :S))
                 SubClassOf(:U :V)",
            );
            if functional {
                base.extend(axioms("FunctionalDataProperty(:d)"));
            }
            let edits = axioms("ClassAssertion(:A :z) SubClassOf(:X :Y)");
            let lim = Limits {
                threads,
                ..Limits::default()
            };
            let mut rows: Vec<_> = base.iter().collect();
            let mut sat = Saturation::new();
            let first = sat.classify(&rows, None, &lim).unwrap();
            assert_eq!(first.stats.tier, Tier::Horn);
            let successor = |sat: &Saturation| {
                let e = sat.interner.class_ex(&Class::new("urn:dt:S")).unwrap();
                let st = sat.ctx[e as usize].get().unwrap().st.lock();
                assert!(st.init);
                st.real
            };
            assert!(!successor(&sat));
            for (i, &(edit, add)) in [(0, true), (1, true), (0, false), (0, true)]
                .iter()
                .enumerate()
            {
                let delta = [&edits[edit]];
                let change = if add {
                    rows.insert(0, delta[0]);
                    Changes {
                        added: &delta,
                        removed: &[],
                    }
                } else {
                    rows.retain(|&k| k != delta[0]);
                    Changes {
                        added: &[],
                        removed: &delta,
                    }
                };
                let (out, top_clears) =
                    count_horn_top_clears(|| sat.classify(&rows, Some(change), &lim).unwrap());
                assert!(out.complete && sat.excluded().is_empty());
                assert_eq!(out.stats.tier, Tier::Horn);
                if i == 0 {
                    // Only the plain run changes its dominated-successor rules.
                    assert_eq!(out.stats.incremental, functional);
                    if functional {
                        assert_eq!(top_clears, 1);
                    }
                }
                if i == 1 {
                    assert!(out.stats.incremental);
                    assert_eq!(out.stats.cleared, 0);
                }
                if sat.index.as_ref().unwrap().has_individuals() {
                    assert_horn_top_real(&sat);
                    assert!(successor(&sat));
                } else {
                    assert!(!add);
                }
                let mut fresh = Saturation::new();
                let expected = fresh.classify(&rows, None, &lim).unwrap();
                assert_eq!(out.taxonomy, expected.taxonomy);
                assert_eq!(out.consistency, expected.consistency);
                assert_eq!(out.incomplete, expected.incomplete);
                assert_eq!(sat.realization(), fresh.realization());
                let a = Class::new("urn:dt:A");
                let description = fresh.describe(&a);
                assert_eq!(sat.describe(&a), description);
                assert_eq!(sat.describe(&a), description);
            }
        }
    }
}

fn synthetic_root_axioms() -> Vec<AxiomKind> {
    let body = "ReflexiveObjectProperty(:self_rel)\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:SelfThing ObjectHasSelf(:self_rel))\n\
         SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))";
    axioms(body)
}

const DECLARATIONS: usize = 65_536;

fn declarations() -> impl Iterator<Item = AxiomKind> {
    (0..DECLARATIONS).map(|i| {
        AxiomKind::Declaration(Entity::NamedIndividual(NamedIndividual::new(format!(
            "urn:dt:g{i}"
        ))))
    })
}

fn synthetic_root_with_declarations() -> Vec<AxiomKind> {
    let mut rows = synthetic_root_axioms();
    rows.extend(declarations());
    rows
}

#[test]
fn declared_individual_promoted_by_horn_fallback_does_not_fill_a_gap() {
    let mut ax: Vec<_> = declarations().collect();
    ax.extend(axioms("ClassAssertion(ObjectUnionOf(:L :R) :g65535)"));
    let rows: Vec<_> = ax.iter().collect();
    let outside = rows
        .iter()
        .enumerate()
        .filter_map(|(i, k)| el_break(k).map(|why| (i, (why.rule.to_owned(), why.message))))
        .collect();
    let lim = Limits {
        threads: 1,
        charge: Some(std::sync::Arc::new(|_| true)),
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    sat.no_rooted = true;
    sat.build(
        &rows,
        &outside,
        None,
        1,
        0,
        0,
        &lim,
        AttemptProvenance::Ineligible,
    )
    .unwrap();
    assert!(sat.horn_tried && sat.interner.has_nominals());
    assert!(sat.interner.get(&Node::Nominal(65_535)).is_some());
    assert_eq!(sat.interner.direct_nominal_slots(), 0);
}

#[test]
fn declared_individual_promoted_in_a_kept_horn_interner_has_bounded_growth() {
    let mut ax: Vec<_> = declarations().collect();
    ax.extend(axioms(
        "FunctionalDataProperty(:d) SubClassOf(:A ObjectAllValuesFrom(:r :B))",
    ));
    let lim = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    let first = sat
        .classify(&ax.iter().collect::<Vec<_>>(), None, &lim)
        .unwrap();
    assert_eq!(first.stats.tier, Tier::Horn);
    let it = &mut sat.interner;
    assert!(!it.has_nominals());
    it.reserve_nodes(1);
    let last = Individual::Named(NamedIndividual::new("urn:dt:g65535"));
    assert_eq!(it.individual_growth(&last), Some(0));
    // Observe the kept normalization itself, before any outer retry.
    let edit = axioms("ClassAssertion(:A :g65535)");
    let mut out = Normalized::default();
    normalize_axioms(&[&edit[0]], 0, &[false], it, &mut out, &lim, None).unwrap();
    assert!(it.has_nominals());
    assert_eq!(it.direct_nominal_slots(), 0);
    assert_eq!(it.get(&Node::Nominal(65_535)), Some(out.ax.individuals[0]));
    assert_eq!(it.individual(&last), out.ax.individuals[0]);
    assert_eq!(it.individual_growth(&last), Some(0));
}

#[test]
fn declared_individual_promotions_keep_one_expression_across_a_gap() {
    let names = ["a", "b", "c", "d"].map(NamedIndividual::new);
    let mut it = Interner::new();
    for n in &names {
        it.individual_id(n);
    }
    let a = it.nominal(&names[0]);
    let mut chunk = Interner::new();
    chunk.nominal(&names[3]);
    it.merge(vec![chunk], &mut |_| Ok::<(), Error>(())).unwrap();
    let d = it.get(&Node::Nominal(3)).unwrap();
    it.clear_met();
    let b = it.nominal(&names[1]);
    let c = it.nominal(&names[2]);
    assert_eq!(it.nominal(&names[3]), d);
    assert_eq!(it.nominal(&names[0]), a);
    assert_eq!(it.direct_nominal_slots(), 1);
    assert_eq!(it.nominals().collect::<Vec<_>>(), [a, b, c, d]);
    assert_eq!(it.met_nominals(), [a, d, b, c]);
}

#[test]
fn synthetic_root_polls_both_live_byte_walks_and_retries() {
    use admission_test::{Point, TestDeadline};
    use std::sync::{Arc, atomic::AtomicBool};
    let mut ax = synthetic_root_axioms();
    ax.extend((0..2 * index::POLL_CHANGED).map(|i| {
        let pair = ["X", "Y"].map(|p| ClassExpression::Class(Class::new(format!("urn:dt:{p}{i}"))));
        AxiomKind::DisjointClasses(pair.into_iter().collect())
    }));
    let rows: Vec<_> = ax.iter().collect();
    let lim = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    for start in [Point::SyntheticRootMeasure, Point::SyntheticRootInserted] {
        let armed = Arc::new(AtomicBool::new(false));
        let signal = armed.clone();
        let visits = Arc::new(AtomicUsize::new(0));
        let seen = visits.clone();
        let timeout = start == Point::SyntheticRootInserted;
        let deadline = Arc::new(TestDeadline::future());
        let expire = deadline.clone();
        let stop = Limits {
            cancelled: Some(Arc::new(move || !timeout && signal.load(Ordering::Relaxed))),
            deadline: Some(deadline.instant()),
            ..lim.clone()
        };
        let result = admission_test::with_hook(
            move |point| {
                if point == start {
                    armed.store(true, Ordering::Relaxed);
                    if timeout {
                        expire.expire();
                    }
                } else if point == Point::DisjointBytes && armed.load(Ordering::Relaxed) {
                    seen.fetch_add(1, Ordering::Relaxed);
                }
            },
            || build_data_attempt(&mut sat, &rows, &stop),
        );
        let expected = if timeout {
            Error::Timeout
        } else {
            Error::Cancelled
        };
        assert_eq!(result.err(), Some(expected));
        assert!(
            visits.load(Ordering::Relaxed) <= index::POLL_CHANGED,
            "{start:?}: {visits:?}"
        );
        sat.reset();
    }
    build_data_attempt(&mut sat, &rows, &lim).unwrap();
    assert!(sat.dl_synthetic_root);
}

#[test]
fn synthetic_root_admits_name_table_growth_before_insertion() {
    use admission_test::Point;
    use std::mem::size_of;
    use std::sync::Arc;
    let ax = synthetic_root_with_declarations();
    let rows: Vec<_> = ax.iter().collect();
    let stage = Arc::new(AtomicUsize::new(0));
    let observed = stage.clone();
    let pool = stage.clone();
    let lim = Limits {
        threads: 1,
        charge: Some(Arc::new(move |bytes| {
            if pool.load(Ordering::Relaxed) == 1 {
                // The names and hashes grow even with no direct nominal slots.
                assert!(bytes >= DECLARATIONS * size_of::<u64>());
                return false;
            }
            true
        })),
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    let result = admission_test::with_hook(
        move |point| match point {
            Point::SyntheticRootStart => observed.store(1, Ordering::Relaxed),
            Point::SyntheticRootInserted => observed.store(2, Ordering::Relaxed),
            _ => {}
        },
        || build_data_attempt(&mut sat, &rows, &lim),
    );
    assert!(matches!(result, Err(Error::Memory { .. })));
    assert_eq!(stage.load(Ordering::Relaxed), 1);
    assert_eq!(sat.interner.individuals.len(), DECLARATIONS);
    assert!(!sat.interner.has_nominals());
    assert!(!sat.dl_synthetic_root);
}

#[test]
fn synthetic_root_polls_declared_names_before_filtering_and_retries() {
    use publish_root_test_hooks::{Event, with_hook};
    use std::sync::Arc;
    let ax = synthetic_root_with_declarations();
    let rows: Vec<_> = ax.iter().collect();
    let polls = Arc::new(AtomicUsize::new(0));
    let signal = polls.clone();
    let seen = polls.clone();
    let lim = Limits {
        threads: 1,
        ..Limits::default()
    };
    let cancel = Limits {
        cancelled: Some(Arc::new(move || signal.load(Ordering::Relaxed) != 0)),
        ..lim.clone()
    };
    let mut sat = Saturation::new();
    let stopped = with_hook(
        Some(Arc::new(move |event| match event {
            Event::PeriodicPoll => {
                seen.fetch_add(1, Ordering::Relaxed);
            }
            Event::Completed => panic!("publication completed despite cancellation"),
            _ => {}
        })),
        || sat.classify(&rows, None, &cancel),
    );
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert!(sat.realization().is_none());
    polls.store(0, Ordering::Relaxed);
    let seen = polls.clone();
    let out = with_hook(
        Some(Arc::new(move |event| {
            if event == Event::PeriodicPoll {
                seen.fetch_add(1, Ordering::Relaxed);
            }
        })),
        || sat.classify(&rows, None, &lim).unwrap(),
    );
    assert!(out.complete && sat.dl_synthetic_root);
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(polls.load(Ordering::Relaxed) >= DECLARATIONS / POLL_INVALIDATE);
    assert!(
        out.taxonomy
            .is_subclass(&Class::new("urn:dt:A"), &Class::new("urn:dt:D"))
    );
    let mut names = 0;
    assert_eq!(
        sat.visit_realization(&mut |name, types| {
            assert!(name.starts_with("urn:dt:g"));
            let mut top = false;
            for t in types {
                top |= t == crate::vocab::OWL_THING;
            }
            assert!(top);
            names += 1;
            true
        }),
        Some(Some(true))
    );
    assert_eq!(names, DECLARATIONS);
}

/// Roadmap item 1751: an ontology without individuals that holds a reflexive property or
/// a self restriction alongside a functional data property enters a rooted data attempt
/// through an anonymous synthetic root that never appears in realization output and resets
/// cleanly when the ontology is cleared.
#[test]
fn synthetic_root_runs_rooted_data_attempt_without_individuals() {
    let ax = synthetic_root_axioms();
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let lim = Limits {
        threads: 1,
        counting: true,
        rooted: true,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    let out = sat.classify(&all, None, &lim).unwrap();
    assert!(out.complete, "incomplete: {:?}", out.incomplete);
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(sat.excluded().is_empty(), "{:?}", sat.excluded());
    assert!(sat.dl_data_last, "why: {:?}", sat.dl_data_why);
    assert!(sat.dl_synthetic_root, "synthetic root should be active");
    assert!(
        out.taxonomy
            .is_subclass(&Class::new("urn:dt:A"), &Class::new("urn:dt:D")),
        "disjunctive entailment A <= D must hold"
    );
    // The synthetic root is anonymous and must never leak into realization output.
    let real = sat.realization().unwrap();
    assert!(
        real.types.is_empty(),
        "no named individuals exist, got {:?}",
        real.types
    );
    // Clearing to an empty ontology resets the synthetic root flag cleanly.
    let empty_out = sat.classify(&[], None, &lim).unwrap();
    assert!(empty_out.complete);
    assert!(!sat.dl_synthetic_root);
}
