//! Diagonal role atoms in the disjunctive and rooted calculi.

use sparkles_owl::classify::{Classification, Classifier, Consistency, Expansion, Limits, Tier};
use sparkles_owl::model::{Axiom, Class};
use sparkles_owl::ofn_read;
use std::collections::{BTreeMap, BTreeSet};

const EX: &str = "http://ex.org/";

// An independent GCI ensures that the selected tier has to do case analysis.
const CASES: &str = "SubClassOf(:Query ObjectUnionOf(:Left :Right))
     SubClassOf(:Left :Answer)
     SubClassOf(:Right :Answer)";

fn axioms(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

fn c(name: &str) -> Class {
    Class::new(format!("{EX}{name}"))
}

fn sub(answer: &Classification, left: &str, right: &str) -> bool {
    answer.taxonomy.is_subclass(&c(left), &c(right))
}

fn disjunctive(body: &str, rooted: bool, counting: bool) -> Classification {
    let input = axioms(&format!("{CASES}\n{body}"));
    let mut classifier = Classifier::of(&input);
    let answer = classifier
        .classify(&Limits {
            rooted,
            counting,
            ..Limits::default()
        })
        .unwrap();
    assert_eq!(answer.stats.tier, Tier::Disjunctive);
    assert!(answer.complete, "{:?}", classifier.excluded());
    assert!(sub(&answer, "Query", "Answer"));
    answer
}

#[test]
fn positive_and_negative_self_are_opposite_cases() {
    let out = disjunctive(
        "SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) :B))
         SubClassOf(:A ObjectComplementOf(ObjectHasSelf(ObjectInverseOf(:r))))
         SubClassOf(ObjectHasSelf(:r) :C)",
        false,
        false,
    );
    assert!(sub(&out, "A", "B"));
    assert!(!sub(&out, "A", "C"));
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
}

#[test]
fn a_conditional_loop_meets_hierarchy_universals_domains_ranges_and_existentials() {
    let out = disjunctive(
        "SubObjectPropertyOf(:r ObjectInverseOf(:s))
         ObjectPropertyDomain(:s :Domain)
         ObjectPropertyRange(:s :Range)
         SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) :B))
         SubClassOf(:A ObjectAllValuesFrom(:s :C))
         SubClassOf(ObjectHasSelf(:s) :D)
         SubClassOf(ObjectSomeValuesFrom(:s :C) :E)
         SubClassOf(:B ObjectIntersectionOf(:C :D :E :Domain :Range))",
        false,
        false,
    );
    for superclass in ["C", "D", "E", "Domain", "Range"] {
        assert!(sub(&out, "A", superclass), "missing A ⊑ {superclass}");
    }
}

#[test]
fn a_reflexive_role_supplies_the_loop_of_its_superrole() {
    let out = disjunctive(
        "ReflexiveObjectProperty(:r)
         SubObjectPropertyOf(:r :s)
         SubClassOf(:A ObjectAllValuesFrom(:s :C))
         SubClassOf(ObjectIntersectionOf(ObjectHasSelf(:s) :C) :D)",
        false,
        false,
    );
    assert!(sub(&out, "A", "D"));
}

#[test]
fn chains_use_a_ground_loop_only_at_its_own_endpoint() {
    for (chain, loop_at, other) in [(":r :s", ":a", ":b"), (":s :r", ":b", ":a")] {
        let body = |at| {
            format!(
                "SubObjectPropertyOf(ObjectPropertyChain({chain}) :t)
                 ClassAssertion(ObjectHasSelf(:r) {at})
                 ObjectPropertyAssertion(:s :a :b)
                 ClassAssertion(ObjectAllValuesFrom(:t :C) :a)
                 SubClassOf(:Probe ObjectOneOf(:b))"
            )
        };
        let out = disjunctive(&body(loop_at), true, false);
        assert!(sub(&out, "Probe", "C"), "chain {chain}");
        let negative = disjunctive(&body(other), true, false);
        assert!(!sub(&negative, "Probe", "C"), "chain {chain}");
    }
}

#[test]
fn a_conditional_diagonal_on_a_successor_supplies_its_filler() {
    let body = "SubClassOf(:A ObjectSomeValuesFrom(:s ObjectUnionOf(ObjectHasSelf(:r) :B)))
                SubClassOf(ObjectHasSelf(:r) :C)
                SubClassOf(:B :C)
                SubClassOf(ObjectSomeValuesFrom(:s :C) :D)";
    let out = disjunctive(body, false, false);
    assert!(sub(&out, "A", "D"));

    let out = disjunctive(
        &format!("{body} ClassAssertion(:A :a) SubClassOf(:Probe ObjectOneOf(:a))"),
        true,
        false,
    );
    assert!(sub(&out, "Probe", "D"));
}

