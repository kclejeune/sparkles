//! The default of rooted classification (roadmap item 823): `Limits::default()` sets
//! `rooted`, so an ontology with individuals or nominals beside disjunctive axioms takes
//! the rooted run and answers in full, and `rooted: false` gives the run without the
//! rooted rules, which leaves the disjunctive axioms out and reports them. Ontologies
//! without individuals, nominals or the universal property classify as before.

use sparkles_owl::classify::{Classifier, Limits, Tier};
use sparkles_owl::model::*;
use sparkles_owl::ofn_read;

const EX: &str = "http://ex.org/";

fn c(s: &str) -> Class {
    Class::new(format!("{EX}{s}"))
}

fn axioms(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

/// `SPARKLES_ROOTED=0` turns the default off for diagnostics, and these tests then check
/// only what an explicit setting gives.
fn default_rooted() -> bool {
    std::env::var_os("SPARKLES_ROOTED").is_none_or(|v| v != "0")
}

/// A union beside a class assertion: only a rooted run takes the union into case analysis
/// and derives `K ⊑ Ans`.
const NOMINAL_UNION: &str = "
Declaration(Class(:K)) Declaration(Class(:S)) Declaration(Class(:D1))
Declaration(Class(:D2)) Declaration(Class(:Ans))
SubObjectPropertyOf(:r :s)
SubClassOf(:K ObjectSomeValuesFrom(:r :S))
SubClassOf(:S ObjectUnionOf(:D1 :D2))
SubClassOf(:D1 ObjectAllValuesFrom(ObjectInverseOf(:s) :Ans))
SubClassOf(:D2 ObjectAllValuesFrom(ObjectInverseOf(:s) :Ans))
ClassAssertion(:K :a)
";

#[test]
fn the_default_is_rooted() {
    if !default_rooted() {
        return;
    }
    assert!(Limits::default().rooted);
    let ax = axioms(NOMINAL_UNION);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .unwrap();
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
    assert!(out.complete);
    assert_eq!(out.stats.tier, Tier::Disjunctive);
    assert!(!out.stats.dl_rooted_over);
    assert!(out.taxonomy.is_subclass(&c("K"), &c("Ans")));
}

#[test]
fn rooted_false_leaves_the_disjunctive_axiom_out() {
    let ax = axioms(NOMINAL_UNION);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            rooted: false,
            ..Limits::default()
        })
        .unwrap();
    assert!(
        !k.excluded().is_empty(),
        "the unrooted run reports the excluded disjunction"
    );
    assert!(!out.complete);
    assert!(!out.taxonomy.is_subclass(&c("K"), &c("Ans")));
}

/// A rooted attempt that passes its bound starts again without the rooted rules and
/// answers as `rooted: false` does.
#[test]
fn a_default_rooted_attempt_past_its_bound_answers_as_unrooted() {
    if !default_rooted() {
        return;
    }
    let ax = axioms(NOMINAL_UNION);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            dl_work: Some(1),
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_rooted_over);
    let mut off = Classifier::of(&ax);
    let without = off
        .classify(&Limits {
            threads: 1,
            rooted: false,
            ..Limits::default()
        })
        .unwrap();
    assert_eq!(out.complete, without.complete);
    assert_eq!(k.excluded().len(), off.excluded().len());
    assert_eq!(
        out.taxonomy.is_subclass(&c("K"), &c("Ans")),
        without.taxonomy.is_subclass(&c("K"), &c("Ans")),
    );
}

/// OWL 2 EL ontologies (with or without individuals) and individual-free disjunctive
/// ontologies classify identically with `rooted: true` and `rooted: false`.
#[test]
fn el_and_unrooted_ontologies_classify_as_before() {
    for body in [
        "SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :B) :D)\n\
         ClassAssertion(:A :a)",
        "SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)",
    ] {
        let ax = axioms(body);
        let mut on = Classifier::of(&ax);
        let a = on
            .classify(&Limits {
                threads: 1,
                rooted: true,
                ..Limits::default()
            })
            .unwrap();
        let mut off = Classifier::of(&ax);
        let b = off
            .classify(&Limits {
                threads: 1,
                rooted: false,
                ..Limits::default()
            })
            .unwrap();
        assert!(!a.stats.dl_rooted_over);
        assert_eq!(a.stats.tier, b.stats.tier);
        assert_eq!(a.stats.conclusions, b.stats.conclusions);
        assert_eq!(a.complete, b.complete);
        assert!(a.complete);
        assert_eq!(a.taxonomy, b.taxonomy);
        assert!(a.taxonomy.is_subclass(&c("A"), &c("D")));
    }
}
