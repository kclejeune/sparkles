//! Shrinkable EL edits, exhaustive small DL interpretations and cancellation points.
//! Set PROPTEST_CASES=1000 for a longer sweep.

#[path = "support/finite_domain.rs"]
mod finite_domain;

use finite_domain::*;
use proptest::prelude::*;
use sparkles_owl::classify::{Classification, Classifier, Consistency, Error, Gap, Limits};
use sparkles_owl::model::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn limits() -> Limits {
    Limits {
        threads: 1,
        ..Default::default()
    }
}

fn value(n: &str) -> ClassExpression {
    ClassExpression::DataHasValue(
        DataProperty::new(format!("{EX}d")),
        Literal::typed(n, "http://www.w3.org/2001/XMLSchema#integer"),
    )
}

fn el_axiom() -> impl Strategy<Value = Axiom> {
    let named = prop::sample::select(vec![ce("A"), ce("B"), ce("C"), ce("D")]);
    let role = prop::sample::select(vec![ope("r"), ope("s"), ope("t")]);
    let expr = prop_oneof![
        4 => named.clone(),
        2 => (role, named.clone()).prop_map(|(r,c)| ClassExpression::some(r,c)),
        1 => (named.clone(), named).prop_map(|(a,b)| ClassExpression::and([a,b])),
        1 => Just(ClassExpression::ObjectHasSelf(ope("r"))),
    ];
    (expr.clone(), expr).prop_map(|(a, b)| Axiom::sub_class_of(a, b))
}

#[derive(Debug)]
enum Edit {
    Toggle(Axiom),
    Remove(usize),
}

fn check_el(extra: Vec<Axiom>, changes: Vec<Edit>, index: usize) {
    let mut held = vec![
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![ope("r"), ope("s")]),
            ope("t"),
        )),
        Axiom::sub_class_of(ce("A"), ClassExpression::ObjectHasSelf(ope("r"))),
        Axiom::sub_class_of(ce("B"), ClassExpression::some(ope("s"), ce("C"))),
        Axiom::sub_class_of(ClassExpression::some(ope("t"), ce("C")), ce("D")),
        Axiom::sub_class_of(ce("D"), value("1")),
        Axiom::sub_class_of(value("1"), ce("C")),
        Axiom::sub_class_of(
            ClassExpression::ObjectOneOf([ind("i")].into_iter().collect()),
            ce("A"),
        ),
    ];
    let bridge = Axiom::sub_class_of(ce("A"), ce("B"));
    for a in extra {
        if !held.contains(&a) && a != bridge {
            held.push(a);
        }
    }
    let limits = Limits {
        el_only: true,
        ..limits()
    };
    let mut kept = Classifier::of(&held);
    assert!(kept.classify(&limits).unwrap().complete);
    let selected = held[index % held.len()].clone();
    // The bridge changes the consequences of the role chain. Also exercise rebuilds
    // on edits to roles, individuals and data, and retained state on ordinary GCIs.
    for (step, change) in [bridge.clone(), bridge, selected.clone(), selected]
        .into_iter()
        .map(Edit::Toggle)
        .chain(changes)
        .enumerate()
    {
        let edit = match change {
            Edit::Toggle(a) => a,
            Edit::Remove(i) if !held.is_empty() => held[i % held.len()].clone(),
            Edit::Remove(_) => continue,
        };
        if let Some(i) = held.iter().position(|a| *a == edit) {
            kept.remove(&[held.remove(i)]);
        } else {
            kept.add(std::slice::from_ref(&edit));
            held.push(edit.clone());
        }
        let got = kept.classify(&limits).unwrap();
        if step < 2 {
            assert!(
                got.stats.incremental,
                "bridge edit rebuilt the whole classifier"
            );
        }
        let mut fresh = Classifier::of(&held);
        let want = fresh.classify(&limits).unwrap();
        assert!(want.complete, "{:?}", fresh.excluded());
        assert_eq!(got.complete, want.complete);
        assert_eq!(got.complete_for_taken, want.complete_for_taken);
        assert_eq!(got.incomplete, want.incomplete);
        assert_eq!(got.consistency, want.consistency);
        assert_eq!(got.consistent, want.consistent);
        assert_eq!(kept.excluded(), fresh.excluded());
        assert_eq!(got.taxonomy, want.taxonomy, "step {step}, edit {edit:?}");
        assert_eq!(kept.realization(), fresh.realization());
        for name in ["A", "B", "C", "D"] {
            assert_eq!(kept.describe(&cls(name)), fresh.describe(&cls(name)));
        }
    }
}