#[test]
fn a_conditional_diagonal_over_the_predecessor_returns_to_its_holder() {
    let body = "SubClassOf(:A ObjectSomeValuesFrom(:s :B))
                SubClassOf(:B ObjectUnionOf(
                    ObjectAllValuesFrom(ObjectInverseOf(:s) ObjectHasSelf(:r))
                    ObjectAllValuesFrom(ObjectInverseOf(:s) :C)))
                SubClassOf(ObjectHasSelf(:r) :D)
                SubClassOf(:C :D)";
    let out = disjunctive(body, false, false);
    assert!(sub(&out, "A", "D"));

    let out = disjunctive(
        &format!("{body} ClassAssertion(:A :a) SubClassOf(:Probe ObjectOneOf(:a))"),
        true,
        false,
    );
    assert!(sub(&out, "Probe", "D"));
}

#[test]
fn ground_equality_turns_a_binary_edge_into_a_loop() {
    let out = disjunctive(
        "ObjectPropertyAssertion(:r :a :b)
         ClassAssertion(ObjectOneOf(:b) :a)
         SubClassOf(ObjectHasSelf(:r) :C)
         SubClassOf(:A ObjectOneOf(:a))",
        true,
        false,
    );
    assert!(sub(&out, "A", "C"));
}

#[test]
fn mixed_equality_uses_both_edge_orientations_without_promoting_query_facts() {
    for role in [":r", "ObjectInverseOf(:r)"] {
        let out = disjunctive(
            &format!(
                "ClassAssertion(ObjectComplementOf(ObjectHasSelf(:r)) :o)
                 SubClassOf(:A ObjectOneOf(:o))
                 SubClassOf(:A ObjectHasValue({role} :o))"
            ),
            true,
            false,
        );
        assert!(out.taxonomy.is_unsatisfiable(&c("A")), "{role}");
        assert!(
            out.consistent,
            "{role}: a query cannot make the root inconsistent"
        );
    }
}

#[test]
fn a_reused_successor_context_does_not_create_a_new_loop() {
    for rooted in [false, true] {
        let individual = if rooted {
            "ClassAssertion(:Anchor :o)"
        } else {
            ""
        };
        let out = disjunctive(
            &format!(
                "{individual}
                 IrreflexiveObjectProperty(:r)
                 SubClassOf(:A ObjectSomeValuesFrom(:r :A))
                 SubClassOf(:B ObjectUnionOf(ObjectHasSelf(:r) :Allowed))"
            ),
            rooted,
            false,
        );
        assert!(sub(&out, "B", "Allowed"));
        assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
    }
}

#[test]
fn disjoint_and_asymmetric_roles_clash_only_in_the_loop_branch() {
    for denial in [
        "DisjointObjectProperties(:s :t) SubObjectPropertyOf(:r :t)",
        "AsymmetricObjectProperty(:s)",
    ] {
        let out = disjunctive(
            &format!(
                "{denial}
                 SubObjectPropertyOf(:r ObjectInverseOf(:s))
                 SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) :Allowed))"
            ),
            false,
            true,
        );
        assert!(sub(&out, "A", "Allowed"), "{denial}");
        assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
    }
}

#[test]
fn an_uncounted_diagonal_keeps_the_horn_share_without_individuals() {
    for property in [
        "AsymmetricObjectProperty(:r)",
        "FunctionalObjectProperty(:r)",
    ] {
        let input = axioms(&format!(
            "{CASES}
             {property}
             SubClassOf(:A ObjectHasSelf(:r))"
        ));
        let mut classifier = Classifier::of(&input);
        let out = classifier
            .classify(&Limits {
                counting: false,
                ..Limits::default()
            })
            .unwrap();
        assert_eq!(out.stats.outside_el.taken, 1);
        let excluded = classifier.excluded();
        assert_eq!(excluded.len(), 1);
        assert_eq!(excluded[0].axiom, axioms(CASES)[0].kind);
        if property.starts_with("Asymmetric") {
            assert!(out.taxonomy.is_unsatisfiable(&c("A")));
        }
    }
}

#[test]
fn counting_an_independent_role_keeps_its_axioms() {
    let out = disjunctive(
        "SubClassOf(:A ObjectHasSelf(:r))
         SubClassOf(:A ObjectMinCardinality(2 :s :F))
         SubClassOf(ObjectMinCardinality(2 :s :F) :B)",
        false,
        true,
    );
    assert!(sub(&out, "A", "B"));
}

#[test]
fn counting_with_a_diagonal_merges_the_successor_into_the_loop() {
    for out in counted_both(
        "FunctionalObjectProperty(:r)
         SubClassOf(:A ObjectHasSelf(:r))
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(:B ObjectComplementOf(ObjectHasSelf(:r)))",
    ) {
        assert!(out.stats.clauses > 0);
        assert!(!sat(&out, "A"));
        assert!(sat(&out, "B"));
    }
}

