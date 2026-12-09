use super::*;
use std::sync::{Arc, atomic::AtomicUsize};

pub(super) fn run_test(f: impl FnOnce(&mut Budget)) {
    let limits = Limits::default();
    let mut b = Budget {
        memory: Meter::new(None),
        limits: &limits,
        spent: 0,
        bound: 524_288,
        visits: 0,
        evidence: HybridEvidence::default(),
    };
    f(&mut b);
}
pub(super) fn ontology(text: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:palette:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({text})"
    ))
    .unwrap()
    .axioms
}
fn toy() -> Vec<Axiom> {
    ontology(
        "ObjectPropertyRange(:p ObjectOneOf(:red :blue))
      FunctionalObjectProperty(:p)
      DifferentIndividuals(:red :blue)
      EquivalentClasses(:Red ObjectHasValue(:p :red))
      SubClassOf(:Blend ObjectSomeValuesFrom(:p owl:Thing))
      SubClassOf(:Blend ObjectAllValuesFrom(:p ObjectOneOf(:red)))
      ClassAssertion(:Blend :b)
      Declaration(Class(:Other))",
    )
}
#[test]
fn replay_checks_original_rows_and_the_actual_witness() {
    let axioms = ontology(
        "ObjectPropertyRange(:p ObjectOneOf(:a :b))
        NegativeObjectPropertyAssertion(:p :b :b) ClassAssertion(:C :a)
        ObjectPropertyAssertion(:p :a :b)
        SubClassOf(:C ObjectExactCardinality(1 :p ObjectOneOf(:a :b)))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        let q = Query::Counter(Source::Name(1), 2);
        let mut m = model::Model {
            slots: 2,
            classes: vec![1],
            roles: vec![2, 0],
            names: vec![0, 1],
        };
        assert!(m.check(&rows, &s, q, b).unwrap());
        assert!(
            !m.check(&rows, &s, Query::Counter(Source::Name(0), 2), b)
                .unwrap()
        );
        m.roles[1] = 2;
        assert!(!m.check(&rows, &s, q, b).unwrap());
        m.roles[1] = 0;
        m.names[1] = 0;
        assert!(!m.check(&rows, &s, q, b).unwrap());
        m.names[1] = 2;
        assert!(!m.check(&rows, &s, q, b).unwrap());
        m.names[1] = 1;
        m.classes[0] = 5;
        assert!(!m.check(&rows, &s, q, b).unwrap());
        m.classes.clear();
        assert!(!m.check(&rows, &s, q, b).unwrap());
    });
}
#[test]
fn finite_exhaustion_on_infinite_chain_is_unknown() {
    let axs = ontology(
        "InverseFunctionalObjectProperty(:p)
        SubClassOf(owl:Thing ObjectSomeValuesFrom(:p owl:Thing))
        ClassAssertion(ObjectMaxCardinality(0 ObjectInverseOf(:p)) :start)",
    );
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        for n in 1..=3 {
            assert!(
                encode::witness(&s, &rows, n, Query::Consistent, b)
                    .unwrap()
                    .is_none()
            );
        }
        assert!(!encode::refuted(&s, &rows, Query::Consistent, b).unwrap());
        assert!(matches!(Answers::classify(&s, &rows, b), Err(Stop::Limit)));
    });
}
#[test]
fn aliases_and_qualified_counts_do_not_strengthen_a_refutation() {
    for (extra, consistent) in [("", true), ("DifferentIndividuals(:a :b)", false)] {
        let axs = ontology(&format!(
            "ClassAssertion(ObjectMaxCardinality(1 :r :F) :x)
          ObjectPropertyAssertion(:r :x :a) ObjectPropertyAssertion(:r :x :b)
          ClassAssertion(:F :a) ClassAssertion(:F :b) {extra}"
        ));
        let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
        run_test(|b| {
            let s = Signature::read(&rows, b).unwrap();
            assert_eq!(
                encode::refuted(&s, &rows, Query::Consistent, b).unwrap(),
                !consistent
            );
            assert_eq!(
                encode::witness(&s, &rows, 2, Query::Consistent, b)
                    .unwrap()
                    .is_some(),
                consistent
            );
        });
    }
    let axs = ontology(
        "ClassAssertion(ObjectMaxCardinality(1 :r :F) :x)
        ObjectPropertyAssertion(:r :x :a) ObjectPropertyAssertion(:r :x :b)
        ClassAssertion(:F :a) DifferentIndividuals(:a :b)",
    );
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        assert!(
            encode::witness(&s, &rows, 2, Query::Consistent, b)
                .unwrap()
                .is_some()
        );
        assert!(!encode::refuted(&s, &rows, Query::Consistent, b).unwrap());
    });
}
#[test]
fn parity_after_refusal_and_across_query_surfaces() {
    let axs = toy();
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let mut baseline = Saturation::new();
    let ordinary = baseline
        .classify(
            &rows,
            None,
            &Limits {
                threads: 1,
                hybrid: false,
                ..Limits::default()
            },
        )
        .unwrap();
    assert!(ordinary.complete);
    let expected = baseline.realization().unwrap();
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let limits = Limits {
                threads,
                expansion,
                dl_work: Some(524_288),
                ..Limits::default()
            };
            let mut sat = Saturation::new();
            let fallback = sat
                .classify(
                    &rows,
                    None,
                    &Limits {
                        dl_work: Some(1),
                        ..limits.clone()
                    },
                )
                .unwrap();
            assert!(!fallback.stats.hybrid_certified);
            assert!(fallback.stats.hybrid_work <= 1);
            let out = sat.classify(&rows, None, &limits).unwrap();
            assert!(out.stats.hybrid_certified, "work {}", out.stats.hybrid_work);
            assert!(out.complete && out.consistent);
            assert_eq!(out.taxonomy, ordinary.taxonomy);
            assert_eq!(sat.realization().unwrap(), expected);
            assert!(out.stats.hybrid_work + out.stats.conclusions <= 524_288);
        }
    }
}
#[test]
fn refused_memory_and_cancelled_replay_leave_no_evidence() {
    let axs = toy();
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    for limits in [
        Limits {
            max_memory: Some(100),
            ..Limits::default()
        },
        Limits {
            charge: Some(Arc::new(|_| false)),
            ..Limits::default()
        },
    ] {
        let paid = Arc::new(AtomicUsize::new(0));
        let session = certified::Session {
            limits: &limits,
            admitted: &paid,
            held: 0,
            peak: std::cell::Cell::new(0),
            defer: std::cell::Cell::new(false),
        };
        let mut work = 0;
        assert!(
            classify(
                &mut Saturation::new(),
                &rows,
                &session,
                &mut work,
                &mut HybridEvidence::default()
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(paid.load(Ordering::Relaxed), 0);
        assert_eq!(session.peak.get(), 0);
    }
    let limits = Limits {
        cancelled: Some(Arc::new(|| true)),
        ..Limits::default()
    };
    let mut b = Budget {
        limits: &limits,
        memory: Meter::new(None),
        spent: 63,
        bound: 100,
        visits: 0,
        evidence: HybridEvidence::default(),
    };
    assert!(matches!(
        Signature::read(&rows, &mut b),
        Err(Stop::Caller(Error::Cancelled))
    ));
}

#[test]
fn fresh_component_requires_a_checked_ground_model_and_preserves_nominals() {
    let src = "ClassAssertion(:A :a) EquivalentClasses(:A ObjectOneOf(:a))
        SubClassOf(:B ObjectSomeValuesFrom(:r :B))";
    let axs = ontology(src);
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        let g = isolated::try_model(&rows, &s, b).unwrap().unwrap().ground;
        let q = Query::Counter(Source::Class(3), 2);
        let mut m = encode::component(g, 1, q, None, b).unwrap().unwrap();
        assert!(m.check_extension(g, q, b).unwrap());
        m.roles[0] = 0;
        assert!(!m.check_extension(g, q, b).unwrap());
        m.roles[0] = 1;
        m.classes[0] = 1;
        assert!(!m.check_extension(g, q, b).unwrap());
    });
    let axs = ontology(&format!("{src} ClassAssertion(ObjectComplementOf(:A) :a)"));
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        assert!(isolated::try_model(&rows, &s, b).unwrap().is_none());
    });
}