#[derive(Debug)]
struct Counting {
    min: u32,
    max: u32,
    inverse: bool,
    functional: bool,
    different_value: bool,
    range: bool,
    assertions: Vec<(usize, usize)>,
}

fn nominal_cover() -> Axiom {
    Axiom::sub_class_of(
        Class::thing(),
        ClassExpression::ObjectOneOf([ind("i"), ind("j")].into_iter().collect()),
    )
}

impl Counting {
    fn axioms(&self) -> Vec<Axiom> {
        let r = if self.inverse { inv("r") } else { ope("r") };
        let mut axioms = vec![
            nominal_cover(),
            ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
                ind("i"),
                ind("j"),
            ]))),
            ax(AxiomKind::ClassAssertion(ce("A"), ind("i"))),
            Axiom::disjoint_classes([ce("B"), ce("C")]),
            Axiom::sub_class_of(
                ce("A"),
                ClassExpression::ObjectMinCardinality(self.min, r.clone(), Some(Box::new(ce("B")))),
            ),
            Axiom::sub_class_of(
                ce("A"),
                ClassExpression::ObjectMaxCardinality(
                    self.max,
                    r,
                    Some(Box::new(ClassExpression::or([ce("B"), ce("C")]))),
                ),
            ),
            ax(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Expression(ope("r")),
                ope("t"),
            )),
            ax(AxiomKind::TransitiveObjectProperty(ope("t"))),
            ax(AxiomKind::ObjectPropertyAssertion(
                ope("t"),
                ind("j"),
                ind("i"),
            )),
            Axiom::sub_class_of(
                ce("A"),
                ClassExpression::all(ope("t"), if self.range { ce("C") } else { ce("B") }),
            ),
            ax(AxiomKind::FunctionalDataProperty(DataProperty::new(
                format!("{EX}d"),
            ))),
            Axiom::sub_class_of(ce("A"), value("1")),
            Axiom::sub_class_of(
                ce("B"),
                value(if self.different_value { "2" } else { "01" }),
            ),
        ];
        if self.functional {
            axioms.push(ax(AxiomKind::FunctionalObjectProperty(ope("r"))));
        }
        for &(c, i) in &self.assertions {
            axioms.push(ax(AxiomKind::ClassAssertion(
                ce(["A", "B", "C"][c]),
                ind(["i", "j"][i]),
            )));
        }
        axioms
    }

    // Thing = {i,j} and i != j make these all possible interpretations up to
    // renaming. A functional integer property extends a model exactly when the
    // values forced on A and B agree at every shared element.
    fn models(&self) -> Vec<[u8; 5]> {
        let relations = (0..16u8).map(|bits| {
            let mut r: Rel = [0; MAX_DOMAIN];
            r[0] = bits & 3;
            r[1] = bits >> 2;
            r
        });
        let mut models = vec![];
        for bits in 0..64u8 {
            let [a, b, c] = [bits & 3, (bits >> 2) & 3, bits >> 4];
            let classes = [a, b, c, top_mask(2), 0];
            if a & 1 == 0
                || b & c != 0
                || (self.different_value && a & b != 0)
                || self
                    .assertions
                    .iter()
                    .any(|&(k, x)| classes[k] & (1 << x) == 0)
            {
                continue;
            }
            let range = if self.range { c } else { b };
            let exists = relations.clone().any(|r| {
                if self.functional && !rel_functional(r, 2) {
                    return false;
                }
                let rows = if self.inverse { transpose(r, 2) } else { r };
                (0..2).all(|x| {
                    a & (1 << x) == 0
                        || ((rows[x] & b).count_ones() >= self.min
                            && (rows[x] & (b | c)).count_ones() <= self.max)
                }) && relations.clone().any(|t| {
                    t[1] & 1 != 0
                        && rel_subset(r, t, 2)
                        && rel_transitive(t, 2)
                        && (0..2).all(|x| a & (1 << x) == 0 || t[x] & !range == 0)
                })
            });
            if exists {
                models.push(classes);
            }
        }
        models
    }
}

fn counting_limits() -> Limits {
    Limits {
        dl_work: Some(1024),
        dl_attempt_work: Some(1024),
        ..limits()
    }
}