#[test]
fn a_counted_diagonal_beside_a_minimum_takes_every_axiom() {
    // The loop of A is on the functional r, and C's minimum of two has witnesses of its
    // own holder (item 1555), so the run keeps the diagonal and the counted rules.
    let diagonal = "SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) :B))";
    let input = axioms(&format!(
        "{CASES}
         FunctionalObjectProperty(:r)
         {diagonal}
         SubClassOf(:C ObjectMinCardinality(2 :r))
         SubClassOf(:D ObjectIntersectionOf(:A ObjectComplementOf(:B)
             ObjectSomeValuesFrom(:r ObjectComplementOf(:E))))
         SubClassOf(:D :E)"
    ));
    let mut classifier = Classifier::of(&input);
    let out = classifier
        .classify(&Limits {
            counting: true,
            ..Limits::default()
        })
        .unwrap();
    assert!(sub(&out, "Query", "Answer"));
    assert!(out.taxonomy.is_unsatisfiable(&c("C")));
    // D has the loop, so its one r-neighbour is D itself, which is E
    assert!(out.taxonomy.is_unsatisfiable(&c("D")));
    assert!(sat(&out, "A"));
    assert_eq!(out.stats.outside_el.taken, 5);
    assert!(out.complete);
    assert!(classifier.excluded().is_empty());
}

#[test]
fn a_role_refusal_inside_a_rooted_diagonal_axiom_retries_without_that_axiom() {
    // With item 1283's Nom rule and item 1450's self-counting, an inverse property
    // beside a functional property and a self restriction in a rooted run is taken whole.
    let inverse_diagonal = "SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) ObjectAllValuesFrom(ObjectInverseOf(:s) :B)))";
    let input = axioms(&format!(
        "{CASES}
         ClassAssertion(:Anchor :o)
         FunctionalObjectProperty(:r)
         {inverse_diagonal}"
    ));
    let mut classifier = Classifier::of(&input);
    let out = classifier
        .classify(&Limits {
            rooted: true,
            counting: true,
            ..Limits::default()
        })
        .unwrap();
    assert!(sub(&out, "Query", "Answer"));
    assert_eq!(out.stats.outside_el.taken, 3);
    assert!(out.complete);
    assert!(
        classifier.excluded().is_empty(),
        "{:?}",
        classifier.excluded()
    );

    // A cardinality on a non-simple transitive property still refuses that axiom and
    // retries without it.
    let branch = "ObjectMaxCardinality(1 :s)";
    let diagonal = format!("SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) {branch}))");
    let input = axioms(&format!(
        "{CASES}
         ClassAssertion(:Anchor :o)
         FunctionalObjectProperty(:r)
         TransitiveObjectProperty(:s)
         {diagonal}"
    ));
    let mut classifier = Classifier::of(&input);
    let out = classifier
        .classify(&Limits {
            rooted: true,
            counting: true,
            ..Limits::default()
        })
        .unwrap();
    assert!(sub(&out, "Query", "Answer"), "{branch}");
    assert_eq!(out.stats.outside_el.taken, 2, "{branch}");
    assert!(!out.complete, "{branch}");
    let excluded = classifier.excluded();
    assert_eq!(excluded.len(), 1, "{branch}");
    assert_eq!(excluded[0].axiom, axioms(&diagonal)[0].kind, "{branch}");
}

#[test]
fn changing_the_diagonal_and_its_consumers_matches_a_fresh_run() {
    let base = axioms(&format!(
        "{CASES}
         SubObjectPropertyOf(:r :s)
         SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:r) :B))
         SubClassOf(:B :C)"
    ));
    let added = axioms("SubClassOf(ObjectHasSelf(:s) :C)");
    let limits = Limits::default();
    let mut classifier = Classifier::of(&base);
    let before = classifier.classify(&limits).unwrap();
    assert!(!sub(&before, "A", "C"));

    classifier.add(&added);
    let after = classifier.classify(&limits).unwrap();
    assert!(sub(&after, "A", "C"));
    let fresh = Classifier::of(base.iter().chain(&added))
        .classify(&limits)
        .unwrap();
    assert_eq!(after.taxonomy, fresh.taxonomy);

    classifier.remove(&added);
    assert_eq!(
        classifier.classify(&limits).unwrap().taxonomy,
        before.taxonomy
    );
}

/// Classifies `body` with counting, without the root and with it. The rooted run gets an
/// individual of its own so that the rooted rules take the ontology.
fn counted_both(body: &str) -> [Classification; 2] {
    [
        disjunctive(body, false, true),
        disjunctive(&format!("{body}\nClassAssertion(:Anchor :o)"), true, true),
    ]
}

fn sat(answer: &Classification, class: &str) -> bool {
    !answer.taxonomy.is_unsatisfiable(&c(class))
}