#[test]
fn a_qualified_limit_does_not_promote_value_to_an_unqualified_universal() {
    for (bound, expected) in [
        ("ObjectMaxCardinality(1 :r)", true),
        ("ObjectMaxCardinality(1 :r :F)", false),
    ] {
        let axs = ontology(&format!(
            "SubClassOf(:A ObjectHasValue(:r :a))
              SubClassOf(:A {bound})
              SubClassOf(ObjectAllValuesFrom(:r ObjectOneOf(:a :b)) :B)"
        ));
        let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
        run_test(|b| {
            let s = Signature::read(&rows, b).unwrap();
            let r = lower::Rules::compile(&rows, &s, b).unwrap();
            let mut v = vec![0; r.cols];
            v[0] = 1;
            v[2] = 1;
            r.label(&mut v, |_| 0, 1, b).unwrap();
            assert_eq!(v[3] != 0, expected);
        });
    }
}

#[test]
fn moving_a_nominal_preserves_all_ground_obligations() {
    let axioms = ontology(
        "ClassAssertion(:A :a) ClassAssertion(:Z :z)
        DifferentIndividuals(:a :z)
        SubClassOf(:B ObjectHasValue(:r :a))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        let ground = isolated::try_model(&rows, &s, b).unwrap().unwrap().ground;
        let q = Query::Counter(Source::Class(3), 4);
        let mut m = encode::component(ground, 1, q, None, b).unwrap().unwrap();
        assert_eq!(m.names[0], 0);
        assert!(m.names[1] >= m.slots);
        assert!(m.check_extension(ground, q, b).unwrap());
        m.classes[0] = 0;
        assert!(!m.check_extension(ground, q, b).unwrap());
        m.classes[0] = 1;
        m.names[1] = 0;
        assert!(!m.check_extension(ground, q, b).unwrap());
    });
}

