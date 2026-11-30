//! The Nom rule of the rooted run (roadmap item 1283, F24 "Nominals in the disjunctive
//! rules"). A nominal with an at-most restriction over an inverse property bounds the
//! elements that reach it, and the rule names them by auxiliary constants. Each case adds
//! one disjunctive axiom that no other axiom meets, so that the rooted run takes it, and
//! runs with counting on, on one and four threads under both expansion strategies. Every
//! case must be taken whole, and the rooted run must not decline it.

use sparkles_owl::classify::{Classification, Classifier, Consistency, Expansion, Limits, Tier};
use sparkles_owl::model::*;
use sparkles_owl::ofn_read;

const EX: &str = "http://ex.org/";

/// A disjunction that no other axiom meets, so that Tier D takes each case below.
const UNION: &str = "SubClassOf(:Z ObjectUnionOf(:Z1 :Z2))";

fn c(s: &str) -> Class {
    match s {
        "Nothing" => Class::nothing(),
        _ => Class::new(format!("{EX}{s}")),
    }
}

fn axioms(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n{UNION}\n)"
    ))
    .unwrap()
    .axioms
}

fn limits(threads: usize, expansion: Expansion, merge: bool, dl_steps: bool) -> Limits {
    Limits {
        threads,
        expansion,
        counting: true,
        rooted: true,
        rooted_merge: merge,
        rooted_eq_split: merge,
        dl_steps,
        ..Limits::default()
    }
}

/// Classifies under every schedule (including concurrent multi-threaded saturation with
/// `dl_steps: false`), checks that the rooted run took every axiom within its bounds and
/// that the runs agree, and returns the last answer.
fn rooted(body: &str, asked: &[(&str, &str)]) -> Classification {
    let ax = axioms(body);
    let mut outs: Vec<(Consistency, Vec<bool>)> = Vec::new();
    let mut last = None;
    for merge in [false, true] {
        for (threads, expansion, dl_steps) in [
            (1, Expansion::Cautious, true),
            (4, Expansion::Cautious, true),
            (4, Expansion::Cautious, false),
            (1, Expansion::Eager, true),
            (4, Expansion::Eager, true),
            (4, Expansion::Eager, false),
        ] {
            let mut k = Classifier::of(&ax);
            let out = k
                .classify(&limits(threads, expansion, merge, dl_steps))
                .unwrap();
            assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
            assert_eq!(out.stats.tier, Tier::Disjunctive);
            assert!(out.stats.clauses > 0, "Tier D took no clause");
            assert!(!out.stats.dl_rooted_declined, "the rooted run declined");
            assert!(!out.stats.dl_counting_over && !out.stats.dl_rooted_over);
            assert!(out.complete);
            let got = asked
                .iter()
                .map(|(a, b)| out.taxonomy.is_subclass(&c(a), &c(b)))
                .collect();
            outs.push((out.consistency, got));
            last = Some(out);
        }
    }
    assert!(
        outs.windows(2).all(|w| w[0] == w[1]),
        "the answer depends on the schedule: {outs:?}"
    );
    last.unwrap()
}

fn check(body: &str, yes: &[(&str, &str)], no: &[(&str, &str)]) {
    let asked: Vec<(&str, &str)> = yes.iter().chain(no).copied().collect();
    let out = rooted(body, &asked);
    assert_eq!(out.consistency, Consistency::Consistent);
    for (a, b) in yes {
        assert!(
            out.taxonomy.is_subclass(&c(a), &c(b)),
            "{a} ⊑ {b} is missing"
        );
        assert!(!out.taxonomy.is_unsatisfiable(&c(a)), "{a} is satisfiable");
    }
    for (a, b) in no {
        assert!(
            !out.taxonomy.is_subclass(&c(a), &c(b)),
            "{a} ⊑ {b} is not entailed"
        );
    }
}

#[test]
fn a_nominal_with_one_predecessor_makes_every_predecessor_one_element() {
    // the hand case nominal-inverse-max: every A is b, so A ⊑ ∃t.⊤ and A ⊑ D
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(1 ObjectInverseOf(:r) owl:Thing))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         SubClassOf(:A :C)
         SubClassOf(:B ObjectSomeValuesFrom(:t owl:Thing))
         ClassAssertion(:B :b)
         EquivalentClasses(:D ObjectIntersectionOf(:C ObjectSomeValuesFrom(:t owl:Thing)))",
        &[("A", "D"), ("A", "C")],
        &[("B", "C"), ("B", "D")],
    );
}

