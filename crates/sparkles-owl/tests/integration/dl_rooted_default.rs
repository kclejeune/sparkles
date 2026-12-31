//! The standard classifier uses rooted rules when needed and keeps its bounded fallback.

use sparkles_owl::classify::{
    Classification, Classifier, Consistency, Limits, Saturation, Tier, logical,
};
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
            bounds: false,
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_rooted_over);
    assert!(!out.complete);
    assert!(!k.excluded().is_empty());
    assert!(!out.taxonomy.is_subclass(&c("K"), &c("Ans")));
}

/// The Horn bounds and SROIQ(D) tableau settle the answer after a rooted attempt passed
/// its bound even when an individual's types stay apart between lower and upper bounds.
#[test]
fn horn_bounds_settle_a_rooted_attempt_past_its_bound() {
    let ax = axioms(NOMINAL_UNION);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            dl_work: Some(1),
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_rooted_over && out.stats.bounds_certified);
    assert!(out.complete && k.excluded().is_empty());
    assert!(out.taxonomy.is_subclass(&c("K"), &c("Ans")));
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

const ROOTED_DEFINITION: &str = include_str!("../fixtures/dl1599/rooted-datatype-definition.ofn");
const SMALL: &str = r#"DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer xsd:maxInclusive "2"^^xsd:integer)"#;

fn assert_datatype_subsumption(out: &Classification) {
    assert!(out.complete && out.complete_for_taken && out.incomplete.is_empty());
    assert_eq!(out.consistency, Consistency::Consistent);
    assert_eq!(out.stats.tier, Tier::Disjunctive);
    assert!(!out.stats.dl_over_budget && !out.stats.dl_rooted_declined);
    assert!(out.stats.dl_work + out.stats.dl_rooted_spent <= 4_096);
    let source = Class::new("urn:ore603:Source");
    let target = Class::new("urn:ore603:Target");
    assert!(!out.taxonomy.is_unsatisfiable(&source));
    assert!(out.taxonomy.is_subclass(&source, &target));
}

#[test]
fn the_default_rooted_classifier_takes_datatype_definitions() {
    let defined = ofn_read::parse(ROOTED_DEFINITION).unwrap().axioms;
    let inlined = ROOTED_DEFINITION
        .lines()
        .filter(|line| !line.contains("Datatype(:Small)") && !line.contains("DatatypeDefinition("))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(":Small", SMALL);
    let inlined = ofn_read::parse(&inlined).unwrap().axioms;
    let defined_kinds: Vec<_> = defined
        .iter()
        .map(|a| &a.kind)
        .filter(|k| logical(k))
        .collect();
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let mut inline_classifier = Classifier::of(&inlined);
        let expected = inline_classifier.classify(&limits).unwrap();
        assert_datatype_subsumption(&expected);
        assert!(inline_classifier.excluded().is_empty());

        let mut sat = Saturation::new();
        let borrowed = sat.classify(&defined_kinds, None, &limits).unwrap();
        assert_datatype_subsumption(&borrowed);
        assert!(sat.excluded().is_empty(), "{:#?}", sat.excluded());
        assert_eq!(borrowed.taxonomy, expected.taxonomy);

        let mut classifier = Classifier::of(&defined);
        let owned = classifier.classify(&limits).unwrap();
        assert_datatype_subsumption(&owned);
        assert!(
            classifier.excluded().is_empty(),
            "{:#?}",
            classifier.excluded()
        );
        assert_eq!(owned.taxonomy, expected.taxonomy);
    }
}

#[test]
fn rooted_datatype_definition_edits_match_fresh_classification() {
    let (definitions, base): (Vec<_>, Vec<_>) = ofn_read::parse(ROOTED_DEFINITION)
        .unwrap()
        .axioms
        .into_iter()
        .partition(|a| matches!(&a.kind, AxiomKind::DatatypeDefinition(..)));
    let lower = ROOTED_DEFINITION.replace(
        SMALL,
        r#"DatatypeRestriction(xsd:integer xsd:maxInclusive "2"^^xsd:integer)"#,
    );
    let cyclic = ROOTED_DEFINITION.replace(SMALL, "DataUnionOf(:Small xsd:integer)");
    let replacement = |text| {
        ofn_read::parse(text)
            .unwrap()
            .axioms
            .into_iter()
            .find(|a| matches!(&a.kind, AxiomKind::DatatypeDefinition(..)))
            .unwrap()
    };
    let original = &definitions[0];
    let lower = replacement(&lower);
    let cyclic = replacement(&cyclic);
    let mut kept = Classifier::of(&base);
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut previous = None;
    let source = Class::new("urn:ore603:Source");
    let target = Class::new("urn:ore603:Target");
    for (definition, complete, subsumes) in [
        (original, true, true),
        (&lower, true, false),
        (&cyclic, false, false),
        (original, true, true),
    ] {
        kept.remove(previous);
        kept.add([definition]);
        previous = Some(definition);
        let got = kept.classify(&limits).unwrap();

        let mut fresh = Classifier::of(base.iter().chain([definition]));
        let expected = fresh.classify(&limits).unwrap();
        let excluded = kept.excluded();
        assert_eq!(excluded, fresh.excluded());
        assert_eq!(got.taxonomy, expected.taxonomy);
        assert_eq!(got.consistency, expected.consistency);
        assert_eq!(got.complete_for_taken, expected.complete_for_taken);
        assert_eq!(got.incomplete, expected.incomplete);
        assert_eq!(got.complete, expected.complete);
        assert_eq!(got.complete, complete);
        assert_eq!(got.taxonomy.is_subclass(&source, &target), subsumes);
        if subsumes {
            assert_datatype_subsumption(&got);
        }
        if complete {
            assert!(excluded.is_empty(), "{excluded:?}");
            assert_eq!(got.consistency, Consistency::Consistent);
        } else {
            assert!(excluded.iter().any(|e| e.axiom == definition.kind));
        }
    }
}