#[test]
fn a_functional_loop_absorbs_its_successor() {
    for out in counted_both(
        "FunctionalObjectProperty(:r)
         SubClassOf(:A ObjectHasSelf(:r))
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(:C ObjectIntersectionOf(:A ObjectComplementOf(:B)))
         SubClassOf(:D ObjectIntersectionOf(:A
             ObjectSomeValuesFrom(:r ObjectComplementOf(ObjectHasSelf(:r)))))",
    ) {
        assert!(sub(&out, "A", "B"));
        assert!(sat(&out, "A"));
        assert!(!sat(&out, "C"));
        assert!(!sat(&out, "D"));
    }
}

#[test]
fn an_at_most_one_loop_merges_with_a_qualified_successor() {
    for out in counted_both(
        "SubClassOf(:A ObjectHasSelf(:s))
         SubClassOf(:A ObjectUnionOf(:L :R))
         SubClassOf(:L :E)
         SubClassOf(:R :E)
         SubClassOf(:A ObjectMaxCardinality(1 :s :E))
         SubClassOf(:A ObjectSomeValuesFrom(:s ObjectIntersectionOf(:E :F)))
         SubClassOf(:G ObjectIntersectionOf(:A ObjectSomeValuesFrom(:s :H)))",
    ) {
        assert!(sub(&out, "A", "F"));
        assert!(sat(&out, "A"));
        // an s-successor outside E is a separate neighbour
        assert!(!sub(&out, "G", "H"));
        assert!(sat(&out, "G"));
    }
}

#[test]
fn a_loop_equates_the_predecessor_with_the_current_element() {
    // A rooted run refuses an inverse property with a maximum (the Nom rule), so this
    // case runs without the root.
    for (role, back) in [(":s", "ObjectInverseOf(:s)"), ("ObjectInverseOf(:s)", ":s")] {
        let out = disjunctive(
            &format!(
                "SubClassOf(:A ObjectSomeValuesFrom({role} :B))
             SubClassOf(:B ObjectHasSelf(:s))
             SubClassOf(:B ObjectMaxCardinality(1 {back}))
             SubClassOf(:B :C)"
            ),
            false,
            true,
        );
        {
            assert!(sub(&out, "A", "B"), "{role}");
            assert!(sub(&out, "A", "C"), "{role}");
            assert!(sat(&out, "A"), "{role}");
        }
    }
}

#[test]
fn a_reflexive_subrole_counts_the_current_element() {
    for out in counted_both(
        "ReflexiveObjectProperty(:r)
         SubObjectPropertyOf(:r :s)
         SubClassOf(:A ObjectMaxCardinality(1 :s))
         SubClassOf(:A ObjectSomeValuesFrom(:s :B))
         SubClassOf(:C ObjectMaxCardinality(1 :s :B))
         SubClassOf(:C ObjectSomeValuesFrom(:s :B))",
    ) {
        assert!(sub(&out, "A", "B"));
        assert!(sat(&out, "A"));
        // the loop is a B-neighbour only if the current element is B
        assert!(!sub(&out, "C", "B"));
        assert!(sat(&out, "C"));
    }
}

#[test]
fn the_current_element_meets_a_cardinality_in_a_negative_position() {
    for out in counted_both(
        "SubClassOf(:A ObjectHasSelf(:s))
         SubClassOf(:A ObjectComplementOf(:B))
         SubClassOf(:A ObjectSomeValuesFrom(:s :B))
         SubClassOf(ObjectMinCardinality(2 :s) :G)
         SubClassOf(:K ObjectHasSelf(:s))
         SubClassOf(:K ObjectSomeValuesFrom(:s :B))",
    ) {
        assert!(sub(&out, "A", "G"));
        // the successor of K may be K itself
        assert!(!sub(&out, "K", "G"));
        assert!(sat(&out, "K"));
    }
}

/// Classifies with counting without asserting completeness, and answers how many axioms
/// the run left out.
fn counted_any(body: &str, rooted: bool) -> (Classification, usize) {
    let anchor = if rooted {
        "ClassAssertion(:Anchor :o)"
    } else {
        ""
    };
    let input = axioms(&format!("{CASES}\n{body}\n{anchor}"));
    let mut classifier = Classifier::of(&input);
    let out = classifier
        .classify(&Limits {
            rooted,
            counting: true,
            ..Limits::default()
        })
        .unwrap();
    let excluded = classifier.excluded().len();
    (out, excluded)
}