fn check_models(classifier: &Classifier, out: &Classification, models: &[[u8; 5]]) {
    let excluded = classifier.excluded();
    assert!(out.complete_for_taken);
    assert_eq!(out.complete, excluded.is_empty());
    // Both budgets can exhaust a DL attempt and force a weaker retry. Without
    // that fallback, only the two-individual nominal cover may be left out.
    let stats = &out.stats;
    let exhausted = stats.dl_counting_over || stats.dl_rooted_over || stats.dl_attempt_over;
    if !out.complete && !exhausted {
        assert_eq!(excluded.len(), 1, "{excluded:?}");
        assert_eq!(excluded[0].axiom, nominal_cover().kind);
        assert!(matches!(excluded[0].gap, Gap::Outside { .. }));
    }
    if out.complete {
        assert_eq!(
            out.consistency,
            if models.is_empty() {
                Consistency::Inconsistent
            } else {
                Consistency::Consistent
            }
        );
    }
    if models.is_empty() {
        assert_ne!(out.consistency, Consistency::Consistent);
        return;
    }
    assert!(out.consistent);
    assert_ne!(out.consistency, Consistency::Inconsistent);
    let names = [
        cls("A"),
        cls("B"),
        cls("C"),
        Class::thing(),
        Class::nothing(),
    ];
    for (individual, types) in classifier.realization().unwrap().types {
        let x = ["i", "j"]
            .iter()
            .position(|n| individual.as_str() == format!("{EX}{n}"))
            .unwrap();
        for ty in types {
            let k = names.iter().position(|c| *c == ty).unwrap();
            assert!(
                models.iter().all(|m| m[k] & (1 << x) != 0),
                "false type {ty:?} for {individual:?}"
            );
        }
    }
    for (i, sub) in names.iter().enumerate() {
        for (j, sup) in names.iter().enumerate() {
            if out.taxonomy.is_subclass(sub, sup) {
                assert!(
                    models.iter().all(|m| m[i] & !m[j] == 0),
                    "false inclusion {sub:?} <= {sup:?}"
                );
            }
        }
    }
}