#[test]
fn a_nominal_with_two_predecessors_bounds_a_count_through_a_successor() {
    // the hand case nominal-bounded-count: three distinct s-successors cannot all reach o
    let out = rooted(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(2 ObjectInverseOf(:r) owl:Thing))
         SubClassOf(:A ObjectMinCardinality(3 :s ObjectSomeValuesFrom(:r ObjectOneOf(:o))))
         SubClassOf(:B ObjectMinCardinality(2 :s ObjectSomeValuesFrom(:r ObjectOneOf(:o))))",
        &[("A", "Nothing"), ("B", "Nothing")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("B")));
}

#[test]
fn a_named_predecessor_of_a_nominal_decides_the_cases_of_every_predecessor() {
    // the hand case nominal-predecessor-cases: every A is a, and a is not C, so A ⊑ E
    check(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(1 ObjectInverseOf(:r) owl:Thing))
         ObjectPropertyAssertion(:r :a :o)
         SubClassOf(:A ObjectIntersectionOf(ObjectHasValue(:r :o) ObjectUnionOf(:C :E)))
         ClassAssertion(ObjectComplementOf(:C) :a)",
        &[("A", "E")],
        &[("A", "C")],
    );
}

#[test]
fn an_inverse_functional_property_into_a_nominal_needs_no_holder() {
    // the at-most restriction of an inverse functional property holds of owl:Thing
    check(
        "InverseFunctionalObjectProperty(:r)
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         ClassAssertion(:B :b)
         SubClassOf(:B :P)",
        &[("A", "P"), ("A", "B")],
        &[("P", "A")],
    );
}

#[test]
fn a_qualified_bound_counts_only_its_filler() {
    // o has at most one r-predecessor that is Q: an A that is Q is b, an A need not be
    check(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(1 ObjectInverseOf(:r) :Q))
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         ClassAssertion(:Q :b)
         ObjectPropertyAssertion(:r :b :o)
         ClassAssertion(:P :b)
         EquivalentClasses(:AQ ObjectIntersectionOf(:A :Q))",
        &[("AQ", "P")],
        &[("A", "P")],
    );
}

#[test]
fn two_steps_back_from_a_nominal_name_one_element() {
    // r is inverse functional, so the r-predecessors of the r-predecessor of o are one
    check(
        "InverseFunctionalObjectProperty(:r)
         SubClassOf(:A1 ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:r ObjectOneOf(:o))))
         SubClassOf(:A2 ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:r ObjectOneOf(:o))))
         ClassAssertion(:A1 :a)
         SubClassOf(:A1 :P)",
        &[("A2", "P")],
        &[("P", "A2")],
    );
}

#[test]
fn an_exact_bound_matching_distinct_named_predecessors_forces_membership() {
    // with at most two r-predecessors and two distinct named ones both in P, every A must
    // be a or b, so A ⊑ P
    check(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(2 ObjectInverseOf(:r) owl:Thing))
         ObjectPropertyAssertion(:r :a :o)
         ObjectPropertyAssertion(:r :b :o)
         DifferentIndividuals(:a :b)
         ClassAssertion(:P :a)
         ClassAssertion(:P :b)
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))",
        &[("A", "P")],
        &[("P", "A")],
    );
}

#[test]
fn a_bound_above_the_predecessors_entails_nothing_more() {
    // with at most three r-predecessors, two distinct named ones in P leave an A free of both
    check(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(3 ObjectInverseOf(:r) owl:Thing))
         ObjectPropertyAssertion(:r :a :o)
         ObjectPropertyAssertion(:r :b :o)
         DifferentIndividuals(:a :b)
         ClassAssertion(:P :a)
         ClassAssertion(:P :b)
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))",
        &[],
        &[("A", "P"), ("P", "A")],
    );
}

#[test]
fn a_disjunctive_nom_constant_receives_top_consequences_for_a_second_nom_step() {
    // o has at most two r-predecessors, and s is inverse functional, so at most two
    // elements reach o by s then r; three distinct t-successors cannot all do so
    let out = rooted(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(2 ObjectInverseOf(:r) owl:Thing))
         InverseFunctionalObjectProperty(:s)
         SubClassOf(:A ObjectMinCardinality(3 :t ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:r ObjectOneOf(:o)))))
         SubClassOf(:B ObjectMinCardinality(2 :t ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:r ObjectOneOf(:o)))))",
        &[("A", "Nothing"), ("B", "Nothing")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("B")));
}