#[test]
fn an_unrooted_minimum_beside_a_counted_loop_has_witnesses_of_each_holder() {
    // Astra's countermodel: a centre in C with two leaves in L, each leaf with a loop
    // and an edge to the centre in both directions, satisfies every axiom. Disjoint
    // witness classes for the minimum would make C unsatisfiable, while the witnesses of
    // each holder differ only under that holder (item 1555).
    let body = "SymmetricObjectProperty(:r)
                SubClassOf(:C :A)
                SubClassOf(:L :A)
                DisjointClasses(:C :L)
                SubClassOf(:A ObjectMinCardinality(2 :r))
                SubClassOf(:A ObjectMaxCardinality(2 :r))
                SubClassOf(:C ObjectAllValuesFrom(:r :L))
                SubClassOf(:L ObjectHasSelf(:r))";
    for number_order in [true, false] {
        let input = axioms(&format!("{CASES}\n{body}"));
        let mut classifier = Classifier::of(&input);
        let out = classifier
            .classify(&Limits {
                counting: true,
                number_order,
                ..Limits::default()
            })
            .unwrap();
        assert!(
            classifier.excluded().is_empty(),
            "{:?}",
            classifier.excluded()
        );
        assert!(out.complete && out.incomplete.is_empty());
        assert_eq!(out.stats.tier, Tier::Disjunctive);
        assert!(sat(&out, "C"));
        assert!(sat(&out, "L"));
        assert!(!sub(&out, "C", "L") && !sub(&out, "L", "C"));
    }
}

#[test]
fn two_witnesses_and_a_loop_under_a_maximum_of_two() {
    let body = "SubClassOf(:A ObjectHasSelf(:s))
         SubClassOf(:A ObjectMinCardinality(2 :s :B))
         SubClassOf(:A ObjectMaxCardinality(2 :s))
         SubClassOf(:C ObjectHasSelf(:s))
         SubClassOf(:C ObjectSomeValuesFrom(:s :B))
         SubClassOf(:C ObjectSomeValuesFrom(:s :D))
         SubClassOf(:C ObjectMaxCardinality(2 :s))";
    let (unrooted, excluded) = counted_any(body, false);
    assert!(unrooted.complete && excluded == 0);
    let out = disjunctive(&format!("{body}\nClassAssertion(:Anchor :o)"), true, true);
    for out in [unrooted, out] {
        // the loop is one of the two witnesses
        assert!(sub(&out, "A", "B"));
        assert!(sat(&out, "A"));
        // one of three neighbours merges, which case is open
        assert!(!sub(&out, "C", "B"));
        assert!(!sub(&out, "C", "D"));
        assert!(sat(&out, "C"));
    }
}

#[test]
fn an_equality_with_the_current_element_loops_a_second_role() {
    // The v-successor equals its holder, since r is functional and loops, so the
    // holder has a t-loop and counts itself for the maximum on t.
    for out in counted_both(
        "FunctionalObjectProperty(:r)
         SubObjectPropertyOf(:v :r)
         SubObjectPropertyOf(:v :t)
         SubClassOf(:A ObjectHasSelf(:r))
         SubClassOf(:A ObjectSomeValuesFrom(:v owl:Thing))
         SubClassOf(:A :B)
         SubClassOf(:A ObjectMaxCardinality(1 :t :B))
         SubClassOf(:A ObjectSomeValuesFrom(:t ObjectIntersectionOf(:B :K)))",
    ) {
        assert!(sub(&out, "A", "K"));
        assert!(sat(&out, "A"));
    }
}

#[test]
fn a_functional_reflexive_role_and_a_qualified_control() {
    for out in counted_both(
        "ReflexiveObjectProperty(:r)
         FunctionalObjectProperty(:r)
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(:C ObjectComplementOf(:B))
         SubClassOf(:C ObjectSomeValuesFrom(:r :B))",
    ) {
        assert!(sub(&out, "A", "B"));
        assert!(!sat(&out, "C"));
    }
    for out in counted_both(
        "ReflexiveObjectProperty(:r)
         SubClassOf(:C ObjectComplementOf(:B))
         SubClassOf(:C ObjectMaxCardinality(1 :r :B))
         SubClassOf(:C ObjectSomeValuesFrom(:r :B))",
    ) {
        // the holder is outside B, so a separate B-witness is allowed
        assert!(sat(&out, "C"));
    }
}

/// Classifies `body`, which names its own individuals, with the rooted counted rules.
fn rooted_counted(body: &str) -> Classification {
    disjunctive(body, true, true)
}

#[test]
fn a_named_individual_counts_itself_under_a_maximum() {
    let out = rooted_counted(
        "ClassAssertion(:H :a)
         ClassAssertion(ObjectHasSelf(:s) :a)
         SubClassOf(:H ObjectMaxCardinality(1 :s))
         ClassAssertion(ObjectSomeValuesFrom(:s :B) :a)
         ObjectPropertyAssertion(:t :c :a)
         SubClassOf(ObjectSomeValuesFrom(:t :B) :W)
         SubClassOf(:Probe ObjectOneOf(:a))
         SubClassOf(:Other ObjectOneOf(:c))",
    );
    assert!(sub(&out, "Probe", "B"));
    assert!(sat(&out, "Probe"));
    // c's query reads B(a) from the maximum at the constant a
    assert!(sub(&out, "Other", "W"));
    assert!(sat(&out, "Other"));
}