#[test]
fn complete_counting_cases() {
    // Each clash depends on a different constraint: the qualified maximum,
    // functionality of r, or the universal on its superproperty t.
    for (min, max, functional, range, expected) in [
        (1, 1, true, false, Consistency::Consistent),
        (2, 1, false, false, Consistency::Inconsistent),
        (2, 2, true, false, Consistency::Inconsistent),
        (1, 1, true, true, Consistency::Inconsistent),
    ] {
        let case = Counting {
            min,
            max,
            inverse: false,
            functional,
            different_value: false,
            range,
            assertions: vec![],
        };
        let models = case.models();
        let mut classifier = Classifier::of(&case.axioms());
        let out = classifier.classify(&counting_limits()).unwrap();
        assert!(out.complete, "{case:?}: {:?}", classifier.excluded());
        assert_eq!(out.consistency, expected);
        check_models(&classifier, &out, &models);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn el_edits(extra in prop::collection::vec(el_axiom(), 0..6),
        changes in prop::collection::vec(prop_oneof![el_axiom().prop_map(Edit::Toggle), (0..20usize).prop_map(Edit::Remove)], 1..8), index in 0..12usize) {
        check_el(extra, changes, index);
    }

    #[test]
    fn dl_counting(min in 0..=2u32, max in 0..=2u32, inverse in any::<bool>(),
        functional in any::<bool>(), different_value in any::<bool>(), range in any::<bool>(),
        assertions in prop::collection::vec((0..3usize,0..2usize),0..4),
        budget in 1..32usize) {
        let case = Counting { min, max, inverse, functional, different_value, range, assertions };
        let models = case.models();
        let axioms = case.axioms();
        let mut classifier = Classifier::of(&axioms);
        let answer = classifier.classify(&counting_limits()).unwrap();
        check_models(&classifier, &answer, &models);
        let tight = Limits { dl_work: Some(budget), dl_attempt_work: Some(budget), bounds: false, ..limits() };
        let mut capped = Classifier::of(&axioms);
        let limited = capped.classify(&tight).unwrap();
        check_models(&capped, &limited, &models);
    }
}

// Disjunction forces a case split to prove S(i). An existential cycle forces
// repeated labels, with an optional inverse universal constraining predecessors.
fn cyclic(depth: usize, inverse: bool) -> Vec<Axiom> {
    let mut axioms = vec![
        Axiom::sub_class_of(ce("P"), ClassExpression::or([ce("Q"), ce("R")])),
        Axiom::sub_class_of(ClassExpression::and([ce("P"), ce("Q")]), ce("S")),
        Axiom::sub_class_of(ClassExpression::and([ce("P"), ce("R")]), ce("S")),
        ax(AxiomKind::ClassAssertion(ce("P"), ind("i"))),
    ];
    let mut tail = ce("P");
    for _ in 0..depth {
        tail = ClassExpression::some(ope("r"), tail);
    }
    axioms.push(Axiom::sub_class_of(ce("P"), tail));
    if inverse {
        axioms.push(Axiom::sub_class_of(
            ce("P"),
            ClassExpression::all(inv("r"), ce("T")),
        ));
    }
    axioms
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn tableau_cancellation(depth in 1..5usize, inverse in any::<bool>(), fraction in 0..100usize) {
        let axioms = cyclic(depth,inverse);
        let calls = Arc::new(AtomicUsize::new(0));
        let run = |cut| {
            calls.store(0,Ordering::Relaxed);
            let count = calls.clone();
            Classifier::of(&axioms).classify(&Limits {
                dl_work: Some(1),
                dl_attempt_work: Some(1),
                bounds: true,
                cancelled: Some(Arc::new(move || count.fetch_add(1,Ordering::Relaxed) >= cut)),
                ..limits()
            })
        };
        let result = run(usize::MAX).unwrap();
        prop_assert!(result.complete && result.consistent);
        prop_assert!(result.stats.bounds_tableau > 0);
        let polls = calls.load(Ordering::Relaxed);
        prop_assert!(polls > 1);
        for cut in [0, polls*fraction/100] {
            prop_assert_eq!(run(cut).unwrap_err(), Error::Cancelled);
            prop_assert!(calls.load(Ordering::Relaxed) <= cut + 2);
        }
    }

    #[test]
    fn functional_integer_values(n in 0..100u32, different in any::<bool>()) {
        // The two lexical forms agree in value space exactly when the offset is zero.
        let axioms = [
            ax(AxiomKind::FunctionalDataProperty(DataProperty::new(format!("{EX}d")))),
            Axiom::sub_class_of(ce("A"), value(&n.to_string())),
            Axiom::sub_class_of(ce("A"), value(&format!("0{}", n + u32::from(different)))),
            ax(AxiomKind::ClassAssertion(ce("A"), ind("i"))),
        ];
        let full = Classifier::of(&axioms).classify(&limits()).unwrap();
        prop_assert!(full.complete);
        prop_assert_eq!(full.consistency, if different { Consistency::Inconsistent } else { Consistency::Consistent });
    }

    #[test]
    fn counting_budget(n in 3..10u32, budget in 1..8usize, inverse in any::<bool>()) {
        let r = if inverse { inv("r") } else { ope("r") };
        let min = ClassExpression::ObjectMinCardinality(n,r.clone(),Some(Box::new(ce("B"))));
        let max = ClassExpression::ObjectMaxCardinality(n-1,r,Some(Box::new(ce("B"))));
        let axioms = [Axiom::sub_class_of(ce("A"),min.clone()), Axiom::sub_class_of(ce("C"),min),
            Axiom::sub_class_of(ce("A"),max)];
        let full = Classifier::of(&axioms).classify(&Limits { bounds: false, ..limits() }).unwrap();
        prop_assert!(full.complete && full.taxonomy.is_unsatisfiable(&cls("A")));
        prop_assert!(!full.taxonomy.is_unsatisfiable(&cls("C")));
        prop_assert!(full.stats.dl_work > budget);
        let capped = Classifier::of(&axioms).classify(&Limits {
            bounds: false, dl_work: Some(budget), ..limits()
        }).unwrap();
        prop_assert!(capped.stats.dl_counting_over && !capped.complete);
        prop_assert!(!capped.taxonomy.is_unsatisfiable(&cls("C")));
        let mut clash = axioms.to_vec();
        clash.push(ax(AxiomKind::ClassAssertion(ce("A"), ind("i"))));
        let verdict = Classifier::of(&clash).classify(&limits()).unwrap();
        prop_assert_eq!(verdict.consistency, Consistency::Inconsistent);
    }
}
