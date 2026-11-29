//! The default of counting (roadmap item 896): `Limits::default()` counts, so a run with
//! number restrictions takes them into the case analysis and answers in full, and
//! `counting: false` gives the run without counting, which leaves them out and reports
//! them. An ontology with no axiom that needs counting classifies as it did before.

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

/// `SPARKLES_COUNTING=0` turns the default off for diagnostics, and these tests then
/// check only what an explicit setting gives.
fn default_counts() -> bool {
    std::env::var_os("SPARKLES_COUNTING").is_none_or(|v| v != "0")
}

/// A minimum of three and a maximum of two over the same filler, which only a run that
/// counts finds unsatisfiable. The Horn rules take a maximum of one, so the pair needs a
/// maximum above one.
const CLASH: &str = "SubClassOf(:A ObjectMinCardinality(3 :r :B))\n\
     SubClassOf(:A ObjectMaxCardinality(2 :r :B))\n\
     SubClassOf(:C ObjectMinCardinality(3 :r :B))";

#[test]
fn the_default_counts() {
    if !default_counts() {
        return;
    }
    assert!(Limits::default().counting);
    let ax = axioms(CLASH);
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
    assert!(!out.stats.dl_counting_over);
    assert!(out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(!out.taxonomy.is_subclass(&c("C"), &Class::nothing()));
}

#[test]
fn counting_false_leaves_the_number_restrictions_out() {
    let ax = axioms(CLASH);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            counting: false,
            ..Limits::default()
        })
        .unwrap();
    assert!(
        !k.excluded().is_empty(),
        "the run without counting reports them"
    );
    assert!(!out.complete);
    assert!(!out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

/// A counting attempt that passes its bound starts again without counting and answers
/// as the run without counting does.
#[test]
fn a_default_attempt_past_its_bound_answers_as_the_run_without_counting() {
    if !default_counts() {
        return;
    }
    let ax = axioms(CLASH);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            dl_work: Some(1),
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_counting_over);
    let mut off = Classifier::of(&ax);
    let without = off
        .classify(&Limits {
            threads: 1,
            counting: false,
            ..Limits::default()
        })
        .unwrap();
    assert_eq!(out.complete, without.complete);
    assert_eq!(k.excluded().len(), off.excluded().len());
    for a in ["A", "C"] {
        assert_eq!(
            out.taxonomy.is_subclass(&c(a), &Class::nothing()),
            without.taxonomy.is_subclass(&c(a), &Class::nothing()),
        );
    }
}

/// OWL 2 EL and disjunctive axioms without number restrictions make no counting attempt,
/// and their answers are those of the run without counting.
#[test]
fn an_ontology_that_needs_no_counting_classifies_as_before() {
    for body in [
        "SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :B) :D)",
        "SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)",
    ] {
        let ax = axioms(body);
        let mut on = Classifier::of(&ax);
        let a = on
            .classify(&Limits {
                threads: 1,
                counting: true,
                ..Limits::default()
            })
            .unwrap();
        let mut off = Classifier::of(&ax);
        let b = off
            .classify(&Limits {
                threads: 1,
                counting: false,
                ..Limits::default()
            })
            .unwrap();
        assert!(!a.stats.dl_counting_over);
        assert_eq!(a.stats.tier, b.stats.tier);
        assert_eq!(a.stats.conclusions, b.stats.conclusions);
        assert_eq!(a.complete, b.complete);
        assert!(a.complete);
        assert!(a.taxonomy.is_subclass(&c("A"), &c("D")));
    }
}