#[test]
fn a_named_individual_counts_itself_under_a_qualified_maximum() {
    let base = "ClassAssertion(:H :a)
         ClassAssertion(ObjectHasSelf(:s) :a)
         SubClassOf(:H ObjectMaxCardinality(1 :s :B))
         ClassAssertion(ObjectSomeValuesFrom(:s ObjectIntersectionOf(:B :K)) :a)
         ObjectPropertyAssertion(:t :c :a)
         SubClassOf(ObjectSomeValuesFrom(:t :K) :W)
         SubClassOf(:Probe ObjectOneOf(:a))
         SubClassOf(:Other ObjectOneOf(:c))";
    let out = rooted_counted(&format!("{base}\nClassAssertion(:B :a)"));
    assert!(sub(&out, "Probe", "K"));
    assert!(sub(&out, "Other", "W"));
    assert!(sat(&out, "Probe") && sat(&out, "Other"));
    // outside B, the individual is not a B-neighbour of itself
    let out = rooted_counted(base);
    assert!(!sub(&out, "Probe", "K"));
    assert!(!sub(&out, "Other", "W"));
    assert!(sat(&out, "Probe") && sat(&out, "Other"));
}

#[test]
fn a_successor_of_an_individual_counts_itself_and_meets_a_constant() {
    // H's element f(a) is its own B-neighbour by s and has the s-neighbour b in B, so
    // f(a) = b. The class Q is its own B-neighbour too, but has no instance, so its
    // equality with b stays in its query.
    let out = rooted_counted(
        "ClassAssertion(ObjectSomeValuesFrom(:e :H) :a)
         SubClassOf(:H ObjectHasSelf(:s))
         SubClassOf(:H :B)
         SubClassOf(:H ObjectMaxCardinality(1 :s :B))
         SubClassOf(:H ObjectSomeValuesFrom(:s ObjectOneOf(:b)))
         SubClassOf(:H :M)
         ClassAssertion(:B :b)
         SubClassOf(:Q ObjectHasSelf(:s))
         SubClassOf(:Q :B)
         SubClassOf(:Q ObjectMaxCardinality(1 :s :B))
         SubClassOf(:Q ObjectSomeValuesFrom(:s ObjectOneOf(:b)))
         SubClassOf(:Q :Z)
         SubClassOf(:Probe ObjectOneOf(:b))
         ObjectPropertyAssertion(:t :c :b)
         SubClassOf(ObjectSomeValuesFrom(:t :M) :W)
         SubClassOf(:Other ObjectOneOf(:c))",
    );
    assert!(sub(&out, "Probe", "M"));
    // c's query reads M(b) from the equality of f(a) and b
    assert!(sub(&out, "Other", "W"));
    assert!(sub(&out, "Probe", "H"));
    // Q is b whenever it has an instance, but Probe may be empty
    assert!(!sub(&out, "Q", "Probe"));
    assert!(!sub(&out, "Probe", "Z"));
    assert!(!sub(&out, "Probe", "Q"));
    assert!(sat(&out, "Probe") && sat(&out, "H") && sat(&out, "Q"));
}

#[test]
fn rooted_minimums_beside_a_loop() {
    let out = rooted_counted(
        "ClassAssertion(:B :b)
         SubClassOf(:A ObjectHasSelf(:s))
         SubClassOf(:A ObjectMinCardinality(2 :s ObjectOneOf(:b)))
         SubClassOf(:C ObjectHasSelf(:s))
         SubClassOf(:C ObjectMinCardinality(2 :s))
         SubClassOf(:D ObjectHasSelf(:s))
         SubClassOf(:D ObjectMaxCardinality(2 :s))
         SubClassOf(:D ObjectSomeValuesFrom(:s
             ObjectIntersectionOf(:P ObjectComplementOf(ObjectHasSelf(:s)))))
         SubClassOf(:D ObjectSomeValuesFrom(:s
             ObjectIntersectionOf(ObjectComplementOf(:P) ObjectComplementOf(ObjectHasSelf(:s)))))
         SubClassOf(:E ObjectIntersectionOf(:C ObjectMaxCardinality(2 :s)))
         SubClassOf(:E ObjectSomeValuesFrom(:s ObjectComplementOf(ObjectHasSelf(:s))))
         SubClassOf(:E ObjectSomeValuesFrom(:s :G))",
    );
    // two different s-neighbours cannot both be b
    assert!(!sat(&out, "A"));
    assert!(sat(&out, "C"));
    // the loop and two different successors without loops are three neighbours
    assert!(!sat(&out, "D"));
    assert!(sat(&out, "E"));
    assert!(!sub(&out, "E", "G"));
}