#[test]
fn a_disjunctive_nom_constant_receives_disjunctive_top_axioms() {
    // every element is P or Q, and both bound s-predecessors to one, so the auxiliary
    // constants introduced for o's two r-predecessors each have at most one s-predecessor
    let out = rooted(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(2 ObjectInverseOf(:r) owl:Thing))
         SubClassOf(owl:Thing ObjectUnionOf(:P :Q))
         SubClassOf(:P ObjectMaxCardinality(1 ObjectInverseOf(:s) owl:Thing))
         SubClassOf(:Q ObjectMaxCardinality(1 ObjectInverseOf(:s) owl:Thing))
         SubClassOf(:A ObjectMinCardinality(3 :t ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:r ObjectOneOf(:o)))))
         SubClassOf(:B ObjectMinCardinality(2 :t ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:r ObjectOneOf(:o)))))",
        &[("A", "Nothing"), ("B", "Nothing")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("B")));
}

#[test]
fn a_root_pred_auxiliary_constant_receives_inverse_functional_guard() {
    // o has at most two r-predecessors (u1 < u2), and a1, a2, a3 are pairwise distinct
    // individuals each with an e-successor reaching o by r, where e ⊑ s and s is inverse
    // functional.
    let out = rooted(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(2 ObjectInverseOf(:r) owl:Thing))
         InverseFunctionalObjectProperty(:s)
         SubObjectPropertyOf(:e :s)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a1)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a2)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a3)
         DifferentIndividuals(:a1 :a2 :a3)",
        &[],
    );
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn a_root_pred_auxiliary_constant_receives_disjunctive_top_axioms() {
    // Same root-PredC auxiliary-constant path, with a disjunctive owl:Thing axiom in place
    // of InverseFunctionalObjectProperty(:s).
    let out = rooted(
        "SubClassOf(ObjectOneOf(:o) ObjectMaxCardinality(2 ObjectInverseOf(:r) owl:Thing))
         SubClassOf(owl:Thing ObjectUnionOf(:P :Q))
         SubClassOf(:P ObjectMaxCardinality(1 ObjectInverseOf(:s) owl:Thing))
         SubClassOf(:Q ObjectMaxCardinality(1 ObjectInverseOf(:s) owl:Thing))
         SubObjectPropertyOf(:e :s)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a1)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a2)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a3)
         DifferentIndividuals(:a1 :a2 :a3)",
        &[],
    );
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn a_non_maximal_root_pred_auxiliary_constant_receives_inverse_functional_guard() {
    // In successor context w = ∃r.{o}, Nom derives `⊤ → K(o) ∨ x ≈ u1`. Under the rooted
    // order with shared ground ordering, `K(o) ≻ x ≈ u1`, so `max = [K(o)]` alone: Factor
    // cannot fire and `w` never sends `REdge(w, u1)`. `PredC` forwards `K(o) ∨ x ≈ u1` to
    // the root, where `f_e(a_i) ≈ u1` is incomparable with `K(o)` and therefore maximal.
    // The root must seed `owl:Thing` consequences (the fresh guard class of
    // `InverseFunctionalObjectProperty(:s)`) at `u1` in `dl_root::flush` so that
    // `e(a1, u1)` and `e(a2, u1)` with `a1 ≠ a2` force `K(o)`, entailing `:Probe ⊑ :K`.
    check(
        "EquivalentClasses(:Probe ObjectOneOf(:o))
         SubClassOf(ObjectOneOf(:o) ObjectUnionOf(:K ObjectMaxCardinality(1 ObjectInverseOf(:r) owl:Thing)))
         InverseFunctionalObjectProperty(:s)
         SubObjectPropertyOf(:e :s)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a1)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a2)
         DifferentIndividuals(:a1 :a2)",
        &[("Probe", "K")],
        &[("K", "Probe")],
    );
}

#[test]
fn a_non_maximal_root_pred_auxiliary_constant_receives_disjunctive_top_axioms() {
    // Same non-maximal root-PredC auxiliary-constant path with a disjunctive `owl:Thing`
    // axiom in place of `InverseFunctionalObjectProperty(:s)`.
    check(
        "EquivalentClasses(:Probe ObjectOneOf(:o))
         SubClassOf(ObjectOneOf(:o) ObjectUnionOf(:K ObjectMaxCardinality(1 ObjectInverseOf(:r) owl:Thing)))
         SubClassOf(owl:Thing ObjectUnionOf(:P :Q))
         SubClassOf(:P ObjectMaxCardinality(1 ObjectInverseOf(:s) owl:Thing))
         SubClassOf(:Q ObjectMaxCardinality(1 ObjectInverseOf(:s) owl:Thing))
         SubObjectPropertyOf(:e :s)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a1)
         ClassAssertion(ObjectSomeValuesFrom(:e ObjectSomeValuesFrom(:r ObjectOneOf(:o))) :a2)
         DifferentIndividuals(:a1 :a2)",
        &[("Probe", "K")],
        &[("K", "Probe")],
    );
}
