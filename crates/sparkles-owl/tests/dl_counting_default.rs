//! The standard classifier applies counting and keeps its bounded fallback.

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

/// A minimum of three and a maximum of two over the same filler, which only a run that
/// counts finds unsatisfiable. The Horn rules take a maximum of one, so the pair needs a
/// maximum above one.
const CLASH: &str = "SubClassOf(:A ObjectMinCardinality(3 :r :B))\n\
     SubClassOf(:A ObjectMaxCardinality(2 :r :B))\n\
     SubClassOf(:C ObjectMinCardinality(3 :r :B))";

#[test]
fn the_default_counts() {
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

/// A counting attempt that passes its bound retries and reports its excluded axioms.
#[test]
fn a_counting_attempt_past_its_bound_reports_the_excluded_axioms() {
    let ax = axioms(CLASH);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            dl_work: Some(1),
            bounds: false,
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_counting_over);
    assert!(!out.complete);
    assert!(!k.excluded().is_empty());
    for a in ["A", "C"] {
        assert!(!out.taxonomy.is_subclass(&c(a), &Class::nothing()));
    }
}

/// The Horn bounds settle the answer after the counting attempt passed its bound: the
/// upper bound leaves `A` unsatisfiable, and Tier D decides it on the module of `A`.
#[test]
fn horn_bounds_settle_a_counting_attempt_past_its_bound() {
    let ax = axioms(CLASH);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            dl_work: Some(1),
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_counting_over && out.stats.bounds_certified);
    assert_eq!(out.stats.bounds_settled, 1);
    assert!(out.complete && k.excluded().is_empty());
    assert!(out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(!out.taxonomy.is_subclass(&c("C"), &Class::nothing()));
}

#[test]
fn counting_does_not_run_without_number_restrictions() {
    for (body, tier) in [
        (
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(ObjectSomeValuesFrom(:r :B) :D)",
            Tier::El,
        ),
        (
            "SubClassOf(:A ObjectUnionOf(:B :C))
         SubClassOf(:B :D)
         SubClassOf(:C :D)",
            Tier::Disjunctive,
        ),
    ] {
        let ax = axioms(body);
        let mut classifier = Classifier::of(&ax);
        let out = classifier
            .classify(&Limits {
                threads: 1,
                dl_work: Some(1),
                ..Limits::default()
            })
            .unwrap();
        assert!(!out.stats.dl_counting_over);
        assert_eq!(out.stats.tier, tier);
        assert!(out.complete);
        assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
    }
}

#[test]
fn the_default_classifier_keeps_eligible_tier_d_contexts_across_an_edit() {
    let mut held = axioms(
        "SubClassOf(:A ObjectUnionOf(:B :C))
         SubClassOf(:B :D)
         SubClassOf(:C :D)
         SubClassOf(:K :L)",
    );
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut classifier = Classifier::of(&held);
    let before = classifier.classify(&limits).unwrap();
    assert_eq!(before.stats.tier, Tier::Disjunctive);
    assert!(before.taxonomy.is_subclass(&c("A"), &c("D")));

    let added = axioms("SubClassOf(:M :K)");
    classifier.add(&added);
    held.extend(added);
    let after = classifier.classify(&limits).unwrap();
    assert!(after.stats.incremental);
    assert!(after.complete);
    assert!(after.taxonomy.is_subclass(&c("M"), &c("L")));
    assert_eq!(
        after.taxonomy,
        Classifier::of(&held).classify(&limits).unwrap().taxonomy
    );
}

#[test]
fn finite_bounds_rebuild_named_types_after_an_edit() {
    let base = axioms("
        EquivalentClasses(:Kind ObjectOneOf(:a :b :c :d))
        EquivalentClasses(:Left ObjectComplementOf(:Right))
        DisjointUnion(:All :Left :Right)
        EquivalentClasses(:Counted ObjectIntersectionOf(:Person ObjectMinCardinality(2 :likes :Kind)))
        DifferentIndividuals(:a :b :c :d)
        ObjectPropertyAssertion(:likes :x :a)
        ClassAssertion(:Person :x)
    ");
    let more = axioms("ObjectPropertyAssertion(:likes :x :b)");
    let mut k = Classifier::of(&base);
    let limits = Limits {
        threads: 1,
        dl_work: Some(1),
        ..Limits::default()
    };
    for present in [false, true, false] {
        if present {
            k.add(&more);
        }
        let result = k.classify(&limits).unwrap();
        assert!(result.complete && result.stats.bounds_certified);
        assert!(k.excluded().is_empty());
        assert!(result.taxonomy.top().classes.contains(&c("All")));
        let types = k.realization().unwrap().types;
        let (_, x) = types
            .iter()
            .find(|(n, _)| n.as_str() == "http://ex.org/x")
            .unwrap();
        assert_eq!(x.contains(&c("Counted")), present);
        assert!(!x.contains(&c("Left")) && !x.contains(&c("Right")));
        if present {
            k.remove(&more);
        }
    }
}

#[test]
fn counting_at_the_work_boundary_preserves_proofs_and_partial_answers() {
    let input = axioms(CLASH);
    let classify = |threads, dl_work, bounds| {
        let mut classifier = Classifier::of(&input);
        let out = classifier
            .classify(&Limits {
                threads,
                dl_work,
                bounds,
                ..Limits::default()
            })
            .unwrap();
        assert_eq!(out.complete, classifier.excluded().is_empty());
        out
    };
    let reference = classify(1, None, false);
    assert!(reference.complete && reference.consistent);
    let work = reference.stats.dl_work;
    assert!(work > 1);
    // The one open obligation is A ⊑ ⊥. C has the same minimum and lacks
    // the conflicting maximum, so no proof may transfer from A to C.
    for threads in [1, 4] {
        for cap in [1, work - 1, work, work + 1] {
            for bounds in [false, true] {
                let out = classify(threads, Some(cap), bounds);
                assert!(out.consistent);
                assert!(!out.taxonomy.is_unsatisfiable(&c("C")));
                if out.complete {
                    assert_eq!(out.taxonomy, reference.taxonomy);
                } else {
                    assert!(out.stats.dl_counting_over);
                    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
                    for sub in out.taxonomy.classes() {
                        for sup in out.taxonomy.classes() {
                            if out.taxonomy.is_subclass(sub, sup) {
                                assert!(reference.taxonomy.is_subclass(sub, sup));
                            }
                        }
                    }
                }
                if cap == 1 {
                    assert_eq!(out.complete, bounds);
                }
                eprintln!(
                    "counting threads={threads} cap={cap} bounds={bounds} complete={} settled={} dl_work={} tableau={} peak={} reference_work={work} reference_peak={}",
                    out.complete,
                    out.stats.bounds_settled,
                    out.stats.dl_work,
                    out.stats.bounds_tableau,
                    out.stats.peak_memory,
                    reference.stats.peak_memory
                );
            }
        }
    }
}