#[test]
fn a_query_conditional_holder_counts_its_constant_neighbour_itself() {
    // Only Q's query puts the individual a in H, so the maximum at a holds in that query
    // and not at the root.
    let out = rooted_counted(
        "ClassAssertion(ObjectHasSelf(:s) :a)
         ClassAssertion(ObjectSomeValuesFrom(:s :B) :a)
         SubClassOf(:H ObjectMaxCardinality(1 :s))
         SubClassOf(:Q ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:a) :H)))
         SubClassOf(ObjectSomeValuesFrom(:t :B) :W)
         SubClassOf(:Probe ObjectOneOf(:a))",
    );
    assert!(sub(&out, "Q", "W"));
    assert!(sat(&out, "Q"));
    // without Q's instance, a need not be in H or B
    assert!(!sub(&out, "Probe", "B"));
    assert!(!sub(&out, "Probe", "H"));
}

/// The `dl603` fixture `stem` with its declared classes, `owl:Thing` and `owl:Nothing`, and
/// the subsumptions between them that HermiT's taxonomy entails, closed under its
/// equivalences, `owl:Thing` and `owl:Nothing` as in `tests/dl_fixtures.rs`.
fn hermit_fixture(stem: &str) -> (Vec<Axiom>, Vec<String>, BTreeSet<(String, String)>) {
    use sparkles_owl::model::{AxiomKind, Entity};
    const THING: &str = "http://www.w3.org/2002/07/owl#Thing";
    const NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dl603");
    let text = std::fs::read_to_string(dir.join(format!("{stem}.ofn"))).unwrap();
    let doc = ofn_read::parse(&text).unwrap();
    let mut classes: BTreeSet<String> = doc
        .axioms
        .iter()
        .filter_map(|a| match &a.kind {
            AxiomKind::Declaration(Entity::Class(c)) => Some(c.as_str().to_string()),
            _ => None,
        })
        .collect();
    classes.insert(THING.to_string());
    classes.insert(NOTHING.to_string());
    let iris = |line: &str| -> Vec<String> {
        line.split('<')
            .skip(1)
            .filter_map(|p| p.split_once('>').map(|(iri, _)| iri.to_string()))
            .collect()
    };
    let mut up: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let hermit = super::oracle_store::read_oracle_file(&dir.join(format!("{stem}.hermit.ofn")))
        .unwrap()
        .unwrap();
    for line in hermit.lines() {
        let ns = iris(line);
        if line.starts_with("SubClassOf(") && ns.len() == 2 {
            up.entry(ns[0].clone()).or_default().insert(ns[1].clone());
        } else if line.starts_with("EquivalentClasses(") {
            for a in &ns {
                for b in &ns {
                    up.entry(a.clone()).or_default().insert(b.clone());
                }
            }
        }
    }
    let above = |c: &str| -> BTreeSet<String> {
        let mut seen = BTreeSet::from([c.to_string(), THING.to_string()]);
        let mut stack = vec![c.to_string()];
        while let Some(x) = stack.pop() {
            for y in up.get(&x).into_iter().flatten() {
                if seen.insert(y.clone()) {
                    stack.push(y.clone());
                }
            }
        }
        seen
    };
    let inconsistent = above(THING).contains(NOTHING);
    let mut want = BTreeSet::new();
    for a in &classes {
        let s = above(a);
        let unsat = inconsistent || s.contains(NOTHING);
        for b in &classes {
            if unsat || s.contains(b) || b == THING || a == NOTHING {
                want.insert((a.clone(), b.clone()));
            }
        }
    }
    (doc.axioms, classes.into_iter().collect(), want)
}

/// The subsumptions between `classes` that an answer holds.
fn answered(answer: &Classification, classes: &[String]) -> BTreeSet<(String, String)> {
    let mut got = BTreeSet::new();
    for a in classes {
        for b in classes {
            if answer
                .taxonomy
                .is_subclass(&Class::new(a.as_str()), &Class::new(b.as_str()))
            {
                got.insert((a.clone(), b.clone()));
            }
        }
    }
    got
}

/// Classifies the `dl603` fixture `stem` with counting and without the root, on one and
/// four threads and with both number orders. Each run must take every axiom, decide
/// consistency, leave no class incomplete and give HermiT's taxonomy exactly.
fn counted_fixture_is_exact(stem: &str) -> Vec<Classification> {
    let (input, classes, want) = hermit_fixture(stem);
    let mut answers = Vec::new();
    for threads in [1, 4] {
        for number_order in [true, false] {
            let mut classifier = Classifier::of(&input);
            let out = classifier
                .classify(&Limits {
                    threads,
                    counting: true,
                    number_order,
                    ..Limits::default()
                })
                .unwrap();
            let run = format!("{stem} on {threads} threads, order {number_order}");
            assert!(
                classifier.excluded().is_empty(),
                "{run}: left out {:?}",
                classifier.excluded()
            );
            assert!(out.complete, "{run}: incomplete");
            assert!(out.incomplete.is_empty(), "{run}: {:?}", out.incomplete);
            assert!(!out.stats.dl_over_budget, "{run}: past the bound");
            assert_eq!(out.consistency, Consistency::Consistent, "{run}");
            let got = answered(&out, &classes);
            let extra: Vec<_> = got.difference(&want).collect();
            let missing: Vec<_> = want.difference(&got).collect();
            assert!(
                extra.is_empty() && missing.is_empty(),
                "{run}: extra {extra:?}, missing {missing:?}"
            );
            answers.push(out);
        }
    }
    answers
}

