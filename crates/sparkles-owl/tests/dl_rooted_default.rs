//! The standard classifier uses rooted rules when needed and keeps its bounded fallback.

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

/// A rooted attempt that passes its bound retries and reports the excluded disjunction.
#[test]
fn a_default_rooted_attempt_past_its_bound_answers_as_unrooted() {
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
    assert!(!out.complete);
    assert!(!k.excluded().is_empty());
    assert!(!out.taxonomy.is_subclass(&c("K"), &c("Ans")));
}

#[test]
fn el_only_reports_the_disjunction() {
    let ax = axioms(NOMINAL_UNION);
    let mut classifier = Classifier::of(&ax);
    let out = classifier
        .classify(&Limits {
            threads: 1,
            el_only: true,
            ..Limits::default()
        })
        .unwrap();
    assert_eq!(out.stats.tier, Tier::Disjunctive);
    assert_eq!(out.stats.dl_contexts, 0);
    assert_eq!(out.stats.clauses, 0);
    assert!(!out.complete);
    assert!(classifier.excluded().iter().any(|e| matches!(
        &e.axiom,
        AxiomKind::SubClassOf(_, ClassExpression::ObjectUnionOf(_))
    )));
    assert!(!out.taxonomy.is_subclass(&c("K"), &c("Ans")));
}