#[test]
fn editing_a_palette_invalidates_the_previous_certificate() {
    let mut axioms = toy();
    let extra = ontology("SubClassOf(:Other :Red)");
    let mut owned = Classifier::new();
    owned.add(&axioms);
    let limits = Limits {
        threads: 1,
        dl_work: Some(524_288),
        ..Limits::default()
    };
    for edit in 0..3 {
        if edit == 1 {
            owned.add(&extra);
            axioms.extend(extra.clone());
        }
        if edit == 2 {
            owned.remove(&extra);
            axioms.truncate(axioms.len() - extra.len());
        }
        let out = owned.classify(&limits).unwrap();
        let fresh: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut ordinary = Saturation::new();
        let baseline = ordinary
            .classify(
                &fresh,
                None,
                &Limits {
                    hybrid: false,
                    ..limits.clone()
                },
            )
            .unwrap();
        assert!(out.complete && out.stats.hybrid_certified);
        assert_eq!(out.taxonomy, baseline.taxonomy);
        assert_eq!(owned.realization(), ordinary.realization());
        let red = Class::new("urn:palette:Red");
        assert_eq!(owned.describe(&red), ordinary.describe(&red));
    }
}

#[test]
fn nested_witnesses_and_superproperty_domains_survive_a_large_abox_signature() {
    let mut source = String::from(
        "ObjectPropertyRange(:p ObjectOneOf(:u :v))
        FunctionalObjectProperty(:p)
        SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B ObjectSomeValuesFrom(:t :E))))
        SubObjectPropertyOf(:r :s)
        ObjectPropertyDomain(:s :Target)",
    );
    for i in 0..35 {
        source.push_str(&format!(" Declaration(NamedIndividual(:i{i}))"));
    }
    let axioms = ontology(&source);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    run_test(|b| {
        let s = Signature::read(&rows, b).unwrap();
        let a = s.class(&Class::new("urn:palette:A")).unwrap();
        let target = s.class(&Class::new("urn:palette:Target")).unwrap();
        let answers = Answers::classify(&s, &rows, b).unwrap();
        assert!(answers.consistent && answers.proved(a, target));
        assert!(!answers.proved(a, 1));
        assert!(b.evidence.models > 1);
    });
}

fn role_chain() -> Vec<Axiom> {
    use std::fmt::Write;
    let mut src = String::from(
        "ObjectPropertyRange(:p ObjectOneOf(:red :blue)) FunctionalObjectProperty(:p)",
    );
    for i in 0..800 {
        write!(src, " SubObjectPropertyOf(:r{i} :r{})", i + 1).unwrap();
    }
    ontology(&src)
}

fn hybrid_attempt(
    rows: &[&K],
    limits: &Limits,
) -> (Option<Taxonomy>, usize, HybridEvidence, usize) {
    let paid = Arc::new(AtomicUsize::new(0));
    let session = certified::Session {
        limits,
        admitted: &paid,
        held: 0,
        peak: 0.into(),
        defer: std::cell::Cell::new(false),
    };
    let mut work = 0;
    let mut evidence = HybridEvidence::default();
    let answer = classify(
        &mut Saturation::new(),
        rows,
        &session,
        &mut work,
        &mut evidence,
    )
    .unwrap();
    (
        answer.map(|(_, t, _)| t),
        work,
        evidence,
        session.peak.get(),
    )
}

#[test]
fn long_role_chain_exhausts_assembly_work() {
    let ax = role_chain();
    let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
    let (answer, work, evidence, _) = hybrid_attempt(
        &rows,
        &Limits {
            threads: 1,
            dl_work: Some(4343),
            ..Limits::default()
        },
    );
    assert!(answer.is_none());
    assert!(evidence.assembly > 0);
    assert!(work + evidence.assembly <= 4343);
}