/// The class `name` of a `dl603` fixture.
fn fixture_class(name: &str) -> Class {
    Class::new(format!("http://example.org/d#{name}"))
}

#[test]
fn sriq_019_a_minimum_of_two_self_loops_meets_a_functional_role() {
    // C3 needs two inverse-r1 neighbours, which are r0-successors, and r0 is functional.
    // C4 has an r0-successor, which makes it C3. HermiT also has C0 empty.
    for out in counted_fixture_is_exact("sriq-019") {
        for name in ["C0", "C3", "C4"] {
            assert!(
                out.taxonomy.is_unsatisfiable(&fixture_class(name)),
                "{name} is satisfiable"
            );
        }
        assert!(out.consistent);
    }
}

#[test]
fn sriq_033_a_reflexive_role_beside_minimums_of_two() {
    // r0 is reflexive, so every element has an inverse-r0 loop and is in C4.
    for out in counted_fixture_is_exact("sriq-033") {
        assert!(
            out.taxonomy.is_subclass(
                &Class::new("http://www.w3.org/2002/07/owl#Thing"),
                &fixture_class("C4")
            ),
            "C4 is not owl:Thing"
        );
        for name in ["C0", "C1", "C2", "C3", "C4", "C5"] {
            assert!(
                !out.taxonomy.is_unsatisfiable(&fixture_class(name)),
                "{name} is unsatisfiable"
            );
        }
    }
}

#[test]
fn adding_and_removing_a_loop_beside_a_minimum_matches_a_fresh_run() {
    // Without the loop the minimum has its witness classes, and with it each holder has
    // its own witness terms. Both answers must be those of a fresh run.
    let base = axioms(&format!(
        "{CASES}
         SubClassOf(:A ObjectMinCardinality(2 :s :B))
         SubClassOf(:A ObjectMaxCardinality(2 :s))
         SubClassOf(:C ObjectIntersectionOf(:A ObjectSomeValuesFrom(:s ObjectComplementOf(:B))))"
    ));
    let added = axioms("SubClassOf(:A ObjectHasSelf(:s))");
    let limits = Limits {
        counting: true,
        ..Limits::default()
    };
    let mut classifier = Classifier::of(&base);
    let before = classifier.classify(&limits).unwrap();
    assert!(before.complete);
    assert!(!sat(&before, "C"));
    assert!(!sub(&before, "A", "B"));

    classifier.add(&added);
    let after = classifier.classify(&limits).unwrap();
    assert!(after.complete, "{:?}", classifier.excluded());
    // the loop is one of the two B-neighbours
    assert!(sub(&after, "A", "B"));
    assert!(!sat(&after, "C"));
    let fresh = Classifier::of(base.iter().chain(&added))
        .classify(&limits)
        .unwrap();
    assert_eq!(after.taxonomy, fresh.taxonomy);

    classifier.remove(&added);
    assert_eq!(
        classifier.classify(&limits).unwrap().taxonomy,
        before.taxonomy
    );
}

#[test]
fn sriq_010_falls_back_to_the_witness_classes_past_the_bound() {
    // With algebraic cardinality reasoning, per-holder witness terms now solve sriq-010
    // with zero exclusions within the default bound. A tighter bound below the per-holder
    // work classifies again with the minimums' witness classes, which leave the self axiom
    // out as before item 1555, and an even tighter bound classifies without counting.
    let (input, classes, want) = hermit_fixture("sriq-010");
    for threads in [1, 4, 8] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let run = |dl_work: Option<usize>| {
                let mut classifier = Classifier::of(&input);
                let out = classifier
                    .classify(&Limits {
                        threads,
                        expansion,
                        counting: true,
                        dl_work,
                        ..Limits::default()
                    })
                    .unwrap();
                let excluded = classifier.excluded().len();
                (answered(&out, &classes), excluded, out)
            };
            let at = format!("{threads} threads, {expansion:?}");
            let (got, excluded, out) = run(None);
            assert_eq!(excluded, 0, "{at}");
            assert!(!out.stats.dl_over_budget, "{at}");
            assert_eq!(out.consistency, Consistency::Consistent, "{at}");
            assert_eq!(got, want, "{at}");
            let tight = out.stats.dl_work.saturating_sub(1).max(1);
            let (got, excluded, out) = run(Some(tight));
            assert_eq!(excluded, 1, "{at}");
            assert!(
                out.stats.dl_over_budget && !out.stats.dl_counting_over,
                "{at}"
            );
            assert_eq!(got, want, "{at}");
            let (got, _, out) = run(Some(1));
            assert!(out.stats.dl_counting_over, "{at}");
            assert!(got.is_subset(&want), "{at}");
        }
    }
}