#[test]
fn long_role_chain_refuses_unadmitted_closure() {
    let ax = role_chain();
    let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
    let (answer, _, _, peak) = hybrid_attempt(
        &rows,
        &Limits {
            threads: 1,
            max_memory: Some(1_500_000),
            dl_work: Some(524_288),
            ..Limits::default()
        },
    );
    assert!(answer.is_none());
    assert!(peak <= 1_500_000);
}

#[test]
fn exact_palette_budget_is_invariant_under_reordering() {
    let ax = ontology(
        "ObjectPropertyRange(:p ObjectOneOf(:v000 :v001 :v002 :v003 :v004))
        FunctionalObjectProperty(:p) ClassAssertion(:C0 :v000) ClassAssertion(:C1 :v001)
        ClassAssertion(:C2 :v002) ClassAssertion(:C3 :v003) ClassAssertion(:C4 :v004)",
    );
    let mut rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
    for cap in [54, 4096] {
        let mut first = None;
        for threads in [1, 4] {
            for expansion in [Expansion::Cautious, Expansion::Eager] {
                for _ in 0..2 {
                    let limits = Limits {
                        threads,
                        expansion,
                        dl_work: Some(cap),
                        ..Limits::default()
                    };
                    let out = Saturation::new().classify(&rows, None, &limits).unwrap();
                    if cap == 4096 {
                        assert!(out.stats.hybrid_certified);
                    }
                    let result = (
                        out.complete,
                        out.stats.hybrid_certified,
                        out.stats.hybrid_work,
                        out.stats.hybrid_evidence.assembly,
                        out.taxonomy,
                    );
                    assert_eq!(&result, first.get_or_insert_with(|| result.clone()));
                    rows.reverse();
                }
            }
        }
    }
}

#[test]
fn class_chain_stops_before_index_rows_at_the_exact_work_cutoff() {
    use std::fmt::Write;
    let mut src = String::from(
        "ObjectPropertyRange(:p ObjectOneOf(:red :blue)) FunctionalObjectProperty(:p)",
    );
    for i in 0..40 {
        write!(
            src,
            " SubClassOf(:C{i} :C{}) ClassAssertion(:C{i} :i{i})",
            i + 1
        )
        .unwrap();
    }
    let ax = ontology(&src);
    let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
    // One unit pays for roles. With a second unit the row builder starts,
    // then refuses the first inclusion scan before allocating its pair buffer.
    for (cap, enters_rows) in [(1112, false), (1113, true)] {
        let entered = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = entered.clone();
        let (answer, work, evidence, _) = admission_test::with_hook(
            move |point| {
                if point == admission_test::Point::HybridIndexRows {
                    seen.set(true);
                }
            },
            || {
                hybrid_attempt(
                    &rows,
                    &Limits {
                        threads: 1,
                        dl_work: Some(cap),
                        ..Limits::default()
                    },
                )
            },
        );
        assert!(answer.is_none());
        assert_eq!(entered.get(), enters_rows);
        assert_eq!((work, evidence.assembly), (1111, cap - 1111));
    }
}

#[test]
fn role_chain_fallback_stays_within_the_physical_heap_cap() {
    let ax = role_chain();
    let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
    let cap = 1_416_000;
    let limits = Limits {
        threads: 1,
        max_memory: Some(cap),
        dl_work: Some(524_288),
        ..Limits::default()
    };
    let (result, heap) =
        numeric::tests::measure(|| Saturation::new().classify(&rows, None, &limits));
    assert!(matches!(result, Err(Error::Memory { .. })));
    assert!(
        heap.peak <= cap,
        "allocated {} bytes under a {cap}-byte cap",
        heap.peak
    );
}

#[test]
fn unsupported_role_axiom_costs_the_same_at_either_end() {
    use std::fmt::Write;
    let mut src = String::from(
        "ObjectPropertyRange(:p ObjectOneOf(:red :blue)) FunctionalObjectProperty(:p)",
    );
    for i in 0..100 {
        write!(src, " SubObjectPropertyOf(:r{i} :r{})", i + 1).unwrap();
    }
    src.push_str(" DisjointObjectProperties(:p :q)");
    let ax = ontology(&src);
    let mut rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
    let attempt = |rows: &[&K]| {
        let out = Saturation::new()
            .classify(
                rows,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        assert!(!out.stats.hybrid_certified && out.stats.hybrid_evidence.abandoned);
        out.stats.hybrid_work
    };
    let last = attempt(&rows);
    rows.rotate_right(1);
    assert_eq!(attempt(&rows), last);
}
